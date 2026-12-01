//! Persistent TOML configuration file support for `documents_to_md`.
//!
//! Discovery & precedence order (lowest to highest):
//! 1. Built-in defaults
//! 2. User config: `~/.config/documents_to_md/config.toml`
//!    (falls back to `dirs::config_dir()/documents_to_md/config.toml` if distinct)
//! 3. Local project config: `./.documents_to_md.toml`
//! 4. Environment variables (`DOCUMENTS_TO_MD_TEMPLATE`)
//! 5. Explicit CLI flags
//!
//! Passing `--config <PATH>` loads only that explicit file instead of auto-discovered
//! files and fails fast if it does not exist or is invalid. Passing `--no-config` skips
//! all configuration file loading.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::frontmatter::{SourceFormat, UpdateFrontmatterMode};
use crate::hardware::HardwareProfilePreset;
use crate::pdf_ocr::CliOcrMode;

/// Environment variable overrides (`DOCUMENTS_TO_MD_*`, plus `OLLAMA_HOST`).
/// Takes precedence over TOML configuration files and is overridden by explicit CLI flags.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct EnvOverrides {
    pub input: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub recursive: Option<bool>,
    pub stdout: Option<bool>,
    pub skip_existing: Option<bool>,
    pub dry_run: Option<bool>,
    pub ocr: Option<CliOcrMode>,
    pub ocr_dpi: Option<f32>,
    pub ocr_offline: Option<bool>,
    pub hw_profile: Option<HardwareProfilePreset>,
    pub hw_info: Option<bool>,
    pub config: Option<PathBuf>,
    pub no_config: Option<bool>,
    pub no_frontmatter: Option<bool>,
    pub preserve_frontmatter: Option<bool>,
    pub update_frontmatter: Option<UpdateFrontmatterMode>,
    pub source_dir: Option<PathBuf>,
    pub note_type: Option<String>,
    pub notebook: Option<String>,
    pub status: Option<String>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub max_tags: Option<usize>,
    pub source_format: Option<SourceFormat>,
    pub vault_root: Option<PathBuf>,
    pub frontmatter_template: Option<PathBuf>,
    pub ollama_model: Option<String>,
    pub ollama_url: Option<String>,
    pub ollama_timeout: Option<u64>,
    pub verbose: Option<bool>,
}

impl EnvOverrides {
    /// Reads all supported `DOCUMENTS_TO_MD_*` (and `OLLAMA_HOST`) environment variables
    /// from the current process environment.
    pub fn from_process_env() -> Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Parses environment variable overrides using a custom lookup closure (enabling
    /// deterministic, parallel-safe unit tests without mutating process-global env).
    pub fn from_lookup<F>(lookup: F) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let get = |key: &str| -> Option<String> {
            lookup(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        let get_bool = |key: &str| -> Result<Option<bool>> {
            match get(key) {
                Some(v) => Ok(Some(parse_env_bool(&v).with_context(|| {
                    format!("Invalid environment variable {key}=`{v}`")
                })?)),
                None => Ok(None),
            }
        };

        let get_path = |key: &str| -> Option<PathBuf> { get(key).map(|v| expand_home_path(&v)) };

        let ocr = match get("DOCUMENTS_TO_MD_OCR") {
            Some(v) => Some(parse_ocr_mode(&v).with_context(|| {
                format!("Invalid environment variable DOCUMENTS_TO_MD_OCR=`{v}`")
            })?),
            None => None,
        };

        let ocr_dpi = match get("DOCUMENTS_TO_MD_OCR_DPI") {
            Some(v) => {
                let dpi = parse_toml_f32(&v).with_context(|| {
                    format!("Invalid environment variable DOCUMENTS_TO_MD_OCR_DPI=`{v}`")
                })?;
                if dpi <= 0.0 || !dpi.is_finite() {
                    bail!("Invalid environment variable DOCUMENTS_TO_MD_OCR_DPI=`{v}`: must be a positive number");
                }
                Some(dpi)
            }
            None => None,
        };

        let hw_profile = match get("DOCUMENTS_TO_MD_HW_PROFILE") {
            Some(v) => Some(parse_hw_profile(&v).with_context(|| {
                format!("Invalid environment variable DOCUMENTS_TO_MD_HW_PROFILE=`{v}`")
            })?),
            None => None,
        };

        let update_frontmatter = match get("DOCUMENTS_TO_MD_UPDATE_FRONTMATTER") {
            Some(v) => Some(parse_update_frontmatter_mode(&v).with_context(|| {
                format!("Invalid environment variable DOCUMENTS_TO_MD_UPDATE_FRONTMATTER=`{v}`")
            })?),
            None => None,
        };

        let tags = get("DOCUMENTS_TO_MD_TAGS")
            .or_else(|| get("DOCUMENTS_TO_MD_TAG"))
            .map(|v| {
                v.split([',', ';'])
                    .map(|item| item.trim().to_string())
                    .filter(|item| !item.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());

        let max_tags = match get("DOCUMENTS_TO_MD_MAX_TAGS") {
            Some(v) => Some(parse_toml_usize(&v).with_context(|| {
                format!("Invalid environment variable DOCUMENTS_TO_MD_MAX_TAGS=`{v}`")
            })?),
            None => None,
        };

        let source_format = match get("DOCUMENTS_TO_MD_SOURCE_FORMAT") {
            Some(v) => Some(parse_source_format(&v).with_context(|| {
                format!("Invalid environment variable DOCUMENTS_TO_MD_SOURCE_FORMAT=`{v}`")
            })?),
            None => None,
        };

        let frontmatter_template =
            get_path("DOCUMENTS_TO_MD_FRONTMATTER_TEMPLATE").or_else(|| get_path("DOCUMENTS_TO_MD_TEMPLATE"));

        let ollama_url = get("DOCUMENTS_TO_MD_OLLAMA_URL").or_else(|| get("OLLAMA_HOST"));

        let ollama_timeout = match get("DOCUMENTS_TO_MD_OLLAMA_TIMEOUT") {
            Some(v) => {
                let secs = parse_toml_usize(&v).with_context(|| {
                    format!("Invalid environment variable DOCUMENTS_TO_MD_OLLAMA_TIMEOUT=`{v}`")
                })? as u64;
                if secs == 0 {
                    bail!("Invalid environment variable DOCUMENTS_TO_MD_OLLAMA_TIMEOUT=`{v}`: must be >= 1");
                }
                Some(secs)
            }
            None => None,
        };

        let env = Self {
            input: get_path("DOCUMENTS_TO_MD_INPUT"),
            output: get_path("DOCUMENTS_TO_MD_OUTPUT"),
            recursive: get_bool("DOCUMENTS_TO_MD_RECURSIVE")?,
            stdout: get_bool("DOCUMENTS_TO_MD_STDOUT")?,
            skip_existing: get_bool("DOCUMENTS_TO_MD_SKIP_EXISTING")?,
            dry_run: get_bool("DOCUMENTS_TO_MD_DRY_RUN")?,
            ocr,
            ocr_dpi,
            ocr_offline: get_bool("DOCUMENTS_TO_MD_OCR_OFFLINE")?,
            hw_profile,
            hw_info: get_bool("DOCUMENTS_TO_MD_HW_INFO")?,
            config: get_path("DOCUMENTS_TO_MD_CONFIG"),
            no_config: get_bool("DOCUMENTS_TO_MD_NO_CONFIG")?,
            no_frontmatter: get_bool("DOCUMENTS_TO_MD_NO_FRONTMATTER")?,
            preserve_frontmatter: get_bool("DOCUMENTS_TO_MD_PRESERVE_FRONTMATTER")?,
            update_frontmatter,
            source_dir: get_path("DOCUMENTS_TO_MD_SOURCE_DIR"),
            note_type: get("DOCUMENTS_TO_MD_TYPE"),
            notebook: get("DOCUMENTS_TO_MD_NOTEBOOK"),
            status: get("DOCUMENTS_TO_MD_STATUS"),
            description: get("DOCUMENTS_TO_MD_DESCRIPTION"),
            tags,
            max_tags,
            source_format,
            vault_root: get_path("DOCUMENTS_TO_MD_VAULT_ROOT"),
            frontmatter_template,
            ollama_model: get("DOCUMENTS_TO_MD_OLLAMA_MODEL"),
            ollama_url,
            ollama_timeout,
            verbose: get_bool("DOCUMENTS_TO_MD_VERBOSE")?,
        };

        // Fail fast on directly contradictory environment variable pairs
        if env.config.is_some() && env.no_config == Some(true) {
            bail!("Conflicting environment variables: DOCUMENTS_TO_MD_CONFIG and DOCUMENTS_TO_MD_NO_CONFIG=true cannot both be set");
        }
        if env.output.is_some() && env.stdout == Some(true) {
            bail!("Conflicting environment variables: DOCUMENTS_TO_MD_OUTPUT and DOCUMENTS_TO_MD_STDOUT=true cannot both be set");
        }
        if env.skip_existing == Some(true) && env.preserve_frontmatter == Some(true) {
            bail!("Conflicting environment variables: DOCUMENTS_TO_MD_SKIP_EXISTING=true and DOCUMENTS_TO_MD_PRESERVE_FRONTMATTER=true cannot both be set");
        }
        if env.update_frontmatter.is_some() {
            for (flag, name) in [
                (env.no_frontmatter, "DOCUMENTS_TO_MD_NO_FRONTMATTER"),
                (env.preserve_frontmatter, "DOCUMENTS_TO_MD_PRESERVE_FRONTMATTER"),
                (env.skip_existing, "DOCUMENTS_TO_MD_SKIP_EXISTING"),
                (env.stdout, "DOCUMENTS_TO_MD_STDOUT"),
            ] {
                if flag == Some(true) {
                    bail!(
                        "Conflicting environment variables: DOCUMENTS_TO_MD_UPDATE_FRONTMATTER cannot be combined with {name}=true"
                    );
                }
            }
        }

        Ok(env)
    }
}

fn expand_home_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(stripped) = trimmed.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(stripped);
    }
    PathBuf::from(trimmed)
}

fn parse_env_bool(raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => bail!("expected boolean (true/false, 1/0, yes/no, on/off), found `{other}`"),
    }
}

fn parse_update_frontmatter_mode(raw: &str) -> Result<UpdateFrontmatterMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "missing" => Ok(UpdateFrontmatterMode::Missing),
        "fill-empty" | "fill_empty" => Ok(UpdateFrontmatterMode::FillEmpty),
        other => bail!("invalid update_frontmatter mode `{other}` (expected: missing, fill-empty)"),
    }
}

/// Parsed configuration settings from one or more merged TOML config files.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct AppConfig {
    // General conversion options
    pub recursive: Option<bool>,
    pub skip_existing: Option<bool>,
    pub verbose: Option<bool>,

    // Frontmatter options
    pub frontmatter_enabled: Option<bool>,
    pub preserve_frontmatter: Option<bool>,
    pub note_type: Option<String>,
    pub notebook: Option<String>,
    pub status: Option<String>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub max_tags: Option<usize>,
    pub source_format: Option<SourceFormat>,
    pub vault_root: Option<PathBuf>,
    pub source_dir: Option<PathBuf>,
    pub frontmatter_template: Option<PathBuf>,

    // OCR options
    pub ocr: Option<CliOcrMode>,
    pub ocr_dpi: Option<f32>,
    pub ocr_offline: Option<bool>,

    // Hardware profile
    pub hw_profile: Option<HardwareProfilePreset>,

    // Optional local Ollama enrichment
    pub ollama_model: Option<String>,
    pub ollama_url: Option<String>,
    pub ollama_timeout: Option<u64>,

    /// Source file paths that were loaded (for verbose diagnostics).
    pub loaded_paths: Vec<PathBuf>,
}

impl AppConfig {
    /// Merges `overlay` on top of `self`: any `Some(...)` field in `overlay` overrides `self`.
    pub fn merge(&mut self, overlay: AppConfig) {
        if overlay.recursive.is_some() {
            self.recursive = overlay.recursive;
        }
        if overlay.skip_existing.is_some() {
            self.skip_existing = overlay.skip_existing;
        }
        if overlay.verbose.is_some() {
            self.verbose = overlay.verbose;
        }
        if overlay.frontmatter_enabled.is_some() {
            self.frontmatter_enabled = overlay.frontmatter_enabled;
        }
        if overlay.preserve_frontmatter.is_some() {
            self.preserve_frontmatter = overlay.preserve_frontmatter;
        }
        if overlay.note_type.is_some() {
            self.note_type = overlay.note_type;
        }
        if overlay.notebook.is_some() {
            self.notebook = overlay.notebook;
        }
        if overlay.status.is_some() {
            self.status = overlay.status;
        }
        if overlay.description.is_some() {
            self.description = overlay.description;
        }
        if overlay.tags.is_some() {
            self.tags = overlay.tags;
        }
        if overlay.max_tags.is_some() {
            self.max_tags = overlay.max_tags;
        }
        if overlay.source_format.is_some() {
            self.source_format = overlay.source_format;
        }
        if overlay.vault_root.is_some() {
            self.vault_root = overlay.vault_root;
        }
        if overlay.source_dir.is_some() {
            self.source_dir = overlay.source_dir;
        }
        if overlay.frontmatter_template.is_some() {
            self.frontmatter_template = overlay.frontmatter_template;
        }
        if overlay.ocr.is_some() {
            self.ocr = overlay.ocr;
        }
        if overlay.ocr_dpi.is_some() {
            self.ocr_dpi = overlay.ocr_dpi;
        }
        if overlay.ocr_offline.is_some() {
            self.ocr_offline = overlay.ocr_offline;
        }
        if overlay.hw_profile.is_some() {
            self.hw_profile = overlay.hw_profile;
        }
        if overlay.ollama_model.is_some() {
            self.ollama_model = overlay.ollama_model;
        }
        if overlay.ollama_url.is_some() {
            self.ollama_url = overlay.ollama_url;
        }
        if overlay.ollama_timeout.is_some() {
            self.ollama_timeout = overlay.ollama_timeout;
        }
        self.loaded_paths.extend(overlay.loaded_paths);
    }

    /// Loads configuration according to CLI `--config` / `--no-config` flags and
    /// auto-discovery rules.
    pub fn load(explicit_path: Option<&Path>, no_config: bool) -> Result<Self> {
        if no_config {
            return Ok(Self::default());
        }

        if let Some(path) = explicit_path {
            return Self::from_file(path);
        }

        let mut merged = Self::default();

        // 1. User-level config (~/.config/documents_to_md/config.toml, or platform config_dir)
        if let Some(user_path) = discover_user_config_path() {
            merged.merge(Self::from_file(&user_path)?);
        }

        // 2. Local project config (./.documents_to_md.toml)
        let local_path = PathBuf::from(".documents_to_md.toml");
        if local_path.is_file() {
            merged.merge(Self::from_file(&local_path)?);
        }

        Ok(merged)
    }

    /// Reads and parses a single TOML configuration file from disk, resolving relative
    /// paths (`vault_root`, `frontmatter_template`) against the config file's directory.
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path).with_context(|| {
            format!("Could not read configuration file {}", path.display())
        })?;
        let base_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut cfg = Self::parse_toml(&content, base_dir, &path.display().to_string())?;
        cfg.loaded_paths.push(path.to_path_buf());
        Ok(cfg)
    }

    /// Parses TOML config content with strict validation of sections, keys, and value types.
    pub fn parse_toml(content: &str, base_dir: &Path, source_label: &str) -> Result<Self> {
        let mut cfg = Self::default();
        let mut current_section = String::new();

        let lines: Vec<&str> = content.lines().collect();
        let mut idx = 0usize;

        while idx < lines.len() {
            let line_no = idx + 1;
            let cleaned = strip_toml_comment(lines[idx]).trim();
            if cleaned.is_empty() {
                idx += 1;
                continue;
            }

            // Section header: [section]
            if cleaned.starts_with('[') {
                if !cleaned.ends_with(']') || cleaned.starts_with("[[") {
                    bail!("{source_label}:{line_no}: invalid section header `{cleaned}`");
                }
                let section = cleaned[1..cleaned.len() - 1].trim().to_ascii_lowercase();
                if !matches!(
                    section.as_str(),
                    "frontmatter" | "ocr" | "hardware" | "ollama"
                ) {
                    bail!(
                        "{source_label}:{line_no}: unknown configuration section `[{section}]` (allowed: [frontmatter], [ocr], [hardware], [ollama])"
                    );
                }
                current_section = section;
                idx += 1;
                continue;
            }

            // Key = value pair
            let Some((raw_key, raw_val_start)) = cleaned.split_once('=') else {
                bail!("{source_label}:{line_no}: expected `key = value`, found `{cleaned}`");
            };

            let key = raw_key.trim();
            if key.is_empty()
                || !key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            {
                bail!("{source_label}:{line_no}: invalid key `{key}`");
            }

            // Support multi-line arrays (`tags = [\n  "a",\n  "b"\n]`)
            let mut raw_val = raw_val_start.trim().to_string();
            if raw_val.starts_with('[') && !is_bracket_balanced(&raw_val) {
                while idx + 1 < lines.len() && !is_bracket_balanced(&raw_val) {
                    idx += 1;
                    let next_clean = strip_toml_comment(lines[idx]).trim();
                    if !next_clean.is_empty() {
                        raw_val.push(' ');
                        raw_val.push_str(next_clean);
                    }
                }
                if !is_bracket_balanced(&raw_val) {
                    bail!("{source_label}:{line_no}: unterminated array for key `{key}`");
                }
            }

            let qualified_key = normalize_qualified_key(&current_section, key);
            apply_config_entry(
                &mut cfg,
                &qualified_key,
                &raw_val,
                base_dir,
                source_label,
                line_no,
            )?;

            idx += 1;
        }

        // Reject contradictory boolean pair inside the same config file
        if cfg.skip_existing == Some(true) && cfg.preserve_frontmatter == Some(true) {
            bail!(
                "{source_label}: `skip_existing = true` and `preserve_frontmatter = true` cannot both be enabled"
            );
        }

        Ok(cfg)
    }
}

/// Discovers the user-level configuration file path.
/// Checks `~/.config/documents_to_md/config.toml` first (cross-platform XDG convention),
/// then falls back to `dirs::config_dir()/documents_to_md/config.toml` (e.g.
/// `~/Library/Application Support/documents_to_md/config.toml` on macOS).
pub fn discover_user_config_path() -> Option<PathBuf> {
    if let Some(home) = dirs::home_dir() {
        let xdg_path = home
            .join(".config")
            .join("documents_to_md")
            .join("config.toml");
        if xdg_path.is_file() {
            return Some(xdg_path);
        }
    }

    if let Some(cfg_dir) = dirs::config_dir() {
        let platform_path = cfg_dir.join("documents_to_md").join("config.toml");
        if platform_path.is_file() {
            return Some(platform_path);
        }
    }

    None
}

fn normalize_qualified_key(section: &str, key: &str) -> String {
    let norm_key = key.to_ascii_lowercase().replace('-', "_");
    if section.is_empty() {
        norm_key
    } else {
        format!("{section}.{norm_key}")
    }
}

fn apply_config_entry(
    cfg: &mut AppConfig,
    qualified_key: &str,
    raw_val: &str,
    base_dir: &Path,
    source_label: &str,
    line_no: usize,
) -> Result<()> {
    let ctx = || format!("{source_label}:{line_no} (key `{qualified_key}`)");

    match qualified_key {
        // General options
        "recursive" => cfg.recursive = Some(parse_toml_bool(raw_val).with_context(ctx)?),
        "skip_existing" => cfg.skip_existing = Some(parse_toml_bool(raw_val).with_context(ctx)?),
        "verbose" => cfg.verbose = Some(parse_toml_bool(raw_val).with_context(ctx)?),

        // Frontmatter options (both top-level and under [frontmatter])
        "no_frontmatter" | "frontmatter.no_frontmatter" => {
            let disabled = parse_toml_bool(raw_val).with_context(ctx)?;
            cfg.frontmatter_enabled = Some(!disabled);
        }
        "frontmatter" | "frontmatter.enabled" => {
            cfg.frontmatter_enabled = Some(parse_toml_bool(raw_val).with_context(ctx)?);
        }
        "preserve_frontmatter" | "frontmatter.preserve_frontmatter" | "frontmatter.preserve" => {
            cfg.preserve_frontmatter = Some(parse_toml_bool(raw_val).with_context(ctx)?);
        }
        "type" | "note_type" | "frontmatter.type" | "frontmatter.note_type" => {
            cfg.note_type = Some(parse_toml_string(raw_val).with_context(ctx)?);
        }
        "notebook" | "frontmatter.notebook" => {
            cfg.notebook = Some(parse_toml_string(raw_val).with_context(ctx)?);
        }
        "status" | "frontmatter.status" => {
            cfg.status = Some(parse_toml_string(raw_val).with_context(ctx)?);
        }
        "description" | "frontmatter.description" => {
            cfg.description = Some(parse_toml_string(raw_val).with_context(ctx)?);
        }
        "tags" | "frontmatter.tags" => {
            cfg.tags = Some(parse_toml_string_array(raw_val).with_context(ctx)?);
        }
        "max_tags" | "frontmatter.max_tags" => {
            cfg.max_tags = Some(parse_toml_usize(raw_val).with_context(ctx)?);
        }
        "source_format" | "frontmatter.source_format" => {
            let s = parse_toml_string(raw_val).with_context(ctx)?;
            cfg.source_format = Some(parse_source_format(&s).with_context(ctx)?);
        }
        "vault_root" | "frontmatter.vault_root" => {
            let s = parse_toml_string(raw_val).with_context(ctx)?;
            if !s.trim().is_empty() {
                cfg.vault_root = Some(resolve_config_path(&s, base_dir));
            }
        }
        "source_dir" | "frontmatter.source_dir" => {
            let s = parse_toml_string(raw_val).with_context(ctx)?;
            if !s.trim().is_empty() {
                cfg.source_dir = Some(resolve_config_path(&s, base_dir));
            }
        }
        "frontmatter_template" | "frontmatter.template" | "frontmatter.frontmatter_template" => {
            let s = parse_toml_string(raw_val).with_context(ctx)?;
            if !s.trim().is_empty() {
                cfg.frontmatter_template = Some(resolve_config_path(&s, base_dir));
            }
        }

        // OCR options (both top-level and under [ocr])
        "ocr" | "ocr.mode" => {
            let s = parse_toml_string(raw_val).with_context(ctx)?;
            cfg.ocr = Some(parse_ocr_mode(&s).with_context(ctx)?);
        }
        "ocr_dpi" | "ocr.dpi" => {
            let dpi = parse_toml_f32(raw_val).with_context(ctx)?;
            if dpi <= 0.0 || !dpi.is_finite() {
                bail!("{source_label}:{line_no}: `ocr_dpi` must be a positive number");
            }
            cfg.ocr_dpi = Some(dpi);
        }
        "ocr_offline" | "ocr.offline" => {
            cfg.ocr_offline = Some(parse_toml_bool(raw_val).with_context(ctx)?);
        }

        // Hardware options (both top-level and under [hardware])
        "hw_profile" | "hardware.profile" | "hardware.hw_profile" => {
            let s = parse_toml_string(raw_val).with_context(ctx)?;
            cfg.hw_profile = Some(parse_hw_profile(&s).with_context(ctx)?);
        }

        // Optional local Ollama enrichment (both top-level and under [ollama])
        "ollama_model" | "ollama.model" => {
            let s = parse_toml_string(raw_val).with_context(ctx)?;
            if !s.trim().is_empty() {
                cfg.ollama_model = Some(s.trim().to_string());
            }
        }
        "ollama_url" | "ollama.url" => {
            let s = parse_toml_string(raw_val).with_context(ctx)?;
            if !s.trim().is_empty() {
                cfg.ollama_url = Some(s.trim().to_string());
            }
        }
        "ollama_timeout" | "ollama.timeout" | "ollama.timeout_secs" => {
            let secs = parse_toml_usize(raw_val).with_context(ctx)? as u64;
            if secs == 0 {
                bail!("{source_label}:{line_no}: `ollama_timeout` must be >= 1 second");
            }
            cfg.ollama_timeout = Some(secs);
        }

        other => {
            bail!("{source_label}:{line_no}: unknown configuration key `{other}`");
        }
    }

    Ok(())
}

/// Resolves a path from a config file: expands leading `~/` to the user's home directory,
/// keeps absolute paths as-is, and resolves relative paths against the config file's directory.
fn resolve_config_path(raw: &str, base_dir: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(stripped) = trimmed.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(stripped);
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        path
    } else {
        base_dir.join(path)
    }
}

fn parse_source_format(s: &str) -> Result<SourceFormat> {
    match s.trim().to_ascii_lowercase().as_str() {
        "relative" => Ok(SourceFormat::Relative),
        "wikilink" => Ok(SourceFormat::Wikilink),
        "file-uri" | "file_uri" => Ok(SourceFormat::FileUri),
        "absolute" => Ok(SourceFormat::Absolute),
        other => bail!(
            "invalid source_format `{other}` (expected: relative, wikilink, file-uri, absolute)"
        ),
    }
}

fn parse_ocr_mode(s: &str) -> Result<CliOcrMode> {
    match s.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(CliOcrMode::Auto),
        "force" => Ok(CliOcrMode::Force),
        "off" => Ok(CliOcrMode::Off),
        other => bail!("invalid ocr mode `{other}` (expected: auto, force, off)"),
    }
}

fn parse_hw_profile(s: &str) -> Result<HardwareProfilePreset> {
    match s.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(HardwareProfilePreset::Auto),
        "intel-6c-64g-8vram" => Ok(HardwareProfilePreset::Intel6c64g8vram),
        "mac-m1-32g" => Ok(HardwareProfilePreset::MacM1_32g),
        "mac-m5-max-64g" => Ok(HardwareProfilePreset::MacM5Max64g),
        "cpu-simd" => Ok(HardwareProfilePreset::CpuSimdOnly),
        other => bail!(
            "invalid hw_profile `{other}` (expected: auto, intel-6c-64g-8vram, mac-m1-32g, mac-m5-max-64g, cpu-simd)"
        ),
    }
}

// ============================================================================
// Lightweight Pure-Rust TOML Value Parsers
// ============================================================================

/// Strips a `# ...` comment outside of single- or double-quoted strings.
fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;

    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn is_bracket_balanced(s: &str) -> bool {
    let mut depth = 0i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;

    for ch in s.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '[' if !in_double && !in_single => depth += 1,
            ']' if !in_double && !in_single => depth -= 1,
            _ => {}
        }
    }
    depth == 0 && !in_double && !in_single
}

fn parse_toml_bool(raw: &str) -> Result<bool> {
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => bail!("expected boolean (`true` or `false`), found `{other}`"),
    }
}

fn parse_toml_usize(raw: &str) -> Result<usize> {
    let cleaned = raw.trim().replace('_', "");
    cleaned
        .parse::<usize>()
        .map_err(|_| anyhow!("expected unsigned integer, found `{raw}`"))
}

fn parse_toml_f32(raw: &str) -> Result<f32> {
    let cleaned = raw.trim().replace('_', "");
    cleaned
        .parse::<f32>()
        .map_err(|_| anyhow!("expected number, found `{raw}`"))
}

fn parse_toml_string(raw: &str) -> Result<String> {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        // TOML literal string (no escapes)
        let inner = &s[1..s.len() - 1];
        if inner.contains('\'') {
            bail!("unexpected single quote inside literal string `{raw}`");
        }
        return Ok(inner.to_string());
    }

    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => bail!("unsupported escape sequence `\\{other}` in string"),
                    None => bail!("unterminated escape sequence in string `{raw}`"),
                }
            } else if ch == '"' {
                bail!("unescaped quote inside string `{raw}`");
            } else {
                out.push(ch);
            }
        }
        return Ok(out);
    }

    bail!("expected quoted string, found `{raw}`")
}

fn parse_toml_string_array(raw: &str) -> Result<Vec<String>> {
    let s = raw.trim();
    if !(s.starts_with('[') && s.ends_with(']')) {
        bail!("expected array `[...]`, found `{raw}`");
    }
    let inner = s[1..s.len() - 1].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }

    let mut items = Vec::new();
    let mut start = 0usize;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;

    for (idx, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            ',' if !in_double && !in_single => {
                let piece = inner[start..idx].trim();
                if !piece.is_empty() {
                    items.push(parse_toml_string(piece)?);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }

    let tail = inner[start..].trim();
    if !tail.is_empty() {
        items.push(parse_toml_string(tail)?);
    }

    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_full_sectioned_and_flat_toml() -> Result<()> {
        let toml = r#"
# Global settings
recursive = true
verbose = true

[frontmatter]
enabled = true
preserve_frontmatter = true
type = "Note"
notebook = "inbox"
status = "active"
tags = [
  "obsidian",
  "knowledge-base", # inline comment
]
max_tags = 7
source_format = "wikilink"
vault_root = "../vault"
template = 'templates/entity.md'

[ocr]
mode = "force"
dpi = 180
offline = true

[hardware]
profile = "mac-m1-32g"

[ollama]
model = "qwen2.5:7b"
url = "http://127.0.0.1:11434"
timeout = 45
"#;

        let base = Path::new("/tmp/project");
        let cfg = AppConfig::parse_toml(toml, base, "test.toml")?;
        assert_eq!(cfg.recursive, Some(true));
        assert_eq!(cfg.verbose, Some(true));
        assert_eq!(cfg.frontmatter_enabled, Some(true));
        assert_eq!(cfg.preserve_frontmatter, Some(true));
        assert_eq!(cfg.note_type.as_deref(), Some("Note"));
        assert_eq!(cfg.notebook.as_deref(), Some("inbox"));
        assert_eq!(cfg.status.as_deref(), Some("active"));
        assert_eq!(
            cfg.tags.as_deref(),
            Some(&["obsidian".to_string(), "knowledge-base".to_string()][..])
        );
        assert_eq!(cfg.max_tags, Some(7));
        assert_eq!(cfg.source_format, Some(SourceFormat::Wikilink));
        assert_eq!(cfg.vault_root, Some(PathBuf::from("/tmp/project/../vault")));
        assert_eq!(
            cfg.frontmatter_template,
            Some(PathBuf::from("/tmp/project/templates/entity.md"))
        );
        assert_eq!(cfg.ocr, Some(CliOcrMode::Force));
        assert_eq!(cfg.ocr_dpi, Some(180.0));
        assert_eq!(cfg.ocr_offline, Some(true));
        assert_eq!(cfg.hw_profile, Some(HardwareProfilePreset::MacM1_32g));
        assert_eq!(cfg.ollama_model.as_deref(), Some("qwen2.5:7b"));
        assert_eq!(cfg.ollama_url.as_deref(), Some("http://127.0.0.1:11434"));
        assert_eq!(cfg.ollama_timeout, Some(45));
        Ok(())
    }

    #[test]
    fn test_config_merge_precedence() -> Result<()> {
        let user_cfg = AppConfig::parse_toml(
            r#"
source_format = "file-uri"
max_tags = 3
ocr = "off"
type = "Reference"
"#,
            Path::new("/home/user/.config/documents_to_md"),
            "user.toml",
        )?;

        let local_cfg = AppConfig::parse_toml(
            r#"
source_format = "wikilink"
type = "ADR"
"#,
            Path::new("/work/repo"),
            "local.toml",
        )?;

        let mut merged = user_cfg;
        merged.merge(local_cfg);

        // Local overrides user, while untouched user fields remain
        assert_eq!(merged.source_format, Some(SourceFormat::Wikilink));
        assert_eq!(merged.note_type.as_deref(), Some("ADR"));
        assert_eq!(merged.max_tags, Some(3));
        assert_eq!(merged.ocr, Some(CliOcrMode::Off));
        Ok(())
    }

    #[test]
    fn test_invalid_toml_unknown_keys_and_conflicts_fail_fast() {
        let base = Path::new(".");

        // Unknown key
        let err = AppConfig::parse_toml("nonexistent_key = true\n", base, "bad.toml").unwrap_err();
        assert!(err.to_string().contains("unknown configuration key"));

        // Unknown section
        let err = AppConfig::parse_toml("[unknown]\nfoo = 1\n", base, "bad.toml").unwrap_err();
        assert!(err.to_string().contains("unknown configuration section"));

        // Invalid enum value
        let err = AppConfig::parse_toml("source_format = \"ftp\"\n", base, "bad.toml").unwrap_err();
        assert!(format!("{err:#}").contains("invalid source_format"));

        // Conflicting booleans in same config
        let err = AppConfig::parse_toml(
            "skip_existing = true\npreserve_frontmatter = true\n",
            base,
            "bad.toml",
        )
        .unwrap_err();
        assert!(err.to_string().contains("cannot both be enabled"));

        // Missing explicit config path fails fast
        assert!(AppConfig::load(Some(Path::new("/nonexistent/documents_to_md.toml")), false).is_err());

        // --no-config returns empty defaults cleanly
        let empty = AppConfig::load(None, true).unwrap();
        assert_eq!(empty, AppConfig::default());
    }

    #[test]
    fn test_hash_inside_quoted_string_is_not_treated_as_comment() -> Result<()> {
        let cfg = AppConfig::parse_toml(
            "description = \"Overview #1: Architecture\" # trailing comment\n",
            Path::new("."),
            "test.toml",
        )?;
        assert_eq!(cfg.description.as_deref(), Some("Overview #1: Architecture"));
        Ok(())
    }

    #[test]
    fn test_env_overrides_all_parameters_and_aliases() -> Result<()> {
        let mut vars = std::collections::HashMap::new();
        vars.insert("DOCUMENTS_TO_MD_INPUT", "docs");
        vars.insert("DOCUMENTS_TO_MD_OUTPUT", "out/md");
        vars.insert("DOCUMENTS_TO_MD_RECURSIVE", "yes");
        vars.insert("DOCUMENTS_TO_MD_SKIP_EXISTING", "1");
        vars.insert("DOCUMENTS_TO_MD_DRY_RUN", "on");
        vars.insert("DOCUMENTS_TO_MD_OCR", "force");
        vars.insert("DOCUMENTS_TO_MD_OCR_DPI", "180");
        vars.insert("DOCUMENTS_TO_MD_OCR_OFFLINE", "true");
        vars.insert("DOCUMENTS_TO_MD_HW_PROFILE", "mac-m1-32g");
        vars.insert("DOCUMENTS_TO_MD_HW_INFO", "false");
        vars.insert("DOCUMENTS_TO_MD_CONFIG", "/tmp/dtm.toml");
        vars.insert("DOCUMENTS_TO_MD_NO_FRONTMATTER", "0");
        vars.insert("DOCUMENTS_TO_MD_SOURCE_DIR", "originals");
        vars.insert("DOCUMENTS_TO_MD_TYPE", "Note");
        vars.insert("DOCUMENTS_TO_MD_NOTEBOOK", "inbox");
        vars.insert("DOCUMENTS_TO_MD_STATUS", "active");
        vars.insert("DOCUMENTS_TO_MD_DESCRIPTION", "Env summary.");
        vars.insert("DOCUMENTS_TO_MD_TAGS", "rust, local-ai; obsidian");
        vars.insert("DOCUMENTS_TO_MD_MAX_TAGS", "7");
        vars.insert("DOCUMENTS_TO_MD_SOURCE_FORMAT", "wikilink");
        vars.insert("DOCUMENTS_TO_MD_VAULT_ROOT", "/tmp/vault");
        vars.insert("DOCUMENTS_TO_MD_TEMPLATE", "templates/entity.md");
        vars.insert("DOCUMENTS_TO_MD_OLLAMA_MODEL", "qwen2.5:7b");
        vars.insert("OLLAMA_HOST", "127.0.0.1:11434");
        vars.insert("DOCUMENTS_TO_MD_OLLAMA_TIMEOUT", "45");
        vars.insert("DOCUMENTS_TO_MD_VERBOSE", "true");

        let env = EnvOverrides::from_lookup(|k| vars.get(k).map(|s| s.to_string()))?;
        assert_eq!(env.input, Some(PathBuf::from("docs")));
        assert_eq!(env.output, Some(PathBuf::from("out/md")));
        assert_eq!(env.recursive, Some(true));
        assert_eq!(env.skip_existing, Some(true));
        assert_eq!(env.dry_run, Some(true));
        assert_eq!(env.ocr, Some(CliOcrMode::Force));
        assert_eq!(env.ocr_dpi, Some(180.0));
        assert_eq!(env.ocr_offline, Some(true));
        assert_eq!(env.hw_profile, Some(HardwareProfilePreset::MacM1_32g));
        assert_eq!(env.hw_info, Some(false));
        assert_eq!(env.config, Some(PathBuf::from("/tmp/dtm.toml")));
        assert_eq!(env.no_frontmatter, Some(false));
        assert_eq!(env.source_dir, Some(PathBuf::from("originals")));
        assert_eq!(env.note_type.as_deref(), Some("Note"));
        assert_eq!(env.notebook.as_deref(), Some("inbox"));
        assert_eq!(env.status.as_deref(), Some("active"));
        assert_eq!(env.description.as_deref(), Some("Env summary."));
        assert_eq!(
            env.tags.as_deref(),
            Some(
                &[
                    "rust".to_string(),
                    "local-ai".to_string(),
                    "obsidian".to_string()
                ][..]
            )
        );
        assert_eq!(env.max_tags, Some(7));
        assert_eq!(env.source_format, Some(SourceFormat::Wikilink));
        assert_eq!(env.vault_root, Some(PathBuf::from("/tmp/vault")));
        assert_eq!(
            env.frontmatter_template,
            Some(PathBuf::from("templates/entity.md"))
        );
        assert_eq!(env.ollama_model.as_deref(), Some("qwen2.5:7b"));
        assert_eq!(env.ollama_url.as_deref(), Some("127.0.0.1:11434"));
        assert_eq!(env.ollama_timeout, Some(45));
        assert_eq!(env.verbose, Some(true));

        // Primary env vars take priority over legacy aliases
        vars.insert("DOCUMENTS_TO_MD_FRONTMATTER_TEMPLATE", "custom.md");
        vars.insert("DOCUMENTS_TO_MD_OLLAMA_URL", "http://localhost:9999");
        let env2 = EnvOverrides::from_lookup(|k| vars.get(k).map(|s| s.to_string()))?;
        assert_eq!(env2.frontmatter_template, Some(PathBuf::from("custom.md")));
        assert_eq!(env2.ollama_url.as_deref(), Some("http://localhost:9999"));
        Ok(())
    }

    #[test]
    fn test_env_overrides_invalid_values_and_conflicts_fail_fast() {
        let lookup_one = |k: &'static str, v: &'static str| {
            EnvOverrides::from_lookup(move |key| {
                if key == k { Some(v.to_string()) } else { None }
            })
        };

        assert!(lookup_one("DOCUMENTS_TO_MD_RECURSIVE", "maybe").is_err());
        assert!(lookup_one("DOCUMENTS_TO_MD_OCR", "magic").is_err());
        assert!(lookup_one("DOCUMENTS_TO_MD_OCR_DPI", "-10").is_err());
        assert!(lookup_one("DOCUMENTS_TO_MD_MAX_TAGS", "abc").is_err());
        assert!(lookup_one("DOCUMENTS_TO_MD_OLLAMA_TIMEOUT", "0").is_err());
        assert!(lookup_one("DOCUMENTS_TO_MD_UPDATE_FRONTMATTER", "overwrite").is_err());

        // Empty string is treated as unset
        assert_eq!(
            lookup_one("DOCUMENTS_TO_MD_OCR", "").unwrap(),
            EnvOverrides::default()
        );

        // Contradictory env pair fails fast
        let err = EnvOverrides::from_lookup(|key| match key {
            "DOCUMENTS_TO_MD_SKIP_EXISTING" => Some("true".to_string()),
            "DOCUMENTS_TO_MD_PRESERVE_FRONTMATTER" => Some("1".to_string()),
            _ => None,
        })
        .unwrap_err();
        assert!(err.to_string().contains("Conflicting environment variables"));
    }
}
