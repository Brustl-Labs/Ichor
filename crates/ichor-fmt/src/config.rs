use std::path::{Path, PathBuf};

/// Default configuration filename discovered by `ichor fmt`.
pub const CONFIG_FILENAME: &str = "ichorfmt.toml";

/// Canonical default indentation width (4 ASCII spaces).
pub const DEFAULT_INDENT_WIDTH: usize = 4;

/// Canonical default maximum line width (100 columns).
pub const DEFAULT_MAX_WIDTH: usize = 100;

/// Formatter configuration loaded from `ichorfmt.toml` or constructed with canonical defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatConfig {
    /// Number of ASCII spaces per indentation level (default: 4).
    pub indent_width: usize,
    /// Target maximum line width in columns before wrapping multi-item groups (default: 100).
    pub max_width: usize,
}

impl Default for FormatConfig {
    fn default() -> Self {
        Self {
            indent_width: DEFAULT_INDENT_WIDTH,
            max_width: DEFAULT_MAX_WIDTH,
        }
    }
}

impl FormatConfig {
    /// Parses `ichorfmt.toml` content into a `FormatConfig`.
    ///
    /// Supports top-level keys or an optional `[fmt]` / `[format]` table:
    /// - `indent_width = <integer>` (1..=16, default 4)
    /// - `max_width = <integer>` (20..=1000, default 100)
    pub fn from_toml_str(content: &str) -> Result<Self, String> {
        let mut cfg = Self::default();

        for (line_idx, raw_line) in content.lines().enumerate() {
            let line_no = line_idx + 1;
            let stripped = strip_toml_comment(raw_line).trim();
            if stripped.is_empty() {
                continue;
            }

            if stripped.starts_with('[') && stripped.ends_with(']') {
                let section = stripped[1..stripped.len() - 1].trim();
                if !matches!(section, "fmt" | "format") {
                    return Err(format!(
                        "line {}: unsupported section `[{}]` in `{}` (expected top-level keys or `[fmt]`)",
                        line_no, section, CONFIG_FILENAME
                    ));
                }
                continue;
            }

            let Some((key_raw, val_raw)) = stripped.split_once('=') else {
                return Err(format!(
                    "line {}: expected `key = value` in `{}`",
                    line_no, CONFIG_FILENAME
                ));
            };

            let key = key_raw.trim();
            let val = val_raw.trim();

            match key {
                "indent_width" => {
                    let parsed = val.parse::<usize>().map_err(|_| {
                        format!(
                            "line {}: invalid `indent_width` value `{}` (expected positive integer)",
                            line_no, val
                        )
                    })?;
                    if !(1..=16).contains(&parsed) {
                        return Err(format!(
                            "line {}: `indent_width` must be between 1 and 16 (got {})",
                            line_no, parsed
                        ));
                    }
                    cfg.indent_width = parsed;
                }
                "max_width" => {
                    let parsed = val.parse::<usize>().map_err(|_| {
                        format!(
                            "line {}: invalid `max_width` value `{}` (expected positive integer)",
                            line_no, val
                        )
                    })?;
                    if !(20..=1000).contains(&parsed) {
                        return Err(format!(
                            "line {}: `max_width` must be between 20 and 1000 (got {})",
                            line_no, parsed
                        ));
                    }
                    cfg.max_width = parsed;
                }
                other => {
                    return Err(format!(
                        "line {}: unknown option `{}` in `{}` (supported: `indent_width`, `max_width`)",
                        line_no, other, CONFIG_FILENAME
                    ));
                }
            }
        }

        Ok(cfg)
    }

    /// Loads `FormatConfig` from an explicit TOML file path.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            format!("failed to read formatter config `{}`: {}", path.display(), e)
        })?;
        Self::from_toml_str(&content)
            .map_err(|e| format!("{}: {}", path.display(), e))
    }

    /// Discovers the nearest `ichorfmt.toml` walking upward from `start`.
    /// Returns canonical defaults when no config file exists.
    pub fn discover(start: &Path) -> Result<Self, String> {
        if let Some(cfg_path) = find_config_file(start) {
            Self::from_file(&cfg_path)
        } else {
            Ok(Self::default())
        }
    }
}

/// Walks upward from `start` (or its parent if `start` is a file) looking for `ichorfmt.toml`.
pub fn find_config_file(start: &Path) -> Option<PathBuf> {
    let mut current = if start.is_file() {
        start.parent()?.to_path_buf()
    } else if start.is_dir() {
        start.to_path_buf()
    } else {
        start.parent()?.to_path_buf()
    };

    if current.as_os_str().is_empty() {
        current = PathBuf::from(".");
    }
    if let Ok(canon) = current.canonicalize() {
        current = canon;
    }

    loop {
        let candidate = current.join(CONFIG_FILENAME);
        if candidate.is_file() {
            return Some(candidate);
        }
        if !current.pop() {
            return None;
        }
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}
