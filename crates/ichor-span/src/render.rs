use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::io::IsTerminal;

use crate::model::{line_col_info, span_to_source_pos, Diagnostic, Severity};
use crate::registry::{lookup_code, DIAGNOSTIC_SCHEMA_VERSION};

/// Supported diagnostic output formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Tty,
    Compact,
    Json,
    Sarif,
}

impl OutputFormat {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "tty" | "human" => Ok(OutputFormat::Tty),
            "compact" => Ok(OutputFormat::Compact),
            "json" => Ok(OutputFormat::Json),
            "sarif" => Ok(OutputFormat::Sarif),
            _ => Err(format!(
                "invalid diagnostic format `{}` (expected tty|compact|json|sarif)",
                s
            )),
        }
    }
}

/// Terminal ANSI color preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorMode {
    #[default]
    Auto,
    Always,
    Never,
}

impl ColorMode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(ColorMode::Auto),
            "always" => Ok(ColorMode::Always),
            "never" => Ok(ColorMode::Never),
            _ => Err(format!(
                "invalid color mode `{}` (expected auto|always|never)",
                s
            )),
        }
    }

    /// Resolves whether ANSI color sequences should be emitted.
    /// Automatically disables colors when not a TTY or when `NO_COLOR` is set.
    pub fn should_use_color(self, is_tty: bool) -> bool {
        match self {
            ColorMode::Always => true,
            ColorMode::Never => false,
            ColorMode::Auto => {
                if std::env::var_os("NO_COLOR").is_some() {
                    return false;
                }
                is_tty
            }
        }
    }

    /// Resolves color enablement against process stderr TTY status and `NO_COLOR`.
    pub fn should_use_color_stderr(self) -> bool {
        self.should_use_color(std::io::stderr().is_terminal())
    }
}

#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub format: OutputFormat,
    pub color: ColorMode,
    /// Optional explicit override for TTY detection (useful in tests).
    pub is_tty_override: Option<bool>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Tty,
            color: ColorMode::Auto,
            is_tty_override: None,
        }
    }
}

impl RenderOptions {
    pub fn use_color(&self) -> bool {
        let is_tty = self
            .is_tty_override
            .unwrap_or_else(|| std::io::stderr().is_terminal());
        self.color.should_use_color(is_tty)
    }
}

struct Ansi {
    enabled: bool,
}

impl Ansi {
    fn red_bold(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[1;31m{}\x1b[0m", s)
        } else {
            s.to_string()
        }
    }

    fn yellow_bold(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[1;33m{}\x1b[0m", s)
        } else {
            s.to_string()
        }
    }

    fn cyan_bold(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[1;36m{}\x1b[0m", s)
        } else {
            s.to_string()
        }
    }

    fn blue_bold(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[1;34m{}\x1b[0m", s)
        } else {
            s.to_string()
        }
    }

    fn green_bold(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[1;32m{}\x1b[0m", s)
        } else {
            s.to_string()
        }
    }

    fn bold(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[1m{}\x1b[0m", s)
        } else {
            s.to_string()
        }
    }
}

/// Renders a single diagnostic in human-readable TTY snippet format.
pub fn render_single_tty(diag: &Diagnostic, default_file: &str, source: &str, use_color: bool) -> String {
    let mut sources = HashMap::new();
    sources.insert(default_file.to_string(), source.to_string());
    if let Some(f) = &diag.file {
        if f != default_file {
            if let Ok(s) = std::fs::read_to_string(f) {
                sources.insert(f.clone(), s);
            }
        }
    }
    render_single_tty_multi(diag, default_file, &sources, use_color)
}

fn render_single_tty_multi(
    diag: &Diagnostic,
    default_file: &str,
    sources: &HashMap<String, String>,
    use_color: bool,
) -> String {
    let ansi = Ansi { enabled: use_color };
    let mut out = String::new();

    let file = diag.file.as_deref().unwrap_or(default_file);
    let source = sources.get(file).map(|s| s.as_str()).unwrap_or("");

    let sev_header = format!("{}[{}]", diag.severity.as_str(), diag.code);
    let styled_header = match diag.severity {
        Severity::Error => ansi.red_bold(&sev_header),
        Severity::Warning => ansi.yellow_bold(&sev_header),
        Severity::Note => ansi.cyan_bold(&sev_header),
    };

    out.push_str(&format!("{}: {}\n", styled_header, ansi.bold(&diag.message)));

    let pos = span_to_source_pos(source, diag.span);
    let (_, _, line_text) = line_col_info(source, diag.span.start);

    // Determine gutter width across primary and secondary spans
    let mut max_line = pos.start_line;
    for sec in &diag.secondary_spans {
        let sec_file = sec.file.as_deref().unwrap_or(file);
        let sec_src = sources.get(sec_file).map(|s| s.as_str()).unwrap_or(source);
        let (sl, _, _) = line_col_info(sec_src, sec.span.start);
        max_line = max_line.max(sl);
    }
    let gutter_w = format!("{}", max_line).len();
    let pad = " ".repeat(gutter_w);

    out.push_str(&format!(
        "{}{} {}:{}:{}\n",
        pad,
        ansi.blue_bold("-->"),
        file,
        pos.start_line,
        pos.start_col
    ));
    out.push_str(&format!(" {} {}\n", pad, ansi.blue_bold("|")));
    out.push_str(&format!(
        " {:>width$} {} {}\n",
        pos.start_line,
        ansi.blue_bold("|"),
        line_text,
        width = gutter_w
    ));

    let line_chars = line_text.chars().count();
    let caret_start_idx = pos.start_col.saturating_sub(1);
    let caret_len = if pos.start_line == pos.end_line {
        pos.end_col
            .saturating_sub(pos.start_col)
            .max(1)
            .min(line_chars.saturating_sub(caret_start_idx).max(1))
    } else {
        line_chars.saturating_sub(caret_start_idx).max(1)
    };
    let spaces = " ".repeat(caret_start_idx);
    let carets = "^".repeat(caret_len);
    let styled_carets = match diag.severity {
        Severity::Error => ansi.red_bold(&carets),
        Severity::Warning => ansi.yellow_bold(&carets),
        Severity::Note => ansi.cyan_bold(&carets),
    };
    if let Some(label) = &diag.primary_label {
        let styled_label = match diag.severity {
            Severity::Error => ansi.red_bold(label),
            Severity::Warning => ansi.yellow_bold(label),
            Severity::Note => ansi.cyan_bold(label),
        };
        out.push_str(&format!(
            " {} {} {}{} {}\n",
            pad,
            ansi.blue_bold("|"),
            spaces,
            styled_carets,
            styled_label
        ));
    } else {
        out.push_str(&format!(
            " {} {} {}{}\n",
            pad,
            ansi.blue_bold("|"),
            spaces,
            styled_carets
        ));
    }

    // Secondary labeled spans
    for sec in &diag.secondary_spans {
        let sec_file = sec.file.as_deref().unwrap_or(file);
        let sec_src = sources.get(sec_file).map(|s| s.as_str()).unwrap_or(source);
        let sec_pos = span_to_source_pos(sec_src, sec.span);
        let (_, _, sec_line_text) = line_col_info(sec_src, sec.span.start);
        if sec_file != file {
            out.push_str(&format!(
                "{}{} {}:{}:{}\n",
                pad,
                ansi.blue_bold(":::"),
                sec_file,
                sec_pos.start_line,
                sec_pos.start_col
            ));
        }
        out.push_str(&format!(
            " {:>width$} {} {}\n",
            sec_pos.start_line,
            ansi.blue_bold("|"),
            sec_line_text,
            width = gutter_w
        ));
        let sec_line_chars = sec_line_text.chars().count();
        let sec_start_idx = sec_pos.start_col.saturating_sub(1);
        let sec_len = if sec_pos.start_line == sec_pos.end_line {
            sec_pos
                .end_col
                .saturating_sub(sec_pos.start_col)
                .max(1)
                .min(sec_line_chars.saturating_sub(sec_start_idx).max(1))
        } else {
            sec_line_chars.saturating_sub(sec_start_idx).max(1)
        };
        let sec_spaces = " ".repeat(sec_start_idx);
        let dashes = "-".repeat(sec_len);
        out.push_str(&format!(
            " {} {} {}{} {}\n",
            pad,
            ansi.blue_bold("|"),
            sec_spaces,
            ansi.blue_bold(&dashes),
            ansi.blue_bold(&sec.label)
        ));
    }

    // Causal notes
    for note in &diag.notes {
        if let Some(ns) = note.span {
            let nfile = note.file.as_deref().unwrap_or(file);
            let nsrc = sources.get(nfile).map(|s| s.as_str()).unwrap_or(source);
            let (nl, nc, _) = line_col_info(nsrc, ns.start);
            out.push_str(&format!(
                " {} {} {}: {} ({}:{}:{})\n",
                pad,
                ansi.blue_bold("="),
                ansi.cyan_bold("note"),
                note.message,
                nfile,
                nl,
                nc
            ));
        } else {
            out.push_str(&format!(
                " {} {} {}: {}\n",
                pad,
                ansi.blue_bold("="),
                ansi.cyan_bold("note"),
                note.message
            ));
        }
    }

    // Suggested fixes
    for fix in &diag.fixes {
        out.push_str(&format!(
            " {} {} {}: {} (`{}`)\n",
            pad,
            ansi.blue_bold("="),
            ansi.green_bold("help"),
            fix.message,
            fix.replacement
        ));
    }

    out
}

/// Renders diagnostics in compact single-line format.
pub fn render_compact(
    sources: &HashMap<String, String>,
    default_file: &str,
    diags: &[Diagnostic],
) -> String {
    let mut out = String::new();
    for diag in diags {
        let file = diag.file.as_deref().unwrap_or(default_file);
        let source = sources.get(file).map(|s| s.as_str()).unwrap_or("");
        let (line, col, _) = line_col_info(source, diag.span.start);
        let code_name = lookup_code(diag.code)
            .map(|c| c.name)
            .unwrap_or("unknown_code");
        out.push_str(&format!(
            "{}:{}:{}: {}[{}/{}]: {}",
            file,
            line,
            col,
            diag.severity.as_str(),
            diag.code,
            code_name,
            diag.message
        ));
        if let Some(first_note) = diag.notes.first() {
            out.push_str(&format!(" (note: {})", first_note.message));
        }
        out.push('\n');
    }
    out
}

// --- Versioned JSON Output Schema ---

#[derive(Debug, Serialize)]
struct JsonReport {
    schema_version: &'static str,
    ok: bool,
    diagnostics: Vec<JsonDiagnostic>,
}

#[derive(Debug, Serialize)]
struct JsonDiagnostic {
    code: &'static str,
    code_name: &'static str,
    code_id: u16,
    category: &'static str,
    severity: &'static str,
    message: String,
    spans: Vec<JsonSpan>,
    notes: Vec<JsonNote>,
    fixes: Vec<JsonFix>,
}

#[derive(Debug, Serialize)]
struct JsonSpan {
    file: String,
    start_byte: usize,
    end_byte: usize,
    start_line: usize,
    start_col: usize,
    end_line: usize,
    end_col: usize,
    is_primary: bool,
    label: Option<String>,
}

#[derive(Debug, Serialize)]
struct JsonNote {
    message: String,
    span: Option<JsonSpan>,
}

#[derive(Debug, Serialize)]
struct JsonFix {
    message: String,
    file: String,
    start_byte: usize,
    end_byte: usize,
    start_line: usize,
    start_col: usize,
    end_line: usize,
    end_col: usize,
    replacement: String,
    applicability: &'static str,
}

fn build_json_span(
    file: &str,
    source: &str,
    span: crate::model::Span,
    is_primary: bool,
    label: Option<String>,
) -> JsonSpan {
    let pos = span_to_source_pos(source, span);
    JsonSpan {
        file: file.to_string(),
        start_byte: pos.start_byte,
        end_byte: pos.end_byte,
        start_line: pos.start_line,
        start_col: pos.start_col,
        end_line: pos.end_line,
        end_col: pos.end_col,
        is_primary,
        label,
    }
}

/// Renders diagnostics in the versioned JSON schema (`--format json`).
pub fn render_json(
    sources: &HashMap<String, String>,
    default_file: &str,
    diags: &[Diagnostic],
) -> String {
    let ok = !diags.iter().any(|d| d.severity == Severity::Error);
    render_json_with_ok(sources, default_file, diags, ok)
}

/// Renders diagnostics in the versioned JSON schema (`--format json`) with an explicit `ok` status.
pub fn render_json_with_ok(
    sources: &HashMap<String, String>,
    default_file: &str,
    diags: &[Diagnostic],
    ok: bool,
) -> String {
    let diagnostics = diags
        .iter()
        .map(|d| {
            let file = d.file.as_deref().unwrap_or(default_file);
            let source = sources.get(file).map(|s| s.as_str()).unwrap_or("");
            let info = lookup_code(d.code);

            let mut spans = Vec::with_capacity(1 + d.secondary_spans.len());
            spans.push(build_json_span(
                file,
                source,
                d.span,
                true,
                d.primary_label.clone(),
            ));
            for sec in &d.secondary_spans {
                let sf = sec.file.as_deref().unwrap_or(file);
                let ss = sources.get(sf).map(|s| s.as_str()).unwrap_or(source);
                spans.push(build_json_span(
                    sf,
                    ss,
                    sec.span,
                    false,
                    Some(sec.label.clone()),
                ));
            }

            let notes = d
                .notes
                .iter()
                .map(|n| {
                    let note_span = n.span.map(|sp| {
                        let nf = n.file.as_deref().unwrap_or(file);
                        let ns = sources.get(nf).map(|s| s.as_str()).unwrap_or(source);
                        build_json_span(nf, ns, sp, false, None)
                    });
                    JsonNote {
                        message: n.message.clone(),
                        span: note_span,
                    }
                })
                .collect();

            let fixes = d
                .fixes
                .iter()
                .map(|f| {
                    let ff = f.file.as_deref().unwrap_or(file);
                    let fs = sources.get(ff).map(|s| s.as_str()).unwrap_or(source);
                    let pos = span_to_source_pos(fs, f.span);
                    JsonFix {
                        message: f.message.clone(),
                        file: ff.to_string(),
                        start_byte: pos.start_byte,
                        end_byte: pos.end_byte,
                        start_line: pos.start_line,
                        start_col: pos.start_col,
                        end_line: pos.end_line,
                        end_col: pos.end_col,
                        replacement: f.replacement.clone(),
                        applicability: f.applicability.as_str(),
                    }
                })
                .collect();

            JsonDiagnostic {
                code: d.code,
                code_name: info.map(|i| i.name).unwrap_or("unknown_code"),
                code_id: info.map(|i| i.numeric_id).unwrap_or(0),
                category: info.map(|i| i.category.as_str()).unwrap_or("unknown"),
                severity: d.severity.as_str(),
                message: d.message.clone(),
                spans,
                notes,
                fixes,
            }
        })
        .collect();

    let report = JsonReport {
        schema_version: DIAGNOSTIC_SCHEMA_VERSION,
        ok,
        diagnostics,
    };
    serde_json::to_string_pretty(&report).expect("JSON diagnostic serialization cannot fail") + "\n"
}

// --- SARIF v2.1.0 Output Schema ---

#[derive(Debug, Serialize)]
struct SarifLog {
    #[serde(rename = "$schema")]
    schema: &'static str,
    version: &'static str,
    runs: Vec<SarifRun>,
}

#[derive(Debug, Serialize)]
struct SarifRun {
    tool: SarifTool,
    results: Vec<SarifResult>,
}

#[derive(Debug, Serialize)]
struct SarifTool {
    driver: SarifDriver,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifDriver {
    name: &'static str,
    version: &'static str,
    information_uri: &'static str,
    rules: Vec<SarifRule>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifRule {
    id: &'static str,
    name: &'static str,
    short_description: SarifMessage,
    default_configuration: SarifRuleConfig,
    properties: SarifRuleProperties,
}

#[derive(Debug, Serialize)]
struct SarifRuleConfig {
    level: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifRuleProperties {
    category: &'static str,
    numeric_id: u16,
}

#[derive(Debug, Serialize)]
struct SarifMessage {
    text: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifResult {
    rule_id: &'static str,
    level: &'static str,
    message: SarifMessage,
    locations: Vec<SarifLocation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    related_locations: Vec<SarifRelatedLocation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fixes: Vec<SarifFix>,
    properties: SarifResultProperties,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifResultProperties {
    code_name: &'static str,
    category: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifLocation {
    physical_location: SarifPhysicalLocation,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<SarifMessage>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifRelatedLocation {
    id: usize,
    physical_location: SarifPhysicalLocation,
    message: SarifMessage,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifPhysicalLocation {
    artifact_location: SarifArtifactLocation,
    region: SarifRegion,
}

#[derive(Debug, Serialize)]
struct SarifArtifactLocation {
    uri: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifRegion {
    start_line: usize,
    start_column: usize,
    end_line: usize,
    end_column: usize,
    byte_offset: usize,
    byte_length: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifFix {
    description: SarifMessage,
    artifact_changes: Vec<SarifArtifactChange>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifArtifactChange {
    artifact_location: SarifArtifactLocation,
    replacements: Vec<SarifReplacement>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifReplacement {
    deleted_region: SarifRegion,
    inserted_content: SarifArtifactContent,
}

#[derive(Debug, Serialize)]
struct SarifArtifactContent {
    text: String,
}

fn make_sarif_physical_location(
    file: &str,
    source: &str,
    span: crate::model::Span,
) -> SarifPhysicalLocation {
    let pos = span_to_source_pos(source, span);
    SarifPhysicalLocation {
        artifact_location: SarifArtifactLocation {
            uri: file.to_string(),
        },
        region: SarifRegion {
            start_line: pos.start_line,
            start_column: pos.start_col,
            end_line: pos.end_line,
            end_column: pos.end_col,
            byte_offset: pos.start_byte,
            byte_length: pos.end_byte.saturating_sub(pos.start_byte),
        },
    }
}

/// Renders diagnostics in SARIF v2.1.0 format (`--format sarif`).
pub fn render_sarif(
    sources: &HashMap<String, String>,
    default_file: &str,
    diags: &[Diagnostic],
) -> String {
    // Collect unique rules in deterministic sorted order
    let mut rules_map: BTreeMap<&'static str, SarifRule> = BTreeMap::new();
    for d in diags {
        rules_map.entry(d.code).or_insert_with(|| {
            let info = lookup_code(d.code);
            SarifRule {
                id: d.code,
                name: info.map(|i| i.name).unwrap_or("unknown_code"),
                short_description: SarifMessage {
                    text: info
                        .map(|i| i.summary.to_string())
                        .unwrap_or_else(|| d.message.clone()),
                },
                default_configuration: SarifRuleConfig {
                    level: info
                        .map(|i| i.default_severity.as_str())
                        .unwrap_or(d.severity.as_str()),
                },
                properties: SarifRuleProperties {
                    category: info.map(|i| i.category.as_str()).unwrap_or("unknown"),
                    numeric_id: info.map(|i| i.numeric_id).unwrap_or(0),
                },
            }
        });
    }

    let results = diags
        .iter()
        .map(|d| {
            let file = d.file.as_deref().unwrap_or(default_file);
            let source = sources.get(file).map(|s| s.as_str()).unwrap_or("");
            let info = lookup_code(d.code);

            let primary_loc = SarifLocation {
                physical_location: make_sarif_physical_location(file, source, d.span),
                message: d.primary_label.clone().map(|text| SarifMessage { text }),
            };

            let mut related_locations = Vec::new();
            let mut next_rel_id = 1usize;
            for sec in &d.secondary_spans {
                let sf = sec.file.as_deref().unwrap_or(file);
                let ss = sources.get(sf).map(|s| s.as_str()).unwrap_or(source);
                related_locations.push(SarifRelatedLocation {
                    id: next_rel_id,
                    physical_location: make_sarif_physical_location(sf, ss, sec.span),
                    message: SarifMessage {
                        text: sec.label.clone(),
                    },
                });
                next_rel_id += 1;
            }

            let mut plain_notes = Vec::new();
            for n in &d.notes {
                if let Some(sp) = n.span {
                    let nf = n.file.as_deref().unwrap_or(file);
                    let ns = sources.get(nf).map(|s| s.as_str()).unwrap_or(source);
                    related_locations.push(SarifRelatedLocation {
                        id: next_rel_id,
                        physical_location: make_sarif_physical_location(nf, ns, sp),
                        message: SarifMessage {
                            text: n.message.clone(),
                        },
                    });
                    next_rel_id += 1;
                } else {
                    plain_notes.push(n.message.clone());
                }
            }

            let fixes = d
                .fixes
                .iter()
                .map(|f| {
                    let ff = f.file.as_deref().unwrap_or(file);
                    let fs = sources.get(ff).map(|s| s.as_str()).unwrap_or(source);
                    let phys = make_sarif_physical_location(ff, fs, f.span);
                    SarifFix {
                        description: SarifMessage {
                            text: format!("{} ({})", f.message, f.applicability.as_str()),
                        },
                        artifact_changes: vec![SarifArtifactChange {
                            artifact_location: phys.artifact_location,
                            replacements: vec![SarifReplacement {
                                deleted_region: phys.region,
                                inserted_content: SarifArtifactContent {
                                    text: f.replacement.clone(),
                                },
                            }],
                        }],
                    }
                })
                .collect();

            SarifResult {
                rule_id: d.code,
                level: d.severity.as_str(),
                message: SarifMessage {
                    text: d.message.clone(),
                },
                locations: vec![primary_loc],
                related_locations,
                fixes,
                properties: SarifResultProperties {
                    code_name: info.map(|i| i.name).unwrap_or("unknown_code"),
                    category: info.map(|i| i.category.as_str()).unwrap_or("unknown"),
                    notes: plain_notes,
                },
            }
        })
        .collect();

    let log = SarifLog {
        schema: "https://json.schemastore.org/sarif-2.1.0.json",
        version: "2.1.0",
        runs: vec![SarifRun {
            tool: SarifTool {
                driver: SarifDriver {
                    name: "ichor",
                    version: env!("CARGO_PKG_VERSION"),
                    information_uri: "https://github.com/Brustl-Labs/Ichor",
                    rules: rules_map.into_values().collect(),
                },
            },
            results,
        }],
    };
    serde_json::to_string_pretty(&log).expect("SARIF serialization cannot fail") + "\n"
}

/// Unified renderer dispatching to TTY, compact, JSON, or SARIF v2.1.0 output.
pub fn render_diagnostics_with_format(
    sources: &HashMap<String, String>,
    default_file: &str,
    diags: &[Diagnostic],
    opts: &RenderOptions,
) -> String {
    match opts.format {
        OutputFormat::Tty => {
            let use_color = opts.use_color();
            let mut out = String::new();
            for d in diags {
                out.push_str(&render_single_tty_multi(d, default_file, sources, use_color));
            }
            out
        }
        OutputFormat::Compact => render_compact(sources, default_file, diags),
        OutputFormat::Json => render_json(sources, default_file, diags),
        OutputFormat::Sarif => render_sarif(sources, default_file, diags),
    }
}
