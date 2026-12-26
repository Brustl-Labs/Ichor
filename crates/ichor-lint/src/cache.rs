use std::collections::BTreeMap;
use std::path::Path;

use ichor_query::fingerprint_str;
use ichor_span::{Diagnostic, DiagnosticFix, FixApplicability, Severity, Span};
use serde::{Deserialize, Serialize};

pub const LINT_CACHE_FILENAME: &str = "lint-cache.json";
const LINT_CACHE_VERSION: u32 = 1;

/// Serialized fix stored with definition-relative offsets so it stays valid when
/// surrounding lines in the file move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedFix {
    pub message: String,
    pub rel_start: usize,
    pub rel_end: usize,
    pub replacement: String,
    pub applicability: FixApplicability,
}

/// Serialized lint diagnostic stored with definition-relative offsets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedLintDiag {
    pub code: String,
    pub severity: Severity,
    pub message: String,
    pub rel_start: usize,
    pub rel_end: usize,
    pub primary_label: Option<String>,
    pub fixes: Vec<CachedFix>,
}

/// Cache entry for a single top-level definition (inspired by `blood/compiler/lint/ask.blood`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedDefEntry {
    pub body_fingerprint: String,
    pub config_fingerprint: String,
    pub diagnostics: Vec<CachedLintDiag>,
}

/// Statistics for a lint run's per-definition cache usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintCacheStats {
    pub cache_hits: usize,
    pub cache_misses: usize,
}

/// Per-definition incremental lint cache with optional disk persistence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LintCache {
    version: u32,
    /// Key: `"<file>::<def_kind>::<def_name>"`
    entries: BTreeMap<String, CachedDefEntry>,
}

impl Default for LintCache {
    fn default() -> Self {
        Self {
            version: LINT_CACHE_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

impl LintCache {
    /// Loads a persisted lint cache from `cache_dir/lint-cache.json` (or returns empty on miss/version mismatch).
    pub fn load_from_dir(cache_dir: &Path) -> Self {
        let path = cache_dir.join(LINT_CACHE_FILENAME);
        let Ok(content) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&content) {
            Ok(cache) if cache.version == LINT_CACHE_VERSION => cache,
            _ => Self::default(),
        }
    }

    /// Saves this lint cache to `cache_dir/lint-cache.json`.
    pub fn save_to_dir(&self, cache_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(cache_dir)
            .map_err(|e| format!("failed to create cache dir `{}`: {}", cache_dir.display(), e))?;
        let path = cache_dir.join(LINT_CACHE_FILENAME);
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize lint cache: {}", e))?;
        std::fs::write(&path, json)
            .map_err(|e| format!("failed to write lint cache `{}`: {}", path.display(), e))
    }

    /// Computes a stable content fingerprint for a definition slice.
    pub fn fingerprint_def(def_source: &str) -> String {
        format!("{:032x}", fingerprint_str(def_source).0)
    }

    /// Looks up cached diagnostics for a definition, rebasing relative spans onto `def_span.start`.
    pub fn get(
        &self,
        file: &str,
        def_kind: &str,
        def_name: &str,
        body_fingerprint: &str,
        config_fingerprint: &str,
        def_span: Span,
    ) -> Option<Vec<Diagnostic>> {
        let key = make_key(file, def_kind, def_name);
        let entry = self.entries.get(&key)?;
        if entry.body_fingerprint != body_fingerprint
            || entry.config_fingerprint != config_fingerprint
        {
            return None;
        }
        let mut out = Vec::with_capacity(entry.diagnostics.len());
        for cd in &entry.diagnostics {
            let static_code = ichor_span::lookup_code(&cd.code)?.code;
            let span = Span::new(
                def_span.start + cd.rel_start,
                def_span.start + cd.rel_end,
            );
            let mut diag = Diagnostic::new(static_code, cd.severity, cd.message.clone(), span)
                .with_file(file.to_string());
            if let Some(lbl) = &cd.primary_label {
                diag = diag.with_primary_label(lbl.clone());
            }
            for f in &cd.fixes {
                let fspan = Span::new(
                    def_span.start + f.rel_start,
                    def_span.start + f.rel_end,
                );
                diag = diag.with_fix(
                    DiagnosticFix::new(
                        f.message.clone(),
                        fspan,
                        f.replacement.clone(),
                        f.applicability,
                    )
                    .with_file(file.to_string()),
                );
            }
            out.push(diag);
        }
        Some(out)
    }

    /// Stores lint diagnostics for a definition using definition-relative offsets.
    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        &mut self,
        file: &str,
        def_kind: &str,
        def_name: &str,
        body_fingerprint: String,
        config_fingerprint: String,
        def_span: Span,
        diagnostics: &[Diagnostic],
    ) {
        let key = make_key(file, def_kind, def_name);
        let cached_diags = diagnostics
            .iter()
            .map(|d| CachedLintDiag {
                code: d.code.to_string(),
                severity: d.severity,
                message: d.message.clone(),
                rel_start: d.span.start.saturating_sub(def_span.start),
                rel_end: d.span.end.saturating_sub(def_span.start),
                primary_label: d.primary_label.clone(),
                fixes: d
                    .fixes
                    .iter()
                    .map(|f| CachedFix {
                        message: f.message.clone(),
                        rel_start: f.span.start.saturating_sub(def_span.start),
                        rel_end: f.span.end.saturating_sub(def_span.start),
                        replacement: f.replacement.clone(),
                        applicability: f.applicability,
                    })
                    .collect(),
            })
            .collect();
        self.entries.insert(
            key,
            CachedDefEntry {
                body_fingerprint,
                config_fingerprint,
                diagnostics: cached_diags,
            },
        );
    }
}

fn make_key(file: &str, def_kind: &str, def_name: &str) -> String {
    format!("{}::{}::{}", file, def_kind, def_name)
}
