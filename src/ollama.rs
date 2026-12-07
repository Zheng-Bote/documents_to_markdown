//! Optional, opt-in local Ollama enrichment for YAML frontmatter `description` and `tags`.
//!
//! When `--ollama-model <MODEL>` is omitted, this module is never invoked and
//! `documents_to_md` performs zero network requests. When enabled, it sends a bounded
//! structural excerpt (title, headings, and opening prose) to the local Ollama HTTP API
//! (`/api/generate`) using structured JSON schema output and falls back gracefully to
//! the offline pure-Rust heuristics on any error or timeout.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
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

/// Context window limit sent to Ollama (`options.num_ctx`).
/// Keeps KV-cache memory bounded (~20 GB instead of ~63 GB for 262k-context models like
/// `qwen3.6:27b`) while leaving ample room for the bounded 6,000-character excerpt + prompt.
pub const DEFAULT_OLLAMA_NUM_CTX: usize = 8_192;

/// Upper bound on generated tokens (`options.num_predict`) for the compact JSON response
/// (1-sentence `description` + up to `max_tags` short tags).
pub const DEFAULT_OLLAMA_NUM_PREDICT: usize = 512;

/// Caches `(endpoint, model)` pairs that rejected the top-level `"think": false` parameter
/// (non-thinking models such as `qwen2.5:7b` or `llama3.2` return HTTP 400 when `think` is set).
static MODELS_WITHOUT_THINK_PARAM: OnceLock<Mutex<HashSet<(String, String)>>> = OnceLock::new();

fn models_without_think_cache() -> &'static Mutex<HashSet<(String, String)>> {
    MODELS_WITHOUT_THINK_PARAM.get_or_init(|| Mutex::new(HashSet::new()))
}

fn model_rejects_think_param(endpoint: &str, model: &str) -> bool {
    let guard = models_without_think_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.contains(&(endpoint.to_string(), model.to_string()))
}

fn mark_model_without_think_param(endpoint: &str, model: &str) {
    let mut guard = models_without_think_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.insert((endpoint.to_string(), model.to_string()));
}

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
    prompt: &'a str,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    think: Option<bool>,
    format: &'a serde_json::Value,
    options: OllamaGenerateOptions,
}

#[derive(Serialize)]
struct OllamaGenerateOptions {
    temperature: f32,
    num_ctx: usize,
    num_predict: usize,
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

fn build_generate_payload<'a>(
    model: &'a str,
    prompt: &'a str,
    schema: &'a serde_json::Value,
    disable_thinking: bool,
) -> OllamaGenerateRequest<'a> {
    OllamaGenerateRequest {
        model,
        prompt,
        stream: false,
        think: disable_thinking.then_some(false),
        format: schema,
        options: OllamaGenerateOptions {
            temperature: 0.2,
            num_ctx: DEFAULT_OLLAMA_NUM_CTX,
            num_predict: DEFAULT_OLLAMA_NUM_PREDICT,
        },
    }
}

fn is_unsupported_think_error(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("think")
        && (lower.contains("not support")
            || lower.contains("unsupported")
            || lower.contains("unknown field")
            || lower.contains("invalid"))
}

fn post_ollama_generate(
    agent: &ureq::Agent,
    endpoint: &str,
    model: &str,
    body_json: &str,
) -> Result<(u16, String)> {
    let mut response = agent
        .post(endpoint)
        .header("Content-Type", "application/json")
        .send(body_json.as_bytes())
        .with_context(|| {
            format!(
                "HTTP request to Ollama endpoint {} failed (model '{}')",
                endpoint, model
            )
        })?;

    let status = response.status().as_u16();
    let raw_body = response
        .body_mut()
        .read_to_string()
        .context("Failed to read Ollama HTTP response body")?;

    Ok((status, raw_body))
}

/// Queries the local Ollama `/api/generate` endpoint and parses the structured JSON
/// frontmatter enrichment response.
///
/// Sends `"think": false` for thinking-capable models (e.g. `qwen3.6:27b`, `qwen3`) so they
/// do not spend the timeout budget on chain-of-thought reasoning before emitting the small
/// JSON object, and caps `options.num_ctx` / `options.num_predict` to keep KV-cache memory
/// bounded. If a non-thinking model rejects `"think": false` with HTTP 400, the request is
/// transparently retried without `"think"` and cached for the remainder of the process.
pub fn enrich_frontmatter(
    cfg: &OllamaConfig,
    title: &str,
    markdown: &str,
    max_tags: usize,
) -> Result<OllamaEnrichment> {
    let endpoint = cfg.generate_endpoint();
    let agent_config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(cfg.timeout_secs)))
        .http_status_as_error(false)
        .build();
    let agent: ureq::Agent = agent_config.into();

    enrich_frontmatter_with_sender(&endpoint, &cfg.model, title, markdown, max_tags, |body| {
        post_ollama_generate(&agent, &endpoint, &cfg.model, body)
    })
}

fn enrich_frontmatter_with_sender<F>(
    endpoint: &str,
    model: &str,
    title: &str,
    markdown: &str,
    max_tags: usize,
    mut send: F,
) -> Result<OllamaEnrichment>
where
    F: FnMut(&str) -> Result<(u16, String)>,
{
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

    let send_think_false = !model_rejects_think_param(endpoint, model);
    let payload = build_generate_payload(model, &prompt, &schema, send_think_false);
    let body_json =
        serde_json::to_string(&payload).context("Failed to serialize Ollama request JSON")?;

    let (mut status, mut raw_body) = send(&body_json)?;

    // Non-thinking models (e.g. qwen2.5:7b, llama3.2) return HTTP 400 when `think` is passed.
    // Cache that fact and immediately retry without `think`.
    if status == 400 && send_think_false && is_unsupported_think_error(&raw_body) {
        mark_model_without_think_param(endpoint, model);
        let fallback_payload = build_generate_payload(model, &prompt, &schema, false);
        let fallback_json = serde_json::to_string(&fallback_payload)
            .context("Failed to serialize fallback Ollama request JSON")?;
        (status, raw_body) = send(&fallback_json)?;
    }

    if !(200..=299).contains(&status) {
        let preview: String = raw_body.trim().chars().take(300).collect();
        bail!(
            "Ollama endpoint {} returned HTTP {} for model '{}': {}",
            endpoint,
            status,
            model,
            preview
        );
    }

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

    #[test]
    fn test_generate_payload_sets_think_false_and_context_limits() -> Result<()> {
        let schema = serde_json::json!({"type": "object"});

        let with_think_false =
            serde_json::to_value(build_generate_payload("qwen3.6:27b", "hello", &schema, true))?;
        assert_eq!(with_think_false["model"], "qwen3.6:27b");
        assert_eq!(with_think_false["stream"], false);
        assert_eq!(with_think_false["think"], false);
        assert_eq!(with_think_false["options"]["num_ctx"], DEFAULT_OLLAMA_NUM_CTX);
        assert_eq!(
            with_think_false["options"]["num_predict"],
            DEFAULT_OLLAMA_NUM_PREDICT
        );

        let without_think =
            serde_json::to_value(build_generate_payload("qwen2.5:7b", "hello", &schema, false))?;
        assert!(without_think.get("think").is_none());
        assert_eq!(without_think["options"]["num_ctx"], DEFAULT_OLLAMA_NUM_CTX);
        Ok(())
    }

    #[test]
    fn test_is_unsupported_think_error_detection() {
        assert!(is_unsupported_think_error(
            r#"{"error":"\"qwen2.5:7b\" does not support thinking"}"#
        ));
        assert!(is_unsupported_think_error(
            r#"{"error":"json: unknown field \"think\""}"#
        ));
        assert!(!is_unsupported_think_error(
            r#"{"error":"model \"missing\" not found"}"#
        ));
    }

    #[test]
    fn test_enrich_frontmatter_sends_think_false_and_retries_non_thinking_models() -> Result<()> {
        let endpoint = "http://mock-ollama.local:11434/api/generate";
        let model = "mock-non-think:7b";
        let mut captured_requests: Vec<serde_json::Value> = Vec::new();

        let mut mock_send = |body: &str| -> Result<(u16, String)> {
            let parsed: serde_json::Value = serde_json::from_str(body)?;
            let has_think = parsed.get("think").is_some();
            captured_requests.push(parsed);

            if has_think {
                Ok((
                    400,
                    r#"{"error":"\"mock-non-think:7b\" does not support thinking"}"#.to_string(),
                ))
            } else {
                Ok((
                    200,
                    r#"{"model":"mock-non-think:7b","response":"{\"description\":\"Compact architecture overview.\",\"tags\":[\"architecture\",\"rust\"]}"}"#.to_string(),
                ))
            }
        };

        // Call 1: sends `think: false` -> 400 -> automatically retries without `think` -> 200
        let first = enrich_frontmatter_with_sender(
            endpoint,
            model,
            "Arch",
            "# Intro\n\nSystem design basics.",
            5,
            &mut mock_send,
        )?;
        assert_eq!(
            first.description.as_deref(),
            Some("Compact architecture overview.")
        );
        assert_eq!(first.tags, vec!["architecture", "rust"]);

        // Call 2: hits cache and omits `think` directly on the first attempt -> 200
        let second = enrich_frontmatter_with_sender(
            endpoint,
            model,
            "Arch",
            "# Intro\n\nSystem design basics.",
            5,
            &mut mock_send,
        )?;
        assert_eq!(second.tags, vec!["architecture", "rust"]);

        assert_eq!(captured_requests.len(), 3);
        assert_eq!(captured_requests[0]["think"], false);
        assert_eq!(
            captured_requests[0]["options"]["num_ctx"],
            DEFAULT_OLLAMA_NUM_CTX
        );
        assert_eq!(
            captured_requests[0]["options"]["num_predict"],
            DEFAULT_OLLAMA_NUM_PREDICT
        );
        assert!(captured_requests[1].get("think").is_none());
        assert!(captured_requests[2].get("think").is_none());
        Ok(())
    }

    #[test]
    fn test_enrich_frontmatter_thinking_model_succeeds_on_first_request() -> Result<()> {
        let endpoint = "http://mock-ollama.local:11434/api/generate";
        let model = "qwen3.6:27b-mock";
        let mut calls = 0usize;

        let res = enrich_frontmatter_with_sender(
            endpoint,
            model,
            "Software-Systeme reviewen",
            "# Software-Systeme reviewen\n\nArchitekturbewertung mit LASR.",
            5,
            |body| {
                calls += 1;
                let parsed: serde_json::Value = serde_json::from_str(body)?;
                assert_eq!(parsed["think"], false);
                assert_eq!(parsed["options"]["num_ctx"], DEFAULT_OLLAMA_NUM_CTX);
                assert_eq!(parsed["options"]["num_predict"], DEFAULT_OLLAMA_NUM_PREDICT);
                Ok((
                    200,
                    r#"{"model":"qwen3.6:27b-mock","response":"{\"description\":\"Strukturierte Bewertung von Software-Architekturen mit der LASR-Methode.\",\"tags\":[\"software-architektur\",\"lasr\",\"reviews\"]}"}"#.to_string(),
                ))
            },
        )?;

        assert_eq!(calls, 1);
        assert_eq!(
            res.description.as_deref(),
            Some("Strukturierte Bewertung von Software-Architekturen mit der LASR-Methode.")
        );
        assert_eq!(res.tags, vec!["software-architektur", "lasr", "reviews"]);
        Ok(())
    }
}
