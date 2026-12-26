use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ichor_manifest::{discover_manifest, toml_parser::{parse_toml, TomlValue}, MANIFEST_FILENAME};
use ichor_query::fingerprint_str;
use ichor_span::Severity;
use serde::{Deserialize, Serialize};

/// Canonical manifest-root lint configuration filename.
pub const LINT_CONFIG_FILENAME: &str = "ichor-lint.json";

/// High-level lint rule groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LintGroup {
    Idiom,
    Naming,
    Performance,
    DeadCode,
}

impl LintGroup {
    pub const fn as_str(self) -> &'static str {
        match self {
            LintGroup::Idiom => "idiom",
            LintGroup::Naming => "naming",
            LintGroup::Performance => "performance",
            LintGroup::DeadCode => "dead_code",
        }
    }
}

/// Configured severity override for an individual lint rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleLevel {
    Off,
    Note,
    Warn,
    Error,
}

impl RuleLevel {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "allow" | "false" | "disabled" => Some(RuleLevel::Off),
            "note" | "info" => Some(RuleLevel::Note),
            "warn" | "warning" | "true" | "enabled" => Some(RuleLevel::Warn),
            "error" | "deny" => Some(RuleLevel::Error),
            _ => None,
        }
    }

    pub fn to_severity(self) -> Option<Severity> {
        match self {
            RuleLevel::Off => None,
            RuleLevel::Note => Some(Severity::Note),
            RuleLevel::Warn => Some(Severity::Warning),
            RuleLevel::Error => Some(Severity::Error),
        }
    }
}

/// Project-level lint configuration loaded from `ichor-lint.json` or `[lint]` in `ichor.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintConfig {
    pub idiom: bool,
    pub naming: bool,
    pub performance: bool,
    pub dead_code: bool,
    /// Opt-in ownership-predicting lexicon checks (Blood parity: `{"lexicon": true}`).
    pub lexicon: bool,
    /// Per-rule overrides keyed by rule code (e.g. `"W0701"`) or rule name (e.g. `"redundant_return"`).
    pub rules: BTreeMap<String, RuleLevel>,
    /// Path exclusion patterns relative to the config root (supports `*` and `**`).
    pub exclude: Vec<String>,
    /// Root directory from which this config was loaded (used for relative exclusion matching).
    pub root_dir: Option<PathBuf>,
}

impl Default for LintConfig {
    fn default() -> Self {
        Self {
            idiom: true,
            naming: true,
            performance: true,
            dead_code: true,
            lexicon: false,
            rules: BTreeMap::new(),
            exclude: Vec::new(),
            root_dir: None,
        }
    }
}

impl LintConfig {
    /// Discovers and loads project lint config starting from `start_path`.
    /// Checks `ichor-lint.json` first (walking up to manifest root), then `[lint]` in `ichor.toml`.
    pub fn discover_for_path(start_path: &Path) -> Result<Self, String> {
        let start_dir = if start_path.is_file() {
            start_path.parent().unwrap_or_else(|| Path::new("."))
        } else {
            start_path
        };

        // 1. Walk up looking for `ichor-lint.json` or `ichor.toml`.
        let mut cur = Some(start_dir);
        while let Some(dir) = cur {
            let json_cfg = dir.join(LINT_CONFIG_FILENAME);
            if json_cfg.is_file() {
                return Self::load_json_file(&json_cfg);
            }
            let manifest = dir.join(MANIFEST_FILENAME);
            if manifest.is_file() {
                return Self::load_from_manifest(&manifest);
            }
            cur = dir.parent();
        }

        // 2. Fallback via `discover_manifest` if needed.
        if let Some(manifest) = discover_manifest(start_dir) {
            if let Some(parent) = manifest.parent() {
                let json_cfg = parent.join(LINT_CONFIG_FILENAME);
                if json_cfg.is_file() {
                    return Self::load_json_file(&json_cfg);
                }
            }
            return Self::load_from_manifest(&manifest);
        }

        Ok(Self::default())
    }

    /// Loads config from an explicit path (`.json` or `.toml`).
    pub fn load_file(path: &Path) -> Result<Self, String> {
        if path.extension().and_then(|e| e.to_str()) == Some("toml") {
            Self::load_from_manifest(path)
        } else {
            Self::load_json_file(path)
        }
    }

    /// Loads `ichor-lint.json`.
    pub fn load_json_file(path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read lint config `{}`: {}", path.display(), e))?;
        let mut cfg = Self::parse_json(&content)?;
        cfg.root_dir = path.parent().map(|p| p.to_path_buf());
        Ok(cfg)
    }

    /// Parses JSON lint configuration content.
    pub fn parse_json(content: &str) -> Result<Self, String> {
        let value: serde_json::Value = serde_json::from_str(content)
            .map_err(|e| format!("invalid JSON in lint config: {}", e))?;
        let obj = value
            .as_object()
            .ok_or_else(|| "lint config root must be a JSON object".to_string())?;

        let mut cfg = Self::default();
        if let Some(v) = obj.get("idiom").and_then(|v| v.as_bool()) {
            cfg.idiom = v;
        }
        if let Some(v) = obj.get("naming").and_then(|v| v.as_bool()) {
            cfg.naming = v;
        }
        if let Some(v) = obj.get("performance").and_then(|v| v.as_bool()) {
            cfg.performance = v;
        }
        if let Some(v) = obj.get("dead_code").and_then(|v| v.as_bool()) {
            cfg.dead_code = v;
        }
        if let Some(v) = obj.get("lexicon").and_then(|v| v.as_bool()) {
            cfg.lexicon = v;
        }
        if let Some(arr) = obj.get("exclude").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    cfg.exclude.push(s.to_string());
                }
            }
        }
        if let Some(rules_obj) = obj.get("rules").and_then(|v| v.as_object()) {
            for (k, v) in rules_obj {
                let level = if let Some(b) = v.as_bool() {
                    if b { RuleLevel::Warn } else { RuleLevel::Off }
                } else if let Some(s) = v.as_str() {
                    RuleLevel::parse(s).ok_or_else(|| {
                        format!(
                            "invalid rule level `{}` for `{}` (expected off|note|warn|error)",
                            s, k
                        )
                    })?
                } else {
                    return Err(format!(
                        "invalid rule value for `{}` (expected string or boolean)",
                        k
                    ));
                };
                cfg.rules.insert(k.clone(), level);
            }
        }
        Ok(cfg)
    }

    /// Loads the optional `[lint]` table from an `ichor.toml` manifest.
    pub fn load_from_manifest(manifest_path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(manifest_path)
            .map_err(|e| format!("failed to read manifest `{}`: {}", manifest_path.display(), e))?;
        let mut cfg = Self::parse_toml_manifest(&content)?;
        cfg.root_dir = manifest_path.parent().map(|p| p.to_path_buf());
        Ok(cfg)
    }

    /// Parses the optional `[lint]` section from `ichor.toml` text.
    pub fn parse_toml_manifest(content: &str) -> Result<Self, String> {
        let doc = parse_toml(content, MANIFEST_FILENAME)
            .map_err(|e| format!("invalid TOML in manifest: {}", e))?;
        let mut cfg = Self::default();
        if let Some(lint_table) = doc.tables.get("lint") {
            if let Some(v) = lint_table.get("idiom").and_then(TomlValue::as_bool) {
                cfg.idiom = v;
            }
            if let Some(v) = lint_table.get("naming").and_then(TomlValue::as_bool) {
                cfg.naming = v;
            }
            if let Some(v) = lint_table.get("performance").and_then(TomlValue::as_bool) {
                cfg.performance = v;
            }
            if let Some(v) = lint_table.get("dead_code").and_then(TomlValue::as_bool) {
                cfg.dead_code = v;
            }
            if let Some(v) = lint_table.get("lexicon").and_then(TomlValue::as_bool) {
                cfg.lexicon = v;
            }
            if let Some(arr) = lint_table.get("exclude").and_then(TomlValue::as_str_array) {
                for (s, _) in arr {
                    cfg.exclude.push(s);
                }
            }
        }
        if let Some(rules_table) = doc.tables.get("lint.rules") {
            for (k, v) in rules_table {
                let level = match v {
                    TomlValue::Bool(true, _) => RuleLevel::Warn,
                    TomlValue::Bool(false, _) => RuleLevel::Off,
                    TomlValue::Str(s, _) => RuleLevel::parse(s).ok_or_else(|| {
                        format!("invalid rule level `{}` for `[lint.rules].{}`", s, k)
                    })?,
                    _ => {
                        return Err(format!("invalid rule value for `[lint.rules].{}`", k));
                    }
                };
                cfg.rules.insert(k.clone(), level);
            }
        }
        Ok(cfg)
    }

    /// Resolves the effective severity for a rule (`None` means disabled).
    pub fn effective_severity(
        &self,
        code: &str,
        name: &str,
        group: LintGroup,
        default_severity: Severity,
        opt_in: bool,
    ) -> Option<Severity> {
        if let Some(level) = self.rules.get(code).or_else(|| self.rules.get(name)) {
            return level.to_severity();
        }
        if opt_in {
            if code == "W0714" || name == "ownership_verb_mismatch" {
                return if self.lexicon {
                    Some(default_severity)
                } else {
                    None
                };
            }
            return None;
        }
        let group_enabled = match group {
            LintGroup::Idiom => self.idiom,
            LintGroup::Naming => self.naming,
            LintGroup::Performance => self.performance,
            LintGroup::DeadCode => self.dead_code,
        };
        if group_enabled {
            Some(default_severity)
        } else {
            None
        }
    }

    /// Returns `true` if `path` matches any configured `exclude` pattern.
    pub fn is_excluded(&self, path: &Path) -> bool {
        if self.exclude.is_empty() {
            return false;
        }
        let rel = if let Some(root) = &self.root_dir {
            path.strip_prefix(root).unwrap_or(path)
        } else {
            path
        };
        let norm = rel.to_string_lossy().replace('\\', "/");
        let full_norm = path.to_string_lossy().replace('\\', "/");
        self.exclude.iter().any(|pat| {
            let p = pat.replace('\\', "/");
            glob_match(&p, &norm) || glob_match(&p, &full_norm)
        })
    }

    /// Computes a stable fingerprint of the active lint configuration for cache invalidation.
    pub fn config_fingerprint(&self) -> String {
        let mut buf = format!(
            "idiom={};naming={};perf={};dead={};lex={};",
            self.idiom, self.naming, self.performance, self.dead_code, self.lexicon
        );
        for (k, v) in &self.rules {
            buf.push_str(&format!("{}={:?};", k, v));
        }
        format!("{:032x}", fingerprint_str(&buf).0)
    }
}

/// Simple glob matcher supporting `*` (non-slash wildcard) and `**` (any path segments).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_rec(&p, &t)
}

fn glob_match_rec(p: &[char], t: &[char]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    if p.len() >= 2 && p[0] == '*' && p[1] == '*' {
        let rest = if p.len() >= 3 && p[2] == '/' {
            &p[3..]
        } else {
            &p[2..]
        };
        for i in 0..=t.len() {
            if glob_match_rec(rest, &t[i..]) {
                return true;
            }
        }
        return false;
    }
    if p[0] == '*' {
        for i in 0..=t.len() {
            if i > 0 && t[i - 1] == '/' {
                break;
            }
            if glob_match_rec(&p[1..], &t[i..]) {
                return true;
            }
        }
        return false;
    }
    if !t.is_empty() && (p[0] == '?' || p[0] == t[0]) {
        return glob_match_rec(&p[1..], &t[1..]);
    }
    false
}
