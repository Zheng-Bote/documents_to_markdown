//! Optional, opt-in local Ollama enrichment for YAML frontmatter `description` and `tags`.
//!
//! When `--ollama-model <MODEL>` is omitted, this module is never invoked and
//! `documents_to_md` performs zero network requests. When enabled, it sends a bounded
//! structural excerpt (title, headings, and opening prose) to the local Ollama HTTP API
//! (`/api/generate`) using structured JSON schema output and falls back gracefully to
//! the offline pure-Rust heuristics on any error or timeout.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::frontmatter::normalize_tag;

/// Default local Ollama HTTP endpoint.
pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";

/// Default global HTTP timeout for Ollama enrichment requests.
pub const DEFAULT_OLLAMA_TIMEOUT_SECS: u64 = 30;

/// Maximum total character budget for the document excerpt sent to Ollama.
pub const MAX_EXCERPT_CHARS: usize = 6_000;

/// Maximum character budget reserved for the document heading outline.
const MAX_OUTLINE_CHARS: usize = 1_800;

/// Runtime configuration for optional local Ollama enrichment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaConfig {
    pub model: String,
    pub url: String,
    pub timeout_secs: u64,
}

impl OllamaConfig {
    pub fn new(model: String, raw_url: Option<&str>, timeout_secs: Option<u64>) -> Self {
        let url = normalize_ollama_url(raw_url.unwrap_or(DEFAULT_OLLAMA_URL));
        let timeout = timeout_secs.unwrap_or(DEFAULT_OLLAMA_TIMEOUT_SECS).max(1);
        Self {
            model,
            url,
            timeout_secs: timeout,
        }
    }

    pub fn generate_endpoint(&self) -> String {
        format!("{}/api/generate", self.url.trim_end_matches('/'))
    }
}

/// Structured enrichment result returned by Ollama.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaEnrichment {
    pub description: Option<String>,
    pub tags: Vec<String>,
}

/// Normalizes an Ollama base URL or `OLLAMA_HOST` value (e.g. `127.0.0.1:11434`,
/// `0.0.0.0:11434`, `http://localhost:11434/`, `https://ollama.local:11434`).
pub fn normalize_ollama_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return DEFAULT_OLLAMA_URL.to_string();
    }

    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };

    // Ollama server often sets OLLAMA_HOST=0.0.0.0:11434; connect via loopback client address.
    if let Some(rest) = with_scheme.strip_prefix("http://0.0.0.0") {
        format!("http://127.0.0.1{rest}")
    } else if let Some(rest) = with_scheme.strip_prefix("http://[::]") {
        format!("http://127.0.0.1{rest}")
    } else {
        with_scheme
    }
}

/// Builds a compact, high-signal document excerpt prioritizing title, heading outline,
/// and opening body prose while stripping code blocks and staying within `max_chars`.
pub fn build_document_excerpt(title: &str, markdown: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }

    let mut headings = Vec::new();
    let mut prose_lines = Vec::new();
    let mut in_code_block = false;

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_code_block = !in_code_block;
            continue;
        }
        if in_code_block || trimmed.is_empty() {
            continue;
        }

        if trimmed.starts_with('#') {
            let heading = trimmed.trim_start_matches('#').trim();
            if !heading.is_empty() {
                headings.push(heading);
            }
        } else {
            prose_lines.push(trimmed);
        }
    }

    let mut out = String::new();
    let title_clean = title.trim();
    if !title_clean.is_empty() {
        out.push_str("Title: ");
        out.push_str(title_clean);
        out.push_str("\n\n");
    }

    // 1. Heading outline (bounded so huge books still leave plenty of room for opening prose)
    if !headings.is_empty() {
        let outline_budget = MAX_OUTLINE_CHARS.min(max_chars / 3);
        let mut outline = String::from("Headings:\n");
        for h in headings {
            let entry = format!("- {h}\n");
            if outline.chars().count() + entry.chars().count() > outline_budget {
                break;
            }
            outline.push_str(&entry);
        }
        if outline.len() > "Headings:\n".len() {
            out.push_str(&outline);
            out.push('\n');
        }
    }

    // 2. Opening prose up to remaining char budget
    let used_chars = out.chars().count();
    let remaining = max_chars.saturating_sub(used_chars);
    if remaining > 32 && !prose_lines.is_empty() {
        out.push_str("Excerpt:\n");
        let mut excerpt_used = "Excerpt:\n".chars().count();
        for line in prose_lines {
            let line_chars = line.chars().count();
            if excerpt_used + line_chars + 1 > remaining {
                let avail = remaining.saturating_sub(excerpt_used);
                if avail > 20 {
                    let truncated: String = line.chars().take(avail).collect();
                    out.push_str(truncated.trim_end());
                }
                break;
            }
            out.push_str(line);
            out.push('\n');
            excerpt_used += line_chars + 1;
        }
    }

    out.trim().to_string()
}

/// Builds the Ollama instruction prompt requesting a concise 1-sentence description
/// in the document's own language and up to `max_tags` content-only tags.
pub fn build_enrichment_prompt(title: &str, markdown: &str, max_tags: usize) -> String {
    let excerpt = build_document_excerpt(title, markdown, MAX_EXCERPT_CHARS);
    let tag_limit = max_tags.max(1);

    format!(
        "You are extracting Obsidian YAML frontmatter metadata from a converted document.\n\
Return ONLY a valid JSON object with keys \"description\" and \"tags\".\n\
Rules:\n\
- \"description\": Write ONE concise, factual sentence (max 180 characters) summarizing what the document is about, in the SAME language as the document (e.g. German for German documents, English for English documents). Do not start with \"This document...\" or \"About this book.\".\n\
- \"tags\": Return up to {tag_limit} concise, lowercase, content-only topic tags (use hyphens for multi-word concepts like \"local-ai\" or \"vector-search\"). Never include file formats (pdf, docx, epub, xlsx, md) or generic structural words (book, chapter, guide, summary).\n\n\
Document:\n\
{excerpt}"
    )
}

#[derive(Serialize)]
struct OllamaGenerateRequest<'a> {
    model: &'a str,
    prompt: String,
    stream: bool,
    format: serde_json::Value,
    options: OllamaGenerateOptions,
}

#[derive(Serialize)]
struct OllamaGenerateOptions {
    temperature: f32,
}

#[derive(Deserialize)]
struct OllamaGenerateEnvelope {
    response: String,
}

#[derive(Deserialize)]
struct OllamaRawEnrichment {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

/// Queries the local Ollama `/api/generate` endpoint and parses the structured JSON
/// frontmatter enrichment response.
pub fn enrich_frontmatter(
    cfg: &OllamaConfig,
    title: &str,
    markdown: &str,
    max_tags: usize,
) -> Result<OllamaEnrichment> {
    let endpoint = cfg.generate_endpoint();
    let prompt = build_enrichment_prompt(title, markdown, max_tags);

    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "description": { "type": "string" },
            "tags": {
                "type": "array",
                "items": { "type": "string" }
            }
        },
        "required": ["description", "tags"]
    });

    let payload = OllamaGenerateRequest {
        model: &cfg.model,
        prompt,
        stream: false,
        format: schema,
        options: OllamaGenerateOptions { temperature: 0.2 },
    };

    let body_json =
        serde_json::to_string(&payload).context("Failed to serialize Ollama request JSON")?;

    let agent_config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(cfg.timeout_secs)))
        .build();
    let agent: ureq::Agent = agent_config.into();

    let mut response = agent
        .post(&endpoint)
        .header("Content-Type", "application/json")
        .send(body_json.as_bytes())
        .with_context(|| {
            format!(
                "HTTP request to Ollama endpoint {} failed (model '{}')",
                endpoint, cfg.model
            )
        })?;

    let raw_body = response
        .body_mut()
        .read_to_string()
        .context("Failed to read Ollama HTTP response body")?;

    parse_ollama_envelope(&raw_body, max_tags)
}

/// Parses Ollama's outer `/api/generate` JSON envelope and extracts sanitized
/// `description` and content-only `tags`.
pub fn parse_ollama_envelope(raw_body: &str, max_tags: usize) -> Result<OllamaEnrichment> {
    let envelope: OllamaGenerateEnvelope = serde_json::from_str(raw_body)
        .context("Invalid JSON envelope returned by Ollama /api/generate")?;
    parse_ollama_enrichment_json(&envelope.response, max_tags)
}

/// Parses the inner structured JSON payload returned in Ollama's `response` field
/// (also tolerating optional markdown code fences around the JSON).
pub fn parse_ollama_enrichment_json(raw_json: &str, max_tags: usize) -> Result<OllamaEnrichment> {
    let trimmed = strip_json_code_fence(raw_json.trim());
    if trimmed.is_empty() {
        bail!("Ollama returned an empty response");
    }

    let parsed: OllamaRawEnrichment = serde_json::from_str(trimmed)
        .with_context(|| format!("Ollama returned invalid enrichment JSON: {trimmed}"))?;

    let description = parsed
        .description
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty());

    let mut tags = Vec::new();
    let mut seen = HashSet::new();
    for raw_tag in parsed.tags {
        if tags.len() >= max_tags {
            break;
        }
        if let Some(norm) = normalize_tag(&raw_tag)
            && !is_disallowed_format_tag(&norm)
            && seen.insert(norm.clone())
        {
            tags.push(norm);
        }
    }

    Ok(OllamaEnrichment { description, tags })
}

fn strip_json_code_fence(s: &str) -> &str {
    let without_open = if let Some(rest) = s.strip_prefix("```json") {
        rest.trim_start()
    } else if let Some(rest) = s.strip_prefix("```") {
        rest.trim_start()
    } else {
        s
    };
    without_open.strip_suffix("```").unwrap_or(without_open).trim()
}

fn is_disallowed_format_tag(tag: &str) -> bool {
    matches!(
        tag,
        "pdf"
            | "docx"
            | "docm"
            | "doc"
            | "odt"
            | "xlsx"
            | "xlsm"
            | "xlsb"
            | "xls"
            | "ods"
            | "pptx"
            | "pptm"
            | "ppt"
            | "odp"
            | "epub"
            | "rtf"
            | "csv"
            | "md"
            | "markdown"
            | "document"
            | "book"
            | "guide"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_ollama_url_variants() {
        assert_eq!(normalize_ollama_url(""), "http://127.0.0.1:11434");
        assert_eq!(
            normalize_ollama_url("127.0.0.1:11434"),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_ollama_url("0.0.0.0:11434/"),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_ollama_url("http://localhost:11434/"),
            "http://localhost:11434"
        );
        assert_eq!(
            normalize_ollama_url("https://ollama.internal:11434/"),
            "https://ollama.internal:11434"
        );
    }

    #[test]
    fn test_build_document_excerpt_respects_budget_and_skips_code() {
        let md = "\
# Local AI Search

```rust
fn secret_code_block_noise() { println!(\"skip me\"); }
```

## Hybrid Retrieval

Combining BM25 lexical matching with dense vector embeddings enables accurate offline search.
";
        let excerpt = build_document_excerpt("Local_AI_Search", md, 500);
        assert!(excerpt.contains("Title: Local_AI_Search"));
        assert!(excerpt.contains("- Local AI Search"));
        assert!(excerpt.contains("- Hybrid Retrieval"));
        assert!(excerpt.contains("Combining BM25 lexical matching"));
        assert!(!excerpt.contains("secret_code_block_noise"));
        assert!(excerpt.chars().count() <= 520);
    }

    #[test]
    fn test_parse_ollama_envelope_sanitizes_and_filters_tags() -> Result<()> {
        let envelope = r##"{
            "model": "qwen2.5:7b",
            "response": "{\"description\": \"  Architecture guide for private   local AI assistants. \", \"tags\": [\"Local AI\", \"#PDF\", \"Ollama\", \"prompt engineering\", \"ollama\", \"markdown\", \"rag\", \"embeddings\", \"extra\"]}"
        }"##;

        let res = parse_ollama_envelope(envelope, 5)?;
        assert_eq!(
            res.description.as_deref(),
            Some("Architecture guide for private local AI assistants.")
        );
        // Deduplicates "ollama", strips format tags ("pdf", "markdown"), normalizes multi-word tags, respects max_tags=5
        assert_eq!(
            res.tags,
            vec!["local-ai", "ollama", "prompt-engineering", "rag", "embeddings"]
        );
        Ok(())
    }

    #[test]
    fn test_parse_ollama_tolerates_markdown_fences_and_rejects_garbage() -> Result<()> {
        let fenced = "```json\n{\"description\": \"Kurze Zusammenfassung.\", \"tags\": [\"ki\", \"suche\"]}\n```";
        let res = parse_ollama_enrichment_json(fenced, 5)?;
        assert_eq!(res.description.as_deref(), Some("Kurze Zusammenfassung."));
        assert_eq!(res.tags, vec!["ki", "suche"]);

        assert!(parse_ollama_enrichment_json("not valid json", 5).is_err());
        assert!(parse_ollama_enrichment_json("", 5).is_err());
        Ok(())
    }

    #[test]
    fn test_enrich_frontmatter_unreachable_server_returns_error_for_fallback() {
        // Port 1 on loopback is guaranteed closed/unreachable so timeout/refusal fails fast
        let cfg = OllamaConfig::new(
            "llama3.2".to_string(),
            Some("http://127.0.0.1:1"),
            Some(2),
        );
        let err = enrich_frontmatter(&cfg, "Doc", "# Heading\n\nBody text.", 5).unwrap_err();
        assert!(format!("{err:#}").contains("HTTP request to Ollama endpoint"));
    }
}
