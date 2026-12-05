//! YAML frontmatter generation for converted Markdown documents based on the
//! Obsidian `entity.md` schema, including relative source linking, embedded
//! document metadata extraction (PDF, OOXML, ODF, EPUB), and pure-Rust
//! heuristic extraction for `description` and `tags`.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Local;
use clap::ValueEnum;
use quick_xml::Reader;
use quick_xml::events::Event;

use crate::ollama::{OllamaConfig, enrich_frontmatter};

/// Template placeholder for Obsidian Templater `modification date`.
pub const MODIFICATION_DATE_TEMPLATE: &str =
    r#"<% tp.file.last_modified_date("YYYY-MM-DD HH:mm:ss") %>"#;

/// Default note type for converted source documents.
pub const DEFAULT_NOTE_TYPE: &str = "Reference";

/// Default maximum number of auto-extracted content tags.
pub const DEFAULT_MAX_TAGS: usize = 5;

/// Controls how `--update-frontmatter` operates on existing Markdown files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UpdateFrontmatterMode {
    /// Add YAML frontmatter only to `.md` files that currently lack a frontmatter block
    Missing,
    /// Add missing frontmatter and backfill missing schema keys or empty values (`""`, `[]`, blank)
    /// in existing frontmatter without overwriting curated non-empty properties
    FillEmpty,
}

/// Outcome of running `--update-frontmatter` on an existing `.md` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrontmatterUpdateOutcome {
    /// File had no frontmatter; a full YAML frontmatter block was prepended.
    Added(String),
    /// Existing frontmatter had missing keys appended and/or empty fields backfilled.
    Updated {
        content: String,
        updated_fields: Vec<String>,
    },
    /// File already satisfied the requested mode; no disk write required.
    Unchanged,
}

/// Controls how the `source` field in YAML frontmatter links to the original file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum SourceFormat {
    /// Relative path from the output `.md` directory to the converted source file (default)
    #[default]
    Relative,
    /// Obsidian wikilink (`[[filename.ext]]`, or vault-relative when `--vault-root` is set)
    Wikilink,
    /// Percent-encoded `file://` URI pointing to the canonicalized source file
    FileUri,
    /// Normalized absolute filesystem path using `/` separators
    Absolute,
}

/// Configuration options controlling YAML frontmatter generation.
#[derive(Debug, Clone)]
pub struct FrontmatterOptions {
    pub enabled: bool,
    pub preserve_existing: bool,
    pub note_type: String,
    pub note_type_explicit: bool,
    pub notebook: Option<String>,
    pub status: String,
    pub status_explicit: bool,
    pub description: Option<String>,
    pub extra_tags: Vec<String>,
    pub max_tags: usize,
    pub source_format: SourceFormat,
    pub vault_root: Option<PathBuf>,
    pub template: Option<FrontmatterTemplate>,
    pub ollama: Option<OllamaConfig>,
}

impl Default for FrontmatterOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            preserve_existing: false,
            note_type: DEFAULT_NOTE_TYPE.to_string(),
            note_type_explicit: false,
            notebook: None,
            status: String::new(),
            status_explicit: false,
            description: None,
            extra_tags: Vec::new(),
            max_tags: DEFAULT_MAX_TAGS,
            source_format: SourceFormat::Relative,
            vault_root: None,
            template: None,
            ollama: None,
        }
    }
}

/// Parsed external YAML frontmatter template (e.g. an Obsidian/Templater `entity.md` file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterTemplate {
    lines: Vec<String>,
}

impl FrontmatterTemplate {
    /// Loads and validates a YAML frontmatter template from disk.
    /// Fails fast if the file cannot be read or contains no valid YAML frontmatter block.
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path).with_context(|| {
            format!("Could not read frontmatter template file {}", path.display())
        })?;
        Self::parse(&content).with_context(|| {
            format!(
                "Invalid frontmatter template {}: expected a valid YAML frontmatter block delimited by `---`",
                path.display()
            )
        })
    }

    /// Parses a YAML frontmatter template from Markdown content, ignoring any body below
    /// the closing `---` and stripping comment-only / blank lines.
    pub fn parse(content: &str) -> Result<Self> {
        let Some(yaml_block) = extract_existing_frontmatter(content) else {
            bail!("Missing or invalid YAML frontmatter block (must start and end with `---` and contain at least one YAML key)");
        };

        let mut raw_lines: Vec<&str> = yaml_block.lines().collect();
        // Drop opening `---` and closing `---` / `...`
        if !raw_lines.is_empty() {
            raw_lines.remove(0);
        }
        if !raw_lines.is_empty() {
            raw_lines.pop();
        }

        let lines: Vec<String> = raw_lines
            .into_iter()
            .filter(|line| {
                let trimmed = line.trim();
                !trimmed.is_empty() && !trimmed.starts_with('#')
            })
            .map(|line| line.trim_end_matches('\r').to_string())
            .collect();

        if lines.is_empty() {
            bail!("YAML frontmatter template contains no properties");
        }

        Ok(Self { lines })
    }

    /// Renders the external template using the computed `FrontmatterData` and CLI overrides,
    /// preserving custom properties and substituting known keys and placeholders.
    pub fn render(&self, data: &FrontmatterData, options: &FrontmatterOptions) -> String {
        let mut rendered_lines = Vec::with_capacity(self.lines.len() + 2);
        rendered_lines.push("---".to_string());

        let mut skip_indented_block = false;

        for line in &self.lines {
            let is_indented = line.starts_with(' ') || line.starts_with('\t');
            if is_indented {
                if skip_indented_block {
                    continue;
                }
                rendered_lines.push(substitute_placeholders(line, data));
                continue;
            }
            skip_indented_block = false;

            let Some((raw_key, raw_rest)) = line.split_once(':') else {
                rendered_lines.push(substitute_placeholders(line, data));
                continue;
            };

            let key_lower = raw_key.trim().to_ascii_lowercase();
            let val_trimmed = raw_rest.trim();

            match key_lower.as_str() {
                "type" => {
                    if options.note_type_explicit || is_empty_or_placeholder_value(val_trimmed) {
                        rendered_lines.push(format!(
                            "{raw_key}: {}",
                            format_yaml_plain_or_quoted(&data.note_type)
                        ));
                    } else {
                        rendered_lines.push(line.clone());
                    }
                }
                "title" => {
                    rendered_lines.push(format!(
                        "{raw_key}: {}",
                        format_yaml_double_quoted(&data.title)
                    ));
                }
                "description" => {
                    if options.description.is_some()
                        || is_empty_or_placeholder_value(val_trimmed)
                        || !data.description.is_empty()
                    {
                        rendered_lines.push(format!(
                            "{raw_key}: {}",
                            format_yaml_double_quoted(&data.description)
                        ));
                    } else {
                        rendered_lines.push(line.clone());
                    }
                }
                "status" => {
                    if options.status_explicit || is_empty_or_placeholder_value(val_trimmed) {
                        rendered_lines.push(format!(
                            "{raw_key}: {}",
                            format_yaml_double_quoted(&data.status)
                        ));
                    } else {
                        rendered_lines.push(line.clone());
                    }
                }
                "notebook" => {
                    if options.notebook.is_some() || is_empty_or_placeholder_value(val_trimmed) {
                        rendered_lines.push(format!(
                            "{raw_key}: {}",
                            format_yaml_double_quoted(&data.notebook)
                        ));
                    } else {
                        rendered_lines.push(line.clone());
                    }
                }
                "tags" => {
                    // Replace empty/placeholder tag blocks with extracted + CLI tags.
                    // If the template uses a block list (`tags:\n  - foo`), skip its child lines.
                    if val_trimmed.is_empty() {
                        skip_indented_block = true;
                    }
                    rendered_lines.push(format!("{raw_key}: {}", format_yaml_tags(&data.tags)));
                }
                "source" => {
                    rendered_lines.push(format!(
                        "{raw_key}: {}",
                        format_yaml_double_quoted(&data.source)
                    ));
                }
                "creation date" | "creation_date" => {
                    if is_empty_or_placeholder_value(val_trimmed) {
                        rendered_lines.push(format!("{raw_key}: {}", data.creation_date));
                    } else {
                        rendered_lines.push(substitute_placeholders(line, data));
                    }
                }
                "modification date" | "modification_date" => {
                    if val_trimmed.contains("tp.file.last_modified_date") {
                        // Preserve Templater last_modified_date expression verbatim
                        rendered_lines.push(line.clone());
                    } else if val_trimmed.is_empty() {
                        rendered_lines.push(format!("{raw_key}: {}", data.modification_date));
                    } else {
                        rendered_lines.push(substitute_placeholders(line, data));
                    }
                }
                _ => {
                    rendered_lines.push(substitute_placeholders(line, data));
                }
            }
        }

        rendered_lines.push("---".to_string());
        rendered_lines.join("\n")
    }
}

fn is_empty_or_placeholder_value(val: &str) -> bool {
    let trimmed = val.trim();
    trimmed.is_empty()
        || trimmed == "\"\""
        || trimmed == "''"
        || trimmed.contains("<%")
        || trimmed.contains("{{")
}

fn substitute_placeholders(line: &str, data: &FrontmatterData) -> String {
    let mut out = line.to_string();
    // Templater placeholders
    out = out.replace("<% tp.file.title %>", &data.file_title);
    out = out.replace("<% tp.file.folder() %>", &data.notebook);
    out = out.replace("<% tp.file.creation_date() %>", &data.creation_date);
    // Lightweight mustache-style placeholders for custom properties
    out = out.replace("{{title}}", &data.title);
    out = out.replace("{{description}}", &data.description);
    out = out.replace("{{source}}", &data.source);
    out = out.replace("{{notebook}}", &data.notebook);
    out = out.replace("{{type}}", &data.note_type);
    out = out.replace("{{status}}", &data.status);
    out = out.replace("{{tags}}", &format_yaml_tags(&data.tags));
    out = out.replace("{{creation_date}}", &data.creation_date);
    out
}

fn format_yaml_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "[]".to_string()
    } else {
        let rendered: Vec<String> = tags
            .iter()
            .map(|t| format_yaml_plain_or_quoted(t))
            .collect();
        format!("[{}]", rendered.join(", "))
    }
}

/// Embedded metadata extracted directly from the original document file.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DocumentMetadata {
    pub title: Option<String>,
    pub description: Option<String>,
    pub keywords: Vec<String>,
}

/// All resolved fields for a generated YAML frontmatter block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterData {
    pub note_type: String,
    /// Document title (embedded metadata > first H1 heading > file name).
    pub title: String,
    /// Output Markdown file stem, matching Obsidian's `tp.file.title`.
    pub file_title: String,
    pub description: String,
    pub status: String,
    pub notebook: String,
    pub tags: Vec<String>,
    pub source: String,
    pub api: String,
    pub creation_date: String,
    pub modification_date: String,
}

impl FrontmatterData {
    /// Renders the YAML frontmatter block (`---\n...\n---`) matching the `entity.md` schema.
    pub fn render_yaml(&self) -> String {
        let type_val = format_yaml_plain_or_quoted(&self.note_type);
        let tags_val = format_yaml_tags(&self.tags);

        format!(
            "---\n\
type: {type_val}\n\
title: {title}\n\
description: {description}\n\
status: {status}\n\
notebook: {notebook}\n\
tags: {tags_val}\n\
uses: []\n\
depends_on: []\n\
contains: []\n\
references: []\n\
adr: []\n\
relation: []\n\
source: {source}\n\
api: {api}\n\
creation date: {creation_date}\n\
modification date: {modification_date}\n\
---",
            title = format_yaml_double_quoted(&self.title),
            description = format_yaml_double_quoted(&self.description),
            status = format_yaml_double_quoted(&self.status),
            notebook = format_yaml_double_quoted(&self.notebook),
            source = format_yaml_double_quoted(&self.source),
            api = format_yaml_double_quoted(&self.api),
            creation_date = self.creation_date,
            modification_date = self.modification_date,
        )
    }
}

/// Builds or preserves YAML frontmatter and prepends it to the converted Markdown body.
/// Returns `(final_markdown, preserved_existing_frontmatter)`.
pub fn apply_frontmatter_with_status(
    markdown: String,
    source_path: &Path,
    output_path: Option<&Path>,
    options: &FrontmatterOptions,
) -> (String, bool) {
    if options.preserve_existing
        && let Some(out_path) = output_path
        && out_path.is_file()
        && let Ok(existing_content) = std::fs::read_to_string(out_path)
        && let Some(preserved_yaml) = extract_existing_frontmatter(&existing_content)
    {
        return (combine_frontmatter_and_body(&preserved_yaml, &markdown), true);
    }

    if !options.enabled {
        return (markdown, false);
    }

    let data = build_frontmatter_data(&markdown, source_path, output_path, options);
    let yaml = match &options.template {
        Some(template) => template.render(&data, options),
        None => data.render_yaml(),
    };
    (combine_frontmatter_and_body(&yaml, &markdown), false)
}

/// Builds YAML frontmatter and prepends it to the converted Markdown body.
/// If `options.enabled` is `false` (and no existing frontmatter is preserved),
/// returns `markdown` unchanged.
#[allow(dead_code)]
pub fn apply_frontmatter(
    markdown: String,
    source_path: &Path,
    output_path: Option<&Path>,
    options: &FrontmatterOptions,
) -> String {
    apply_frontmatter_with_status(markdown, source_path, output_path, options).0
}

fn combine_frontmatter_and_body(yaml_block: &str, markdown: &str) -> String {
    let trimmed_body = markdown.trim_start_matches(['\r', '\n']);

    if trimmed_body.is_empty() {
        format!("{yaml_block}\n")
    } else if trimmed_body.ends_with('\n') {
        format!("{yaml_block}\n\n{trimmed_body}")
    } else {
        format!("{yaml_block}\n\n{trimmed_body}\n")
    }
}

/// Splits a Markdown document into `(Some(frontmatter_block), remaining_body)` if a valid
/// leading YAML frontmatter block (`---\n...\n---`) is present, or `(None, original)` otherwise.
pub fn split_existing_frontmatter(existing_markdown: &str) -> (Option<String>, &str) {
    let content = existing_markdown
        .strip_prefix('\u{FEFF}')
        .unwrap_or(existing_markdown);

    let mut lines = content.split_inclusive('\n');
    let Some(first_line) = lines.next() else {
        return (None, content);
    };
    let first_trimmed = first_line.trim_end_matches(['\r', '\n']).trim_end();
    if first_trimmed != "---" {
        return (None, content);
    }

    let mut collected = String::from(first_line);
    let mut consumed_bytes = first_line.len();
    let mut has_yaml_key = false;

    for line in lines {
        consumed_bytes += line.len();
        let trimmed = line.trim_end_matches(['\r', '\n']).trim_end();
        if trimmed == "---" || trimmed == "..." {
            if !has_yaml_key {
                return (None, content);
            }
            collected.push_str(trimmed);
            let body = &content[consumed_bytes..];
            return (Some(collected), body);
        }

        let stripped = trimmed.trim_start();
        if !stripped.is_empty() && !stripped.starts_with('#') && stripped.contains(':') {
            has_yaml_key = true;
        }
        collected.push_str(line);
    }

    (None, content)
}

/// Extracts a leading YAML frontmatter block (`---\n...\n---`) verbatim from an
/// existing Markdown document. Returns `None` if no valid frontmatter block exists.
pub fn extract_existing_frontmatter(existing_markdown: &str) -> Option<String> {
    split_existing_frontmatter(existing_markdown).0
}

/// Inspects an existing Markdown document and adds missing YAML frontmatter (`Missing`)
/// or backfills missing schema keys and empty values (`FillEmpty`) without re-converting
/// the original source document or overwriting curated non-empty user fields.
pub fn update_markdown_frontmatter(
    existing_markdown: &str,
    md_path: &Path,
    matched_source: Option<&Path>,
    mode: UpdateFrontmatterMode,
    options: &FrontmatterOptions,
) -> FrontmatterUpdateOutcome {
    let creation_date = Local::now().format("%Y-%m-%d %H:%M").to_string();
    update_markdown_frontmatter_with_timestamp(
        existing_markdown,
        md_path,
        matched_source,
        mode,
        options,
        creation_date,
    )
}

fn update_markdown_frontmatter_with_timestamp(
    existing_markdown: &str,
    md_path: &Path,
    matched_source: Option<&Path>,
    mode: UpdateFrontmatterMode,
    options: &FrontmatterOptions,
    creation_date: String,
) -> FrontmatterUpdateOutcome {
    let (existing_fm, body) = split_existing_frontmatter(existing_markdown);

    let Some(existing_yaml) = existing_fm else {
        // No frontmatter yet -> generate complete frontmatter block in both modes
        let data = build_frontmatter_data_inner(
            body,
            matched_source,
            Some(md_path),
            options,
            creation_date,
            true,
            true,
        );
        let yaml = render_frontmatter_block(&data, options);
        return FrontmatterUpdateOutcome::Added(combine_frontmatter_and_body(&yaml, body));
    };

    if mode == UpdateFrontmatterMode::Missing {
        return FrontmatterUpdateOutcome::Unchanged;
    }

    // Mode == FillEmpty: inspect existing YAML to see which keys are present / empty
    let existing_entries = parse_top_level_yaml_keys(&existing_yaml);
    let need_description = existing_entries
        .get("description")
        .is_none_or(|state| state.is_empty);
    let need_tags = existing_entries
        .get("tags")
        .is_none_or(|state| state.is_empty);

    let data = build_frontmatter_data_inner(
        body,
        matched_source,
        Some(md_path),
        options,
        creation_date,
        need_description,
        need_tags,
    );
    let target_yaml = render_frontmatter_block(&data, options);

    match merge_fill_empty_frontmatter(&existing_yaml, &target_yaml, &data.file_title, options) {
        Some((merged_yaml, updated_fields)) => {
            let content = reattach_frontmatter_and_original_body(&merged_yaml, body);
            FrontmatterUpdateOutcome::Updated {
                content,
                updated_fields,
            }
        }
        None => FrontmatterUpdateOutcome::Unchanged,
    }
}

fn render_frontmatter_block(data: &FrontmatterData, options: &FrontmatterOptions) -> String {
    match &options.template {
        Some(template) => template.render(data, options),
        None => data.render_yaml(),
    }
}

fn reattach_frontmatter_and_original_body(yaml_block: &str, original_body: &str) -> String {
    if original_body.is_empty() {
        format!("{yaml_block}\n")
    } else if original_body.starts_with('\n') || original_body.starts_with("\r\n") {
        format!("{yaml_block}\n{original_body}")
    } else {
        format!("{yaml_block}\n\n{original_body}")
    }
}

#[derive(Debug, Clone)]
struct ExistingKeyState {
    is_empty: bool,
}

fn canonical_yaml_key(raw_key: &str) -> String {
    match raw_key.trim().to_ascii_lowercase().as_str() {
        "creation_date" | "creation date" => "creation date".to_string(),
        "modification_date" | "modification date" => "modification date".to_string(),
        other => other.to_string(),
    }
}

fn parse_top_level_yaml_keys(yaml_block: &str) -> HashMap<String, ExistingKeyState> {
    let lines: Vec<&str> = yaml_block.lines().collect();
    let inner = if lines.len() >= 2 {
        &lines[1..lines.len() - 1]
    } else {
        &[]
    };

    let mut map = HashMap::new();
    for (idx, line) in inner.iter().enumerate() {
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            continue;
        };
        let canon = canonical_yaml_key(raw_key);
        let has_block_children = has_indented_children(inner, idx);
        let is_empty = is_yaml_value_empty(raw_val, has_block_children);
        map.insert(canon, ExistingKeyState { is_empty });
    }
    map
}

fn has_indented_children(lines: &[&str], key_idx: usize) -> bool {
    for next_line in &lines[key_idx + 1..] {
        let trimmed = next_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        return next_line.starts_with(' ') || next_line.starts_with('\t');
    }
    false
}

fn is_yaml_value_empty(raw_val: &str, has_block_children: bool) -> bool {
    if has_block_children {
        return false;
    }
    let val = raw_val.trim();
    val.is_empty()
        || val == "\"\""
        || val == "''"
        || val == "[]"
        || val == "{}"
        || val.eq_ignore_ascii_case("null")
        || val == "~"
}

/// Backfills empty fillable keys in `existing_yaml` and appends missing schema/template
/// keys from `target_yaml` without overwriting any curated non-empty user values.
fn merge_fill_empty_frontmatter(
    existing_yaml: &str,
    target_yaml: &str,
    file_title: &str,
    options: &FrontmatterOptions,
) -> Option<(String, Vec<String>)> {
    // Parse target schema entries in exact order
    let target_lines: Vec<&str> = target_yaml.lines().collect();
    let target_inner = if target_lines.len() >= 2 {
        &target_lines[1..target_lines.len() - 1]
    } else {
        return None;
    };

    let mut target_ordered: Vec<(String, String, String)> = Vec::new(); // (canon_key, raw_key, rendered_val)
    let mut target_by_key: HashMap<String, (String, String)> = HashMap::new();

    for line in target_inner {
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            continue;
        };
        let canon = canonical_yaml_key(raw_key);
        let val_trimmed = raw_val.trim().to_string();
        target_by_key.insert(canon.clone(), (raw_key.trim().to_string(), val_trimmed.clone()));
        target_ordered.push((canon, raw_key.trim().to_string(), val_trimmed));
    }

    let existing_lines: Vec<&str> = existing_yaml.lines().collect();
    if existing_lines.len() < 2 {
        return None;
    }
    let open_delim = existing_lines[0].trim_end_matches('\r');
    let close_delim = existing_lines[existing_lines.len() - 1].trim_end_matches('\r');
    let existing_inner = &existing_lines[1..existing_lines.len() - 1];

    let mut out_lines: Vec<String> = Vec::with_capacity(existing_lines.len() + target_ordered.len());
    out_lines.push(open_delim.to_string());

    let mut present_keys: HashSet<String> = HashSet::new();
    let mut updated_fields: Vec<String> = Vec::new();

    for (idx, line) in existing_inner.iter().enumerate() {
        let clean_line = line.trim_end_matches('\r');
        if clean_line.starts_with(' ') || clean_line.starts_with('\t') {
            out_lines.push(clean_line.to_string());
            continue;
        }
        let trimmed = clean_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            out_lines.push(clean_line.to_string());
            continue;
        }
        let Some((raw_key, raw_val)) = clean_line.split_once(':') else {
            out_lines.push(clean_line.to_string());
            continue;
        };

        let canon = canonical_yaml_key(raw_key);
        present_keys.insert(canon.clone());

        let has_children = has_indented_children(existing_inner, idx);
        let is_empty = is_yaml_value_empty(raw_val, has_children);
        // A title that merely repeats the file name was auto-generated by earlier versions
        // and is upgraded to the resolved document title.
        let is_filename_title = canon == "title"
            && !file_title.is_empty()
            && unquote_yaml_scalar(raw_val) == file_title;

        if (is_empty || is_filename_title)
            && is_backfillable_when_empty(&canon, options)
            && let Some((_, target_val)) = target_by_key.get(&canon)
            && !is_yaml_value_empty(target_val, false)
            && unquote_yaml_scalar(target_val) != unquote_yaml_scalar(raw_val)
        {
            out_lines.push(format!("{raw_key}: {target_val}"));
            updated_fields.push(raw_key.trim().to_string());
        } else {
            out_lines.push(clean_line.to_string());
        }
    }

    // Append any schema/template keys that are completely missing from the existing frontmatter
    for (canon, raw_key, target_val) in target_ordered {
        if !present_keys.contains(&canon) {
            if target_val.is_empty() {
                out_lines.push(format!("{raw_key}: \"\""));
            } else {
                out_lines.push(format!("{raw_key}: {target_val}"));
            }
            updated_fields.push(raw_key);
        }
    }

    if updated_fields.is_empty() {
        return None;
    }

    out_lines.push(close_delim.to_string());
    Some((out_lines.join("\n"), updated_fields))
}

/// Strips surrounding quotes from a single-line YAML scalar and unescapes `\"` / `''`.
fn unquote_yaml_scalar(raw: &str) -> String {
    let val = raw.trim();
    if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
        val[1..val.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else if val.len() >= 2 && val.starts_with('\'') && val.ends_with('\'') {
        val[1..val.len() - 1].replace("''", "'")
    } else {
        val.to_string()
    }
}

fn is_backfillable_when_empty(canon_key: &str, options: &FrontmatterOptions) -> bool {
    match canon_key {
        "type"
        | "title"
        | "description"
        | "notebook"
        | "tags"
        | "source"
        | "creation date"
        | "modification date" => true,
        "status" => options.status_explicit,
        _ => false,
    }
}

/// Computes all frontmatter fields for a document.
pub fn build_frontmatter_data(
    markdown: &str,
    source_path: &Path,
    output_path: Option<&Path>,
    options: &FrontmatterOptions,
) -> FrontmatterData {
    let creation_date = Local::now().format("%Y-%m-%d %H:%M").to_string();
    build_frontmatter_data_inner(
        markdown,
        Some(source_path),
        output_path,
        options,
        creation_date,
        true,
        true,
    )
}

fn build_frontmatter_data_inner(
    markdown: &str,
    source_path: Option<&Path>,
    output_path: Option<&Path>,
    options: &FrontmatterOptions,
    creation_date: String,
    compute_description: bool,
    compute_tags: bool,
) -> FrontmatterData {
    let fallback_path = output_path.or(source_path).unwrap_or_else(|| Path::new(""));
    let file_title = resolve_title(source_path.unwrap_or(fallback_path), output_path);
    let notebook = resolve_notebook(
        source_path.unwrap_or(fallback_path),
        output_path,
        options.notebook.as_deref(),
    );
    let source = match source_path {
        Some(src) => format_source_link(
            src,
            output_path,
            options.source_format,
            options.vault_root.as_deref(),
        ),
        None => String::new(),
    };
    let doc_meta = source_path
        .map(extract_document_metadata)
        .unwrap_or_default();
    let title = resolve_document_title(doc_meta.title.as_deref(), markdown, &file_title);

    // Optional, strictly opt-in local Ollama enrichment (skipped if not needed or covered by CLI overrides)
    let needs_description = compute_description && options.description.is_none();
    let needs_tags = compute_tags && options.max_tags > options.extra_tags.len();
    let ollama_result = if let Some(ref ollama_cfg) = options.ollama
        && (needs_description || needs_tags)
    {
        match enrich_frontmatter(ollama_cfg, &title, markdown, options.max_tags) {
            Ok(res) => Some(res),
            Err(err) => {
                eprintln!(
                    "Warning: Ollama enrichment failed for '{}' ({err:#}); falling back to offline heuristics.",
                    title
                );
                None
            }
        }
    } else {
        None
    };

    let ollama_description = ollama_result
        .as_ref()
        .and_then(|r| r.description.as_deref())
        .map(clean_metadata_description)
        .filter(|s| !s.is_empty());

    let description = if !compute_description {
        String::new()
    } else {
        match &options.description {
            Some(custom) => collapse_whitespace(custom),
            None => ollama_description
                .or_else(|| {
                    doc_meta
                        .description
                        .as_deref()
                        .map(clean_metadata_description)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| extract_description_from_markdown(markdown, &title)),
        }
    };

    // Priority for tags: explicit CLI --tag > Ollama tags (if enabled) > embedded metadata > offline heuristics
    let tags = if !compute_tags {
        Vec::new()
    } else {
        let mut combined_keywords = Vec::new();
        if let Some(ref res) = ollama_result {
            combined_keywords.extend(res.tags.iter().cloned());
        }
        combined_keywords.extend(doc_meta.keywords.iter().cloned());

        extract_tags(
            markdown,
            &title,
            &combined_keywords,
            &options.extra_tags,
            options.max_tags,
        )
    };

    FrontmatterData {
        note_type: if options.note_type.trim().is_empty() {
            DEFAULT_NOTE_TYPE.to_string()
        } else {
            options.note_type.trim().to_string()
        },
        title,
        file_title,
        description,
        status: collapse_whitespace(&options.status),
        notebook,
        tags,
        source,
        api: String::new(),
        creation_date,
        modification_date: MODIFICATION_DATE_TEMPLATE.to_string(),
    }
}

// ============================================================================
// 1. Path, Title, and Notebook Resolution
// ============================================================================

/// Resolves the note title from the output Markdown stem (matching `tp.file.title`),
/// falling back to the source file stem.
pub fn resolve_title(source_path: &Path, output_path: Option<&Path>) -> String {
    output_path
        .and_then(|p| p.file_stem())
        .or_else(|| source_path.file_stem())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Maximum length (in chars) of a title accepted from metadata or an H1 heading.
const MAX_TITLE_CHARS: usize = 300;

/// How many leading H1 headings are inspected when looking for the document title.
const MAX_TITLE_H1_CANDIDATES: usize = 6;

/// Resolves the document title in priority order:
/// 1. plausible embedded metadata title (`dc:title`, PDF `/Title`),
/// 2. first meaningful H1 heading in the converted Markdown,
/// 3. the file name (`file_title`).
pub fn resolve_document_title(
    metadata_title: Option<&str>,
    markdown: &str,
    file_title: &str,
) -> String {
    metadata_title
        .map(collapse_whitespace)
        .filter(|t| is_plausible_metadata_title(t))
        .or_else(|| extract_title_from_markdown(markdown))
        .unwrap_or_else(|| file_title.to_string())
}

/// Rejects typical junk found in embedded title metadata: authoring-tool defaults,
/// file names, filesystem paths, and opaque identifiers.
fn is_plausible_metadata_title(title: &str) -> bool {
    let len = title.chars().count();
    if !(2..=MAX_TITLE_CHARS).contains(&len) || !title.chars().any(char::is_alphabetic) {
        return false;
    }

    let lower = title.to_lowercase();

    // Filesystem paths (Windows drive letters, backslashes, absolute Unix paths)
    if title.contains('\\') || title.starts_with('/') || title.starts_with("file:") {
        return false;
    }
    let bytes = title.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }

    // File names
    const FILE_EXTENSIONS: &[&str] = &[
        ".pdf", ".doc", ".docx", ".odt", ".rtf", ".txt", ".md", ".tex", ".dvi", ".ps", ".eps",
        ".ai", ".indd", ".qxd", ".qxp", ".htm", ".html", ".xml", ".ppt", ".pptx", ".xls", ".xlsx",
        ".epub", ".fm", ".pages",
    ];
    if FILE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext)) {
        return false;
    }

    // Authoring-tool defaults and placeholders
    const JUNK_PREFIXES: &[&str] = &[
        "microsoft word -",
        "microsoft powerpoint -",
        "microsoft excel -",
        "untitled",
        "unbenannt",
        "ohne titel",
        "adobe illustrator",
        "adobe indesign",
        "layout 1",
        "new document",
        "neues dokument",
    ];
    if JUNK_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return false;
    }
    const JUNK_EXACT: &[&str] = &[
        "title",
        "titel",
        "document",
        "dokument",
        "book",
        "buch",
        "cover",
        "presentation",
        "präsentation",
        "powerpoint presentation",
        "powerpoint-präsentation",
        "slide 1",
        "folie 1",
        "unknown",
        "none",
        "null",
        "n/a",
    ];
    if JUNK_EXACT.contains(&lower.trim()) {
        return false;
    }

    // Opaque single-token identifiers such as `B0GX3GNZZ2_EBOK` or `doc_2024_10`
    if !title.contains(char::is_whitespace) {
        let has_digit = title.chars().any(|c| c.is_ascii_digit());
        if title.contains('_') || (has_digit && len >= 8) {
            return false;
        }
    }

    true
}

/// Returns the first meaningful level-1 ATX heading (`# Title`) of the Markdown body,
/// skipping fenced code blocks and front-matter section headings (Contents, Copyright,
/// Preface, ...). Gives up at the first chapter-like heading, since the document then
/// has no dedicated title heading.
pub fn extract_title_from_markdown(markdown: &str) -> Option<String> {
    let mut in_fence = false;
    let mut inspected = 0usize;

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if line.len() - trimmed.len() > 3 {
            continue; // indented code block
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let Some(raw_heading) = trimmed.strip_prefix("# ") else {
            continue;
        };

        let heading = clean_heading_text(raw_heading);
        if heading.is_empty() {
            continue;
        }
        inspected += 1;
        if inspected > MAX_TITLE_H1_CANDIDATES {
            return None;
        }

        if is_front_matter_heading(&heading) {
            continue;
        }
        if is_chapter_like_heading(&heading) {
            return None;
        }

        let len = heading.chars().count();
        if !(2..=MAX_TITLE_CHARS).contains(&len) || !heading.chars().any(char::is_alphabetic) {
            return None;
        }
        return Some(heading);
    }
    None
}

/// Strips inline Markdown/HTML formatting, conversion artifacts and closing hashes
/// from a heading and decodes HTML entities.
fn clean_heading_text(raw: &str) -> String {
    let mut text = raw.trim().trim_end_matches('#').trim().to_string();

    // AsciiDoc-style document title artifacts (`# = Title`)
    text = text.trim_start_matches(['=', ' ']).to_string();

    // Images are dropped entirely, links keep their label
    text = strip_markdown_images_and_links(&text);
    text = strip_html_tags(&text);
    for marker in ["**", "__", "`"] {
        text = text.replace(marker, "");
    }
    let decoded = quick_xml::escape::unescape(&text)
        .map(|c| c.into_owned())
        .unwrap_or(text);

    collapse_whitespace(&decoded)
        .trim_matches(|c: char| c == '*' || c == '_' || c.is_whitespace())
        .trim_end_matches(':')
        .trim()
        .to_string()
}

fn strip_markdown_images_and_links(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        let is_image = chars[i] == '!' && chars.get(i + 1) == Some(&'[');
        let label_start = if is_image { i + 2 } else { i + 1 };
        if (is_image || chars[i] == '[')
            && let Some(label_len) = chars[label_start..].iter().position(|&c| c == ']')
        {
            let label_end = label_start + label_len;
            if chars.get(label_end + 1) == Some(&'(')
                && let Some(url_len) = chars[label_end + 2..].iter().position(|&c| c == ')')
            {
                if !is_image {
                    out.extend(&chars[label_start..label_end]);
                }
                i = label_end + 2 + url_len + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Lowercases and removes all whitespace, so that OCR/extraction artifacts such as
/// `Prefac e` or `Table of  Contents` still match.
fn compact_heading_key(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Returns the part of a heading before a `:` / dash separator (`Introduction: Why ...`).
fn heading_head(heading: &str) -> &str {
    [":", " – ", " — ", " - "]
        .iter()
        .filter_map(|sep| heading.find(sep))
        .min()
        .map_or(heading, |idx| &heading[..idx])
}

fn is_front_matter_heading(heading: &str) -> bool {
    const FRONT_MATTER: &[&str] = &[
        "contents",
        "content",
        "tableofcontents",
        "toc",
        "contenido",
        "inhalt",
        "inhaltsverzeichnis",
        "copyright",
        "impressum",
        "cover",
        "titlepage",
        "titelseite",
        "titelei",
        "halftitle",
        "dedication",
        "widmung",
        "acknowledgment",
        "acknowledgments",
        "acknowledgement",
        "acknowledgements",
        "danksagung",
        "danksagungen",
        "preface",
        "vorwort",
        "foreword",
        "geleitwort",
        "introduction",
        "einleitung",
        "abouttheauthor",
        "abouttheauthors",
        "überdenautor",
        "überdieautoren",
        "aboutthisbook",
        "überdiesesbuch",
        "howtousethisbook",
        "epigraph",
        "prologue",
        "prolog",
        "disclaimer",
        "legalnotice",
        "rechtlicherhinweis",
        "hinweisezurbenutzung",
        "liebeleserin,lieberleser,",
        "liebeleserin,lieberleser",
    ];
    let key = compact_heading_key(heading_head(heading));
    FRONT_MATTER.contains(&key.as_str())
}

fn is_chapter_like_heading(heading: &str) -> bool {
    if heading.starts_with(|c: char| c.is_ascii_digit()) {
        return true;
    }
    const CHAPTER_WORDS: &[&str] = &[
        "chapter",
        "kapitel",
        "part",
        "teil",
        "section",
        "abschnitt",
        "lesson",
        "lektion",
        "appendix",
        "anhang",
        "capítulo",
        "chapitre",
    ];
    let first_word = heading
        .split(|c: char| c.is_whitespace() || c == ':' || c == '.')
        .next()
        .unwrap_or("")
        .to_lowercase();
    CHAPTER_WORDS.contains(&first_word.as_str())
}

/// Resolves the `notebook` field as the immediate parent folder name of the output
/// Markdown file (matching `tp.file.folder()`), or the source file's parent folder
/// when writing to stdout.
pub fn resolve_notebook(
    source_path: &Path,
    output_path: Option<&Path>,
    override_notebook: Option<&str>,
) -> String {
    if let Some(custom) = override_notebook {
        return collapse_whitespace(custom);
    }

    let target_file = output_path.unwrap_or(source_path);
    let abs_file = normalize_path_with_existing_ancestor(target_file);
    abs_file
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Formats the `source` frontmatter field according to the selected `SourceFormat`.
pub fn format_source_link(
    source_path: &Path,
    output_path: Option<&Path>,
    format: SourceFormat,
    vault_root: Option<&Path>,
) -> String {
    match format {
        SourceFormat::Relative => compute_relative_source_path(source_path, output_path),
        SourceFormat::Wikilink => format_wikilink_source(source_path, vault_root),
        SourceFormat::FileUri => format_file_uri(source_path),
        SourceFormat::Absolute => {
            path_to_forward_slashes(&normalize_path_with_existing_ancestor(source_path))
        }
    }
}

/// Formats `source` as an Obsidian wikilink (`[[filename.ext]]`), or vault-relative
/// (`[[folder/filename.ext]]`) when `vault_root` contains `source_path`.
pub fn format_wikilink_source(source_path: &Path, vault_root: Option<&Path>) -> String {
    let abs_source = normalize_path_with_existing_ancestor(source_path);

    if let Some(root) = vault_root {
        let abs_root = normalize_path_with_existing_ancestor(root);
        if let Ok(rel) = abs_source.strip_prefix(&abs_root) {
            let rel_str = path_to_forward_slashes(rel);
            if !rel_str.is_empty() && rel_str != "." {
                return format!("[[{rel_str}]]");
            }
        }
    }

    let filename = abs_source
        .file_name()
        .or_else(|| source_path.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path_to_forward_slashes(&abs_source));
    format!("[[{filename}]]")
}

/// Formats `source` as an RFC 3986 / RFC 8089 percent-encoded `file://` URI.
pub fn format_file_uri(source_path: &Path) -> String {
    let abs_source = normalize_path_with_existing_ancestor(source_path);
    let mut uri = String::from("file://");
    let mut has_leading_slash = false;

    for comp in abs_source.components() {
        match comp {
            Component::Prefix(prefix) => {
                // Windows drive prefix (e.g. `C:`) needs a leading slash: `file:///C:/...`
                uri.push('/');
                has_leading_slash = true;
                let prefix_str = prefix.as_os_str().to_string_lossy();
                uri.push_str(&prefix_str);
            }
            Component::RootDir => {
                if !has_leading_slash {
                    uri.push('/');
                    has_leading_slash = true;
                }
            }
            Component::Normal(seg) => {
                if !uri.ends_with('/') {
                    uri.push('/');
                }
                percent_encode_uri_segment(&seg.to_string_lossy(), &mut uri);
            }
            Component::CurDir | Component::ParentDir => {}
        }
    }

    if uri == "file://" {
        uri.push('/');
    }
    uri
}

fn percent_encode_uri_segment(segment: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in segment.as_bytes() {
        let is_safe = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*'
                    | b'+' | b',' | b';' | b'=' | b'@'
            );
        if is_safe {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
}

/// Computes the relative path from the output `.md` file's directory (or CWD when
/// `output_path` is `None`) to `source_path`, always formatted with `/` separators.
pub fn compute_relative_source_path(source_path: &Path, output_path: Option<&Path>) -> String {
    let abs_source = normalize_path_with_existing_ancestor(source_path);
    let base_dir = match output_path {
        Some(out) => {
            let abs_out = normalize_path_with_existing_ancestor(out);
            abs_out
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        }
        None => std::env::current_dir()
            .map(|cwd| normalize_path_with_existing_ancestor(&cwd))
            .unwrap_or_else(|_| PathBuf::from(".")),
    };

    if let Some(rel) = relative_path_between(&base_dir, &abs_source) {
        path_to_forward_slashes(&rel)
    } else {
        path_to_forward_slashes(&abs_source)
    }
}

/// Canonicalizes the deepest existing ancestor of `path` and re-appends the remaining
/// non-existent components, ensuring symlink consistency (e.g. `/var` vs `/private/var`
/// on macOS) even when the target directory has not yet been created.
fn normalize_path_with_existing_ancestor(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        lexical_clean(path)
    } else {
        match std::env::current_dir() {
            Ok(cwd) => lexical_clean(&cwd.join(path)),
            Err(_) => lexical_clean(path),
        }
    };

    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return canon;
    }

    let mut tail = Vec::new();
    let mut cursor = abs.as_path();
    while let Some(parent) = cursor.parent() {
        if let Some(name) = cursor.file_name() {
            tail.push(name.to_os_string());
        }
        if parent.exists() {
            if let Ok(mut base) = std::fs::canonicalize(parent) {
                for seg in tail.into_iter().rev() {
                    base.push(seg);
                }
                return base;
            }
            break;
        }
        cursor = parent;
    }

    abs
}

/// Lexically resolves `.` and `..` path components without touching the filesystem.
fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Computes a relative `PathBuf` from directory `from_dir` to `to_path`.
fn relative_path_between(from_dir: &Path, to_path: &Path) -> Option<PathBuf> {
    let from_comps: Vec<Component<'_>> = from_dir.components().collect();
    let to_comps: Vec<Component<'_>> = to_path.components().collect();

    // Ensure prefixes/roots match (important on Windows drive letters).
    if from_comps.first() != to_comps.first() {
        return None;
    }

    let common_len = from_comps
        .iter()
        .zip(to_comps.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let mut result = PathBuf::new();
    for _ in common_len..from_comps.len() {
        result.push("..");
    }
    for comp in &to_comps[common_len..] {
        result.push(comp.as_os_str());
    }

    if result.as_os_str().is_empty() {
        result.push(".");
    }
    Some(result)
}

fn path_to_forward_slashes(path: &Path) -> String {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().into_owned()),
            Component::RootDir => Some(String::new()),
            Component::CurDir => Some(".".to_string()),
            Component::ParentDir => Some("..".to_string()),
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
        })
        .collect();

    if parts.is_empty() {
        return String::new();
    }
    if parts.len() == 1 && parts[0].is_empty() {
        return "/".to_string();
    }
    parts.join("/")
}

// ============================================================================
// 2. Embedded Document Metadata Extraction (PDF, OOXML, ODF, EPUB)
// ============================================================================

const MAX_METADATA_XML_BYTES: u64 = 512 * 1024;

/// Best-effort extraction of embedded `description` and `keywords` from supported
/// document formats. Never returns an error; falls back to empty metadata if absent.
pub fn extract_document_metadata(source_path: &Path) -> DocumentMetadata {
    let Some(ext) = source_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
    else {
        return DocumentMetadata::default();
    };

    match ext.as_str() {
        "pdf" => extract_pdf_metadata(source_path).unwrap_or_default(),
        "docx" | "docm" | "xlsx" | "xlsm" | "pptx" | "pptm" | "ppsx" | "ppsm" => {
            extract_ooxml_metadata(source_path).unwrap_or_default()
        }
        "odt" | "ods" | "odp" => extract_odf_metadata(source_path).unwrap_or_default(),
        "epub" => extract_epub_metadata(source_path).unwrap_or_default(),
        _ => DocumentMetadata::default(),
    }
}

fn extract_pdf_metadata(path: &Path) -> Option<DocumentMetadata> {
    let doc = lopdf::Document::load(path).ok()?;
    let info_obj = doc.trailer.get(b"Info").ok()?;
    let info_dict = match info_obj {
        lopdf::Object::Reference(id) => doc.get_object(*id).ok()?.as_dict().ok()?,
        lopdf::Object::Dictionary(dict) => dict,
        _ => return None,
    };

    let mut meta = DocumentMetadata::default();

    if let Some(title) = pdf_dict_string(&doc, info_dict, b"Title") {
        let cleaned = collapse_whitespace(&title);
        if !cleaned.is_empty() {
            meta.title = Some(cleaned);
        }
    }

    if let Some(subject) = pdf_dict_string(&doc, info_dict, b"Subject") {
        let cleaned = collapse_whitespace(&subject);
        if !cleaned.is_empty() {
            meta.description = Some(cleaned);
        }
    }

    if let Some(kw) = pdf_dict_string(&doc, info_dict, b"Keywords") {
        meta.keywords.extend(split_keyword_string(&kw));
    }

    Some(meta)
}

fn pdf_dict_string(
    doc: &lopdf::Document,
    dict: &lopdf::Dictionary,
    key: &[u8],
) -> Option<String> {
    let obj = dict.get(key).ok()?;
    let resolved = match obj {
        lopdf::Object::Reference(id) => doc.get_object(*id).ok()?,
        other => other,
    };

    match resolved {
        lopdf::Object::String(bytes, _) => Some(decode_pdf_string(bytes)),
        lopdf::Object::Name(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    }
}

fn decode_pdf_string(bytes: &[u8]) -> String {
    // UTF-16BE with BOM
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    // UTF-16LE with BOM
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    // UTF-8 if valid, otherwise Latin-1 / PDFDocEncoding fallback
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        utf8.to_string()
    } else {
        bytes.iter().map(|&b| b as char).collect()
    }
}

fn read_zip_entry_string(archive: &mut zip::ZipArchive<File>, entry_name: &str) -> Option<String> {
    let file = archive.by_name(entry_name).ok()?;
    let mut limited = file.take(MAX_METADATA_XML_BYTES);
    let mut content = String::new();
    limited.read_to_string(&mut content).ok()?;
    Some(content)
}

fn extract_ooxml_metadata(path: &Path) -> Option<DocumentMetadata> {
    let file = File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let xml = read_zip_entry_string(&mut archive, "docProps/core.xml")?;
    Some(parse_xml_metadata(&xml))
}

fn extract_odf_metadata(path: &Path) -> Option<DocumentMetadata> {
    let file = File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let xml = read_zip_entry_string(&mut archive, "meta.xml")?;
    Some(parse_xml_metadata(&xml))
}

fn extract_epub_metadata(path: &Path) -> Option<DocumentMetadata> {
    let file = File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;

    // Locate OPF via META-INF/container.xml first, then fallback to first *.opf entry.
    let opf_path = read_zip_entry_string(&mut archive, "META-INF/container.xml")
        .and_then(|xml| find_epub_opf_path(&xml))
        .or_else(|| {
            for i in 0..archive.len() {
                if let Ok(entry) = archive.by_index(i)
                    && let Ok(name_cow) = entry.name()
                {
                    let name = name_cow.into_owned();
                    if name.to_ascii_lowercase().ends_with(".opf") {
                        return Some(name);
                    }
                }
            }
            None
        })?;

    let xml = read_zip_entry_string(&mut archive, &opf_path)?;
    Some(parse_xml_metadata(&xml))
}

fn find_epub_opf_path(container_xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(container_xml);
    reader.config_mut().trim_text(true);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let qname = e.name();
                let local = xml_local_name(qname.as_ref());
                if local.eq_ignore_ascii_case("rootfile") {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref().eq_ignore_ascii_case(b"full-path") {
                            let val = String::from_utf8_lossy(attr.value.as_ref()).into_owned();
                            if !val.is_empty() {
                                return Some(val);
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    None
}

fn parse_xml_metadata(xml: &str) -> DocumentMetadata {
    let mut reader = Reader::from_str(xml);

    let mut title: Option<String> = None;
    let mut description: Option<String> = None;
    let mut subjects: Vec<String> = Vec::new();
    let mut keywords: Vec<String> = Vec::new();
    let mut current_tag: Option<String> = None;
    let mut current_buf = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                let local = xml_local_name(qname.as_ref()).to_ascii_lowercase();
                if matches!(
                    local.as_str(),
                    "title" | "description" | "subject" | "keywords" | "keyword"
                ) {
                    current_tag = Some(local);
                    current_buf.clear();
                } else {
                    current_tag = None;
                }
            }
            Ok(Event::Text(ref e)) => {
                if current_tag.is_some()
                    && let Ok(raw) = std::str::from_utf8(e.as_ref())
                {
                    let unescaped = quick_xml::escape::unescape(raw)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| raw.to_string());
                    current_buf.push_str(&unescaped);
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if current_tag.is_some()
                    && let Ok(name) = std::str::from_utf8(e.as_ref())
                {
                    let entity = format!("&{name};");
                    if let Ok(resolved) = quick_xml::escape::unescape(&entity) {
                        current_buf.push_str(&resolved);
                    }
                }
            }
            Ok(Event::CData(ref e)) => {
                if current_tag.is_some() {
                    let raw = String::from_utf8_lossy(e.as_ref());
                    current_buf.push_str(&raw);
                }
            }
            Ok(Event::End(_)) => {
                if let Some(tag) = current_tag.take() {
                    let cleaned = collapse_whitespace(&strip_html_tags(&current_buf));
                    if !cleaned.is_empty() {
                        match tag.as_str() {
                            // EPUB may list several dc:title entries (main title, subtitle,
                            // series); the first one is the primary title.
                            "title" => {
                                if title.is_none() {
                                    title = Some(cleaned);
                                }
                            }
                            "description" => {
                                if description.is_none() {
                                    description = Some(cleaned);
                                }
                            }
                            "subject" => subjects.push(cleaned),
                            "keywords" | "keyword" => {
                                keywords.extend(split_keyword_string(&cleaned));
                            }
                            _ => {}
                        }
                    }
                    current_buf.clear();
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    // If no explicit dc:description exists, a single sentence-like dc:subject can serve as
    // description; shorter subjects become keyword candidates.
    for subj in subjects {
        if description.is_none() && subj.split_whitespace().count() >= 5 {
            description = Some(subj);
        } else {
            keywords.extend(split_keyword_string(&subj));
        }
    }

    DocumentMetadata {
        title,
        description,
        keywords,
    }
}

fn xml_local_name(full: &[u8]) -> &str {
    let s = std::str::from_utf8(full).unwrap_or("");
    s.rsplit(':').next().unwrap_or(s)
}

fn split_keyword_string(raw: &str) -> Vec<String> {
    raw.split([',', ';', '\n', '\r', '|'])
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty())
        .collect()
}

// ============================================================================
// 3. Heuristic Description Extraction from Markdown
// ============================================================================

const MAX_DESCRIPTION_CHARS: usize = 200;

fn clean_metadata_description(raw: &str) -> String {
    let stripped = collapse_whitespace(&strip_html_tags(raw));
    let normalized = fix_pdf_hyphenation(&stripped);
    let cleaned = strip_intro_prefixes(&normalized);
    if cleaned.is_empty() || is_boilerplate_text(cleaned) {
        return String::new();
    }
    truncate_to_single_sentence(cleaned, MAX_DESCRIPTION_CHARS)
}

/// Extracts a concise single-sentence description from converted Markdown content,
/// skipping cover noise, headings, tables of contents, copyright notices, code blocks,
/// and Markdown tables.
pub fn extract_description_from_markdown(markdown: &str, title: &str) -> String {
    let norm_title = normalize_for_comparison(title);
    let mut in_code_block = false;
    let mut in_toc_section = false;
    let mut toc_heading_level: usize = 0;

    let mut current_para: Vec<String> = Vec::new();
    let mut fallback_subtitle: Option<String> = None;

    let flush_candidate = |lines: &mut Vec<String>,
                           fallback_subtitle: &mut Option<String>|
     -> Option<String> {
        if lines.is_empty() {
            return None;
        }
        let joined = lines.join(" ");
        lines.clear();

        let inline_cleaned = clean_markdown_inline(&joined);
        let dehyphenated = fix_pdf_hyphenation(&inline_cleaned);
        let cleaned = strip_intro_prefixes(&dehyphenated).to_string();
        if cleaned.is_empty() {
            return None;
        }

        if is_noise_paragraph(&cleaned, &norm_title) {
            return None;
        }

        let words = cleaned.split_whitespace().count();
        let has_sentence_punct = cleaned.contains(". ")
            || cleaned.ends_with('.')
            || cleaned.ends_with('!')
            || cleaned.ends_with('?');

        if words >= 7 && has_sentence_punct {
            return Some(truncate_to_single_sentence(&cleaned, MAX_DESCRIPTION_CHARS));
        }

        if fallback_subtitle.is_none() && (4..=24).contains(&words) && cleaned.chars().count() >= 25
        {
            *fallback_subtitle = Some(truncate_to_single_sentence(&cleaned, MAX_DESCRIPTION_CHARS));
        }
        None
    };

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();

        // Toggle fenced code blocks
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            if let Some(found) = flush_candidate(&mut current_para, &mut fallback_subtitle) {
                return found;
            }
            in_code_block = !in_code_block;
            continue;
        }
        if in_code_block {
            continue;
        }

        // Blank line terminates paragraph
        if trimmed.is_empty() {
            if let Some(found) = flush_candidate(&mut current_para, &mut fallback_subtitle) {
                return found;
            }
            continue;
        }

        // Heading detection + TOC section tracking
        if let Some((level, heading_text)) = parse_markdown_heading(trimmed) {
            if let Some(found) = flush_candidate(&mut current_para, &mut fallback_subtitle) {
                return found;
            }
            if is_toc_heading(heading_text) {
                in_toc_section = true;
                toc_heading_level = level;
            } else if in_toc_section && level <= toc_heading_level {
                in_toc_section = false;
            }
            continue;
        }

        // Skip TOC content until next heading or until clearly outside TOC
        if in_toc_section {
            // If we hit a non-TOC prose paragraph (long sentence with punctuation and no trailing page number),
            // allow exiting TOC heuristically (important for PDFs where TOC wasn't followed by equal-level heading).
            if is_toc_entry_line(trimmed) || is_list_item(trimmed) {
                continue;
            }
            let cleaned_probe = clean_markdown_inline(trimmed);
            let words = cleaned_probe.split_whitespace().count();
            if words >= 10
                && (cleaned_probe.contains(". ") || cleaned_probe.ends_with('.'))
                && !is_noise_paragraph(&cleaned_probe, &norm_title)
            {
                in_toc_section = false;
            } else {
                continue;
            }
        }

        // Skip horizontal rules, tables, images, standalone HTML tags, list items, TOC lines
        if is_horizontal_rule(trimmed)
            || is_table_line(trimmed)
            || is_list_item(trimmed)
            || is_toc_entry_line(trimmed)
            || is_standalone_html_or_image(trimmed)
        {
            if let Some(found) = flush_candidate(&mut current_para, &mut fallback_subtitle) {
                return found;
            }
            continue;
        }

        // Strip leading blockquote markers `>`
        let content = trimmed.trim_start_matches('>').trim();
        if !content.is_empty() {
            current_para.push(content.to_string());
        }
    }

    if let Some(found) = flush_candidate(&mut current_para, &mut fallback_subtitle) {
        return found;
    }

    fallback_subtitle.unwrap_or_default()
}

fn parse_markdown_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    if rest.starts_with(' ') || rest.starts_with('\t') {
        Some((hashes, rest.trim().trim_end_matches('#').trim()))
    } else {
        None
    }
}

fn is_toc_heading(heading: &str) -> bool {
    let norm = normalize_for_comparison(heading);
    matches!(
        norm.as_str(),
        "tableofcontents" | "contents" | "inhaltsverzeichnis" | "inhalt" | "toc"
    )
}

fn is_toc_entry_line(trimmed: &str) -> bool {
    // Pattern like "Chapter 1: Getting Started\t5" or "Introduction 2" or "Section ... 14"
    if trimmed.contains('\t') {
        if let Some(last) = trimmed.split('\t').next_back() {
            let last_t = last.trim();
            if !last_t.is_empty() && last_t.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    if trimmed.contains("...") || trimmed.contains(". . .") {
        return true;
    }
    // Line ending with a small page number after whitespace (not a year like 2026)
    let mut parts = trimmed.split_whitespace().rev();
    if let (Some(last), Some(prev)) = (parts.next(), parts.next()) {
        if last.len() <= 3
            && last.chars().all(|c| c.is_ascii_digit())
            && !prev.ends_with('.')
            && trimmed.len() < 110
            && !trimmed.contains(". ")
        {
            return true;
        }
    }
    false
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let no_escape = trimmed.replace('\\', "");
    let chars: Vec<char> = no_escape.chars().filter(|c| !c.is_whitespace()).collect();
    chars.len() >= 3 && chars.iter().all(|&c| c == '-' || c == '*' || c == '_')
}

fn is_table_line(trimmed: &str) -> bool {
    trimmed.starts_with('|') || (trimmed.matches('|').count() >= 2)
}

fn is_list_item(trimmed: &str) -> bool {
    if trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("+ ")
        || trimmed.starts_with("• ")
    {
        return true;
    }
    // Numbered list item like "1. foo" or "2) foo"
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 4 {
        let rest = &trimmed[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return true;
        }
    }
    false
}

fn is_standalone_html_or_image(trimmed: &str) -> bool {
    (trimmed.starts_with('<') && trimmed.ends_with('>'))
        || (trimmed.starts_with("![") && trimmed.ends_with(')'))
}

fn is_noise_paragraph(cleaned: &str, norm_title: &str) -> bool {
    if cleaned.chars().count() < 20 {
        return true;
    }
    // Exact or near-exact repeat of the document title
    let norm = normalize_for_comparison(cleaned);
    if !norm_title.is_empty() && (norm == norm_title || norm_title.contains(&norm)) {
        return true;
    }
    // Pure URL
    if cleaned.starts_with("http://") || cleaned.starts_with("https://") {
        return true;
    }
    // Boilerplate / copyright / publisher notices
    if is_boilerplate_text(cleaned) {
        return true;
    }
    // Mostly ALL-CAPS cover text (e.g. "AUTOMATION MEMORY PRIVATE LOCAL POWERFUL")
    let letters: Vec<char> = cleaned.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.is_empty() {
        return true;
    }
    let upper_count = letters.iter().filter(|c| c.is_uppercase()).count();
    if letters.len() >= 12 && (upper_count * 100 / letters.len()) >= 65 {
        return true;
    }
    false
}

fn is_boilerplate_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "this book is available at",
        "this is a leanpub book",
        "this version was published on",
        "lean publishing process",
        "all rights reserved",
        "alle rechte vorbehalten",
        "copyright ©",
        "© 19",
        "© 20",
        "isbn ",
        "isbn:",
        "table of contents",
        "inhaltsverzeichnis",
        "publisher's logo",
        "printed in ",
        "published by ",
        "veröffentlicht von ",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

/// Removes common inline Markdown syntax while preserving readable text.
fn clean_markdown_inline(input: &str) -> String {
    let no_html = strip_html_tags(input);
    let mut out = String::with_capacity(no_html.len());
    let bytes = no_html.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Image: ![alt](url) -> skip
        if bytes[i] == b'!' && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            if let Some(end) = skip_markdown_link_or_image(&no_html, i + 1) {
                i = end;
                continue;
            }
        }
        // Link: [label](url) -> keep label (unless label itself is a URL)
        if bytes[i] == b'[' {
            if let Some((label, end)) = parse_markdown_link(&no_html, i) {
                let trimmed_label = label.trim();
                if !trimmed_label.starts_with("http://") && !trimmed_label.starts_with("https://") {
                    out.push_str(trimmed_label);
                }
                i = end;
                continue;
            }
        }
        // Backslash escape for punctuation
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1] as char;
            if matches!(next, '*' | '_' | '[' | ']' | '(' | ')' | '#' | '`' | '~' | '>') {
                out.push(next);
                i += 2;
                continue;
            }
        }
        // Strip emphasis & inline code markers
        if matches!(bytes[i], b'*' | b'`' | b'~') {
            i += 1;
            continue;
        }
        // Advance one UTF-8 character
        let ch = no_html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    collapse_whitespace(&out)
}

fn parse_markdown_link(s: &str, open_bracket: usize) -> Option<(&str, usize)> {
    let rest = &s[open_bracket + 1..];
    let close_bracket_rel = rest.find(']')?;
    let label = &rest[..close_bracket_rel];
    let after_bracket = open_bracket + 1 + close_bracket_rel + 1;
    if s.as_bytes().get(after_bracket) != Some(&b'(') {
        return None;
    }
    let after_paren = &s[after_bracket + 1..];
    let close_paren_rel = after_paren.find(')')?;
    let end = after_bracket + 1 + close_paren_rel + 1;
    Some((label, end))
}

fn skip_markdown_link_or_image(s: &str, open_bracket: usize) -> Option<usize> {
    parse_markdown_link(s, open_bracket).map(|(_, end)| end)
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Normalizes PDF line-wrap hyphenation artifacts (e.g. `six- figure` -> `six-figure`,
/// `in- formation` -> `information`, `Verar- beitung` -> `Verarbeitung`) while
/// preserving intentional already-joined compounds (`production-grade`), spaced dashes
/// (`foo - bar`), and German/English suspended hyphens (`Ein- und Ausgang`, `short- and long-term`).
pub fn fix_pdf_hyphenation(input: &str) -> String {
    // Strip Unicode soft hyphens (including any space left behind from a soft-hyphen line break)
    let mut soft_cleaned = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{00AD}' {
            while chars.peek().is_some_and(|c| c.is_whitespace()) {
                chars.next();
            }
        } else {
            soft_cleaned.push(ch);
        }
    }

    let mut out: Vec<String> = Vec::new();
    for word in soft_cleaned.split_whitespace() {
        if let Some(prev) = out.last_mut()
            && let Some(merged) = try_merge_hyphenated_pair(prev, word)
        {
            *prev = merged;
            continue;
        }
        out.push(word.to_string());
    }
    out.join(" ")
}

fn try_merge_hyphenated_pair(prev: &str, next: &str) -> Option<String> {
    let left = prev.strip_suffix('-')?;
    if left.is_empty() {
        return None;
    }

    // Must have an alphanumeric character immediately before `-` and an alphabetic character starting `next`.
    if !left.chars().last().is_some_and(|c| c.is_alphanumeric()) {
        return None;
    }
    let next_first = next.chars().next()?;
    if !next_first.is_alphabetic() {
        return None;
    }

    // Do NOT merge suspended hyphens (Ergänzungsbindestrich), e.g. "Ein- und Ausgang", "short- and long-term".
    let right_word: String = next
        .chars()
        .take_while(|c| c.is_alphabetic())
        .flat_map(|c| c.to_lowercase())
        .collect();
    const CONJUNCTIONS: &[&str] = &["and", "or", "to", "nor", "und", "oder", "bzw", "sowie", "wie"];
    if CONJUNCTIONS.contains(&right_word.as_str()) {
        return None;
    }

    // Inspect the last segment of `left` (handles chained compounds like `multi-step-` and leading punctuation like `(six-`).
    let left_segment = left.rsplit('-').next().unwrap_or(left);
    let left_core = left_segment.trim_start_matches(|c: char| !c.is_alphanumeric());
    let left_lower = left_core.to_lowercase();

    let keep_hyphen = should_keep_hyphen(left_core, &left_lower, next_first, &right_word);
    if keep_hyphen {
        Some(format!("{left}-{next}"))
    } else {
        Some(format!("{left}{next}"))
    }
}

fn should_keep_hyphen(left_core: &str, left_lower: &str, next_first: char, right_word: &str) -> bool {
    // 1. Numeric prefixes (e.g. `64-bit`, `16-Core`, `3D-Druck`)
    if left_core.chars().last().is_some_and(|c| c.is_ascii_digit()) {
        return true;
    }

    // 2. All-uppercase acronyms (e.g. `PDF-Dateien`, `AI-powered`, `API-Gateway`, `KI-Assistent`)
    let alpha_chars: Vec<char> = left_core.chars().filter(|c| c.is_alphabetic()).collect();
    if alpha_chars.len() >= 2 && alpha_chars.iter().all(|c| c.is_uppercase()) {
        return true;
    }

    // 3. Capitalized continuation word (e.g. `Mac-Studio`, `Rust-Compiler`, `KI-System`)
    if next_first.is_uppercase() {
        return true;
    }

    // 4. `multi-` is usually hyphenated except in `multiple` / `multiply` / `multiplication`
    if left_lower == "multi" {
        return !matches!(right_word, "ple" | "ples" | "ply" | "plied" | "plication");
    }

    // 5. Standalone compound modifiers / number words that remain hyphenated when line-wrapped
    const HYPHENATED_COMPOUND_PREFIXES: &[&str] = &[
        "built",
        "client",
        "cloud",
        "cross",
        "data",
        "double",
        "edge",
        "eight",
        "end",
        "enterprise",
        "fine",
        "first",
        "five",
        "four",
        "free",
        "full",
        "half",
        "hard",
        "high",
        "human",
        "local",
        "long",
        "low",
        "machine",
        "mid",
        "mini",
        "nine",
        "non",
        "one",
        "open",
        "production",
        "read",
        "real",
        "run",
        "second",
        "self",
        "server",
        "seven",
        "short",
        "single",
        "six",
        "step",
        "ten",
        "third",
        "three",
        "time",
        "triple",
        "two",
        "type",
        "user",
        "well",
        "write",
        "zero",
    ];
    HYPHENATED_COMPOUND_PREFIXES.contains(&left_lower)
}

/// Strips generic meta lead-in prefixes (DE & EN, e.g. `"About this book."`, `"Über dieses Buch:"`,
/// `"Preface."`) from the beginning of a candidate description paragraph.
pub fn strip_intro_prefixes(input: &str) -> &str {
    const INTRO_PREFIXES: &[&str] = &[
        "about this book",
        "about this guide",
        "about this handbook",
        "about this manual",
        "about this document",
        "about this article",
        "about this paper",
        "about this report",
        "about this specification",
        "about the book",
        "about the guide",
        "about the document",
        "welcome to this book",
        "welcome to this guide",
        "welcome to this handbook",
        "executive summary",
        "introduction",
        "preface",
        "foreword",
        "overview",
        "abstract",
        "summary",
        "tl;dr",
        "tldr",
        "über dieses buch",
        "über diesen leitfaden",
        "über dieses handbuch",
        "über dieses dokument",
        "über diesen artikel",
        "über diesen bericht",
        "über das buch",
        "über das dokument",
        "willkommen zu diesem buch",
        "willkommen zu diesem handbuch",
        "zusammenfassung",
        "kurzfassung",
        "einleitung",
        "einführung",
        "überblick",
        "vorwort",
        "hinweis",
    ];

    let mut current = input.trim();
    loop {
        let mut stripped_any = false;
        for prefix in INTRO_PREFIXES {
            if let Some(rest) = strip_prefix_case_insensitive(current, prefix) {
                if rest.is_empty() {
                    return "";
                }
                // Allow optional whitespace before dash/colon separators (e.g. "Vorwort — ...")
                // while rejecting mid-word matches (e.g. "Summarizing...").
                let rest_after_ws = rest.trim_start();
                let after_punct =
                    rest_after_ws.trim_start_matches(['.', ':', '!', '—', '–', '-']);
                if after_punct.len() < rest_after_ws.len()
                    && (after_punct.is_empty()
                        || after_punct.starts_with(char::is_whitespace))
                {
                    current = after_punct.trim_start();
                    stripped_any = true;
                    break;
                }
            }
        }
        if !stripped_any {
            break;
        }
    }
    current
}

/// Unicode-safe case-insensitive prefix match returning the remaining slice of `text`.
fn strip_prefix_case_insensitive<'a>(text: &'a str, lowercase_prefix: &str) -> Option<&'a str> {
    let mut text_chars = text.char_indices();
    let mut prefix_chars = lowercase_prefix.chars();

    while let Some(p_ch) = prefix_chars.next() {
        let (_, t_ch) = text_chars.next()?;
        let mut lower_iter = t_ch.to_lowercase();
        let first_lc = lower_iter.next()?;
        if first_lc != p_ch {
            return None;
        }
        // Match any remaining chars from multi-char lowercase expansion
        for extra_lc in lower_iter {
            if prefix_chars.next()? != extra_lc {
                return None;
            }
        }
    }

    match text_chars.next() {
        Some((next_idx, _)) => Some(&text[next_idx..]),
        None => Some(""),
    }
}

fn truncate_to_single_sentence(text: &str, max_chars: usize) -> String {
    let cleaned = collapse_whitespace(text);
    let sentence = extract_first_sentence(&cleaned);
    if sentence.chars().count() <= max_chars {
        return sentence.to_string();
    }

    // Truncate cleanly at a word boundary
    let mut end_byte = 0;
    for (idx, (byte_pos, _)) in sentence.char_indices().enumerate() {
        if idx >= max_chars.saturating_sub(1) {
            break;
        }
        end_byte = byte_pos;
    }
    let slice = &sentence[..end_byte];
    let cut = slice
        .rfind(char::is_whitespace)
        .filter(|&pos| pos > slice.len() / 2)
        .unwrap_or(slice.len());
    let trimmed = slice[..cut].trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '–')
    });
    format!("{trimmed}…")
}

fn extract_first_sentence(text: &str) -> &str {
    const ABBREVIATIONS: &[&str] = &[
        "e.g.", "i.e.", "etc.", "vs.", "dr.", "mr.", "mrs.", "ms.", "prof.", "fig.", "no.", "vol.",
        "z.b.", "bzw.", "ca.", "usw.", "vgl.", "inkl.", "exkl.", "ggf.", "abs.", "art.", "nr.",
    ];

    let bytes = text.as_bytes();
    for (i, ch) in text.char_indices() {
        if matches!(ch, '.' | '!' | '?') {
            let next_pos = i + ch.len_utf8();
            let at_end = next_pos >= bytes.len();
            let followed_by_space = !at_end && text[next_pos..].starts_with(char::is_whitespace);

            if at_end || followed_by_space {
                let candidate = &text[..next_pos];
                // Avoid splitting on short abbreviations or version numbers (e.g. "v2.0")
                if ch == '.' {
                    let last_word = candidate
                        .split_whitespace()
                        .next_back()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if ABBREVIATIONS.contains(&last_word.as_str()) {
                        continue;
                    }
                    // Single-letter initial like "J." or "A."
                    if last_word.chars().count() <= 2 && last_word.ends_with('.') {
                        continue;
                    }
                }
                if candidate.chars().count() >= 25 {
                    return candidate.trim();
                }
            }
        }
    }
    text.trim()
}

// ============================================================================
// 4. Content Keyword / Tag Extraction (Pure Rust)
// ============================================================================

/// Extracts up to `max_tags` content-based Obsidian tags combining explicit CLI tags,
/// embedded document keywords, and weighted keyword extraction from title, headings,
/// and Markdown body.
pub fn extract_tags(
    markdown: &str,
    title: &str,
    metadata_keywords: &[String],
    extra_tags: &[String],
    max_tags: usize,
) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. Explicit CLI --tag values always come first
    for raw in extra_tags {
        if let Some(tag) = normalize_tag(raw)
            && seen.insert(tag.clone())
        {
            result.push(tag);
        }
    }

    if max_tags == 0 {
        return result;
    }

    // 2. Embedded document metadata keywords (filtered for stopwords & noise)
    for raw in metadata_keywords {
        if result.len() >= max_tags {
            return result;
        }
        if let Some(tag) = normalize_tag(raw)
            && !is_stopword(&tag)
            && seen.insert(tag.clone())
        {
            result.push(tag);
        }
    }

    if result.len() >= max_tags {
        return result;
    }

    // 3. Weighted keyword & bigram extraction from Title + Headings + Body
    let mut title_hits: HashMap<String, usize> = HashMap::new();
    let mut heading_hits: HashMap<String, usize> = HashMap::new();
    let mut body_hits: HashMap<String, usize> = HashMap::new();

    let mut title_bigrams: HashMap<String, usize> = HashMap::new();
    let mut heading_bigrams: HashMap<String, usize> = HashMap::new();
    let mut body_bigrams: HashMap<String, usize> = HashMap::new();

    record_tokens_and_bigrams(title, &mut title_hits, &mut title_bigrams);

    let mut in_code_block = false;
    let mut in_toc_section = false;
    let mut toc_heading_level: usize = 0;

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_code_block = !in_code_block;
            continue;
        }
        if in_code_block || trimmed.is_empty() || is_horizontal_rule(trimmed) {
            continue;
        }

        if let Some((level, heading_text)) = parse_markdown_heading(trimmed) {
            if is_toc_heading(heading_text) {
                in_toc_section = true;
                toc_heading_level = level;
                continue;
            }
            if in_toc_section && level <= toc_heading_level {
                in_toc_section = false;
            }
            if !in_toc_section {
                let cleaned = clean_markdown_inline(heading_text);
                record_tokens_and_bigrams(&cleaned, &mut heading_hits, &mut heading_bigrams);
            }
            continue;
        }

        if in_toc_section {
            if is_toc_entry_line(trimmed) || is_list_item(trimmed) {
                continue;
            }
            // Allow exiting TOC if clearly prose
            if trimmed.len() > 80 && trimmed.contains(". ") {
                in_toc_section = false;
            } else {
                continue;
            }
        }

        if is_toc_entry_line(trimmed) || is_standalone_html_or_image(trimmed) {
            continue;
        }

        let cleaned = clean_markdown_inline(trimmed);
        if is_boilerplate_text(&cleaned) {
            continue;
        }
        record_tokens_and_bigrams(&cleaned, &mut body_hits, &mut body_bigrams);
    }

    // Merge simple singular/plural counts BEFORE logarithmic scoring so pluralizable words
    // (e.g. "model" + "models") are not artificially inflated over non-pluralized terms
    // (e.g. "ollama") or multi-word bigrams.
    merge_simple_plural_counts(&mut title_hits, &mut heading_hits, &mut body_hits);
    merge_simple_plural_counts(&mut title_bigrams, &mut heading_bigrams, &mut body_bigrams);

    // Score unigrams
    let mut all_tokens: HashSet<String> = HashSet::new();
    all_tokens.extend(title_hits.keys().cloned());
    all_tokens.extend(heading_hits.keys().cloned());
    all_tokens.extend(body_hits.keys().cloned());

    let mut unigram_scores: HashMap<String, f64> = HashMap::with_capacity(all_tokens.len());
    for tok in all_tokens {
        let t_cnt = *title_hits.get(&tok).unwrap_or(&0);
        let h_cnt = *heading_hits.get(&tok).unwrap_or(&0);
        let b_cnt = *body_hits.get(&tok).unwrap_or(&0);

        let mut score = 0.0;
        if t_cnt > 0 {
            score += 8.0;
        }
        if h_cnt > 0 {
            score += 4.5 * (1.0 + (h_cnt as f64).ln());
        }
        if b_cnt > 0 {
            score += 1.8 * (b_cnt as f64).ln_1p();
        }
        // Boost words that appear both in headings/title AND in the body text
        if (t_cnt > 0 || h_cnt > 0) && b_cnt > 0 {
            score *= 1.3;
        }
        // Slight preference for substantive domain words over very short words
        if tok.chars().count() >= 5 {
            score *= 1.05;
        }
        unigram_scores.insert(tok, score);
    }

    // Score high-signal bigrams originating from title and headings
    let mut candidate_bigrams: HashSet<String> = HashSet::new();
    candidate_bigrams.extend(title_bigrams.keys().cloned());
    candidate_bigrams.extend(heading_bigrams.keys().cloned());

    let mut bigram_scores: HashMap<String, f64> = HashMap::new();
    for bg in candidate_bigrams {
        let t_cnt = *title_bigrams.get(&bg).unwrap_or(&0);
        let h_cnt = *heading_bigrams.get(&bg).unwrap_or(&0);
        let b_cnt = *body_bigrams.get(&bg).unwrap_or(&0);

        // Require recurrence evidence to avoid incidental one-off heading pairs:
        // - In title + confirmed in headings or body, OR
        // - Appears in >= 2 headings, OR
        // - Appears in >= 1 heading AND >= 2 times in body prose (3+ total mentions).
        let eligible = (t_cnt > 0 && (h_cnt > 0 || b_cnt > 0))
            || h_cnt >= 2
            || (h_cnt >= 1 && b_cnt >= 2);
        if !eligible {
            continue;
        }

        let mut score = 0.0;
        if t_cnt > 0 {
            score += 14.0;
        }
        if h_cnt > 0 {
            score += 6.8 * (1.0 + (h_cnt as f64).ln());
        }
        if b_cnt > 0 {
            score += 2.6 * (b_cnt as f64).ln_1p();
        }
        if (t_cnt > 0 || h_cnt > 0) && b_cnt > 0 {
            score *= 1.35;
        }
        bigram_scores.insert(bg, score);
    }

    // Combine bigrams and unigrams into a single ranked list
    let mut ranked: Vec<(String, f64, bool)> =
        Vec::with_capacity(unigram_scores.len() + bigram_scores.len());
    for (tok, score) in bigram_scores {
        ranked.push((tok, score, true));
    }
    for (tok, score) in unigram_scores {
        ranked.push((tok, score, false));
    }

    ranked.sort_by(|(a_tok, a_score, _), (b_tok, b_score, _)| {
        b_score
            .partial_cmp(a_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a_tok.cmp(b_tok))
    });

    // Greedily pick top tags while suppressing redundant overlapping bigrams and
    // constituent unigrams already represented by a selected bigram.
    let mut covered_by_bigram: HashSet<String> = HashSet::new();
    let mut selected_unigrams: HashSet<String> = HashSet::new();

    // Seed coverage sets from any explicit/metadata tags already added
    for existing in &result {
        if let Some((w1, w2)) = existing.split_once('-') {
            insert_word_forms(&mut covered_by_bigram, w1);
            insert_word_forms(&mut covered_by_bigram, w2);
        } else {
            insert_word_forms(&mut selected_unigrams, existing);
        }
    }

    for (tok, _score, is_bigram) in ranked {
        if result.len() >= max_tags {
            break;
        }
        if seen.contains(&tok) {
            continue;
        }

        if is_bigram {
            let Some((w1, w2)) = tok.split_once('-') else {
                continue;
            };
            // Avoid overlapping bigrams (e.g. "local-ai" + "ai-search") and
            // avoid picking a bigram if one of its words was already picked as a unigram.
            if covered_by_bigram.contains(w1)
                || covered_by_bigram.contains(w2)
                || selected_unigrams.contains(w1)
                || selected_unigrams.contains(w2)
            {
                continue;
            }
            if seen.insert(tok.clone()) {
                insert_word_forms(&mut covered_by_bigram, w1);
                insert_word_forms(&mut covered_by_bigram, w2);
                result.push(tok);
            }
        } else {
            // Skip unigram if already covered by a higher-ranked selected bigram
            if covered_by_bigram.contains(&tok) {
                continue;
            }
            if seen.insert(tok.clone()) {
                insert_word_forms(&mut selected_unigrams, &tok);
                result.push(tok);
            }
        }
    }

    result
}

/// Merges simple English/German `-s` plural pairs directly at the count level
/// (preserving the singular form when both exist) so pluralizable terms are scored fairly.
fn merge_simple_plural_counts(
    title_hits: &mut HashMap<String, usize>,
    heading_hits: &mut HashMap<String, usize>,
    body_hits: &mut HashMap<String, usize>,
) {
    let mut all_keys: HashSet<String> = HashSet::new();
    all_keys.extend(title_hits.keys().cloned());
    all_keys.extend(heading_hits.keys().cloned());
    all_keys.extend(body_hits.keys().cloned());

    let mut sorted_keys: Vec<String> = all_keys.iter().cloned().collect();
    sorted_keys.sort();

    for key in sorted_keys {
        if key.len() < 5 || !key.ends_with('s') || key.ends_with("ss") {
            continue;
        }
        let singular = &key[..key.len() - 1];
        if !all_keys.contains(singular) {
            continue;
        }

        let sing_total = title_hits.get(singular).copied().unwrap_or(0) * 4
            + heading_hits.get(singular).copied().unwrap_or(0) * 2
            + body_hits.get(singular).copied().unwrap_or(0);
        let plur_total = title_hits.get(&key).copied().unwrap_or(0) * 4
            + heading_hits.get(&key).copied().unwrap_or(0) * 2
            + body_hits.get(&key).copied().unwrap_or(0);

        let singular_owned = singular.to_string();
        let (target, source) = if sing_total >= plur_total / 2 {
            (singular_owned, key)
        } else {
            (key, singular_owned)
        };

        for map in [&mut *title_hits, &mut *heading_hits, &mut *body_hits] {
            if let Some(cnt) = map.remove(&source) {
                *map.entry(target.clone()).or_insert(0) += cnt;
            }
        }
    }
}

fn insert_word_forms(set: &mut HashSet<String>, word: &str) {
    set.insert(word.to_string());
    if word.len() >= 5 && word.ends_with('s') && !word.ends_with("ss") {
        set.insert(word[..word.len() - 1].to_string());
    } else if word.len() >= 4 && !word.ends_with('s') {
        set.insert(format!("{word}s"));
    }
}

/// Tokenizes `text` while preserving boundary breaks on stopwords and punctuation so
/// bigrams are only formed from genuinely adjacent domain words.
fn record_tokens_and_bigrams(
    text: &str,
    unigram_counts: &mut HashMap<String, usize>,
    bigram_counts: &mut HashMap<String, usize>,
) {
    let mut prev_token: Option<String> = None;

    for raw_word in text.split_whitespace() {
        let lower_raw = raw_word.to_ascii_lowercase();
        if lower_raw.starts_with("http://")
            || lower_raw.starts_with("https://")
            || lower_raw.starts_with("www.")
            || lower_raw.contains('@')
        {
            prev_token = None;
            continue;
        }

        let mut buf = String::new();
        for ch in raw_word.chars() {
            if ch.is_alphanumeric() {
                for lc in ch.to_lowercase() {
                    buf.push(lc);
                }
            } else {
                if !buf.is_empty() {
                    emit_token_and_bigram(&buf, &mut prev_token, unigram_counts, bigram_counts);
                    buf.clear();
                }
                // Hard punctuation breaks bigram adjacency; hyphens/underscores inside titles
                // (e.g. `Local_AI_Search_Engine` or `prompt-engineering`) preserve adjacency.
                if !matches!(ch, '-' | '_' | '–' | '—' | '\'' | '’') {
                    prev_token = None;
                }
            }
        }

        if !buf.is_empty() {
            emit_token_and_bigram(&buf, &mut prev_token, unigram_counts, bigram_counts);
        }
    }
}

fn emit_token_and_bigram(
    raw_piece: &str,
    prev_token: &mut Option<String>,
    unigram_counts: &mut HashMap<String, usize>,
    bigram_counts: &mut HashMap<String, usize>,
) {
    if let Some(tok) = filter_keyword_token(raw_piece) {
        *unigram_counts.entry(tok.clone()).or_insert(0) += 1;

        if let Some(prev) = prev_token.as_deref()
            && prev != tok
            && prev.chars().count() + 1 + tok.chars().count() <= 32
        {
            let bigram = format!("{prev}-{tok}");
            *bigram_counts.entry(bigram).or_insert(0) += 1;
        }

        *prev_token = Some(tok);
    } else {
        // Stopwords, numbers, or filtered tokens break bigram adjacency
        *prev_token = None;
    }
}

fn filter_keyword_token(raw: &str) -> Option<String> {
    let tok = raw.trim();
    let char_len = tok.chars().count();
    if char_len > 32 {
        return None;
    }
    if tok.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // Reject tokens that are mostly digits (e.g. "2026a", "v1", "100ms")
    let alpha_count = tok.chars().filter(|c| c.is_alphabetic()).count();
    if alpha_count < 2 {
        return None;
    }
    if char_len < 3 && !is_allowed_short_tag(tok) {
        return None;
    }
    if is_stopword(tok) {
        return None;
    }
    Some(tok.to_string())
}

fn is_allowed_short_tag(tok: &str) -> bool {
    matches!(
        tok,
        "ai" | "ml" | "ki" | "db" | "ui" | "ux" | "go" | "ci" | "cd" | "io" | "ip" | "os" | "qa"
    )
}

/// Normalizes an explicit or metadata tag to an Obsidian-compatible tag string.
pub fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(trimmed.len());
    let mut prev_sep = false;

    for ch in trimmed.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_sep = false;
        } else if matches!(ch, ' ' | '-' | '_' | '/') && !out.is_empty() && !prev_sep {
            out.push(if ch == '/' { '/' } else { '-' });
            prev_sep = true;
        }
    }

    let cleaned = out.trim_matches(['-', '/']).to_string();
    let char_len = cleaned.chars().count();
    if char_len == 0 || char_len > 40 {
        return None;
    }
    if cleaned.chars().all(|c| c.is_ascii_digit() || c == '-') {
        return None;
    }
    if char_len < 3 && !is_allowed_short_tag(&cleaned) {
        return None;
    }
    Some(cleaned)
}

// Sorted in strict Rust `&str` (UTF-8) order for O(log n) binary search.
const STOPWORDS: &[&str] = &[
    "aber", "about", "above", "abschnitt", "across", "after", "again", "against", "all", "alle",
    "allem", "allen", "aller", "alles", "already", "also", "always", "among", "and", "ander",
    "andere", "anderem", "anderen", "anderer", "anderes", "anhang", "another", "any", "appendix",
    "are", "around", "auch", "auf", "aus", "author", "back", "based", "because", "been", "before",
    "bei", "beide", "beim", "being", "beispiel", "beispiele", "below", "bereits", "best",
    "better", "between", "big", "bin", "bis", "bist", "book", "books", "both", "buch", "build",
    "building", "but", "by", "can", "cannot", "case", "cases", "chapter", "chapters", "check",
    "clear", "come", "common", "complete", "conclusion", "content", "contents", "copyright",
    "could", "create", "creating", "current", "dabei", "dadurch", "dafür", "dagegen", "daher",
    "damit", "danach", "dann", "darauf", "daraus", "darin", "darum", "darüber", "das", "dass",
    "dazu", "dein", "deine", "dem", "den", "denn", "der", "deren", "des", "deshalb", "dessen",
    "details", "dich", "did", "die", "dies", "diese", "diesem", "diesen", "dieser", "dieses",
    "different", "dir", "doch", "does", "doing", "dokument", "dokumente", "done", "dont", "dort",
    "down", "durch", "during", "each", "eben", "edition", "eigen", "eigene", "ein", "eine",
    "einem", "einen", "einer", "eines", "einige", "einleitung", "else", "end", "end-to-end",
    "enough", "enthalten", "ergibt", "erst", "erste", "ersten", "etc", "etwa", "etwas", "euch",
    "euer", "eure", "even", "every", "everything", "example", "examples", "falls", "fast",
    "fazit", "few", "figure", "figures", "file", "files", "find", "first", "following", "for",
    "found", "four", "from", "full", "für", "ganz", "ganze", "gar", "geben", "gegen", "gehen",
    "geht", "genau", "get", "getting", "gibt", "give", "given", "gives", "good", "great", "guide",
    "habe", "haben", "habt", "had", "handbook", "handbuch", "has", "hast", "hat", "hatte",
    "hatten", "have", "having", "help", "her", "here", "hier", "high", "him", "hin", "hinter",
    "his", "how", "however", "ich", "ihm", "ihn", "ihnen", "ihr", "ihre", "ihrem", "ihren",
    "ihrer", "ihres", "immer", "important", "index", "info", "information", "inhalt",
    "inhaltsverzeichnis", "instead", "into", "introduction", "ist", "its", "itself", "jede",
    "jedem", "jeden", "jeder", "jedes", "jedoch", "jetzt", "just", "kann", "kannst", "kapitel",
    "keep", "kein", "keine", "keinem", "keinen", "keiner", "keines", "key", "know", "können",
    "könnte", "large", "last", "later", "leanpub", "learn", "less", "let", "level", "like",
    "line", "lines", "list", "little", "long", "look", "machen", "macht", "made", "main", "make",
    "makes", "making", "man", "manche", "manual", "many", "may", "maybe", "mehr", "mein", "meine",
    "meinem", "meinen", "meiner", "meines", "mich", "might", "mir", "mit", "mode", "more", "most",
    "much", "muss", "musst", "must", "müssen", "müsst", "nach", "nachdem", "name", "names",
    "natürlich", "neben", "need", "needed", "needs", "nein", "neue", "neuen", "neuer", "neues",
    "never", "new", "next", "nicht", "nichts", "noch", "non", "none", "not", "note", "notes",
    "now", "number", "nur", "oben", "oder", "off", "often", "ohne", "one", "ones", "only", "open",
    "order", "other", "others", "our", "out", "over", "overview", "own", "page", "pages", "part",
    "parts", "per", "please", "point", "points", "possible", "preface", "prerequisites",
    "problem", "problems", "provide", "provides", "publication", "publications", "published",
    "publisher", "put", "quick", "rather", "read", "reader", "reading", "real", "really", "recht",
    "rechte", "reference", "references", "result", "results", "right", "rights", "run", "running",
    "same", "say", "schon", "section", "sections", "see", "sehr", "sein", "seine", "seinem",
    "seinen", "seiner", "seines", "seit", "seite", "seiten", "selbst", "set", "setting", "setup",
    "several", "shall", "she", "should", "show", "shows", "sich", "sie", "simple", "since",
    "sind", "single", "small", "sobald", "sodass", "sofort", "sogar", "solche", "soll", "sollen",
    "sollte", "sollten", "some", "something", "sondern", "sonst", "sowie", "start", "started",
    "starting", "state", "step", "steps", "still", "such", "summary", "sure", "system", "systems",
    "table", "tables", "take", "takes", "taking", "teil", "teile", "tell", "than", "that", "the",
    "their", "them", "themselves", "then", "there", "these", "they", "thing", "things", "think",
    "this", "those", "though", "three", "through", "time", "times", "title", "toc", "together",
    "too", "top", "total", "toward", "towards", "trotz", "true", "try", "two", "type", "types",
    "und", "under", "understand", "understanding", "uns", "unser", "unsere", "unserem", "unseren",
    "unserer", "unter", "until", "upon", "use", "used", "useful", "user", "users", "uses",
    "using", "value", "values", "various", "version", "very", "via", "viel", "viele", "vielen",
    "vielleicht", "vom", "von", "vor", "want", "war", "waren", "warst", "warum", "was", "way",
    "ways", "web", "weil", "weit", "weiter", "weitere", "weiteren", "welche", "welchem",
    "welchen", "welcher", "welches", "well", "wenig", "wenige", "wenn", "wer", "werde", "werden",
    "werdet", "were", "what", "when", "where", "whether", "which", "while", "who", "whole", "why",
    "wichtig", "wie", "wieder", "will", "wir", "wird", "wirklich", "wirst", "with", "within",
    "without", "wo", "work", "working", "works", "world", "would", "write", "writing", "written",
    "www", "während", "year", "years", "yes", "yet", "you", "your", "yours", "yourself", "zum",
    "zur", "zusammen", "zusammenfassung", "zwar", "zwischen", "über", "überblick",
];

fn is_stopword(word: &str) -> bool {
    STOPWORDS.binary_search(&word).is_ok()
}

// ============================================================================
// 5. YAML & Text Utilities
// ============================================================================

fn format_yaml_double_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn format_yaml_plain_or_quoted(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return "\"\"".to_string();
    }
    let is_safe_plain = trimmed
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '/'))
        && !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~"
        );
    if is_safe_plain {
        trimmed.to_string()
    } else {
        format_yaml_double_quoted(trimmed)
    }
}

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_for_comparison(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    #[test]
    fn test_relative_source_path_same_and_nested_dirs() -> anyhow::Result<()> {
        let base = std::env::temp_dir().join(format!(
            "documents_to_md_fm_rel_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("docs/sub"))?;
        fs::create_dir_all(base.join("out/sub"))?;

        let src_file = base.join("docs/sub/report.docx");
        File::create(&src_file)?;

        // Same directory
        let out_same = base.join("docs/sub/report.md");
        assert_eq!(
            compute_relative_source_path(&src_file, Some(&out_same)),
            "report.docx"
        );

        // Sibling output tree (non-existent deeper dir too)
        let out_other = base.join("out/sub/report.md");
        assert_eq!(
            compute_relative_source_path(&src_file, Some(&out_other)),
            "../../docs/sub/report.docx"
        );

        // Nested output directory that doesn't exist yet
        let out_new = base.join("docs/sub/md/report.md");
        assert_eq!(
            compute_relative_source_path(&src_file, Some(&out_new)),
            "../report.docx"
        );

        let _ = fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn test_frontmatter_render_matches_entity_schema() {
        let data = FrontmatterData {
            note_type: "Reference".to_string(),
            title: "My \"Quoted\" Doc".to_string(),
            file_title: "My_Quoted_Doc".to_string(),
            description: "A concise description.".to_string(),
            status: String::new(),
            notebook: "research".to_string(),
            tags: vec!["rust".to_string(), "search".to_string()],
            source: "../My \"Quoted\" Doc.pdf".to_string(),
            api: String::new(),
            creation_date: "2026-11-11 13:56".to_string(),
            modification_date: MODIFICATION_DATE_TEMPLATE.to_string(),
        };

        let yaml = data.render_yaml();
        let expected = "\
---
type: Reference
title: \"My \\\"Quoted\\\" Doc\"
description: \"A concise description.\"
status: \"\"
notebook: \"research\"
tags: [rust, search]
uses: []
depends_on: []
contains: []
references: []
adr: []
relation: []
source: \"../My \\\"Quoted\\\" Doc.pdf\"
api: \"\"
creation date: 2026-11-11 13:56
modification date: <% tp.file.last_modified_date(\"YYYY-MM-DD HH:mm:ss\") %>
---";
        assert_eq!(yaml, expected);
    }

    #[test]
    fn test_description_skips_cover_boilerplate_and_toc() {
        let md = "\
# Local AI Search Engine

<a id=\"cover\"></a>

**Local AI Search Engine**

This book is available at [https://leanpub.com/localaisearchengine](https://leanpub.com/localaisearchengine)

This is a [Leanpub](https://leanpub.com) book. Leanpub empowers authors.

© 2026 Steve Publications

## Table of Contents

1. [Introduction](#intro)
2. [Chapter 1](#ch1)

## Introduction

Modern knowledge workers store thousands of local documents across PDFs and notes. This handbook walks through building a private hybrid search engine from scratch using embeddings and BM25.
";
        let desc = extract_description_from_markdown(md, "Local_AI_Search_Engine");
        assert_eq!(
            desc,
            "Modern knowledge workers store thousands of local documents across PDFs and notes."
        );
    }

    #[test]
    fn test_extract_tags_respects_limit_and_content_only() {
        let md = "\
# Ollama Assistant Handbook

## Installing Ollama and Managing Local Models

Ollama runs large language models locally with quantized weights and prompt templates.

## Prompt Engineering and Embeddings

Use embeddings and vector retrieval with Ollama models for private RAG assistants.
";
        let tags = extract_tags(md, "Ollama_Assistant_Handbook", &[], &[], 5);
        assert_eq!(tags.len(), 5);
        assert!(tags.contains(&"ollama".to_string()));
        assert!(!tags.contains(&"pdf".to_string()));
        assert!(!tags.contains(&"chapter".to_string()));
    }

    #[test]
    fn test_xml_metadata_extraction_ooxml_and_epub() {
        let core_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
                           xmlns:dc="http://purl.org/dc/elements/1.1/">
            <dc:title>Architecture Spec</dc:title>
            <dc:description>Overview of the zero-trust encryption pipeline &amp; key rotation.</dc:description>
            <cp:keywords>encryption, zero-trust; key-management</cp:keywords>
        </cp:coreProperties>"#;

        let meta = parse_xml_metadata(core_xml);
        assert_eq!(
            meta.description.as_deref(),
            Some("Overview of the zero-trust encryption pipeline & key rotation.")
        );
        assert_eq!(
            meta.keywords,
            vec!["encryption", "zero-trust", "key-management"]
        );
    }

    #[test]
    fn test_stopwords_sorted() {
        // Strictly sorted in UTF-8 order so binary_search is guaranteed exact
        for pair in STOPWORDS.windows(2) {
            assert!(
                pair[0] < pair[1],
                "STOPWORDS out of order: {:?} >= {:?}",
                pair[0],
                pair[1]
            );
        }
        assert!(is_stopword("chapter"));
        assert!(is_stopword("inhaltsverzeichnis"));
        assert!(is_stopword("über"));
        assert!(is_stopword("während"));
        assert!(is_stopword("the"));
        assert!(is_stopword("zwischen"));
        assert!(!is_stopword("ollama"));
        assert!(!is_stopword("embeddings"));
        assert!(!is_stopword("rust"));
    }

    #[test]
    fn test_apply_frontmatter_disabled_returns_unchanged() -> anyhow::Result<()> {
        let temp = std::env::temp_dir().join(format!(
            "documents_to_md_fm_disabled_{}.txt",
            std::process::id()
        ));
        File::create(&temp)?.write_all(b"hello")?;
        let opts = FrontmatterOptions {
            enabled: false,
            ..Default::default()
        };
        let out = apply_frontmatter("# Hello\n".to_string(), &temp, None, &opts);
        assert_eq!(out, "# Hello\n");
        let _ = fs::remove_file(&temp);
        Ok(())
    }

    #[test]
    fn test_extract_existing_frontmatter_cases() {
        let valid = "---\ntype: ADR\ntitle: \"Custom\"\ntags: [security, rust]\nuses: [Vault]\n---\n\n# Old Body\n";
        assert_eq!(
            extract_existing_frontmatter(valid).as_deref(),
            Some("---\ntype: ADR\ntitle: \"Custom\"\ntags: [security, rust]\nuses: [Vault]\n---")
        );

        // BOM + CRLF support
        let bom_crlf = "\u{FEFF}---\r\ntype: Note\r\ntitle: \"Win\"\r\n---\r\n\r\nBody";
        assert_eq!(
            extract_existing_frontmatter(bom_crlf).as_deref(),
            Some("---\r\ntype: Note\r\ntitle: \"Win\"\r\n---")
        );

        // Horizontal rules without YAML keys must NOT be treated as frontmatter
        let hr_only = "---\n\nJust a horizontal rule paragraph\n\n---\n";
        assert!(extract_existing_frontmatter(hr_only).is_none());

        // Missing closing delimiter
        let unclosed = "---\ntype: Note\ntitle: \"Broken\"\n";
        assert!(extract_existing_frontmatter(unclosed).is_none());

        // Plain markdown without frontmatter
        assert!(extract_existing_frontmatter("# Title\n\nSome text.\n").is_none());
    }

    #[test]
    fn test_preserve_existing_frontmatter_keeps_curated_metadata() -> anyhow::Result<()> {
        let temp_dir = std::env::temp_dir().join(format!(
            "documents_to_md_preserve_fm_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir)?;

        let src_path = temp_dir.join("spec.csv");
        File::create(&src_path)?.write_all(b"Col\nVal\n")?;

        let md_path = temp_dir.join("spec.md");
        let curated_fm = "\
---
type: Component
title: \"spec\"
description: \"Manually curated description for md-ai.\"
status: \"active\"
notebook: \"architecture\"
tags: [curated, graph]
uses: [Encryption Service]
depends_on: [Auth Gateway]
contains: []
references: []
adr: [ADR-001]
relation: []
source: \"spec.csv\"
api: \"/v1/spec\"
creation date: 2026-01-15 09:00
modification date: <% tp.file.last_modified_date(\"YYYY-MM-DD HH:mm:ss\") %>
---";
        fs::write(&md_path, format!("{curated_fm}\n\n# Old outdated body\n"))?;

        let opts = FrontmatterOptions {
            preserve_existing: true,
            ..Default::default()
        };
        let (result, preserved) = apply_frontmatter_with_status(
            "# Freshly converted body\n\nUpdated content.\n".to_string(),
            &src_path,
            Some(&md_path),
            &opts,
        );

        assert!(preserved);
        assert_eq!(
            result,
            format!("{curated_fm}\n\n# Freshly converted body\n\nUpdated content.\n")
        );

        // If existing file has NO frontmatter, falls back to generating fresh frontmatter
        let plain_md = temp_dir.join("plain.md");
        fs::write(&plain_md, "# No frontmatter yet\n")?;
        let (fallback_res, fallback_preserved) = apply_frontmatter_with_status(
            "# New content\n".to_string(),
            &src_path,
            Some(&plain_md),
            &opts,
        );
        assert!(!fallback_preserved);
        assert!(fallback_res.starts_with("---\ntype: Reference\n"));
        assert!(fallback_res.ends_with("# New content\n"));

        let _ = fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn test_fix_pdf_hyphenation_variants() {
        // Compound prefixes keep hyphen
        assert_eq!(
            fix_pdf_hyphenation("six- figure budgets and open- source tools"),
            "six-figure budgets and open-source tools"
        );
        // Chained compounds
        assert_eq!(
            fix_pdf_hyphenation("a multi- step- pipeline for 64- bit systems"),
            "a multi-step-pipeline for 64-bit systems"
        );
        // Mid-word PDF line-break splits drop hyphen (EN & DE)
        assert_eq!(
            fix_pdf_hyphenation("in- formation re- trieval and Verar- beitung of docu- ments"),
            "information retrieval and Verarbeitung of documents"
        );
        // multi- exception for "multiple" vs "multi-agent"
        assert_eq!(
            fix_pdf_hyphenation("multi- ple multi- agent workflows"),
            "multiple multi-agent workflows"
        );
        // Uppercase acronyms & capitalized continuations keep hyphen
        assert_eq!(
            fix_pdf_hyphenation("PDF- Dateien und KI- Assistenten mit AI- powered OCR"),
            "PDF-Dateien und KI-Assistenten mit AI-powered OCR"
        );
        // Intentional already-joined compounds & spaced dashes stay untouched
        assert_eq!(
            fix_pdf_hyphenation("production-grade zero-trust setup - fully local"),
            "production-grade zero-trust setup - fully local"
        );
        // German & English suspended hyphens (Ergänzungsbindestrich) must NOT be merged
        assert_eq!(
            fix_pdf_hyphenation("Ein- und Ausgang sowie short- and long-term goals"),
            "Ein- und Ausgang sowie short- and long-term goals"
        );
        // Unicode soft hyphens
        assert_eq!(
            fix_pdf_hyphenation("Do\u{00AD}ku\u{00AD} ment"),
            "Dokument"
        );
    }

    #[test]
    fn test_strip_intro_prefixes_en_and_de() {
        assert_eq!(
            strip_intro_prefixes("About this book. You do not need cloud APIs."),
            "You do not need cloud APIs."
        );
        assert_eq!(
            strip_intro_prefixes("Preface: About this guide. Build local search engines."),
            "Build local search engines."
        );
        assert_eq!(
            strip_intro_prefixes("Über dieses Buch: Dieses Handbuch erklärt lokale KI-Systeme."),
            "Dieses Handbuch erklärt lokale KI-Systeme."
        );
        assert_eq!(
            strip_intro_prefixes("Vorwort — Einführung in die Architektur."),
            "Einführung in die Architektur."
        );
        // Standalone intro prefix returns empty so noise filter skips it
        assert_eq!(strip_intro_prefixes("About this book."), "");
        // Must NOT strip real words that happen to start with a prefix substring
        assert_eq!(
            strip_intro_prefixes("Summarizing complex documents requires care."),
            "Summarizing complex documents requires care."
        );
    }

    #[test]
    fn test_description_refines_pdf_lead_in_and_hyphenation() {
        let md = "\
# The Ollama Assistant Handbook

About this book. You do not need cloud APIs, massive infra- structure, or six- figure budgets to build a capable, private, production-grade AI assistant. Second sentence follows here.
";
        let desc = extract_description_from_markdown(md, "The_Ollama_Assistant_Handbook");
        assert_eq!(
            desc,
            "You do not need cloud APIs, massive infrastructure, or six-figure budgets to build a capable, private, production-grade AI assistant."
        );
    }

    #[test]
    fn test_bigram_tags_english_and_overlap_suppression() {
        let md = "\
# Local AI Search Engine

## Building a Local AI Search Engine

A local AI search engine combines vector search with BM25 ranking.

## Prompt Engineering for Vector Search

Effective prompt engineering improves vector search precision and recall.
Prompt engineering also helps evaluate search engine relevance.
Vector search pipelines rely on embeddings and prompt engineering.
";
        let tags = extract_tags(md, "Local_AI_Search_Engine", &[], &[], 5);
        assert_eq!(tags.len(), 5);
        // Should extract cohesive concept bigrams
        assert!(
            tags.contains(&"search-engine".to_string()) || tags.contains(&"local-ai".to_string()),
            "Expected concept bigrams in {tags:?}"
        );
        assert!(
            tags.contains(&"prompt-engineering".to_string()),
            "Expected prompt-engineering in {tags:?}"
        );
        // Should NOT waste slots on redundant constituent unigrams once bigram is chosen
        if tags.contains(&"prompt-engineering".to_string()) {
            assert!(!tags.contains(&"prompt".to_string()));
            assert!(!tags.contains(&"engineering".to_string()));
        }
        // Should NOT select overlapping bigrams sharing the same word ("local-ai" + "ai-search")
        assert!(
            !(tags.contains(&"local-ai".to_string()) && tags.contains(&"ai-search".to_string())),
            "Overlapping bigrams should be suppressed: {tags:?}"
        );
    }

    #[test]
    fn test_bigram_tags_german_headings_and_stopword_boundaries() {
        let md = "\
# Lokale KI Architektur

## Lokale KI für sichere Datenverarbeitung

Lokale KI ermöglicht datenschutzfreundliche Analyse ohne Cloud.
Lokale KI reduziert Latenz bei der Dokumentenverarbeitung.

## Vektor Suche und Wissensgraph

Die Vektor Suche verbindet Embeddings mit einem Wissensgraph.
Moderne Vektor Suche unterstützt hybride Abfragen für lokale KI.
";
        let tags = extract_tags(md, "Lokale_KI_Architektur", &[], &[], 5);
        assert_eq!(tags.len(), 5);
        assert!(
            tags.contains(&"lokale-ki".to_string()),
            "Expected lokale-ki in {tags:?}"
        );
        assert!(
            tags.contains(&"vektor-suche".to_string()),
            "Expected vektor-suche in {tags:?}"
        );
        // Stopword "für" / "und" must break bigram adjacency
        assert!(!tags.contains(&"ki-sichere".to_string()));
        assert!(!tags.contains(&"suche-wissensgraph".to_string()));
    }

    #[test]
    fn test_source_formats_all_variants_and_special_chars() -> anyhow::Result<()> {
        let base = std::env::temp_dir().join(format!(
            "documents_to_md_src_fmt_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let vault_sub = base.join("vault/Architektur Notes");
        let out_dir = base.join("vault/md");
        fs::create_dir_all(&vault_sub)?;
        fs::create_dir_all(&out_dir)?;

        let src_file = vault_sub.join("Übersicht #1 (50%).pdf");
        File::create(&src_file)?;
        let out_file = out_dir.join("Übersicht #1 (50%).md");

        // 1. Relative
        assert_eq!(
            format_source_link(&src_file, Some(&out_file), SourceFormat::Relative, None),
            "../Architektur Notes/Übersicht #1 (50%).pdf"
        );

        // 2. Wikilink (basename without vault_root)
        assert_eq!(
            format_source_link(&src_file, Some(&out_file), SourceFormat::Wikilink, None),
            "[[Übersicht #1 (50%).pdf]]"
        );

        // 2b. Wikilink (vault-relative with vault_root)
        let vault_root = base.join("vault");
        assert_eq!(
            format_source_link(
                &src_file,
                Some(&out_file),
                SourceFormat::Wikilink,
                Some(&vault_root)
            ),
            "[[Architektur Notes/Übersicht #1 (50%).pdf]]"
        );

        // 2c. Wikilink fallback to basename when source is outside vault_root
        let outside_vault = base.join("other_vault");
        fs::create_dir_all(&outside_vault)?;
        assert_eq!(
            format_source_link(
                &src_file,
                Some(&out_file),
                SourceFormat::Wikilink,
                Some(&outside_vault)
            ),
            "[[Übersicht #1 (50%).pdf]]"
        );

        // 3. FileUri (percent-encoded spaces, umlauts, `#`, `%`)
        let uri = format_source_link(&src_file, Some(&out_file), SourceFormat::FileUri, None);
        assert!(uri.starts_with("file:///"), "Expected file:/// URI, got {uri}");
        assert!(
            uri.ends_with("/Architektur%20Notes/%C3%9Cbersicht%20%231%20(50%25).pdf"),
            "Unexpected URI encoding: {uri}"
        );

        // 4. Absolute
        let abs = format_source_link(&src_file, Some(&out_file), SourceFormat::Absolute, None);
        assert!(abs.starts_with('/'), "Expected absolute path, got {abs}");
        assert!(
            abs.ends_with("/Architektur Notes/Übersicht #1 (50%).pdf"),
            "Unexpected absolute path: {abs}"
        );

        let _ = fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn test_external_frontmatter_template_obsidian_entity_and_custom_fields() -> anyhow::Result<()> {
        let template_src = r#"---
type: <% (await tp.system.suggester(["Note", "Reference", "ADR"])) ?? "Note" %>
title: "<% tp.file.title %>"
# Comment that must be stripped
description: ""
status: "draft"
notebook: "<% tp.file.folder() %>"
tags: []
# Knowledge graph relations
uses: []
owner: "platform-team"
summary_ref: "{{title}} ({{notebook}})"
source: ""
creation date: <% tp.file.creation_date() %>
modification date: <% tp.file.last_modified_date("dddd Do MMMM YYYY HH:mm:ss") %>
---

# <% tp.file.title %>

## Überblick
Body boilerplate that must be ignored.
"#;

        let tpl = FrontmatterTemplate::parse(template_src)?;
        let data = FrontmatterData {
            note_type: "Reference".to_string(),
            title: "Search_Engine".to_string(),
            file_title: "Search_Engine".to_string(),
            description: "Local hybrid search architecture.".to_string(),
            status: String::new(),
            notebook: "research".to_string(),
            tags: vec!["search-engine".to_string(), "local-ai".to_string()],
            source: "../Search_Engine.epub".to_string(),
            api: String::new(),
            creation_date: "2026-12-01 13:55".to_string(),
            modification_date: MODIFICATION_DATE_TEMPLATE.to_string(),
        };

        // 1. Default options: static template `status: "draft"` is preserved; comments & body stripped;
        //    Templater modification date expression preserved verbatim; custom fields kept + substituted.
        let opts = FrontmatterOptions::default();
        let rendered = tpl.render(&data, &opts);
        assert!(rendered.starts_with("---\ntype: Reference\n"));
        assert!(rendered.contains("title: \"Search_Engine\"\n"));
        assert!(rendered.contains("description: \"Local hybrid search architecture.\"\n"));
        assert!(rendered.contains("status: \"draft\"\n"));
        assert!(rendered.contains("notebook: \"research\"\n"));
        assert!(rendered.contains("tags: [search-engine, local-ai]\n"));
        assert!(rendered.contains("uses: []\n"));
        assert!(rendered.contains("owner: \"platform-team\"\n"));
        assert!(rendered.contains("summary_ref: \"Search_Engine (research)\"\n"));
        assert!(rendered.contains("source: \"../Search_Engine.epub\"\n"));
        assert!(rendered.contains("creation date: 2026-12-01 13:55\n"));
        assert!(rendered.contains(
            "modification date: <% tp.file.last_modified_date(\"dddd Do MMMM YYYY HH:mm:ss\") %>\n"
        ));
        assert!(!rendered.contains("# Comment"));
        assert!(!rendered.contains("Body boilerplate"));

        // 2. Explicit CLI overrides beat static template values
        let override_opts = FrontmatterOptions {
            note_type: "ADR".to_string(),
            note_type_explicit: true,
            status: "accepted".to_string(),
            status_explicit: true,
            ..Default::default()
        };
        let mut override_data = data.clone();
        override_data.note_type = "ADR".to_string();
        override_data.status = "accepted".to_string();
        let rendered_override = tpl.render(&override_data, &override_opts);
        assert!(rendered_override.contains("type: ADR\n"));
        assert!(rendered_override.contains("status: \"accepted\"\n"));

        Ok(())
    }

    #[test]
    fn test_external_template_validation_and_preserve_interaction() -> anyhow::Result<()> {
        // Invalid templates fail fast
        assert!(FrontmatterTemplate::parse("# No frontmatter here\n").is_err());
        assert!(FrontmatterTemplate::parse("---\n# Only comment\n---\n").is_err());
        assert!(
            FrontmatterTemplate::from_file(Path::new("/nonexistent/documents_to_md_tpl.md"))
                .is_err()
        );

        // Template + --preserve-frontmatter: existing frontmatter wins over template
        let temp_dir = std::env::temp_dir().join(format!(
            "documents_to_md_tpl_preserve_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir)?;

        let tpl_path = temp_dir.join("custom.md");
        fs::write(
            &tpl_path,
            "---\ntype: CustomType\ntitle: \"\"\ncustom_flag: true\nsource: \"\"\n---\n",
        )?;
        let tpl = FrontmatterTemplate::from_file(&tpl_path)?;

        let src_path = temp_dir.join("doc.csv");
        File::create(&src_path)?.write_all(b"A\nB\n")?;

        let existing_md = temp_dir.join("doc.md");
        fs::write(&existing_md, "---\ntype: Preserved\ntitle: \"KeepMe\"\n---\n\nOld\n")?;

        let opts = FrontmatterOptions {
            preserve_existing: true,
            template: Some(tpl.clone()),
            ..Default::default()
        };
        let (out_preserved, was_preserved) =
            apply_frontmatter_with_status("New body\n".to_string(), &src_path, Some(&existing_md), &opts);
        assert!(was_preserved);
        assert!(out_preserved.starts_with("---\ntype: Preserved\ntitle: \"KeepMe\"\n---"));

        // Brand-new target file uses the loaded template
        let fresh_md = temp_dir.join("fresh.md");
        let (out_fresh, was_fresh_preserved) =
            apply_frontmatter_with_status("Fresh body\n".to_string(), &src_path, Some(&fresh_md), &opts);
        assert!(!was_fresh_preserved);
        assert!(out_fresh.contains("type: CustomType\n"));
        assert!(out_fresh.contains("custom_flag: true\n"));
        assert!(out_fresh.contains("source: \"doc.csv\"\n"));

        let _ = fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn test_bundled_repo_entity_template_matches_builtin_schema() -> anyhow::Result<()> {
        let tpl_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates/entity.md");
        let tpl = FrontmatterTemplate::from_file(&tpl_path)?;

        let data = FrontmatterData {
            note_type: DEFAULT_NOTE_TYPE.to_string(),
            title: "Sample_Doc".to_string(),
            file_title: "Sample_Doc".to_string(),
            description: "Concise document summary.".to_string(),
            status: String::new(),
            notebook: "docs".to_string(),
            tags: vec!["local-ai".to_string(), "search-engine".to_string()],
            source: "Sample_Doc.pdf".to_string(),
            api: String::new(),
            creation_date: "2026-12-01 14:25".to_string(),
            modification_date: MODIFICATION_DATE_TEMPLATE.to_string(),
        };

        let opts = FrontmatterOptions::default();
        assert_eq!(tpl.render(&data, &opts), data.render_yaml());
        Ok(())
    }

    #[test]
    fn test_ollama_unreachable_falls_back_gracefully_to_offline_heuristics() -> anyhow::Result<()> {
        let temp_dir = std::env::temp_dir().join(format!(
            "documents_to_md_ollama_fb_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir)?;

        let src_path = temp_dir.join("Local_AI_Search.txt");
        File::create(&src_path)?;
        let out_path = temp_dir.join("Local_AI_Search.md");

        let md = "\
# Local AI Search

## Hybrid Vector Search

Private local AI search engines combine BM25 ranking with vector embeddings for fast offline retrieval.
";
        let opts = FrontmatterOptions {
            ollama: Some(OllamaConfig::new(
                "llama3.2".to_string(),
                Some("http://127.0.0.1:1"),
                Some(2),
            )),
            ..Default::default()
        };

        let (result, preserved) =
            apply_frontmatter_with_status(md.to_string(), &src_path, Some(&out_path), &opts);
        assert!(!preserved);
        assert!(result.contains(
            "description: \"Private local AI search engines combine BM25 ranking with vector embeddings for fast offline retrieval.\"\n"
        ));
        assert!(result.contains("tags: ["));

        let _ = fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn test_update_frontmatter_missing_and_fill_empty_modes() -> anyhow::Result<()> {
        let temp_dir = std::env::temp_dir().join(format!(
            "documents_to_md_update_fm_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(temp_dir.join("notes"))?;

        let md_path = temp_dir.join("notes/Local_AI_Search.md");
        let src_path = temp_dir.join("notes/Local_AI_Search.epub");
        File::create(&src_path)?;

        let plain_md = "\
# Local AI Search

## Hybrid Vector Search

Private local AI search engines combine BM25 ranking with vector embeddings for fast offline retrieval.
";
        let opts = FrontmatterOptions::default();

        // 1. Missing mode adds full frontmatter when none exists
        let added = update_markdown_frontmatter_with_timestamp(
            plain_md,
            &md_path,
            Some(&src_path),
            UpdateFrontmatterMode::Missing,
            &opts,
            "2026-12-01 16:50".to_string(),
        );
        let added_content = match added {
            FrontmatterUpdateOutcome::Added(c) => c,
            other => panic!("Expected Added, got {other:?}"),
        };
        assert!(added_content.starts_with("---\ntype: Reference\n"));
        assert!(added_content.contains("title: \"Local AI Search\"\n"));
        assert!(added_content.contains("notebook: \"notes\"\n"));
        assert!(added_content.contains("source: \"Local_AI_Search.epub\"\n"));
        assert!(added_content.contains("creation date: 2026-12-01 16:50\n"));

        // 2. Missing mode skips files that already have frontmatter
        let skip_existing_fm = update_markdown_frontmatter_with_timestamp(
            &added_content,
            &md_path,
            Some(&src_path),
            UpdateFrontmatterMode::Missing,
            &opts,
            "2026-12-01 16:55".to_string(),
        );
        assert_eq!(skip_existing_fm, FrontmatterUpdateOutcome::Unchanged);

        // 3. FillEmpty mode is idempotent on already-complete frontmatter
        let already_complete = update_markdown_frontmatter_with_timestamp(
            &added_content,
            &md_path,
            Some(&src_path),
            UpdateFrontmatterMode::FillEmpty,
            &opts,
            "2026-12-01 16:55".to_string(),
        );
        assert_eq!(already_complete, FrontmatterUpdateOutcome::Unchanged);

        // 4. FillEmpty mode preserves curated non-empty fields, comments, multi-line lists,
        //    and custom keys, while filling ONLY empty fields and appending missing schema keys
        let partial_md = "\
---
type: ADR
# Curated note header
title: \"Custom Curated Title\"
description: \"\"
tags:
  - curated-tag
uses: [Auth Service]
custom_owner: \"platform\"
source: \"\"
---

# Local AI Search

Private local AI search engines combine BM25 ranking with vector embeddings for fast offline retrieval.
";
        let updated = update_markdown_frontmatter_with_timestamp(
            partial_md,
            &md_path,
            Some(&src_path),
            UpdateFrontmatterMode::FillEmpty,
            &opts,
            "2026-12-01 16:55".to_string(),
        );
        let (merged_content, updated_fields) = match updated {
            FrontmatterUpdateOutcome::Updated {
                content,
                updated_fields,
            } => (content, updated_fields),
            other => panic!("Expected Updated, got {other:?}"),
        };

        // Curated fields preserved verbatim
        assert!(merged_content.contains("type: ADR\n"));
        assert!(merged_content.contains("# Curated note header\n"));
        assert!(merged_content.contains("title: \"Custom Curated Title\"\n"));
        assert!(merged_content.contains("tags:\n  - curated-tag\n"));
        assert!(merged_content.contains("uses: [Auth Service]\n"));
        assert!(merged_content.contains("custom_owner: \"platform\"\n"));

        // Empty fields backfilled
        assert!(merged_content.contains(
            "description: \"Private local AI search engines combine BM25 ranking with vector embeddings for fast offline retrieval.\"\n"
        ));
        assert!(merged_content.contains("source: \"Local_AI_Search.epub\"\n"));
        assert!(updated_fields.contains(&"description".to_string()));
        assert!(updated_fields.contains(&"source".to_string()));
        assert!(!updated_fields.contains(&"tags".to_string())); // multi-line tags preserved!

        // Missing schema keys appended
        assert!(merged_content.contains("notebook: \"notes\"\n"));
        assert!(merged_content.contains("depends_on: []\n"));
        assert!(merged_content.contains("creation date: 2026-12-01 16:55\n"));

        // Running FillEmpty a second time is a no-op (Unchanged)
        let second_pass = update_markdown_frontmatter_with_timestamp(
            &merged_content,
            &md_path,
            Some(&src_path),
            UpdateFrontmatterMode::FillEmpty,
            &opts,
            "2026-12-01 17:00".to_string(),
        );
        assert_eq!(second_pass, FrontmatterUpdateOutcome::Unchanged);

        let _ = fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn test_update_frontmatter_without_source_leaves_source_empty() {
        let md_path = Path::new("/tmp/notes/Standalone_Note.md");
        let md = "# Standalone Note\n\nThis note was written directly in Obsidian without an external PDF source.\n";
        let opts = FrontmatterOptions::default();

        let res = update_markdown_frontmatter_with_timestamp(
            md,
            md_path,
            None,
            UpdateFrontmatterMode::Missing,
            &opts,
            "2026-12-01 16:55".to_string(),
        );
        match res {
            FrontmatterUpdateOutcome::Added(out) => {
                assert!(out.contains("title: \"Standalone Note\"\n"));
                assert!(out.contains("source: \"\"\n"));
                assert!(out.contains(
                    "description: \"This note was written directly in Obsidian without an external PDF source.\"\n"
                ));
            }
            other => panic!("Expected Added, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_xml_metadata_extracts_first_dc_title() {
        let opf = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title id="t1">LLAMA &amp; OLLAMA AI USER GUIDE: The Complete Handbook</dc:title>
  <dc:title id="t2">Series Subtitle</dc:title>
</metadata></package>"#;
        let meta = parse_xml_metadata(opf);
        assert_eq!(
            meta.title.as_deref(),
            Some("LLAMA & OLLAMA AI USER GUIDE: The Complete Handbook")
        );
    }

    #[test]
    fn test_metadata_title_plausibility() {
        assert!(is_plausible_metadata_title(
            "Ollama in Action: Building Safe, Private AI"
        ));
        assert!(is_plausible_metadata_title("ChatGPT & Co."));
        assert!(is_plausible_metadata_title("llama.cpp Projects Handbook"));
        assert!(is_plausible_metadata_title("Input/Output Systems"));

        assert!(!is_plausible_metadata_title(
            r"Z:\Arbeit\Rheinwerk\2024-10\bilder\01_005.pdf"
        ));
        assert!(!is_plausible_metadata_title("Adobe Illustrator Artwork"));
        assert!(!is_plausible_metadata_title(
            "Microsoft Word - Bericht_final.docx"
        ));
        assert!(!is_plausible_metadata_title("Untitled-1"));
        assert!(!is_plausible_metadata_title("report_final.pdf"));
        assert!(!is_plausible_metadata_title("B0GX3GNZZ2_EBOK_nodrm"));
        assert!(!is_plausible_metadata_title("doc20241010"));
        assert!(!is_plausible_metadata_title("Title"));
        assert!(!is_plausible_metadata_title("   "));
    }

    #[test]
    fn test_extract_title_from_markdown_first_h1() {
        let md = "\
```bash
# install the tool
```

# Ollama in Action: Building Safe, Private AI ##

# Preface
";
        assert_eq!(
            extract_title_from_markdown(md).as_deref(),
            Some("Ollama in Action: Building Safe, Private AI")
        );
    }

    #[test]
    fn test_extract_title_skips_front_matter_and_cleans_artifacts() {
        let md = "# Table of Contents\n\n# Prefac e\n\n# = **ChatGPT &amp; Co.**\n";
        assert_eq!(
            extract_title_from_markdown(md).as_deref(),
            Some("ChatGPT & Co.")
        );

        let linked = "# [Local AI Search](https://example.com) ![logo](logo.png)\n";
        assert_eq!(
            extract_title_from_markdown(linked).as_deref(),
            Some("Local AI Search")
        );
    }

    #[test]
    fn test_extract_title_gives_up_at_chapter_headings() {
        assert_eq!(
            extract_title_from_markdown("# Copyright\n\n# PREFACE\n\n# CHAPTER 1\n"),
            None
        );
        assert_eq!(
            extract_title_from_markdown("# Introduction: Why Local AI\n\n# 1. Getting Started\n"),
            None
        );
        assert_eq!(
            extract_title_from_markdown("## Only subheadings\n\ntext\n"),
            None
        );
    }

    #[test]
    fn test_resolve_document_title_priority() {
        let md = "# Heading Title\n\nBody.\n";
        assert_eq!(
            resolve_document_title(Some("Metadata Title"), md, "file_stem"),
            "Metadata Title"
        );
        assert_eq!(
            resolve_document_title(Some("Adobe Illustrator Artwork"), md, "file_stem"),
            "Heading Title"
        );
        assert_eq!(
            resolve_document_title(None, md, "file_stem"),
            "Heading Title"
        );
        assert_eq!(
            resolve_document_title(None, "No headings.\n", "file_stem"),
            "file_stem"
        );
    }

    #[test]
    fn test_template_tp_file_title_keeps_file_name() -> Result<()> {
        let template = FrontmatterTemplate::parse(
            "---\ntitle: \"<% tp.file.title %>\"\naliases: [\"<% tp.file.title %>\"]\n---\n",
        )?;
        let data = FrontmatterData {
            note_type: DEFAULT_NOTE_TYPE.to_string(),
            title: "Ollama in Action".to_string(),
            file_title: "Ollama_in_Action".to_string(),
            description: String::new(),
            status: String::new(),
            notebook: String::new(),
            tags: Vec::new(),
            source: String::new(),
            api: String::new(),
            creation_date: "2026-12-05 14:00".to_string(),
            modification_date: MODIFICATION_DATE_TEMPLATE.to_string(),
        };
        let rendered = template.render(&data, &FrontmatterOptions::default());
        assert!(rendered.contains("title: \"Ollama in Action\"\n"));
        assert!(rendered.contains("aliases: [\"Ollama_in_Action\"]\n"));
        Ok(())
    }

    #[test]
    fn test_fill_empty_upgrades_filename_title_but_keeps_curated_title() {
        let md_path = Path::new("/tmp/notes/Ollama_in_Action.md");
        let opts = FrontmatterOptions::default();
        let body = "\n# Ollama in Action: Building Safe, Private AI\n\nOllama runs local language models privately.\n";

        let stale = format!("---\ntype: Reference\ntitle: \"Ollama_in_Action\"\n---\n{body}");
        match update_markdown_frontmatter_with_timestamp(
            &stale,
            md_path,
            None,
            UpdateFrontmatterMode::FillEmpty,
            &opts,
            "2026-12-05 14:00".to_string(),
        ) {
            FrontmatterUpdateOutcome::Updated {
                content,
                updated_fields,
            } => {
                assert!(
                    content.contains("title: \"Ollama in Action: Building Safe, Private AI\"\n")
                );
                assert!(updated_fields.contains(&"title".to_string()));
            }
            other => panic!("Expected Updated, got {other:?}"),
        }

        let curated = format!("---\ntype: Reference\ntitle: \"My Own Title\"\n---\n{body}");
        if let FrontmatterUpdateOutcome::Updated { content, .. } =
            update_markdown_frontmatter_with_timestamp(
                &curated,
                md_path,
                None,
                UpdateFrontmatterMode::FillEmpty,
                &opts,
                "2026-12-05 14:00".to_string(),
            )
        {
            assert!(content.contains("title: \"My Own Title\"\n"));
        }
    }
}
