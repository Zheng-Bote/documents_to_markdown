# documents_to_md

**English** | [Deutsch](README_de.md)

A fast, hardware-adaptive Rust CLI tool for **macOS** and **Linux** that converts diverse document formats into clean **GitHub-Flavored Markdown** locally using [`anydoc`](https://github.com/firecrawl/anydoc), [`pdf-inspector`](https://github.com/firecrawl/pdf-inspector), and **PP-OCRv6** (`oar-ocr` / ONNX Runtime + SIMD).

## Features

- **Single File or Batch Directory Conversion:** Convert an individual file or an entire directory (optionally recursive via `-r` / `--recursive`).
- **Intelligent Format Quality Prioritization:** When a document exists in multiple formats within the same source directory (e.g., `Local_AI_Search_Engine.epub` and `Local_AI_Search_Engine.pdf`), the tool automatically selects the format with the highest structural fidelity (`.epub`) and skips redundant lower-priority formats.
- **Hybrid PDF Extraction & Selective PP-OCRv6 (`pdf-inspector` + `PP-OCRv6`):**
  - Digital PDF pages with embedded text are extracted natively in milliseconds.
  - Only pages that actually require OCR (e.g., `page 1 of 217 needs OCR` for a book cover or scanned page) are rendered and processed through the **PP-OCRv6** ONNX model, seamlessly fusing with native text pages.
- **Multi-Backend PDF Renderer (Zero-Config on macOS & Linux):**
  1. `PDFium` (when `libpdfium.dylib` / `libpdfium.so` is available on the host)
  2. **macOS Native `CoreGraphics` / `Quartz2D`** (`CGPDFDocument` + `CGBitmapContext` + **ARM64 NEON SIMD** RGBA→RGB conversion – works out-of-the-box on every Mac without external PDFium libraries!)
  3. **Pure-Rust `lopdf` XObject Extractor** (extracts embedded raster images directly in Rust)
- **Automatic Obsidian YAML Frontmatter & Custom Templates:** Generates structured YAML frontmatter (matching [`templates/entity.md`](templates/entity.md)) by default for every converted Markdown file, including configurable `source` link (`relative`, `wikilink`, `file-uri`, `absolute`), target folder as `notebook`, local `creation date`, Templater `modification date`, safe re-conversion (`--preserve-frontmatter`), and offline extraction of `description` and up to 5 content/bigram `tags` (with optional opt-in local Ollama enrichment via `--ollama-model`). Disable anytime via `--no-frontmatter`.
- **Persistent TOML Configuration & Native macOS App:** Supports `~/.config/documents_to_md/config.toml` and `./.documents_to_md.toml` (`--config` / `--no-config`) plus a standalone macOS `DocumentsToMd.app` (with custom Retina icon, interactive Finder dialogs, and drag-and-drop `.dmg`).
- **Hardware-Adaptive Optimization & SIMD:**
  Automatically detects CPU architecture, physical/logical core counts, **SIMD instruction sets** (`ARM64 NEON`, `x86_64 AVX-512`, `AVX2+FMA`, `SSE4.1`), system RAM, and GPU/VRAM to adapt worker concurrency, ONNX Execution Providers (`CoreML`, `CUDA`, `OpenVINO`, `Level-3 SIMD CPU`), batch chunk sizes, and render DPI.

---

## Architecture

![System Context](docs/architecture/00-system-context.svg)

---

## Hardware-Adaptive Profiles & SIMD Optimization

Run `documents_to_md --hw-info` to inspect the detected host hardware and computed execution plan. You can also explicitly select or benchmark reference profiles using `--hw-profile <PROFILE>`:

| Hardware Profile (`--hw-profile`) | Detected Architecture & SIMD | ONNX Execution Provider | PP-OCRv6 Tuning (Workers / Threads / Batch / DPI) |
| :--- | :--- | :--- | :--- |
| **`intel-6c-64g-8vram`**<br>*(e.g., Intel CPU 6 Cores, 64GB RAM, 8GB VRAM)* | `x86_64 AVX2 + FMA` or `AVX-512` | **NVIDIA CUDA** (VRAM arena capped at 6 GB to prevent OOM, `ConvAlgo::Default`) + SIMD-CPU fallback | **2 Workers × 3 Intra-Threads** (6 cores saturated), 16 pages batch chunk, 150 DPI, 2560px escalated detector preload enabled |
| **`mac-m1-32g`**<br>*(e.g., Mac Studio M1, 10 Cores, 32GB RAM)* | `ARM64 NEON (128-bit ASIMD)` | **Apple CoreML** (`MLProgram`, CPU + GPU + 16-Core Neural Engine, FP16) + NEON SIMD | **3 Workers × 3 Intra-Threads** (1 core reserved for Quartz2D rendering), 12 pages batch chunk, 150 DPI, 2560px detector preload enabled |
| **`mac-m5-max-64g`**<br>*(e.g., Mac Studio M5 Max, 16 Cores, 64GB RAM)* | `ARM64 NEON (128-bit ASIMD)` | **Apple CoreML** (`MLProgram`, CPU + 40-Core GPU + Neural Engine, FP16) + NEON SIMD | **5 Workers × 3 Intra-Threads**, 24 pages batch chunk, **180 DPI** high-res rendering, 2560px detector preload enabled |
| **`cpu-simd`** | `NEON` / `AVX-512` / `AVX2` / `SSE4.1` | **ONNX Runtime Level-3 Native SIMD CPU** | 1–4 Workers (scaled by cores & RAM), SIMD ink-density pre-filter |

### SIMD Acceleration Details
1. **Pixel Conversion (`rgba_to_rgb_simd`):** Employs native `vld4q_u8` and `vst3q_u8` NEON intrinsics on Apple Silicon / ARM64 (de-interleaving 16 pixels = 64 bytes per vector cycle) and `_mm_shuffle_epi8` (SSSE3/AVX2) on `x86_64`.
2. **SIMD Ink-Density Pre-Filter (`has_meaningful_foreground_ink_simd`):** Scans rendered pages via vector comparison (`vcltq_u8` + `vaddvq_u8`) in `< 0.1 ms` for foreground ink, skipping blank or solid-white pages without expensive neural network inference.
3. **PP-OCRv6 Tensor Normalization (`oar-ocr` `simd`):** Leverages `multiversion` + `wide` SIMD for image resizing and tensor preprocessing.

---

## Format Prioritization Hierarchy

When multiple files in the same directory share the same base name (`file_stem`), `documents_to_md` automatically chooses the format offering the highest semantic fidelity:

| Tier | Category | File Formats (Descending Priority) | Rationale |
| :--- | :--- | :--- | :--- |
| **1 (Best)** | Modern XML & Open Standards | `docx`, `docm`, `odt`, `epub`, `xlsx`, `xlsm`, `ods`, `pptx`, `pptm`, `ppsx`, `ppsm`, `odp` | Full native document tree (headings, tables, lists, links, metadata) |
| **2** | Binary / Legacy Office Formats | `xlsb`, `doc`, `xls`, `ppt`, `pps`, `pot` | Structured binary containers (OLE / BIFF) |
| **3** | Rich Text & Plain Tabular | `rtf`, `csv` | Flat or limited structural metadata |
| **4 (Lowest)** | Fixed Layout / Print | `pdf` | Hybrid processing via `pdf-inspector` + `PP-OCRv6` |

---

## Obsidian YAML Frontmatter & Templates

By default, every converted Markdown document begins with a structured YAML frontmatter block matching the bundled reference template [`templates/entity.md`](templates/entity.md):

```yaml
---
type: Reference
title: "Local AI Search Engine"
description: "A practical guide to indexing, embedding and searching documents with open-source AI."
status: ""
notebook: "data"
tags: [search-engine, local-ai, document, embedding-model, vector-database]
uses: []
depends_on: []
contains: []
references: []
adr: []
relation: []
source: "data/Local_AI_Search_Engine.epub"
api: ""
creation date: 2026-12-01 14:25
modification date: <% tp.file.last_modified_date("YYYY-MM-DD HH:mm:ss") %>
---
```

- **Document Title Detection:** `title` is taken from the embedded metadata title (`dc:title`, PDF `/Title`) when plausible, otherwise from the first meaningful `# H1` heading (skipping Contents, Copyright, Preface, …), and finally from the file name. Templater `<% tp.file.title %>` keeps resolving to the file name; `fill-empty` upgrades titles that only repeat the file name.
- **Offline Metadata & Heuristics:** Reads embedded metadata from PDF (`/Info`), OOXML (`docProps/core.xml`), ODF (`meta.xml`), and EPUB (`.opf`), falling back to pure-Rust heuristics (with PDF line-wrap de-hyphenation, DE/EN intro-prefix filtering, and weighted heading/title bigram tag extraction).
- **Safe Re-Conversion (`--preserve-frontmatter`):** Retains your existing manually curated YAML frontmatter verbatim when updating the converted Markdown body below it.
- **Direct Frontmatter Backfill (`--update-frontmatter <missing|fill-empty>`):** Add missing frontmatter (`missing`) or backfill missing schema keys & empty values (`fill-empty`) directly on existing `.md` files (single file or recursive folder) without re-converting PDF/Office sources. Automatically links matching original files in the same folder or `--source-dir <DIR>` by format priority.
- **Flexible `source` Linking (`--source-format`):** Choose between `relative` (default), `wikilink` (optionally vault-relative via `--vault-root`), RFC 3986 percent-encoded `file-uri`, or `absolute`.
- **Custom Templates (`--frontmatter-template` / `DOCUMENTS_TO_MD_TEMPLATE`):** Copy and customize [`templates/entity.md`](templates/entity.md) to add your own YAML properties; comments and template body text below `---` are stripped automatically.
- **Persistent TOML Configuration (`--config` / `--no-config`):** Store recurring defaults in `~/.config/documents_to_md/config.toml` (user-wide) and/or `./.documents_to_md.toml` (project-local). Precedence order is `CLI flags > environment variables > local config > user config > built-in defaults`:
  ```toml
  recursive = true

  [frontmatter]
  preserve_frontmatter = true
  source_format = "wikilink"
  vault_root = "~/Documents/obsidian-vault"
  template = "templates/entity.md"
  max_tags = 5

  [ocr]
  mode = "auto"
  offline = false

  [hardware]
  profile = "auto"

  [ollama]
  # Optional opt-in local LLM enrichment (omit or leave unset for 100% offline heuristics)
  # model = "qwen2.5:7b"
  # url = "http://127.0.0.1:11434"
  # timeout = 30
  ```
- **Optional Local Ollama Enrichment (`--ollama-model`):** Strictly opt-in (default makes zero network requests). Sends a bounded document excerpt (title, headings, opening prose) to your local Ollama instance (`--ollama-url` / `OLLAMA_HOST`, default `http://127.0.0.1:11434`) using structured JSON schema output for semantic 1-sentence `description` and content `tags`, falling back gracefully to offline heuristics if Ollama is unreachable or times out.

---

## Installation & Build

```bash
# Optional on macOS for local PP-OCRv6 acceleration (if not already installed):
brew install onnxruntime

# Compile release binary with native CPU/SIMD optimizations:
RUSTFLAGS="-C target-cpu=native" cargo build --release

# Or build via Makefile (release binary + macOS .app bundle + drag-and-drop .dmg):
make build
make macos-app
make macos-dmg

# Install CLI binary (~/.local/bin) and macOS App (~/Applications) without sudo:
make install
```

On macOS, `DocumentsToMd.app` ships with a custom app icon and an interactive Finder dialog allowing you to pick a single file or folder, choose between skipping existing `.md` files (`--skip-existing`) or updating bodies while preserving curated YAML frontmatter (`--preserve-frontmatter`), and enable recursive subfolder conversion (`-r`). Drag-and-drop and CLI argument forwarding remain supported.

---

## CLI Usage

```text
Usage: documents_to_md [OPTIONS] [INPUT]

Arguments:
  [INPUT]  Input file or source directory (optional when using `--hw-info`)

Options:
  -o, --output <OUTPUT>      Optional output file (single file) or output directory (directory mode)
  -r, --recursive            Process directories recursively including subfolders
      --stdout               Write converted Markdown directly to stdout (single file only)
      --skip-existing        Skip conversion if the target `.md` file already exists
      --dry-run              Show which files would be converted and which duplicate formats skipped
      --ocr <MODE>           OCR mode for PDF files via pdf-inspector + PP-OCRv6 [default: auto] [possible values: auto, force, off]
      --ocr-dpi <DPI>        Render resolution in DPI for PDF OCR pages (default: hardware-tuned 150 or 180 DPI)
      --ocr-offline          Never download missing PP-OCRv6 ONNX models (use local cache only)
      --hw-profile <PROFILE> Hardware profile for SIMD / threading / GPU tuning [default: auto]
                             [possible values: auto, intel-6c-64g-8vram, mac-m1-32g, mac-m5-max-64g, cpu-simd]
      --hw-info              Display detected computer hardware (CPU, SIMD, RAM, GPU/VRAM) and tuning plan
      --config <PATH>        Path to an explicit TOML configuration file (overrides auto-discovered config files)
      --no-config            Ignore all auto-discovered TOML configuration files
      --no-frontmatter       Disable automatic YAML frontmatter generation (enabled by default)
      --preserve-frontmatter Preserve existing YAML frontmatter when overwriting target `.md` files (updates body only)
      --update-frontmatter <MODE>
                             Backfill missing frontmatter (`missing`) or missing/empty fields (`fill-empty`) directly in `.md` files
      --source-dir <DIR>     Optional directory of original source documents for `source` linking during `--update-frontmatter`
      --type <TYPE>          Note `type` field in generated YAML frontmatter [default: Reference]
      --notebook <NAME>      Override `notebook` field in YAML frontmatter (defaults to target folder name)
      --status <STATUS>      Optional `status` field in YAML frontmatter
      --description <TEXT>   Override auto-extracted `description` field in YAML frontmatter
      --tag <TAG>            Additional tag(s) for YAML frontmatter (repeatable)
      --max-tags <COUNT>     Maximum number of auto-extracted content tags [default: 5]
      --source-format <FMT>  Format of `source` link in YAML frontmatter [default: relative]
                             [possible values: relative, wikilink, file-uri, absolute]
      --vault-root <DIR>     Optional Obsidian vault root directory (for vault-relative `--source-format wikilink` links)
      --frontmatter-template <PATH>
                             Path to an external Obsidian/Templater YAML frontmatter template file (also via `DOCUMENTS_TO_MD_TEMPLATE`)
      --ollama-model <MODEL> Opt-in local Ollama model for semantic `description` & `tags` (default: disabled / offline)
      --ollama-url <URL>     Base URL for local Ollama API [default: `OLLAMA_HOST` or `http://127.0.0.1:11434`]
      --ollama-timeout <SEC> HTTP timeout in seconds for Ollama enrichment requests [default: 30]
  -v, --verbose              Verbose output (lists ignored duplicate formats, hardware plan, and OCR timings)
  -h, --help                 Print help (use `-h` for summary, `--help` for details)
  -V, --version              Print version information
```

### Examples

```bash
# 1. Display detected host hardware and SIMD configuration
./target/release/documents_to_md --hw-info

# 2. Convert an entire folder (including hybrid OCR for PDFs like The_Ollama_Assistant_Handbook.pdf)
./target/release/documents_to_md data --skip-existing -o data/md/ -v

# 3. Benchmark or enforce a specific hardware profile
./target/release/documents_to_md data -o data/md/ --hw-profile mac-m5-max-64g -v

# 4. Convert a single file directly to stdout
./target/release/documents_to_md spreadsheet.xlsx --stdout

# 5. Re-convert an updated document while preserving curated Obsidian frontmatter
./target/release/documents_to_md handbook.pdf --preserve-frontmatter

# 6. Convert with Obsidian wikilink source paths and a custom frontmatter template
./target/release/documents_to_md ./vault/docs -r \
  --source-format wikilink --vault-root ./vault \
  --frontmatter-template templates/entity.md

# 7. Convert without YAML frontmatter
./target/release/documents_to_md report.docx --no-frontmatter

# 8. Convert with an explicit TOML configuration file
./target/release/documents_to_md ./vault/docs --config ~/.config/documents_to_md/config.toml

# 9. Enrich frontmatter description & tags using a local Ollama model (opt-in)
./target/release/documents_to_md handbook.pdf --ollama-model qwen2.5:7b

# 10. Backfill missing or empty frontmatter in existing .md files without re-converting sources
./target/release/documents_to_md ./vault/notes -r --update-frontmatter fill-empty --source-dir ./originals --dry-run

# 11. Run completely via environment variables (no CLI flags required)
DOCUMENTS_TO_MD_INPUT=./vault/docs DOCUMENTS_TO_MD_RECURSIVE=true \
  DOCUMENTS_TO_MD_SOURCE_FORMAT=wikilink DOCUMENTS_TO_MD_VAULT_ROOT=./vault \
  ./target/release/documents_to_md
```

### Environment Variables

Every CLI parameter can also be set via environment variables (precedence: **`CLI > ENV > local .documents_to_md.toml > user config.toml > built-in defaults`**). Boolean variables accept `true`/`false`, `1`/`0`, `yes`/`no`, `on`/`off`; empty strings are treated as unset.

| CLI Parameter | Environment Variable | Alias / Notes |
| :--- | :--- | :--- |
| `[INPUT]` | `DOCUMENTS_TO_MD_INPUT` | Input file or directory |
| `-o, --output` | `DOCUMENTS_TO_MD_OUTPUT` | Supports `~/` expansion |
| `-r, --recursive` | `DOCUMENTS_TO_MD_RECURSIVE` | Boolean |
| `--stdout` | `DOCUMENTS_TO_MD_STDOUT` | Boolean |
| `--skip-existing` | `DOCUMENTS_TO_MD_SKIP_EXISTING` | Boolean |
| `--dry-run` | `DOCUMENTS_TO_MD_DRY_RUN` | Boolean |
| `--ocr` | `DOCUMENTS_TO_MD_OCR` | `auto`, `force`, `off` |
| `--ocr-dpi` | `DOCUMENTS_TO_MD_OCR_DPI` | Positive number (e.g. `150`, `180`) |
| `--ocr-offline` | `DOCUMENTS_TO_MD_OCR_OFFLINE` | Boolean |
| `--hw-profile` | `DOCUMENTS_TO_MD_HW_PROFILE` | `auto`, `intel-6c-64g-8vram`, `mac-m1-32g`, `mac-m5-max-64g`, `cpu-simd` |
| `--hw-info` | `DOCUMENTS_TO_MD_HW_INFO` | Boolean |
| `--config` | `DOCUMENTS_TO_MD_CONFIG` | Explicit TOML config path |
| `--no-config` | `DOCUMENTS_TO_MD_NO_CONFIG` | Boolean |
| `--no-frontmatter` | `DOCUMENTS_TO_MD_NO_FRONTMATTER` | Boolean |
| `--preserve-frontmatter` | `DOCUMENTS_TO_MD_PRESERVE_FRONTMATTER` | Boolean |
| `--update-frontmatter` | `DOCUMENTS_TO_MD_UPDATE_FRONTMATTER` | `missing`, `fill-empty` |
| `--source-dir` | `DOCUMENTS_TO_MD_SOURCE_DIR` | Directory of original source files |
| `--type` | `DOCUMENTS_TO_MD_TYPE` | Note type (e.g. `Reference`, `Note`, `ADR`) |
| `--notebook` | `DOCUMENTS_TO_MD_NOTEBOOK` | Notebook name |
| `--status` | `DOCUMENTS_TO_MD_STATUS` | Status string |
| `--description` | `DOCUMENTS_TO_MD_DESCRIPTION` | Custom description |
| `--tag` | `DOCUMENTS_TO_MD_TAGS` | Alias: `DOCUMENTS_TO_MD_TAG` (`,` or `;` separated) |
| `--max-tags` | `DOCUMENTS_TO_MD_MAX_TAGS` | Unsigned integer |
| `--source-format` | `DOCUMENTS_TO_MD_SOURCE_FORMAT` | `relative`, `wikilink`, `file-uri`, `absolute` |
| `--vault-root` | `DOCUMENTS_TO_MD_VAULT_ROOT` | Obsidian vault root directory |
| `--frontmatter-template` | `DOCUMENTS_TO_MD_FRONTMATTER_TEMPLATE` | Alias: `DOCUMENTS_TO_MD_TEMPLATE` |
| `--ollama-model` | `DOCUMENTS_TO_MD_OLLAMA_MODEL` | Opt-in Ollama model name |
| `--ollama-url` | `DOCUMENTS_TO_MD_OLLAMA_URL` | Fallback: `OLLAMA_HOST` |
| `--ollama-timeout` | `DOCUMENTS_TO_MD_OLLAMA_TIMEOUT` | Seconds (`>= 1`) |
| `-v, --verbose` | `DOCUMENTS_TO_MD_VERBOSE` | Boolean |

---

## Architecture

The architecture documentation with D2 diagrams (system context, module map, conversion and PDF/OCR pipelines, hardware-adaptive plan, frontmatter, configuration precedence, and build/runtime topology) lives in [`docs/architecture`](docs/architecture/README.md). Regenerate all SVGs with `docs/architecture/render.sh`.
