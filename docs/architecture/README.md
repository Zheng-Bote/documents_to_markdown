# Architektur-Diagramme

Diese Diagramme beschreiben die Architektur von **documents_to_md** auf Basis des
aktuellen Quellcodes (v0.5.0). Sie sind mit [D2](https://d2lang.com) erstellt und
liegen sowohl als lesbare `.d2`-Quellen als auch als gerenderte `.svg`-Dateien vor.

## Übersicht

| Nr. | Diagramm | Fokus |
| :-- | :--- | :--- |
| 00 | [Systemkontext](00-system-context.svg) | Akteure, Kernsystem, externe Bibliotheken und Systemdienste (D2 + C4) |
| 01 | [Modul- und Abhängigkeitskarte](01-module-map.svg) | Rust-Module, Verantwortlichkeiten und zentrale Crates |
| 02 | [Laufzeit-Ablauf der Konvertierung](02-conversion-pipeline.svg) | CLI-Einstieg, Modus-Weichen, Datei-/Ordnerverarbeitung und Ausgabe |
| 03 | [Hybrid-PDF-Pipeline](03-pdf-hybrid-pipeline.svg) | Native PDF-Extraktion, selektives PP-OCRv6, Rendering und Fusion |
| 04 | [Hardware-adaptive Optimierung](04-hardware-adaptive-plan.svg) | Hardware-Erkennung, Presets, Tuning und ONNX-Execution-Provider |
| 05 | [Frontmatter-Pipeline](05-frontmatter-pipeline.svg) | Metadaten, Titel, Beschreibung, Tags und YAML-Rendering |
| 06 | [Konfigurationsauflösung](06-config-precedence.svg) | Vorrangregeln, TOML-Discovery und Validierung |
| 07 | [Build- und Laufzeit-Topologie](07-build-runtime-topology.svg) | Cargo-Build, macOS-App-Bundle und Laufzeitabhängigkeiten |

## Architekturüberblick

`documents_to_md` ist ein einzelnes Rust-CLI-Binary mit einer klaren, schichtweisen
Struktur:

1. **Einstieg und Konfiguration** – `main.rs` parst die CLI, `config.rs` führt
   Built-in-Defaults, User-TOML, projektlokale TOML, Umgebungsvariablen und
   CLI-Flags zu `EffectiveSettings` zusammen.
2. **Hardware-Planung** – `hardware.rs` erkennt CPU, SIMD, RAM und GPU/VRAM und
   berechnet daraus `HardwareOptimizationPlan` (Worker, Threads, Chunk-Größe, DPI,
   Execution Provider).
3. **Dokument-Konvertierung** – strukturierte Formate laufen über `anydoc`. PDFs
   nutzen zunächst den nativen Pfad und wechseln bei Bedarf in die Hybrid-Pipeline
   aus `pdf_ocr.rs` (`pdf-inspector` + PP-OCRv6).
4. **Frontmatter** – `frontmatter.rs` extrahiert Metadaten, leitet Titel,
   Beschreibung und Tags ab, rendert das Obsidian-YAML und unterstützt sowohl
   `--preserve-frontmatter` als auch den nachträglichen Backfill bestehender
   `.md`-Dateien.
5. **Optionale Anreicherung** – `ollama.rs` wird ausschließlich bei explizit
   gesetztem `--ollama-model` aktiv; der Standardpfad bleibt vollständig offline.

## 00 · Systemkontext

### D2-Ansicht

![Systemkontext](00-system-context.svg)

- **Akteure:** CLI-Nutzer:innen (Terminal, Skripte, CI) und macOS-Nutzer:innen
  (Finder, Drag & Drop über `DocumentsToMd.app`).
- **Kernsystem:** `main.rs` orchestriert Settings, Format-Konvertierung,
  Hybrid-PDF-Pipeline und Frontmatter-Generierung.
- **Externe Systeme:** `anydoc`, `pdf-inspector`, ONNX Runtime mit PP-OCRv6,
  der OS-PDF-Stack (PDFium/CoreGraphics/lopdf), das Dateisystem und optional
  eine lokale Ollama-Instanz.
- **Richtung:** Quelldokumente werden gelesen, Markdown und YAML werden in den
  Zielordner bzw. Obsidian-Vault geschrieben.

### C4-Ansicht (Structurizr)

![System Context (C4)](structurizr/SystemContext.svg)

**Legende:**

<img src="structurizr/SystemContext-key.svg" height="100" alt="C4 Legende">

Die C4-Ansicht ist eine zweite, streng systemorientierte Darstellung desselben
Systemkontexts. Sie fokussiert Akteure, das System in Scope und direkte externe
Abhängigkeiten; interne Konvertierungsdetails bleiben bewusst außen vor.
`anydoc`, `pdf-inspector` und ONNX Runtime sind eingebettete Bibliotheken und
werden hier als architektonisch prägende externe Systeme gezeigt. CI/CD und
Maintainer:in erscheinen nur in der optionalen
[System Landscape](structurizr/SystemLandscape.svg). Details zum Modell stehen
in der [Structurizr-Dokumentation](structurizr/README.md).

## 01 · Modul- und Abhängigkeitskarte

![Modul- und Abhängigkeitskarte](01-module-map.svg)

| Modul | Zentrale Verantwortung |
| :--- | :--- |
| `main.rs` | `run()`, CLI/Settings, Format-Priorisierung, Einzeldatei- und Ordnerkonvertierung, Frontmatter-Backfill |
| `config.rs` | `EnvOverrides`, `AppConfig::load/merge/parse_toml`, Discovery von User- und Local-TOML |
| `hardware.rs` | Hardware-Erkennung, Presets, `HardwareOptimizationPlan`, ORT-Session-Konfiguration, SIMD-Helfer |
| `pdf_ocr.rs` | `AdaptivePdfRenderer`, `HardwareAwareOcrEngine`, ONNX-Runtime-Discovery, `convert_pdf_hybrid()` |
| `frontmatter.rs` | Metadaten-Extraktion, Titel-/Beschreibungs-/Tag-Ableitung, YAML-Template, Update-Modi |
| `ollama.rs` | Dokument-Excerpt, Prompt, `/api/generate`-Aufruf und JSON-Schema-Parsing |

## 02 · Laufzeit-Ablauf der Konvertierung

![Laufzeit-Ablauf der Konvertierung](02-conversion-pipeline.svg)

- **Start:** CLI-Parsing und Umgebungsvariablen, danach Laden und Mergen der
  TOML-Konfigurationen.
- **Drei Betriebsarten:** `--hw-info`, `--update-frontmatter` und die normale
  Datei-/Ordnerkonvertierung.
- **Ordnermodus:** `collect_candidate_groups()` gruppiert Dateien nach
  `(Verzeichnis, file_stem)` und sortiert sie nach Format-Priorität. Bei einem
  Fehler wird automatisch das nächste Format versucht.
- **PDF-Weiche:** `anydoc` versucht zuerst die native Extraktion; bei
  `NeedsOcr` oder einem Fehler übernimmt `convert_pdf_hybrid()`.
- **Ausgabe:** Frontmatter wird ergänzt oder bewahrt, anschließend wird die
  `.md`-Datei geschrieben (bzw. bei `--stdout` direkt ausgegeben).

## 03 · Hybrid-PDF-Pipeline

![Hybrid-PDF-Pipeline](03-pdf-hybrid-pipeline.svg)

1. **Native Extraktion:** `pdf_inspector::extract_pages_markdown_mem()` liefert
   den Text digitaler Seiten und markiert Seiten, die OCR benötigen.
2. **Routing:** `auto` verarbeitet nur die markierten Seiten, `force` alle
   Seiten, `off` überspringt OCR zugunsten des nativen Textes.
3. **Engine-Initialisierung:** Modell-Cache (optional Download), dynamisches
   Laden von `libonnxruntime`, Aufbau der PP-OCRv6-Worker. Der Accelerator
   (CoreML/CUDA/OpenVINO) wird versucht und fällt transparent auf SIMD-CPU zurück.
4. **Rendering:** PDFium, macOS CoreGraphics oder der Pure-Rust-`lopdf`-Pfad;
   RGBA→RGB läuft über SIMD, ein Tinten-Vorfilter überspringt leere Seiten.
5. **OCR:** Detektion (960 px, eskaliert 2560 px), Quad-Sortierung, Cropping und
   Recognition mit Confidence-Filter, parallel über Rayon-Worker.
6. **Fusion:** Native Seiten und OCR-Spans werden pro Chunk zusammengeführt und
   in Dokumentreihenfolge zu Markdown assembliert. Bei einem Engine-Fehler
   bleiben native Seiten als graceful Degradation erhalten.

## 04 · Hardware-adaptive Optimierung

![Hardware-adaptive Optimierung](04-hardware-adaptive-plan.svg)

- **Erkennung:** `sysinfo` liefert Kerne und RAM, `detect_runtime_simd()` das
  SIMD-Set, eine GPU-Probe VRAM und Beschleuniger.
- **Presets:** `auto`, `intel-6c-64g-8vram`, `mac-m1-32g`,
  `mac-m5-max-64g` und `cpu-simd`.
- **Tuning:** Worker-Anzahl, Intra-/Inter-Threads, Seiten-Chunk-Größe,
  Render-DPI und Detektor-Preload werden je nach Beschleuniger berechnet.
- **Konsumenten:** ORT-Session-Konfiguration, OCR-Engine, PDF-Pipeline,
  globaler Rayon-Pool und der SIMD-Renderer.

## 05 · Frontmatter-Pipeline

![Frontmatter-Pipeline](05-frontmatter-pipeline.svg)

- **Preserve:** Bei `--preserve-frontmatter` bleibt ein vorhandenes YAML
  unverändert; nur der Body wird ersetzt.
- **Metadaten:** PDF `/Info`, OOXML `docProps/core.xml`, ODF `meta.xml` und
  EPUB `.opf`; bei fehlenden Angaben greifen Heuristiken.
- **Titel:** plausibler Metadaten-Titel → erste sinnvolle `# H1` → Dateiname.
- **Beschreibung/Tags:** CLI-Overrides → Ollama (opt-in) → eingebettete
  Metadaten → Offline-Heuristiken.
- **Rendering:** eigenes YAML-Template oder Standard-Schema, danach
  `combine_frontmatter_and_body()`.
- **Backfill:** `--update-frontmatter missing|fill-empty` arbeitet direkt auf
  bestehenden `.md`-Dateien, ohne die Quelle neu zu konvertieren.

## 06 · Konfigurationsauflösung

![Konfigurationsauflösung](06-config-precedence.svg)

Vorrang (niedrig → hoch):

1. Built-in Defaults
2. `~/.config/documents_to_md/config.toml` bzw. `dirs::config_dir()`
3. `./.documents_to_md.toml`
4. Umgebungsvariablen `DOCUMENTS_TO_MD_*`
5. CLI-Flags

`--config` ersetzt die automatische Discovery durch genau eine Datei,
`--no-config` deaktiviert alle Datei-Konfigurationen.

## 07 · Build- und Laufzeit-Topologie

![Build- und Laufzeit-Topologie](07-build-runtime-topology.svg)

- **Build:** `cargo build --release` mit `RUSTFLAGS="-C target-cpu=native"`,
  gesteuert über das `Makefile`.
- **Artefakte:** CLI-Binary, `DocumentsToMd.app` (Launcher + Icon) und
  Distributionspakete unter `dist/`.
- **Startwege:** Terminal/Skripte rufen das Binary direkt auf; die macOS-App
  nutzt `macos-launcher.sh` mit `osascript`-Dialogen für Datei/Ordner,
  Skip/Preserve und Rekursivität.
- **Laufzeit:** TOML-Konfiguration, optionales YAML-Template, PP-OCRv6-Modell-
  Cache, `libonnxruntime`, optional PDFium und optional Ollama.

## Quellen und Rendering

Die `.d2`-Dateien sind die maßgebliche Quelle für die D2-Diagramme. Sie
verwenden den TALA-Layout-Engine (in D2 ab v0.10 enthalten) und Container mit
eigener Layout-Richtung. Der C4-System-Context wird separat aus
`structurizr/workspace.dsl` erzeugt.

```bash
# D2: einzelnes Diagramm neu rendern
d2 --layout=tala 03-pdf-hybrid-pipeline.d2 03-pdf-hybrid-pipeline.svg

# D2: alle Diagramme neu rendern
./render.sh

# Structurizr: C4-System-Context inkl. Legende neu exportieren
cd structurizr && ./render.sh
```

Voraussetzungen: `d2` ≥ 0.10.0 und `structurizr`. Die SVGs sind eigenständig
und können direkt in GitHub, Obsidian oder einem Browser angezeigt werden.

