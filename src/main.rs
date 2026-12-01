mod config;
mod frontmatter;
mod hardware;
mod ollama;
mod pdf_ocr;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use anydoc::Format;
use clap::Parser;
use walkdir::WalkDir;

use crate::config::{AppConfig, EnvOverrides};
use crate::frontmatter::{
    DEFAULT_MAX_TAGS, DEFAULT_NOTE_TYPE, FrontmatterOptions, FrontmatterTemplate,
    FrontmatterUpdateOutcome, SourceFormat, UpdateFrontmatterMode, apply_frontmatter_with_status,
    update_markdown_frontmatter,
};
use crate::hardware::{HardwareOptimizationPlan, HardwareProfilePreset};
use crate::ollama::OllamaConfig;
use crate::pdf_ocr::{CliOcrMode, convert_pdf_hybrid};

const VERSION_INFO: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (anydoc 0.2.5, pdf-inspector 1.27.1 + PP-OCRv6 SIMD)"
);

const AFTER_HELP_TEXT: &str = "\
SUPPORTED FORMATS & PRIORITIZATION:
  When a file exists in multiple formats in the same directory (e.g. report.docx
  and report.pdf), the format with the richest structure is chosen automatically:

  1. Modern XML / Open Standards (highest priority):
     docx > docm > odt > epub > xlsx > xlsm > ods > pptx > pptm > ppsx > ppsm > odp
  2. Binary / Legacy Office formats:
     xlsb > doc > xls > ppt > pps > pot
  3. Plain Text / Tabular formats:
     rtf > csv
  4. Fixed Page Layout (lowest priority, with hybrid OCR via pdf-inspector + PP-OCRv6):
     pdf

HARDWARE-ADAPTIVE PDF & PP-OCRv6 OPTIMIZATION (SIMD / GPU / Neural Engine):
  For PDF files, the program combines `pdf-inspector` with `PP-OCRv6` (ONNX):
  - Pages with native text are extracted directly in milliseconds.
  - Only scanned pages / image pages (e.g. page 1 of 217) are rasterized and processed
    via PP-OCRv6.
  - Execution automatically tunes itself to host hardware (`--hw-info` displays details):
    * Intel/AMD + dedicated GPU (e.g. 6 Cores, 64GB RAM, 8GB VRAM):
      AVX2/AVX-512 SIMD + CUDA Execution Provider (VRAM arena limited to 75%).
    * Apple Silicon M1..M4 (e.g. Mac Studio M1, 32GB Unified RAM):
      ARM64 NEON SIMD + CoreML (CPU + GPU + 16-Core Neural Engine), 3 workers × 3 threads.
    * Apple Silicon High-End (e.g. Mac Studio M5 Max, 64GB Unified RAM):
      ARM64 NEON SIMD + CoreML (FP16 GPU + Neural Engine), 5-6 workers, 24-batch, 180 DPI.

EXAMPLES:
  Display detected hardware, SIMD instruction set, and PP-OCRv6 optimization profile:
    documents_to_md --hw-info

  Convert folder (with Obsidian YAML frontmatter, skip existing .md files):
    documents_to_md data --skip-existing -o data/md/ -v

  Convert single PDF file with custom note type and extra tag:
    documents_to_md handbook.pdf --type Note --tag ai-assistant -v

  Convert without YAML frontmatter:
    documents_to_md report.docx --no-frontmatter

  Dry run (preview selected files and formats without writing to disk):
    documents_to_md ./documents -r --dry-run";

/// Converts documents into GitHub-Flavored Markdown using `anydoc`, `pdf-inspector`, and `PP-OCRv6`.
#[derive(Parser, Debug)]
#[command(
    name = "documents_to_md",
    version = VERSION_INFO,
    long_version = VERSION_INFO,
    about = "Converts documents (DOCX, ODT, XLSX, PPTX, EPUB, RTF, CSV, PDF + PP-OCRv6) to Markdown",
    long_about = "Converts single documents or entire directories (optionally recursive) using `anydoc`, `pdf-inspector`, and hardware-accelerated `PP-OCRv6` (SIMD / CoreML / CUDA) into clean GitHub-Flavored Markdown.\n\nWhen a file exists in multiple formats in the source directory, the best structural format is automatically selected.",
    after_help = AFTER_HELP_TEXT,
    disable_help_flag = true,
    disable_version_flag = true
)]
struct Cli {
    /// Input file or source directory (optional when using `--hw-info` or `DOCUMENTS_TO_MD_INPUT`)
    #[arg(value_name = "INPUT")]
    input: Option<PathBuf>,

    /// Optional target file (for single file) or target directory (for directory conversion).
    /// Defaults to `<filename>.md` next to the source file.
    #[arg(short, long, value_name = "OUTPUT")]
    output: Option<PathBuf>,

    /// Search directory recursively including all subdirectories
    #[arg(short, long)]
    recursive: bool,

    /// Output Markdown directly to standard output (stdout, single file only)
    #[arg(long, conflicts_with = "output")]
    stdout: bool,

    /// Skip conversion if target `.md` file already exists
    #[arg(long)]
    skip_existing: bool,

    /// Dry run: show which files would be converted and which formats skipped without writing files
    #[arg(long)]
    dry_run: bool,

    /// OCR mode for PDF files via pdf-inspector + PP-OCRv6 (`auto`, `force`, `off`; default: `auto`)
    #[arg(long, value_enum, value_name = "MODE")]
    ocr: Option<CliOcrMode>,

    /// Optional render resolution in DPI for PDF OCR pages (default: hardware-dependent 150 or 180 DPI)
    #[arg(long, value_name = "DPI")]
    ocr_dpi: Option<f32>,

    /// Do not download missing PP-OCRv6 ONNX models from the internet (use local cache only)
    #[arg(long)]
    ocr_offline: bool,

    /// Hardware profile preset for SIMD / Threading / GPU optimization (`auto`, `intel-6c-64g-8vram`, `mac-m1-32g`, `mac-m5-max-64g`, `cpu-simd`; default: `auto`)
    #[arg(long, value_enum, value_name = "PROFILE")]
    hw_profile: Option<HardwareProfilePreset>,

    /// Display detected computer hardware (CPU, SIMD, RAM, GPU/VRAM) and optimization tuning parameters
    #[arg(long)]
    hw_info: bool,

    /// Path to an explicit TOML configuration file (overrides auto-discovered user/local config files)
    #[arg(long, value_name = "PATH", conflicts_with = "no_config")]
    config: Option<PathBuf>,

    /// Ignore all auto-discovered TOML configuration files (`~/.config/documents_to_md/config.toml` and `.documents_to_md.toml`)
    #[arg(long)]
    no_config: bool,

    /// Disable automatic YAML frontmatter generation (enabled by default)
    #[arg(long)]
    no_frontmatter: bool,

    /// Preserve an existing YAML frontmatter block when overwriting a target `.md` file (updates Markdown body only)
    #[arg(long, conflicts_with = "skip_existing")]
    preserve_frontmatter: bool,

    /// Backfill missing YAML frontmatter (`missing`) or missing/empty fields (`fill-empty`) directly in existing `.md` files without re-converting source documents
    #[arg(
        long,
        value_enum,
        value_name = "MODE",
        conflicts_with_all = ["no_frontmatter", "preserve_frontmatter", "skip_existing", "stdout"]
    )]
    update_frontmatter: Option<UpdateFrontmatterMode>,

    /// Optional directory containing original source documents to link `source` and read metadata during `--update-frontmatter`
    #[arg(long, value_name = "DIR")]
    source_dir: Option<PathBuf>,

    /// Note `type` field in generated YAML frontmatter (default: `Reference`)
    #[arg(long = "type", value_name = "TYPE")]
    note_type: Option<String>,

    /// Override `notebook` field in YAML frontmatter (defaults to target folder name)
    #[arg(long, value_name = "NAME")]
    notebook: Option<String>,

    /// Optional `status` field in YAML frontmatter (e.g. `active`, `deprecated`)
    #[arg(long, value_name = "STATUS")]
    status: Option<String>,

    /// Override auto-extracted `description` field in YAML frontmatter
    #[arg(long, value_name = "TEXT")]
    description: Option<String>,

    /// Additional tag(s) for YAML frontmatter (repeatable; combined with auto-extracted content keywords)
    #[arg(long = "tag", action = clap::ArgAction::Append, value_name = "TAG")]
    tags: Vec<String>,

    /// Maximum number of auto-extracted content tags in YAML frontmatter (default: `5`)
    #[arg(long, value_name = "COUNT")]
    max_tags: Option<usize>,

    /// Format of the `source` link in YAML frontmatter (`relative`, `wikilink`, `file-uri`, `absolute`; default: `relative`)
    #[arg(long, value_enum, value_name = "FORMAT")]
    source_format: Option<SourceFormat>,

    /// Optional Obsidian vault root directory (used with `--source-format wikilink` for vault-relative links)
    #[arg(long, value_name = "DIR")]
    vault_root: Option<PathBuf>,

    /// Path to an external Obsidian/Templater YAML frontmatter template file (also via `DOCUMENTS_TO_MD_TEMPLATE`)
    #[arg(long, value_name = "PATH")]
    frontmatter_template: Option<PathBuf>,

    /// Opt-in local Ollama model for semantic frontmatter `description` and `tags` (default: disabled / 100% offline)
    #[arg(long, value_name = "MODEL")]
    ollama_model: Option<String>,

    /// Base URL for local Ollama HTTP API (default: `OLLAMA_HOST` or `http://127.0.0.1:11434`)
    #[arg(long, value_name = "URL")]
    ollama_url: Option<String>,

    /// HTTP timeout in seconds for Ollama enrichment requests (default: `30`)
    #[arg(long, value_name = "SECONDS")]
    ollama_timeout: Option<u64>,

    /// Verbose output (lists ignored lower-priority formats, hardware profile details, and OCR statistics)
    #[arg(short, long)]
    verbose: bool,

    /// Show help (short overview with `-h`, extended help with `--help`)
    #[arg(short = 'h', long = "help", action = clap::ArgAction::Help)]
    help: Option<bool>,

    /// Display program, anydoc, and pdf-inspector versions
    #[arg(short = 'V', long = "version", action = clap::ArgAction::Version)]
    version: Option<bool>,
}

/// Effective runtime settings resolved from built-in defaults, TOML config files,
/// environment variables (`DOCUMENTS_TO_MD_*`), and explicit CLI arguments
/// (`CLI > ENV > local config > user config > defaults`).
#[derive(Debug, Clone)]
struct EffectiveSettings {
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    recursive: bool,
    stdout: bool,
    skip_existing: bool,
    dry_run: bool,
    ocr: CliOcrMode,
    ocr_dpi: Option<f32>,
    ocr_offline: bool,
    hw_profile: HardwareProfilePreset,
    hw_info: bool,
    verbose: bool,
    update_frontmatter: Option<UpdateFrontmatterMode>,
    source_dir: Option<PathBuf>,
    frontmatter: FrontmatterOptions,
    loaded_config_paths: Vec<PathBuf>,
}

impl Cli {
    /// Resolves `(explicit_config_path, no_config)` with `CLI > ENV` precedence before loading TOML files.
    fn resolve_config_loading(&self, env: &EnvOverrides) -> (Option<PathBuf>, bool) {
        if self.no_config {
            (None, true)
        } else if self.config.is_some() {
            (self.config.clone(), false)
        } else if env.no_config == Some(true) {
            (None, true)
        } else {
            (env.config.clone(), false)
        }
    }

    fn resolve_settings(
        &self,
        env: &EnvOverrides,
        cfg: &AppConfig,
    ) -> Result<EffectiveSettings> {
        let input = self.input.clone().or_else(|| env.input.clone());

        // Output vs. stdout (CLI > ENV)
        let (output, stdout) = if self.stdout {
            (None, true)
        } else if self.output.is_some() {
            (self.output.clone(), false)
        } else if env.stdout == Some(true) {
            (None, true)
        } else {
            (env.output.clone(), false)
        };

        // Frontmatter enabled (CLI > ENV > config > default true)
        let frontmatter_enabled = if self.no_frontmatter {
            false
        } else if let Some(no_fm) = env.no_frontmatter {
            !no_fm
        } else {
            cfg.frontmatter_enabled.unwrap_or(true)
        };

        // Skip-existing vs. preserve-frontmatter (CLI > ENV > config)
        let (skip_existing, preserve_frontmatter) = if self.skip_existing {
            (true, false)
        } else if self.preserve_frontmatter {
            (false, true)
        } else if env.skip_existing == Some(true) {
            (true, false)
        } else if env.preserve_frontmatter == Some(true) {
            (false, true)
        } else {
            (
                env.skip_existing.or(cfg.skip_existing).unwrap_or(false),
                env.preserve_frontmatter
                    .or(cfg.preserve_frontmatter)
                    .unwrap_or(false),
            )
        };

        // Update-frontmatter mode (CLI > ENV; CLI normal-conversion flags suppress ENV update mode)
        let cli_forces_conversion_mode =
            self.no_frontmatter || self.preserve_frontmatter || self.skip_existing || self.stdout;
        let update_frontmatter = if self.update_frontmatter.is_some() {
            self.update_frontmatter
        } else if cli_forces_conversion_mode {
            None
        } else {
            env.update_frontmatter
        };

        // Precedence for template: CLI > ENV (DOCUMENTS_TO_MD_FRONTMATTER_TEMPLATE / DOCUMENTS_TO_MD_TEMPLATE) > config
        let template_path = self
            .frontmatter_template
            .clone()
            .or_else(|| env.frontmatter_template.clone())
            .or_else(|| cfg.frontmatter_template.clone());

        let template = if let Some(path) = template_path {
            if self.frontmatter_template.is_some()
                || frontmatter_enabled
                || update_frontmatter.is_some()
            {
                Some(FrontmatterTemplate::from_file(&path)?)
            } else {
                None
            }
        } else {
            None
        };

        let extra_tags = if !self.tags.is_empty() {
            self.tags.clone()
        } else if let Some(ref env_tags) = env.tags {
            env_tags.clone()
        } else {
            cfg.tags.clone().unwrap_or_default()
        };

        let note_type_val = self
            .note_type
            .clone()
            .or_else(|| env.note_type.clone())
            .or_else(|| cfg.note_type.clone());
        let status_val = self
            .status
            .clone()
            .or_else(|| env.status.clone())
            .or_else(|| cfg.status.clone());

        // Opt-in local Ollama enrichment: CLI > ENV > config
        let ollama_model = self
            .ollama_model
            .clone()
            .or_else(|| env.ollama_model.clone())
            .or_else(|| cfg.ollama_model.clone())
            .filter(|m| !m.trim().is_empty());
        let ollama_url = self
            .ollama_url
            .clone()
            .or_else(|| env.ollama_url.clone())
            .or_else(|| cfg.ollama_url.clone());
        let ollama_timeout = self
            .ollama_timeout
            .or(env.ollama_timeout)
            .or(cfg.ollama_timeout);
        let ollama = ollama_model
            .map(|model| OllamaConfig::new(model, ollama_url.as_deref(), ollama_timeout));

        let frontmatter = FrontmatterOptions {
            enabled: frontmatter_enabled,
            preserve_existing: preserve_frontmatter,
            note_type: note_type_val
                .clone()
                .unwrap_or_else(|| DEFAULT_NOTE_TYPE.to_string()),
            note_type_explicit: note_type_val.is_some(),
            notebook: self
                .notebook
                .clone()
                .or_else(|| env.notebook.clone())
                .or_else(|| cfg.notebook.clone()),
            status: status_val.clone().unwrap_or_default(),
            status_explicit: status_val.is_some(),
            description: self
                .description
                .clone()
                .or_else(|| env.description.clone())
                .or_else(|| cfg.description.clone()),
            extra_tags,
            max_tags: self
                .max_tags
                .or(env.max_tags)
                .or(cfg.max_tags)
                .unwrap_or(DEFAULT_MAX_TAGS),
            source_format: self
                .source_format
                .or(env.source_format)
                .or(cfg.source_format)
                .unwrap_or(SourceFormat::Relative),
            vault_root: self
                .vault_root
                .clone()
                .or_else(|| env.vault_root.clone())
                .or_else(|| cfg.vault_root.clone()),
            template,
            ollama,
        };

        Ok(EffectiveSettings {
            input,
            output,
            recursive: self.recursive || env.recursive.or(cfg.recursive).unwrap_or(false),
            stdout,
            skip_existing,
            dry_run: self.dry_run || env.dry_run.unwrap_or(false),
            ocr: self.ocr.or(env.ocr).or(cfg.ocr).unwrap_or(CliOcrMode::Auto),
            ocr_dpi: self.ocr_dpi.or(env.ocr_dpi).or(cfg.ocr_dpi),
            ocr_offline: self.ocr_offline || env.ocr_offline.or(cfg.ocr_offline).unwrap_or(false),
            hw_profile: self
                .hw_profile
                .or(env.hw_profile)
                .or(cfg.hw_profile)
                .unwrap_or(HardwareProfilePreset::Auto),
            hw_info: self.hw_info || env.hw_info.unwrap_or(false),
            verbose: self.verbose || env.verbose.or(cfg.verbose).unwrap_or(false),
            update_frontmatter,
            source_dir: self
                .source_dir
                .clone()
                .or_else(|| env.source_dir.clone())
                .or_else(|| cfg.source_dir.clone()),
            frontmatter,
            loaded_config_paths: cfg.loaded_paths.clone(),
        })
    }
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
                eprintln!("Warning: Could not read directory entry: {err}");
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
    settings: &EffectiveSettings,
    plan: &HardwareOptimizationPlan,
) -> Result<String> {
    let is_pdf = Format::from_path(path) == Some(Format::Pdf);

    if is_pdf {
        // Fast native path first unless --ocr force is set
        if settings.ocr == CliOcrMode::Auto {
            match anydoc::to_markdown(path) {
                Ok(md) => return Ok(md),
                Err(anydoc::ConvertError::NeedsOcr { pages, page_count }) => {
                    if settings.verbose {
                        eprintln!(
                            "Info: PDF {} requires OCR on {} of {} page(s) ({:?}) -> initiating pdf-inspector + PP-OCRv6...",
                            path.display(),
                            pages.len(),
                            page_count,
                            pages
                        );
                    }
                }
                Err(err) => {
                    // For other errors, still attempt pdf-inspector hybrid pipeline before giving up
                    if settings.verbose {
                        eprintln!(
                            "Notice: Standard PDF extraction reported '{err}', trying hybrid OCR pipeline..."
                        );
                    }
                }
            }
        }

        let report = convert_pdf_hybrid(
            path,
            plan,
            settings.ocr,
            settings.ocr_dpi,
            settings.ocr_offline,
            settings.verbose,
        )?;
        if settings.verbose || !report.pages_routed_to_ocr.is_empty() {
            eprintln!(
                "PDF Hybrid Pipeline ({}): {} total pages, {} OCR candidates ({:?}), {} recognized via PP-OCRv6 (Renderer: {}, EP: {}, Duration: {} ms [Render: {} ms, OCR: {} ms])",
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
                settings.ocr,
                settings.ocr_dpi,
                settings.ocr_offline,
                settings.verbose,
            )?;
            Ok(report.markdown)
        }
        Err(err) => Err(err).with_context(|| format!("Error converting {}", path.display())),
    }
}

fn convert_single_file(
    settings: &EffectiveSettings,
    input_file: &Path,
    plan: &HardwareOptimizationPlan,
) -> Result<()> {
    if !input_file.is_file() {
        bail!(
            "Input path is not a regular file: {}",
            input_file.display()
        );
    }

    if path_priority(input_file).is_none() {
        bail!(
            "Unsupported file format: {}. Supported formats are: docx, docm, doc, odt, xlsx, xlsm, xlsb, xls, ods, pptx, pptm, ppsx, ppsm, ppt, pps, pot, odp, epub, rtf, csv, pdf.",
            input_file.display()
        );
    }

    if settings.stdout {
        if settings.dry_run {
            println!(
                "[DRY-RUN] Would convert {} to stdout",
                input_file.display()
            );
            return Ok(());
        }
        let raw_markdown = convert_document_to_markdown(input_file, settings, plan)?;
        let (markdown, _) =
            apply_frontmatter_with_status(raw_markdown, input_file, None, &settings.frontmatter);
        use std::io::Write;
        if let Err(err) = std::io::stdout().write_all(markdown.as_bytes())
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(err).context("Could not write Markdown to stdout");
        }
        return Ok(());
    }

    let output_path = match &settings.output {
        Some(out) => {
            if out.is_dir() {
                let stem = input_file
                    .file_stem()
                    .context("Input file has no valid file stem")?
                    .to_string_lossy();
                out.join(format!("{stem}.md"))
            } else {
                out.clone()
            }
        }
        None => input_file.with_extension("md"),
    };

    if settings.skip_existing && output_path.exists() {
        if settings.verbose {
            println!(
                "Skipping {} (target file {} already exists)",
                input_file.display(),
                output_path.display()
            );
        }
        return Ok(());
    }

    if settings.dry_run {
        println!(
            "[DRY-RUN] {} -> {}",
            input_file.display(),
            output_path.display()
        );
        return Ok(());
    }

    let raw_markdown = convert_document_to_markdown(input_file, settings, plan)?;
    let (markdown, preserved_fm) = apply_frontmatter_with_status(
        raw_markdown,
        input_file,
        Some(&output_path),
        &settings.frontmatter,
    );

    if settings.verbose && preserved_fm {
        println!(
            "Info: Preserved existing YAML frontmatter in {}",
            output_path.display()
        );
    }

    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "Could not create target directory {}",
                parent.display()
            )
        })?;
    }

    fs::write(&output_path, markdown).with_context(|| {
        format!(
            "Could not write Markdown file {}",
            output_path.display()
        )
    })?;

    println!(
        "Converted: {} -> {}",
        input_file.display(),
        output_path.display()
    );

    Ok(())
}

fn convert_directory(
    settings: &EffectiveSettings,
    input_dir: &Path,
    plan: &HardwareOptimizationPlan,
) -> Result<bool> {
    if settings.stdout {
        bail!(
            "--stdout can only be used with a single file, not with a directory."
        );
    }

    let groups = collect_candidate_groups(input_dir, settings.recursive)?;
    if groups.is_empty() {
        println!(
            "No supported documents found in {}{}.",
            input_dir.display(),
            if settings.recursive {
                " (recursive)"
            } else {
                " (non-recursive, use -r for subfolders)"
            }
        );
        return Ok(true);
    }

    let mut converted_count = 0usize;
    let mut skipped_duplicates_count = 0usize;
    let mut skipped_existing_count = 0usize;
    let mut error_count = 0usize;

    for group in &groups {
        let output_path = resolve_dir_output_path(input_dir, settings.output.as_deref(), group);
        let duplicate_count = group.candidates.len().saturating_sub(1);
        skipped_duplicates_count += duplicate_count;

        if duplicate_count > 0 && (settings.verbose || settings.dry_run) {
            let skipped_list: Vec<String> = group
                .skipped_paths()
                .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
                .collect();
            println!(
                "Info: For '{}', choosing '{}' (ignoring lower-priority formats: {})",
                group.stem,
                group
                    .best_path()
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                skipped_list.join(", ")
            );
        }

        if settings.skip_existing && output_path.exists() {
            skipped_existing_count += 1;
            if settings.verbose {
                println!(
                    "Skipping '{}' (target file {} already exists)",
                    group.best_path().display(),
                    output_path.display()
                );
            }
            continue;
        }

        if settings.dry_run {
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
            match convert_document_to_markdown(candidate_path, settings, plan) {
                Ok(md) => {
                    if idx > 0 {
                        eprintln!(
                            "Notice: Fallback to {} succeeded.",
                            candidate_path.display()
                        );
                    }
                    chosen_source = Some(candidate_path.as_path());
                    markdown_out = Some(md);
                    break;
                }
                Err(err) => {
                    eprintln!(
                        "Warning: Conversion of {} failed: {err:#}",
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
                    "Error: Could not convert any format for '{}' in {} (last error: {err:#})",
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
                    "Error: Could not create target directory {}: {err}",
                    parent.display()
                );
                error_count += 1;
                continue;
            }
        }

        let (markdown, preserved_fm) = apply_frontmatter_with_status(
            markdown,
            source_path,
            Some(&output_path),
            &settings.frontmatter,
        );
        if settings.verbose && preserved_fm {
            println!(
                "Info: Preserved existing YAML frontmatter in {}",
                output_path.display()
            );
        }

        if let Err(err) = fs::write(&output_path, markdown) {
            eprintln!(
                "Error: Could not write file {}: {err}",
                output_path.display()
            );
            error_count += 1;
            continue;
        }

        converted_count += 1;
        println!(
            "Converted: {} -> {}",
            source_path.display(),
            output_path.display()
        );
    }

    println!(
        "\nSummary: {} converted, {} redundant format(s) skipped, {} existing skipped, {} error(s).",
        converted_count, skipped_duplicates_count, skipped_existing_count, error_count
    );

    Ok(error_count == 0)
}

fn is_markdown_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

/// Finds the highest-priority original source document matching `md_path`'s file stem
/// in `search_dir` (e.g. `report.docx` > `report.epub` > `report.pdf`).
fn find_best_source_in_dir(search_dir: &Path, stem: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(search_dir).ok()?;
    let mut best: Option<(PathBuf, u8)> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(priority) = path_priority(&path) else {
            continue;
        };
        let Some(cand_stem) = path.file_stem().map(|s| s.to_string_lossy()) else {
            continue;
        };
        if cand_stem != stem {
            continue;
        }

        let replace = match &best {
            None => true,
            Some((best_path, best_prio)) => {
                priority > *best_prio || (priority == *best_prio && path < *best_path)
            }
        };
        if replace {
            best = Some((path, priority));
        }
    }

    best.map(|(p, _)| p)
}

/// Locates a matching original source file for `md_path` in `--source-dir` (checking
/// the matching relative subfolder first, then root) or next to `md_path` itself.
fn find_matching_source_document(
    md_path: &Path,
    base_md_dir: Option<&Path>,
    source_dir: Option<&Path>,
) -> Option<PathBuf> {
    let stem = md_path.file_stem()?.to_string_lossy();

    if let Some(src_root) = source_dir {
        if let Some(md_root) = base_md_dir
            && let Some(md_parent) = md_path.parent()
            && let Ok(rel_dir) = md_parent.strip_prefix(md_root)
            && !rel_dir.as_os_str().is_empty()
        {
            let mirrored_dir = src_root.join(rel_dir);
            if mirrored_dir.is_dir()
                && let Some(found) = find_best_source_in_dir(&mirrored_dir, &stem)
            {
                return Some(found);
            }
        }
        return find_best_source_in_dir(src_root, &stem);
    }

    let parent = md_path.parent()?;
    let search_dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    find_best_source_in_dir(search_dir, &stem)
}

fn update_frontmatter_single_file(
    settings: &EffectiveSettings,
    md_path: &Path,
    mode: UpdateFrontmatterMode,
) -> Result<()> {
    if !is_markdown_file(md_path) {
        bail!(
            "--update-frontmatter expects a `.md` file or directory, got: {}",
            md_path.display()
        );
    }

    let content = fs::read_to_string(md_path)
        .with_context(|| format!("Could not read Markdown file {}", md_path.display()))?;
    let matched_source =
        find_matching_source_document(md_path, None, settings.source_dir.as_deref());

    if settings.verbose
        && let Some(ref src) = matched_source
    {
        println!(
            "Info: Matched source document for {} -> {}",
            md_path.display(),
            src.display()
        );
    }

    match update_markdown_frontmatter(
        &content,
        md_path,
        matched_source.as_deref(),
        mode,
        &settings.frontmatter,
    ) {
        FrontmatterUpdateOutcome::Added(new_content) => {
            if settings.dry_run {
                println!(
                    "[DRY-RUN] Would add missing frontmatter to {}",
                    md_path.display()
                );
            } else {
                fs::write(md_path, new_content).with_context(|| {
                    format!("Could not write updated Markdown file {}", md_path.display())
                })?;
                println!("Added frontmatter: {}", md_path.display());
            }
        }
        FrontmatterUpdateOutcome::Updated {
            content: new_content,
            updated_fields,
        } => {
            if settings.dry_run {
                println!(
                    "[DRY-RUN] Would update frontmatter in {} (fields: {})",
                    md_path.display(),
                    updated_fields.join(", ")
                );
            } else {
                fs::write(md_path, new_content).with_context(|| {
                    format!("Could not write updated Markdown file {}", md_path.display())
                })?;
                println!(
                    "Updated frontmatter: {} (fields: {})",
                    md_path.display(),
                    updated_fields.join(", ")
                );
            }
        }
        FrontmatterUpdateOutcome::Unchanged => {
            if settings.verbose || settings.dry_run {
                println!("Unchanged: {}", md_path.display());
            }
        }
    }

    Ok(())
}

fn update_frontmatter_directory(
    settings: &EffectiveSettings,
    input_dir: &Path,
    mode: UpdateFrontmatterMode,
) -> Result<bool> {
    let max_depth = if settings.recursive { usize::MAX } else { 1 };
    let mut md_files: Vec<PathBuf> = WalkDir::new(input_dir)
        .max_depth(max_depth)
        .follow_links(true)
        .into_iter()
        .filter_map(|e| match e {
            Ok(entry) => Some(entry.into_path()),
            Err(err) => {
                eprintln!("Warning: Could not read directory entry: {err}");
                None
            }
        })
        .filter(|p| is_markdown_file(p))
        .collect();
    md_files.sort();

    if md_files.is_empty() {
        println!(
            "No Markdown (.md) files found in {}{}.",
            input_dir.display(),
            if settings.recursive {
                " (recursive)"
            } else {
                " (non-recursive, use -r for subfolders)"
            }
        );
        return Ok(true);
    }

    let mut added_count = 0usize;
    let mut updated_count = 0usize;
    let mut unchanged_count = 0usize;
    let mut error_count = 0usize;

    for md_path in &md_files {
        let content = match fs::read_to_string(md_path) {
            Ok(c) => c,
            Err(err) => {
                eprintln!("Error: Could not read {}: {err}", md_path.display());
                error_count += 1;
                continue;
            }
        };

        let matched_source =
            find_matching_source_document(md_path, Some(input_dir), settings.source_dir.as_deref());

        if settings.verbose
            && let Some(ref src) = matched_source
        {
            println!(
                "Info: Matched source document for {} -> {}",
                md_path.display(),
                src.display()
            );
        }

        match update_markdown_frontmatter(
            &content,
            md_path,
            matched_source.as_deref(),
            mode,
            &settings.frontmatter,
        ) {
            FrontmatterUpdateOutcome::Added(new_content) => {
                if settings.dry_run {
                    println!(
                        "[DRY-RUN] Would add missing frontmatter to {}",
                        md_path.display()
                    );
                    added_count += 1;
                } else if let Err(err) = fs::write(md_path, new_content) {
                    eprintln!("Error: Could not write {}: {err}", md_path.display());
                    error_count += 1;
                } else {
                    println!("Added frontmatter: {}", md_path.display());
                    added_count += 1;
                }
            }
            FrontmatterUpdateOutcome::Updated {
                content: new_content,
                updated_fields,
            } => {
                if settings.dry_run {
                    println!(
                        "[DRY-RUN] Would update frontmatter in {} (fields: {})",
                        md_path.display(),
                        updated_fields.join(", ")
                    );
                    updated_count += 1;
                } else if let Err(err) = fs::write(md_path, new_content) {
                    eprintln!("Error: Could not write {}: {err}", md_path.display());
                    error_count += 1;
                } else {
                    println!(
                        "Updated frontmatter: {} (fields: {})",
                        md_path.display(),
                        updated_fields.join(", ")
                    );
                    updated_count += 1;
                }
            }
            FrontmatterUpdateOutcome::Unchanged => {
                unchanged_count += 1;
                if settings.verbose {
                    println!("Unchanged: {}", md_path.display());
                }
            }
        }
    }

    println!(
        "\nSummary: {} frontmatter added, {} updated, {} unchanged, {} error(s).",
        added_count, updated_count, unchanged_count, error_count
    );

    Ok(error_count == 0)
}

fn run() -> Result<bool> {
    let cli = Cli::parse();
    let env_overrides = EnvOverrides::from_process_env()?;
    let (explicit_cfg, no_config) = cli.resolve_config_loading(&env_overrides);
    let app_config = AppConfig::load(explicit_cfg.as_deref(), no_config)?;
    let settings = cli.resolve_settings(&env_overrides, &app_config)?;
    let plan = HardwareOptimizationPlan::from_preset(settings.hw_profile);

    // Configure global Rayon thread pool according to hardware plan
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(plan.rayon_threads)
        .build_global();

    if settings.hw_info {
        println!("=== Hardware & SIMD Optimization Profile ===");
        println!("{}", plan.format_summary());
        println!("===========================================");
        return Ok(true);
    }

    if settings.verbose {
        if !settings.loaded_config_paths.is_empty() {
            let paths: Vec<String> = settings
                .loaded_config_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            println!("Info: Loaded config file(s): {}", paths.join(", "));
        }
        println!("=== Hardware & SIMD Optimization Profile ===");
        println!("{}", plan.format_summary());
        println!("===========================================");
    }

    let Some(ref input) = settings.input else {
        bail!("No input path provided (pass <INPUT> or set DOCUMENTS_TO_MD_INPUT). Use --help for usage.");
    };

    if !input.exists() {
        bail!("Input path does not exist: {}", input.display());
    }

    if let Some(update_mode) = settings.update_frontmatter {
        if let Some(ref src_dir) = settings.source_dir
            && !src_dir.is_dir()
        {
            bail!(
                "Source directory specified via --source-dir does not exist or is not a directory: {}",
                src_dir.display()
            );
        }
        return if input.is_dir() {
            update_frontmatter_directory(&settings, input, update_mode)
        } else {
            update_frontmatter_single_file(&settings, input, update_mode)?;
            Ok(true)
        };
    }

    if input.is_dir() {
        convert_directory(&settings, input, &plan)
    } else {
        convert_single_file(&settings, input, &plan)?;
        Ok(true)
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(err) => {
            eprintln!("Error: {err:#}");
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
            ocr: None,
            ocr_dpi: None,
            ocr_offline: true,
            hw_profile: None,
            hw_info: false,
            config: None,
            no_config: true,
            no_frontmatter: false,
            preserve_frontmatter: false,
            update_frontmatter: None,
            source_dir: None,
            note_type: None,
            notebook: None,
            status: None,
            description: None,
            tags: Vec::new(),
            max_tags: None,
            source_format: None,
            vault_root: None,
            frontmatter_template: None,
            ollama_model: None,
            ollama_url: None,
            ollama_timeout: None,
            verbose: true,
            help: None,
            version: None,
        };
        let settings = cli.resolve_settings(&EnvOverrides::default(), &AppConfig::default())?;
        let plan = HardwareOptimizationPlan::from_preset(settings.hw_profile);

        let success = convert_directory(&settings, &temp_dir, &plan)?;
        assert!(success);

        let md_path = temp_dir.join("table.md");
        assert!(md_path.exists());
        let md_content = fs::read_to_string(&md_path)?;
        assert!(md_content.starts_with("---\ntype: Reference\n"));
        assert!(md_content.contains("title: \"table\"\n"));
        assert!(md_content.contains("source: \"table.csv\"\n"));
        assert!(md_content.contains(
            "modification date: <% tp.file.last_modified_date(\"YYYY-MM-DD HH:mm:ss\") %>\n"
        ));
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
        assert!(help_out.contains("SUPPORTED FORMATS & PRIORITIZATION"));
        assert!(help_out.contains("HARDWARE-ADAPTIVE PDF & PP-OCRv6 OPTIMIZATION"));
        assert!(help_out.contains("--hw-profile"));
        assert!(help_out.contains("--ocr"));
        assert!(help_out.contains("--version"));
        assert!(help_out.contains("--help"));
    }

    #[test]
    fn test_hw_info_arg_parsing() {
        let cli_no_input = Cli::try_parse_from(["documents_to_md", "--hw-info"]).unwrap();
        assert!(cli_no_input.hw_info);
        assert!(cli_no_input.input.is_none());

        let cli_with_input = Cli::try_parse_from(["documents_to_md", "data", "--hw-info"]).unwrap();
        assert!(cli_with_input.hw_info);
        assert_eq!(cli_with_input.input, Some(PathBuf::from("data")));

        let cli_preserve =
            Cli::try_parse_from(["documents_to_md", "data", "--preserve-frontmatter"]).unwrap();
        assert!(cli_preserve.preserve_frontmatter);

        // --preserve-frontmatter conflicts with --skip-existing
        assert!(
            Cli::try_parse_from([
                "documents_to_md",
                "data",
                "--preserve-frontmatter",
                "--skip-existing"
            ])
            .is_err()
        );

        // --source-format variants & --vault-root parsing
        let cli_wiki = Cli::try_parse_from([
            "documents_to_md",
            "data",
            "--source-format",
            "wikilink",
            "--vault-root",
            "/tmp/vault",
        ])
        .unwrap();
        assert_eq!(cli_wiki.source_format, Some(SourceFormat::Wikilink));
        assert_eq!(cli_wiki.vault_root, Some(PathBuf::from("/tmp/vault")));

        let cli_uri = Cli::try_parse_from([
            "documents_to_md",
            "data",
            "--source-format",
            "file-uri",
        ])
        .unwrap();
        assert_eq!(cli_uri.source_format, Some(SourceFormat::FileUri));

        let cli_abs = Cli::try_parse_from([
            "documents_to_md",
            "data",
            "--source-format",
            "absolute",
        ])
        .unwrap();
        assert_eq!(cli_abs.source_format, Some(SourceFormat::Absolute));

        let cli_tpl = Cli::try_parse_from([
            "documents_to_md",
            "data",
            "--frontmatter-template",
            "/tmp/entity.md",
        ])
        .unwrap();
        assert_eq!(
            cli_tpl.frontmatter_template,
            Some(PathBuf::from("/tmp/entity.md"))
        );

        // --config & --no-config parsing and mutual exclusion
        let cli_cfg = Cli::try_parse_from([
            "documents_to_md",
            "data",
            "--config",
            "/tmp/custom.toml",
        ])
        .unwrap();
        assert_eq!(cli_cfg.config, Some(PathBuf::from("/tmp/custom.toml")));
        assert!(!cli_cfg.no_config);

        assert!(
            Cli::try_parse_from([
                "documents_to_md",
                "data",
                "--config",
                "/tmp/custom.toml",
                "--no-config"
            ])
            .is_err()
        );
    }

    #[test]
    fn test_config_cli_precedence_overrides_config_values() -> Result<()> {
        let cfg = AppConfig::parse_toml(
            r#"
recursive = true
preserve_frontmatter = true

[frontmatter]
type = "Note"
source_format = "wikilink"
max_tags = 3
tags = ["from-config"]

[ocr]
mode = "off"
dpi = 120
"#,
            Path::new("/tmp"),
            "precedence.toml",
        )?;

        // Without CLI/ENV overrides, config values apply
        let cli_defaults = Cli::try_parse_from(["documents_to_md", "data"]).unwrap();
        let eff_from_cfg = cli_defaults.resolve_settings(&EnvOverrides::default(), &cfg)?;
        assert!(eff_from_cfg.recursive);
        assert!(eff_from_cfg.frontmatter.preserve_existing);
        assert!(!eff_from_cfg.skip_existing);
        assert_eq!(eff_from_cfg.frontmatter.note_type, "Note");
        assert_eq!(eff_from_cfg.frontmatter.source_format, SourceFormat::Wikilink);
        assert_eq!(eff_from_cfg.frontmatter.max_tags, 3);
        assert_eq!(eff_from_cfg.frontmatter.extra_tags, vec!["from-config"]);
        assert_eq!(eff_from_cfg.ocr, CliOcrMode::Off);
        assert_eq!(eff_from_cfg.ocr_dpi, Some(120.0));

        // ENV overrides config values, and CLI overrides both ENV and config
        let env = EnvOverrides::from_lookup(|k| match k {
            "DOCUMENTS_TO_MD_TYPE" => Some("Service".to_string()),
            "DOCUMENTS_TO_MD_SOURCE_FORMAT" => Some("absolute".to_string()),
            "DOCUMENTS_TO_MD_MAX_TAGS" => Some("4".to_string()),
            "DOCUMENTS_TO_MD_TAGS" => Some("from-env".to_string()),
            "DOCUMENTS_TO_MD_OCR" => Some("auto".to_string()),
            "DOCUMENTS_TO_MD_INPUT" => Some("env_input".to_string()),
            _ => None,
        })?;
        let cli_no_args = Cli::try_parse_from(["documents_to_md"]).unwrap();
        let eff_from_env = cli_no_args.resolve_settings(&env, &cfg)?;
        assert_eq!(eff_from_env.input, Some(PathBuf::from("env_input")));
        assert_eq!(eff_from_env.frontmatter.note_type, "Service");
        assert_eq!(eff_from_env.frontmatter.source_format, SourceFormat::Absolute);
        assert_eq!(eff_from_env.frontmatter.max_tags, 4);
        assert_eq!(eff_from_env.frontmatter.extra_tags, vec!["from-env"]);
        assert_eq!(eff_from_env.ocr, CliOcrMode::Auto);
        assert_eq!(eff_from_env.ocr_dpi, Some(120.0)); // untouched config fallback

        // Explicit CLI flags override both ENV and config values (including --skip-existing beating config preserve_frontmatter)
        let cli_override = Cli::try_parse_from([
            "documents_to_md",
            "data",
            "--skip-existing",
            "--type",
            "ADR",
            "--source-format",
            "file-uri",
            "--max-tags",
            "6",
            "--tag",
            "from-cli",
            "--ocr",
            "force",
            "--ocr-dpi",
            "200",
        ])
        .unwrap();
        let eff_override = cli_override.resolve_settings(&env, &cfg)?;
        assert_eq!(eff_override.input, Some(PathBuf::from("data")));
        assert!(eff_override.skip_existing);
        assert!(!eff_override.frontmatter.preserve_existing);
        assert_eq!(eff_override.frontmatter.note_type, "ADR");
        assert_eq!(eff_override.frontmatter.source_format, SourceFormat::FileUri);
        assert_eq!(eff_override.frontmatter.max_tags, 6);
        assert_eq!(eff_override.frontmatter.extra_tags, vec!["from-cli"]);
        assert_eq!(eff_override.ocr, CliOcrMode::Force);
        assert_eq!(eff_override.ocr_dpi, Some(200.0));
        assert!(eff_override.frontmatter.ollama.is_none());

        // Ollama CLI flags override config values
        let cli_ollama = Cli::try_parse_from([
            "documents_to_md",
            "data",
            "--ollama-model",
            "llama3.2:3b",
            "--ollama-url",
            "http://localhost:11434/",
            "--ollama-timeout",
            "45",
        ])
        .unwrap();
        let eff_ollama = cli_ollama.resolve_settings(&EnvOverrides::default(), &cfg)?;
        let ollama_cfg = eff_ollama.frontmatter.ollama.expect("ollama enabled");
        assert_eq!(ollama_cfg.model, "llama3.2:3b");
        assert_eq!(ollama_cfg.url, "http://localhost:11434");
        assert_eq!(ollama_cfg.timeout_secs, 45);

        // --update-frontmatter parsing & flag conflicts
        let cli_upd = Cli::try_parse_from([
            "documents_to_md",
            "data/md",
            "--update-frontmatter",
            "fill-empty",
            "--source-dir",
            "data",
        ])
        .unwrap();
        assert_eq!(
            cli_upd.update_frontmatter,
            Some(UpdateFrontmatterMode::FillEmpty)
        );
        assert_eq!(cli_upd.source_dir, Some(PathBuf::from("data")));

        for conflicting in [
            "--no-frontmatter",
            "--preserve-frontmatter",
            "--skip-existing",
            "--stdout",
        ] {
            assert!(
                Cli::try_parse_from([
                    "documents_to_md",
                    "data",
                    "--update-frontmatter",
                    "missing",
                    conflicting,
                ])
                .is_err(),
                "Expected conflict with {conflicting}"
            );
        }
        Ok(())
    }

    #[test]
    fn test_update_frontmatter_directory_matches_best_source_in_source_dir() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!(
            "documents_to_md_upd_dir_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        let src_dir = temp_dir.join("originals/sub");
        let md_dir = temp_dir.join("notes/sub");
        fs::create_dir_all(&src_dir)?;
        fs::create_dir_all(&md_dir)?;

        // Two formats exist in source_dir: epub has higher priority than pdf
        File::create(src_dir.join("Guide.pdf"))?;
        File::create(src_dir.join("Guide.epub"))?;

        let md_file = md_dir.join("Guide.md");
        fs::write(
            &md_file,
            "# Guide\n\nThis comprehensive architecture guide explains local search pipelines in Rust.\n",
        )?;

        let cli = Cli::try_parse_from([
            "documents_to_md",
            md_dir.parent().unwrap().to_str().unwrap(),
            "-r",
            "--no-config",
            "--update-frontmatter",
            "missing",
            "--source-dir",
            src_dir.parent().unwrap().to_str().unwrap(),
        ])?;
        let settings = cli.resolve_settings(&EnvOverrides::default(), &AppConfig::default())?;
        let ok = update_frontmatter_directory(
            &settings,
            md_dir.parent().unwrap(),
            UpdateFrontmatterMode::Missing,
        )?;
        assert!(ok);

        let updated = fs::read_to_string(&md_file)?;
        assert!(updated.starts_with("---\ntype: Reference\n"));
        assert!(updated.contains("title: \"Guide\"\n"));
        assert!(updated.contains("notebook: \"sub\"\n"));
        assert!(updated.contains("source: \"../../originals/sub/Guide.epub\"\n"));
        assert!(updated.contains(
            "description: \"This comprehensive architecture guide explains local search pipelines in Rust.\"\n"
        ));

        let _ = fs::remove_dir_all(&temp_dir);
        Ok(())
    }
}
