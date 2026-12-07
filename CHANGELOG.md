# Changelog

All notable changes to `documents_to_md` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.5.1] - 2026-12-07

### Added
- **Architecture Documentation (`docs/architecture`)**:
  - Added D2 architecture diagrams (system context, module map, conversion & hybrid PDF/OCR pipelines, hardware-adaptive plan, frontmatter pipeline, config precedence, build/runtime topology) and Structurizr C4 workspace with SVG render scripts.

### Fixed
- **Ollama Enrichment for Thinking-Capable & Large-Context Models (`src/ollama.rs`)**:
  - Disabled reasoning output (`"think": false`) on `/api/generate` requests so thinking-by-default models (e.g. `qwen3.6:27b`, `qwen3`) emit the compact frontmatter JSON directly instead of spending the HTTP timeout budget on chain-of-thought tokens.
  - Added transparent HTTP 400 retry and per-process caching when targeting non-thinking models (e.g. `qwen2.5:7b`, `llama3.2`) that reject the `think` parameter.
  - Bounded `options.num_ctx` (`8192`) and `options.num_predict` (`512`) to prevent large-context models (e.g. 262k context) from allocating excessive KV-cache memory alongside PP-OCRv6 workers.

## [0.5.0] - 2026-12-05

### Added
- **Document Title Detection for Frontmatter `title` (#20)**:
  - `title` is now resolved as: plausible embedded metadata title (EPUB/ODF/OOXML `dc:title`, PDF `/Title`) > first meaningful `# H1` heading > file name (previous behaviour).
  - Rejects junk metadata titles (file names, filesystem paths, authoring-tool defaults such as `Microsoft Word - …` / `Adobe Illustrator Artwork`, opaque IDs) and skips front-matter headings (Contents, Copyright, Preface, Impressum, …); gives up at chapter-like headings.
  - Templater `<% tp.file.title %>` still resolves to the file name; `{{title}}` uses the document title.
  - `--update-frontmatter fill-empty` upgrades titles that merely repeat the file name, while curated titles are preserved.
- **Full Environment Variable Support (`DOCUMENTS_TO_MD_*`) (#18)**:
  - Every CLI parameter can now be configured via its corresponding `DOCUMENTS_TO_MD_<PARAM>` environment variable (preserving backwards compatibility with `DOCUMENTS_TO_MD_TEMPLATE` and `OLLAMA_HOST`).
  - Enforces strict configuration precedence (`CLI > ENV > local .documents_to_md.toml > user config.toml > defaults`), supports `~/` path expansion and flexible booleans (`true`/`false`, `1`/`0`, `yes`/`no`, `on`/`off`), and fails fast on invalid values or contradictory environment pairs.
- **Direct Markdown Frontmatter Backfill (`--update-frontmatter <missing|fill-empty>` & `--source-dir <DIR>`) (#16)**:
  - `missing`: Prepends YAML frontmatter only to existing `.md` files lacking a frontmatter block without re-converting source documents.
  - `fill-empty`: Adds missing frontmatter, appends missing schema/template keys, and fills only empty values (`""`, `[]`, blank) while preserving all non-empty curated fields, comments, multi-line lists, and custom keys verbatim.
  - Automatically matches original source documents in the same directory or `--source-dir <DIR>` (including mirrored subfolders) using `extension_priority` to populate `source` and read embedded metadata.
  - Supports `--dry-run`, `-r`, `--frontmatter-template`, `--source-format`, `--vault-root`, `--ollama-model`, and `source_dir` in `config.toml`.

## [0.4.0] - 2026-12-01

### Added
- **Optional Local Ollama Enrichment (#10)**:
  - Opt-in `src/ollama.rs` client (`--ollama-model`, `--ollama-url` / `OLLAMA_HOST`, `--ollama-timeout`, plus `[ollama]` section in `config.toml`).
  - Sends a bounded title/headings/prose excerpt via Ollama's structured JSON schema format for semantic one-sentence `description` and content `tags`, with automatic warning and fallback to offline pure-Rust heuristics when unreachable or invalid.
  - Default runs without `--ollama-model` remain 100% offline with zero network calls.
- **Persistent TOML Configuration Files (#8)**:
  - Zero-dependency pure-Rust TOML config loader (`src/config.rs`) auto-discovering `~/.config/documents_to_md/config.toml` (or platform config dir) and `./.documents_to_md.toml`.
  - Added `--config <PATH>` and `--no-config` CLI options, relative path resolution against the config directory (including `~/` expansion), and strict precedence (`CLI > env > local config > user config > defaults`).
- **Enhanced macOS Application Bundle (`DocumentsToMd.app`) (#9)**:
  - Dedicated Finder launcher (`assets/macos-launcher.sh`) with interactive selection for single file vs. folder, conversion mode (`--skip-existing` vs. `--preserve-frontmatter`), optional recursive subfolder scanning (`-r`), safe AppleScript dialog passing, and clean cancel handling.
  - Custom multi-resolution Retina macOS application icon (`assets/DocumentsToMd.icns`) registered via `CFBundleIconFile` in `Info.plist`.

### Changed
- Updated `Makefile` target `macos-dmg` to use `diskutil image create from --volumeName ... --format UDZO` on modern macOS (eliminating `hdiutil create` deprecation warnings) with automatic fallback to `hdiutil create` on older macOS releases (#7).
- Updated `README.md`, `README_de.md`, and `NOTICE` for v0.4.0.

## [0.3.0] - 2026-12-01

### Added
- **Automatic Obsidian YAML Frontmatter (`entity.md` schema)**:
  - Enabled by default for single-file, directory, and `--stdout` conversion (disable with `--no-frontmatter`).
  - Bundled default/example template at `templates/entity.md` matching the built-in schema.
  - Populates `source` with the relative path from the generated `.md` file to the actually converted source file.
  - Automatically derives `title`, `notebook` (target folder), `creation date` (`YYYY-MM-DD HH:MM`), and Templater `modification date`.
  - Extracts `description` and up to 5 content `tags` offline from embedded document metadata (PDF `/Info`, OOXML `docProps/core.xml`, ODF `meta.xml`, EPUB `.opf`) and pure-Rust Markdown heuristics.
  - Enhanced offline tag extraction to detect high-signal multi-word bigram tags from titles and headings (e.g. `search-engine`, `local-ai`, `embedding-model`, `vector-database`, `mcp-server`) with count-level plural merging and overlap/unigram redundancy suppression (#2).
  - Added `--preserve-frontmatter` to retain existing YAML frontmatter verbatim when refreshing converted Markdown bodies.
  - Added optional CLI overrides: `--type`, `--notebook`, `--status`, `--description`, `--tag`, and `--max-tags`.
  - Added `--source-format <relative|wikilink|file-uri|absolute>` (default `relative`) and optional `--vault-root <DIR>` for vault-relative Obsidian wikilinks (#3).
  - Added `--frontmatter-template <PATH>` (and `DOCUMENTS_TO_MD_TEMPLATE` env fallback) to load custom external Obsidian/Templater YAML frontmatter templates while preserving custom properties and stripping comments/template body (#4).
- **Packaging & Release Tooling**:
  - Added `make macos-dmg` target in `Makefile` to build a drag-and-drop macOS `.dmg` disk image containing `DocumentsToMd.app`, `/Applications` symlink, and `entity.md`.
  - Bundled `templates/entity.md` inside `DocumentsToMd.app/Contents/Resources/templates/` and Linux distribution packages.
  - Added Spec Kit issue template in `.github/ISSUE_TEMPLATE/feature_spec.md`.
  - Updated `README.md`, `README_de.md`, and `NOTICE` with frontmatter documentation and third-party notices.

### Fixed
- Gracefully handle `BrokenPipe` errors when piping `--stdout` output (e.g. `documents_to_md file.epub --stdout | head`).
- Refined frontmatter `description` heuristic to de-hyphenate PDF line-wrap artifacts (while preserving compound words and DE/EN suspended hyphens) and strip generic DE/EN meta lead-in prefixes (e.g. `About this book.`, `Über dieses Buch.`) (#1).

## [0.2.0] - 2026-11-29

### Added
- **Hardware-Adaptive PDF & PP-OCRv6 Hybrid Engine**:
  - Integrated `pdf-inspector` and PaddleOCR `PP-OCRv6` (ONNX Runtime) for intelligent PDF parsing.
  - Native text pages are extracted directly in milliseconds without rasterization.
  - Scanned/image-only pages are automatically routed to the hardware-accelerated PP-OCRv6 pipeline.
- **Hardware Detection & SIMD Optimization**:
  - Automatic detection of host CPU cores, memory (RAM), GPU architecture, and VRAM.
  - SIMD raster conversion kernels: ARM64 NEON (128-bit ASIMD) and x86_64 AVX2/AVX-512.
  - SIMD empty-page ink check: Skips blank pages prior to neural network inference.
  - Dedicated hardware accelerators supported via ONNX Runtime Execution Providers:
    - **Apple CoreML**: CPU + GPU + Neural Engine on Apple Silicon (M1..M5 Max).
    - **NVIDIA CUDA**: CUDA execution with tuned VRAM memory arenas on Linux/x86.
    - **Intel OpenVINO**: CPU SIMD and iGPU/NPU acceleration.
    - **Pure CPU SIMD**: Fallback execution provider.
- **CLI Options**:
  - `--hw-info`: Displays host hardware capabilities, detected SIMD instruction sets, and execution provider configuration, then exits cleanly.
  - `--hw-profile <PROFILE>`: Selects hardware tuning presets (`auto`, `intel-6c-64g-8vram`, `mac-m1-32g`, `mac-m5-max-64g`, `cpu-simd`).
  - `--ocr <MODE>`: Selects OCR mode for PDF files (`auto`, `force`, `off`).
  - `--ocr-dpi <DPI>`: Custom rasterization resolution for OCR pages.
  - `--ocr-offline`: Enforces local cache usage without downloading models.
- **Documentation**:
  - Bilingual README files: English `README.md` and German `README_de.md`.
  - Added `NOTICE` file documenting licenses and attributions for third-party libraries and models.

### Changed
- Translated all CLI help texts, argument value names, log output, and internal source code comments from German to English.
- Updated package description and CLI version output.

---

## [0.1.0] - 2026-11-29

### Added
- Initial release of `documents_to_md`.
- Multi-format document conversion via `anydoc`: DOCX, DOCM, DOC, ODT, XLSX, XLSM, XLSB, XLS, ODS, PPTX, PPTM, PPSX, PPSM, PPT, PPS, POT, ODP, EPUB, RTF, CSV, and PDF.
- Quality-based format prioritization when multiple file formats share the same stem in a directory.
- Recursive directory scanning, `--dry-run`, `--skip-existing`, and `--stdout` support.
- CLI options `--version` and `--help`.
