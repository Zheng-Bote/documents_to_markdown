mod hardware;
mod pdf_ocr;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use anydoc::Format;
use clap::Parser;
use walkdir::WalkDir;

use crate::hardware::{HardwareOptimizationPlan, HardwareProfilePreset};
use crate::pdf_ocr::{CliOcrMode, convert_pdf_hybrid};

const VERSION_INFO: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (anydoc 0.2.5, pdf-inspector 1.27.1 + PP-OCRv6 SIMD)"
);

const AFTER_HELP_TEXT: &str = "\
UNTERSTÜTZTE FORMATE & PRIORISIERUNG:
  Liegt eine Datei im selben Ordner in mehreren Formaten vor (z. B. report.docx
  und report.pdf), wird automatisch das Format mit der besten Struktur gewählt:

  1. Moderne XML-/Open-Standards (höchste Priorität):
     docx > docm > odt > epub > xlsx > xlsm > ods > pptx > pptm > ppsx > ppsm > odp
  2. Binäre / Legacy Office-Formate:
     xlsb > doc > xls > ppt > pps > pot
  3. Einfache Text-/Markup-Formate:
     rtf > csv
  4. Fixes Seitenlayout (niedrigste Priorität, mit Hybrid-OCR via pdf-inspector + PP-OCRv6):
     pdf

HARDWARE-ADAPTIVE PDF- & PP-OCRv6-OPTIMIERUNG (SIMD / GPU / Neural Engine):
  Für PDF-Dateien nutzt das Programm `pdf-inspector` kombiniert mit `PP-OCRv6` (ONNX):
  - Seiten mit nativem Text werden direkt extrahiert (Millisekunden).
  - Nur gescannte Seiten / Bildseiten (z. B. Seite 1 von 217) werden gerendert und via
    PP-OCRv6 erkannt.
  - Die Ausführung passt sich automatisch an die Hardware an (`--hw-info` zeigt Details):
    * Intel/AMD + dedizierte GPU (z. B. 6 Cores, 64GB RAM, 8GB VRAM):
      AVX2/AVX-512 SIMD + CUDA Execution Provider (VRAM-Arena auf 75% begrenzt).
    * Apple Silicon M1..M4 (z. B. Mac Studio M1, 32GB Unified RAM):
      ARM64 NEON SIMD + CoreML (CPU + GPU + 16-Core Neural Engine), 3 Worker × 3 Threads.
    * Apple Silicon High-End (z. B. Mac Studio M5 Max, 64GB Unified RAM):
      ARM64 NEON SIMD + CoreML (FP16-GPU + Neural Engine), 5-6 Worker, 24er Batch, 180 DPI.

BEISPIELE:
  Erkannte Hardware, SIMD-Befehlssatz und PP-OCRv6-Optimierung anzeigen:
    documents_to_md --hw-info

  Ordner konvertieren (überspringt bestehende .md, nutzt Hybrid-OCR für PDFs):
    documents_to_md data --skip-existing -o data/md/ -v

  Einzelne PDF-Datei mit explizitem Hardware-Profil konvertieren:
    documents_to_md handbuch.pdf --hw-profile mac-m5-max-64g -v

  Trockenlauf (zeigt nur an, welche Dateien/Formate gewählt würden):
    documents_to_md ./dokumente -r --dry-run";

/// Konvertiert Dokumente mithilfe von `anydoc`, `pdf-inspector` und `PP-OCRv6` in GitHub-Flavored Markdown.
#[derive(Parser, Debug)]
#[command(
    name = "documents_to_md",
    version = VERSION_INFO,
    long_version = VERSION_INFO,
    about = "Konvertiert Dokumente (DOCX, ODT, XLSX, PPTX, EPUB, RTF, CSV, PDF + PP-OCRv6) nach Markdown",
    long_about = "Konvertiert einzelne Dokumente oder ganze Ordner (optional rekursiv) mithilfe von `anydoc`, `pdf-inspector` und hardware-beschleunigtem `PP-OCRv6` (SIMD / CoreML / CUDA) in sauberes GitHub-Flavored Markdown.\n\nLiegt eine Datei im Quell-Ordner bereits in verschiedenen Formaten vor, wird automatisch das strukturell beste Input-Format genutzt.",
    after_help = AFTER_HELP_TEXT,
    disable_help_flag = true,
    disable_version_flag = true
)]
struct Cli {
    /// Eingabedatei oder Quell-Ordner (optional bei `--hw-info`)
    #[arg(value_name = "EINGABE", required_unless_present = "hw_info")]
    input: Option<PathBuf>,

    /// Optionale Zieldatei (bei Einzeldatei) oder Ziel-Ordner (bei Ordner-Konvertierung).
    /// Standardmäßig wird `<dateiname>.md` direkt neben der Quelldatei erstellt.
    #[arg(short, long, value_name = "AUSGABE")]
    output: Option<PathBuf>,

    /// Ordner rekursiv inklusive aller Unterverzeichnisse durchsuchen
    #[arg(short, long)]
    recursive: bool,

    /// Markdown direkt auf der Standardausgabe (stdout) ausgeben (nur für Einzeldateien)
    #[arg(long, conflicts_with = "output")]
    stdout: bool,

    /// Konvertierung überspringen, falls die `.md`-Zieldatei bereits existiert
    #[arg(long)]
    skip_existing: bool,

    /// Trockenlauf: Zeigt an, welche Dateien konvertiert und welche Formate übersprungen würden, ohne Dateien zu schreiben
    #[arg(long)]
    dry_run: bool,

    /// OCR-Modus für PDF-Dateien via pdf-inspector + PP-OCRv6 (`auto`, `force`, `off`)
    #[arg(long, value_enum, default_value_t = CliOcrMode::Auto, value_name = "MODUS")]
    ocr: CliOcrMode,

    /// Optionale Render-Auflösung in DPI für PDF-OCR-Seiten (Standard: hardwareabhängig 150 oder 180 DPI)
    #[arg(long, value_name = "DPI")]
    ocr_dpi: Option<f32>,

    /// Keine fehlenden PP-OCRv6 ONNX-Modelle aus dem Internet herunterladen (nur lokalen Cache nutzen)
    #[arg(long)]
    ocr_offline: bool,

    /// Hardware-Profil für SIMD / Threading / GPU-Optimierung (`auto`, `intel-6c-64g-8vram`, `mac-m1-32g`, `mac-m5-max-64g`, `cpu-simd`)
    #[arg(long, value_enum, default_value_t = HardwareProfilePreset::Auto, value_name = "PROFIL")]
    hw_profile: HardwareProfilePreset,

    /// Erkannte Computer-Hardware (CPU, SIMD, RAM, GPU/VRAM) und Optimierungsparameter anzeigen
    #[arg(long)]
    hw_info: bool,

    /// Ausführliche Ausgabe (listet u.a. ignorierte schlechtere Formate, Hardware-Profil und OCR-Statistiken auf)
    #[arg(short, long)]
    verbose: bool,

    /// Hilfe anzeigen (Kurzübersicht mit `-h`, ausführliche Hilfe mit `--help`)
    #[arg(short = 'h', long = "help", action = clap::ArgAction::Help)]
    help: Option<bool>,

    /// Programm-, anydoc- und pdf-inspector-Version anzeigen
    #[arg(short = 'V', long = "version", action = clap::ArgAction::Version)]
    version: Option<bool>,
}

/// Returns the quality priority score for a supported file extension (case-insensitive).
/// Higher score means better semantic fidelity for Markdown conversion.
pub fn extension_priority(ext: &str) -> Option<u8> {
    let ext_lower = ext.to_ascii_lowercase();
    Format::from_extension(&ext_lower)?;

    let score = match ext_lower.as_str() {
        // Tier 1: Modern XML & Structured Open Standards
        "docx" => 100,
        "docm" => 99,
        "odt" => 98,
        "epub" => 97,
        "xlsx" => 96,
        "xlsm" => 95,
        "ods" => 94,
        "pptx" => 93,
        "pptm" => 92,
        "ppsx" => 91,
        "ppsm" => 90,
        "odp" => 89,

        // Tier 2: Binary / Legacy Office Formats
        "xlsb" => 79,
        "doc" => 78,
        "xls" => 77,
        "ppt" => 76,
        "pps" => 75,
        "pot" => 74,

        // Tier 3: Rich Text & Plain Tabular
        "rtf" => 65,
        "csv" => 60,

        // Tier 4: Fixed-layout / Print Format (with hybrid pdf-inspector + PP-OCRv6 support)
        "pdf" => 10,

        _ => 50,
    };
    Some(score)
}

/// Returns the priority score for a file path, or `None` if the extension is not supported by `anydoc`.
pub fn path_priority(path: &Path) -> Option<u8> {
    let ext = path.extension()?.to_str()?;
    extension_priority(ext)
}

/// Represents a group of files in the same directory sharing the same file stem,
/// ordered from best format (index 0) to lowest priority format.
#[derive(Debug, Clone)]
pub struct CandidateGroup {
    pub parent_dir: PathBuf,
    pub stem: String,
    pub candidates: Vec<(PathBuf, u8)>,
}

impl CandidateGroup {
    pub fn best_path(&self) -> &Path {
        &self.candidates[0].0
    }

    pub fn skipped_paths(&self) -> impl Iterator<Item = &Path> {
        self.candidates.iter().skip(1).map(|(p, _)| p.as_path())
    }
}

/// Collects supported files from `dir` (recursively if `recursive` is true)
/// and groups files in the same directory with the same file stem, ordering
/// candidates by format quality (highest priority first).
pub fn collect_candidate_groups(dir: &Path, recursive: bool) -> Result<Vec<CandidateGroup>> {
    let max_depth = if recursive { usize::MAX } else { 1 };
    let mut grouped: BTreeMap<(PathBuf, String), Vec<(PathBuf, u8)>> = BTreeMap::new();

    for entry in WalkDir::new(dir)
        .max_depth(max_depth)
        .follow_links(true)
        .into_iter()
        .filter_map(|e| match e {
            Ok(entry) => Some(entry),
            Err(err) => {
                eprintln!("Warnung: Konnte Verzeichniseintrag nicht lesen: {err}");
                None
            }
        })
    {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let Some(priority) = path_priority(path) else {
            continue;
        };

        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
            continue;
        };
        let parent = path.parent().unwrap_or(dir).to_path_buf();

        grouped
            .entry((parent, stem))
            .or_default()
            .push((path.to_path_buf(), priority));
    }

    let mut result = Vec::with_capacity(grouped.len());
    for ((parent_dir, stem), mut candidates) in grouped {
        candidates.sort_by(|(path_a, prio_a), (path_b, prio_b)| {
            prio_b.cmp(prio_a).then_with(|| path_a.cmp(path_b))
        });

        result.push(CandidateGroup {
            parent_dir,
            stem,
            candidates,
        });
    }

    Ok(result)
}

fn resolve_dir_output_path(
    base_input_dir: &Path,
    output_dir: Option<&Path>,
    group: &CandidateGroup,
) -> PathBuf {
    let md_filename = format!("{}.md", group.stem);
    match output_dir {
        Some(out_root) => {
            let rel_parent = group
                .parent_dir
                .strip_prefix(base_input_dir)
                .unwrap_or(Path::new(""));
            out_root.join(rel_parent).join(md_filename)
        }
        None => group.parent_dir.join(md_filename),
    }
}

/// Converts a single document path to Markdown, using `pdf-inspector` + hardware-optimized
/// `PP-OCRv6` for PDFs that require OCR on one or more pages.
fn convert_document_to_markdown(
    path: &Path,
    cli: &Cli,
    plan: &HardwareOptimizationPlan,
) -> Result<String> {
    let is_pdf = Format::from_path(path) == Some(Format::Pdf);

    if is_pdf {
        // Fast native path first unless --ocr force is set
        if cli.ocr == CliOcrMode::Auto {
            match anydoc::to_markdown(path) {
                Ok(md) => return Ok(md),
                Err(anydoc::ConvertError::NeedsOcr { pages, page_count }) => {
                    if cli.verbose {
                        eprintln!(
                            "Info: PDF {} benötigt OCR auf {} von {} Seite(n) ({:?}) -> starte pdf-inspector + PP-OCRv6...",
                            path.display(),
                            pages.len(),
                            page_count,
                            pages
                        );
                    }
                }
                Err(err) => {
                    // For other errors, still attempt pdf-inspector hybrid pipeline before giving up
                    if cli.verbose {
                        eprintln!(
                            "Hinweis: Standard-PDF-Extraktion meldete '{err}', versuche Hybrid-OCR-Pipeline..."
                        );
                    }
                }
            }
        }

        let report = convert_pdf_hybrid(
            path,
            plan,
            cli.ocr,
            cli.ocr_dpi,
            cli.ocr_offline,
            cli.verbose,
        )?;
        if cli.verbose || !report.pages_routed_to_ocr.is_empty() {
            eprintln!(
                "PDF-Hybrid-Pipeline ({}): {} Seiten gesamt, {} OCR-Kandidaten ({:?}), {} via PP-OCRv6 erkannt (Renderer: {}, EP: {}, Dauer: {} ms [Render: {} ms, OCR: {} ms])",
                path.file_name().unwrap_or_default().to_string_lossy(),
                report.page_count,
                report.pages_needing_ocr.len(),
                report.pages_needing_ocr,
                report.pages_routed_to_ocr.len(),
                report.renderer_backend,
                report.ocr_execution_provider,
                report.total_time_ms,
                report.render_time_ms,
                report.ocr_time_ms
            );
        }
        return Ok(report.markdown);
    }

    // Non-PDF documents (DOCX, EPUB, ODT, XLSX, PPTX, RTF, CSV, ...)
    match anydoc::to_markdown(path) {
        Ok(md) => Ok(md),
        Err(anydoc::ConvertError::NeedsOcr { .. }) => {
            // In case a PDF file had a non-standard extension
            let report = convert_pdf_hybrid(
                path,
                plan,
                cli.ocr,
                cli.ocr_dpi,
                cli.ocr_offline,
                cli.verbose,
            )?;
            Ok(report.markdown)
        }
        Err(err) => Err(err).with_context(|| format!("Fehler beim Konvertieren von {}", path.display())),
    }
}

fn convert_single_file(
    cli: &Cli,
    input_file: &Path,
    plan: &HardwareOptimizationPlan,
) -> Result<()> {
    if !input_file.is_file() {
        bail!(
            "Eingabepfad ist keine reguläre Datei: {}",
            input_file.display()
        );
    }

    if path_priority(input_file).is_none() {
        bail!(
            "Nicht unterstütztes Dateiformat: {}. Unterstützt werden: docx, docm, doc, odt, xlsx, xlsm, xlsb, xls, ods, pptx, pptm, ppsx, ppsm, ppt, pps, pot, odp, epub, rtf, csv, pdf.",
            input_file.display()
        );
    }

    if cli.stdout {
        if cli.dry_run {
            println!(
                "[DRY-RUN] Würde {} nach stdout konvertieren",
                input_file.display()
            );
            return Ok(());
        }
        let markdown = convert_document_to_markdown(input_file, cli, plan)?;
        print!("{markdown}");
        return Ok(());
    }

    let output_path = match &cli.output {
        Some(out) => {
            if out.is_dir() {
                let stem = input_file
                    .file_stem()
                    .context("Eingabedatei hat keinen gültigen Dateinamen")?
                    .to_string_lossy();
                out.join(format!("{stem}.md"))
            } else {
                out.clone()
            }
        }
        None => input_file.with_extension("md"),
    };

    if cli.skip_existing && output_path.exists() {
        if cli.verbose {
            println!(
                "Überspringe {} (Zieldatei {} existiert bereits)",
                input_file.display(),
                output_path.display()
            );
        }
        return Ok(());
    }

    if cli.dry_run {
        println!(
            "[DRY-RUN] {} -> {}",
            input_file.display(),
            output_path.display()
        );
        return Ok(());
    }

    let markdown = convert_document_to_markdown(input_file, cli, plan)?;

    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "Konnte Zielverzeichnis {} nicht erstellen",
                parent.display()
            )
        })?;
    }

    fs::write(&output_path, markdown).with_context(|| {
        format!(
            "Konnte Markdown-Datei {} nicht schreiben",
            output_path.display()
        )
    })?;

    println!(
        "Konvertiert: {} -> {}",
        input_file.display(),
        output_path.display()
    );

    Ok(())
}

fn convert_directory(
    cli: &Cli,
    input_dir: &Path,
    plan: &HardwareOptimizationPlan,
) -> Result<bool> {
    if cli.stdout {
        bail!(
            "--stdout kann nur bei einer einzelnen Datei verwendet werden, nicht bei einem Ordner."
        );
    }

    let groups = collect_candidate_groups(input_dir, cli.recursive)?;
    if groups.is_empty() {
        println!(
            "Keine unterstützten Dokumente in {} gefunden{}.",
            input_dir.display(),
            if cli.recursive {
                " (rekursiv)"
            } else {
                " (nicht-rekursiv, nutze -r für Unterordner)"
            }
        );
        return Ok(true);
    }

    let mut converted_count = 0usize;
    let mut skipped_duplicates_count = 0usize;
    let mut skipped_existing_count = 0usize;
    let mut error_count = 0usize;

    for group in &groups {
        let output_path = resolve_dir_output_path(input_dir, cli.output.as_deref(), group);
        let duplicate_count = group.candidates.len().saturating_sub(1);
        skipped_duplicates_count += duplicate_count;

        if duplicate_count > 0 && (cli.verbose || cli.dry_run) {
            let skipped_list: Vec<String> = group
                .skipped_paths()
                .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
                .collect();
            println!(
                "Info: Für '{}' wird '{}' bevorzugt (ignoriere schlechtere Formate: {})",
                group.stem,
                group
                    .best_path()
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                skipped_list.join(", ")
            );
        }

        if cli.skip_existing && output_path.exists() {
            skipped_existing_count += 1;
            if cli.verbose {
                println!(
                    "Überspringe '{}' (Zieldatei {} existiert bereits)",
                    group.best_path().display(),
                    output_path.display()
                );
            }
            continue;
        }

        if cli.dry_run {
            println!(
                "[DRY-RUN] {} -> {}",
                group.best_path().display(),
                output_path.display()
            );
            converted_count += 1;
            continue;
        }

        // Try candidates in priority order (best format first; fallback if corrupted)
        let mut last_err = None;
        let mut chosen_source = None;
        let mut markdown_out = None;

        for (idx, (candidate_path, _prio)) in group.candidates.iter().enumerate() {
            match convert_document_to_markdown(candidate_path, cli, plan) {
                Ok(md) => {
                    if idx > 0 {
                        eprintln!(
                            "Hinweis: Fallback auf {} war erfolgreich.",
                            candidate_path.display()
                        );
                    }
                    chosen_source = Some(candidate_path.as_path());
                    markdown_out = Some(md);
                    break;
                }
                Err(err) => {
                    eprintln!(
                        "Warnung: Konvertierung von {} fehlgeschlagen: {err:#}",
                        candidate_path.display()
                    );
                    last_err = Some(err);
                }
            }
        }

        let (Some(source_path), Some(markdown)) = (chosen_source, markdown_out) else {
            error_count += 1;
            if let Some(err) = last_err {
                eprintln!(
                    "Fehler: Konnte kein Format für '{}' in {} konvertieren (letzter Fehler: {err:#})",
                    group.stem,
                    group.parent_dir.display()
                );
            }
            continue;
        };

        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            if let Err(err) = fs::create_dir_all(parent) {
                eprintln!(
                    "Fehler: Konnte Zielverzeichnis {} nicht erstellen: {err}",
                    parent.display()
                );
                error_count += 1;
                continue;
            }
        }

        if let Err(err) = fs::write(&output_path, markdown) {
            eprintln!(
                "Fehler: Konnte Datei {} nicht schreiben: {err}",
                output_path.display()
            );
            error_count += 1;
            continue;
        }

        converted_count += 1;
        println!(
            "Konvertiert: {} -> {}",
            source_path.display(),
            output_path.display()
        );
    }

    println!(
        "\nZusammenfassung: {} konvertiert, {} redundante Formate übersprungen, {} bereits vorhanden übersprungen, {} Fehler.",
        converted_count, skipped_duplicates_count, skipped_existing_count, error_count
    );

    Ok(error_count == 0)
}

fn run() -> Result<bool> {
    let cli = Cli::parse();
    let plan = HardwareOptimizationPlan::from_preset(cli.hw_profile);

    // Configure global Rayon thread pool according to hardware plan
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(plan.rayon_threads)
        .build_global();

    if cli.hw_info || cli.verbose {
        println!("=== Hardware- & SIMD-Optimierungsprofil ===");
        println!("{}", plan.format_summary());
        println!("===========================================");
        if cli.hw_info && cli.input.is_none() {
            return Ok(true);
        }
    }

    let Some(input) = &cli.input else {
        bail!("Kein Eingabepfad angegeben. Nutze --help für Hilfe.");
    };

    if !input.exists() {
        bail!("Eingabepfad existiert nicht: {}", input.display());
    }

    if input.is_dir() {
        convert_directory(&cli, input, &plan)
    } else {
        convert_single_file(&cli, input, &plan)?;
        Ok(true)
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(err) => {
            eprintln!("Fehler: {err:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    #[test]
    fn test_format_priority_order() {
        assert!(extension_priority("docx").unwrap() > extension_priority("odt").unwrap());
        assert!(extension_priority("odt").unwrap() > extension_priority("doc").unwrap());
        assert!(extension_priority("doc").unwrap() > extension_priority("rtf").unwrap());
        assert!(extension_priority("rtf").unwrap() > extension_priority("pdf").unwrap());

        assert!(extension_priority("xlsx").unwrap() > extension_priority("ods").unwrap());
        assert!(extension_priority("ods").unwrap() > extension_priority("xlsb").unwrap());
        assert!(extension_priority("xlsb").unwrap() > extension_priority("xls").unwrap());
        assert!(extension_priority("xls").unwrap() > extension_priority("csv").unwrap());
        assert!(extension_priority("csv").unwrap() > extension_priority("pdf").unwrap());

        assert!(extension_priority("pptx").unwrap() > extension_priority("odp").unwrap());
        assert!(extension_priority("odp").unwrap() > extension_priority("ppt").unwrap());
        assert!(extension_priority("ppt").unwrap() > extension_priority("pdf").unwrap());

        assert!(extension_priority("md").is_none());
        assert!(extension_priority("txt").is_none());
        assert!(extension_priority("png").is_none());
    }

    #[test]
    fn test_candidate_grouping_selects_best_format() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!(
            "documents_to_md_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(temp_dir.join("sub"))?;

        File::create(temp_dir.join("report.pdf"))?;
        File::create(temp_dir.join("report.doc"))?;
        File::create(temp_dir.join("report.docx"))?;
        File::create(temp_dir.join("report.rtf"))?;

        File::create(temp_dir.join("data.csv"))?;
        File::create(temp_dir.join("data.xlsx"))?;
        File::create(temp_dir.join("data.pdf"))?;

        File::create(temp_dir.join("sub").join("notes.odt"))?;
        File::create(temp_dir.join("sub").join("notes.pdf"))?;

        let non_rec_groups = collect_candidate_groups(&temp_dir, false)?;
        assert_eq!(non_rec_groups.len(), 2);

        let data_group = non_rec_groups.iter().find(|g| g.stem == "data").unwrap();
        assert_eq!(
            data_group.best_path().file_name().unwrap().to_str().unwrap(),
            "data.xlsx"
        );
        assert_eq!(data_group.candidates.len(), 3);

        let report_group = non_rec_groups.iter().find(|g| g.stem == "report").unwrap();
        assert_eq!(
            report_group.best_path().file_name().unwrap().to_str().unwrap(),
            "report.docx"
        );
        assert_eq!(report_group.candidates.len(), 4);

        let rec_groups = collect_candidate_groups(&temp_dir, true)?;
        assert_eq!(rec_groups.len(), 3);
        let notes_group = rec_groups.iter().find(|g| g.stem == "notes").unwrap();
        assert_eq!(
            notes_group.best_path().file_name().unwrap().to_str().unwrap(),
            "notes.odt"
        );

        let _ = fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn test_fallback_when_best_format_is_corrupted() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!(
            "documents_to_md_fallback_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir)?;

        File::create(temp_dir.join("table.xlsx"))?.write_all(b"not a valid zip/xlsx")?;
        File::create(temp_dir.join("table.csv"))?.write_all(b"Name,Role\nAlice,Engineer\n")?;

        let cli = Cli {
            input: Some(temp_dir.clone()),
            output: None,
            recursive: false,
            stdout: false,
            skip_existing: false,
            dry_run: false,
            ocr: CliOcrMode::Auto,
            ocr_dpi: None,
            ocr_offline: true,
            hw_profile: HardwareProfilePreset::Auto,
            hw_info: false,
            verbose: true,
            help: None,
            version: None,
        };
        let plan = HardwareOptimizationPlan::from_preset(cli.hw_profile);

        let success = convert_directory(&cli, &temp_dir, &plan)?;
        assert!(success);

        let md_path = temp_dir.join("table.md");
        assert!(md_path.exists());
        let md_content = fs::read_to_string(&md_path)?;
        assert!(md_content.contains("Alice"));
        assert!(md_content.contains("Engineer"));

        let _ = fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn test_cli_help_and_version() {
        use clap::CommandFactory;

        let mut cmd = Cli::command();
        cmd.clone().debug_assert();

        let version_out = cmd.render_version();
        assert!(version_out.contains(env!("CARGO_PKG_VERSION")));
        assert!(version_out.contains("anydoc"));
        assert!(version_out.contains("PP-OCRv6"));

        let help_out = cmd.render_long_help().to_string();
        assert!(help_out.contains("UNTERSTÜTZTE FORMATE & PRIORISIERUNG"));
        assert!(help_out.contains("HARDWARE-ADAPTIVE PDF- & PP-OCRv6-OPTIMIERUNG"));
        assert!(help_out.contains("--hw-profile"));
        assert!(help_out.contains("--ocr"));
        assert!(help_out.contains("--version"));
        assert!(help_out.contains("--help"));
    }
}
