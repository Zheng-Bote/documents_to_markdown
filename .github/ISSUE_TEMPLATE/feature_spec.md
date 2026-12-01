---
name: Feature Specification (Spec Kit)
about: Propose a new feature or enhancement for documents_to_md (CLI, document conversion, hybrid PDF/OCR, hardware/SIMD, or YAML frontmatter).
title: "Feature: "
labels: "feature, spec-kit"
assignees: ""
---

## Feature Intent

_Describe what the feature does and why it is needed. Keep it concise. Reference current behaviour (file/function) where relevant._

## Requirements (EARS Syntax)

_Use EARS patterns: `THE SYSTEM SHALL …` (ubiquitous), `WHEN <trigger>, THE SYSTEM SHALL …` (event), `WHILE <state>, …` (state), `WHERE <feature/option>, …` (optional), `IF <condition>, THEN THE SYSTEM SHALL …` (unwanted behaviour)._

1. **WHEN** _trigger_, **THE SYSTEM SHALL** _response_.
2. **IF** _condition_, **THEN THE SYSTEM SHALL** _response_.
3. **THE SYSTEM SHALL** _response_.

## Scope

_Which modules and files are affected? Delete the lines that do not apply._

- **CLI & Orchestration:** `src/main.rs`
- **Frontmatter & Metadata Extraction:** `src/frontmatter.rs`
- **Hybrid PDF & PP-OCRv6 Pipeline:** `src/pdf_ocr.rs`
- **Hardware Detection & SIMD Kernels:** `src/hardware.rs`
- **Build, Packaging & Dependencies:** `Cargo.toml`, `Makefile`
- **Documentation:** `README.md`, `README_de.md`, `CHANGELOG.md`, `NOTICE`

### Open Decisions

_Questions that must be answered before or during implementation (delete if none)._

## Architecture & Quality Alignment (Drift Control)

Please confirm that this feature respects the architectural constraints of `documents_to_md`:

- [ ] **Offline-First & Deterministic:** Core document conversion and frontmatter extraction remain locally runnable without mandatory network access (`--ocr-offline` and pure-Rust heuristics continue to work offline).
- [ ] **Modular Separation:** Responsibilities stay cleanly separated across `src/main.rs` (CLI/orchestration), `src/frontmatter.rs` (YAML frontmatter & metadata), `src/pdf_ocr.rs` (hybrid PDF/OCR), and `src/hardware.rs` (hardware profiling & SIMD).
- [ ] **Read-Only Source & Fallback Safety:** Original input documents are never modified; format prioritization and corrupted-file fallback behavior remain intact.
- [ ] **Cross-Platform & Hardware Portability:** Builds cleanly on macOS (Apple Silicon / Intel) and Linux (`x86_64` / `aarch64`) with safe fallbacks when optional native accelerators (CoreML, CUDA, PDFium) are absent.
- [ ] **YAML & Obsidian Compatibility:** Generated or preserved frontmatter stays valid YAML conforming to the `entity.md` schema with safe escaping.
- [ ] **Rust Standards:** Idiomatic Rust (2024 edition), `anyhow` error handling with context, zero compiler warnings, and English source comments / CLI output.
- [ ] **Licensing & Attribution:** `MIT` license and third-party attributions in `NOTICE` are maintained.

## Acceptance Criteria

- [ ] Criterion 1
- [ ] Criterion 2
- [ ] Unit tests added/updated and passing (`cargo test --offline`)
- [ ] `README.md`, `README_de.md`, and `CHANGELOG.md` are up-to-date
