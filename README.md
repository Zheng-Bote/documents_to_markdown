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
- **Automatic Obsidian YAML Frontmatter:** Generates structured YAML frontmatter (matching the `entity.md` schema) by default for every converted Markdown file, including relative `source` link to the converted original file, target folder as `notebook`, local `creation date`, Templater `modification date`, and automatic offline extraction of `description` and up to 5 content `tags` (from embedded PDF/OOXML/ODF/EPUB metadata and weighted Markdown keyword & bigram heuristics, e.g. `local-ai`, `search-engine`, `vector-database`). Disable anytime via `--no-frontmatter`.
- **Hardware-Adaptive Optimization & SIMD:**
  Automatically detects CPU architecture, physical/logical core counts, **SIMD instruction sets** (`ARM64 NEON`, `x86_64 AVX-512`, `AVX2+FMA`, `SSE4.1`), system RAM, and GPU/VRAM to adapt worker concurrency, ONNX Execution Providers (`CoreML`, `CUDA`, `OpenVINO`, `Level-3 SIMD CPU`), batch chunk sizes, and render DPI.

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

## Installation & Build

```bash
# Optional on macOS for local PP-OCRv6 acceleration (if not already installed):
brew install onnxruntime

# Compile release binary with native CPU/SIMD optimizations:
RUSTFLAGS="-C target-cpu=native" cargo build --release

# The compiled binary is located at:
./target/release/documents_to_md
```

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
      --no-frontmatter       Disable automatic YAML frontmatter generation (enabled by default)
      --preserve-frontmatter Preserve existing YAML frontmatter when overwriting target `.md` files (updates body only)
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
```
