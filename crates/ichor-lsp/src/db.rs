use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ichor_ast::{ImportDecl, ImportKind, Item, Program};
use ichor_driver::{discover_source_files, locate_trusted_std_dir, SOURCE_EXTENSION};
use ichor_lexer::Token;
use ichor_manifest::{discover_manifest, PackageGraph, ResolveOptions};
use ichor_query::IncrementalFrontend;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::TypedProgram;

use crate::index::{
    build_file_index, compute_folding_ranges, FileExports, FileIndex, SymbolDef, SymbolKey,
};
use crate::protocol::FoldingRange;
use crate::text::{hash_str, path_to_uri, uri_to_path, LineIndex};

const BUILTIN_PRELUDE_SRC: &str = r#"
pub enum Option<T> {
    Some(T),
    None,
}
pub enum Result<T, E> {
    Ok(T),
    Err(E),
}
"#;

/// Cooperative cancellation handle checked between incremental analysis stages.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

/// Error returned when an LSP analysis or request handler is cancelled via [`CancellationToken`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("request cancelled")
    }
}

impl std::error::Error for Cancelled {}

impl CancellationToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone)]
pub struct DocumentState {
    pub uri: String,
    pub version: Option<i32>,
    pub text: String,
    pub content_hash: u64,
    pub line_index: LineIndex,
    pub is_open: bool,
}

impl DocumentState {
    pub fn new(uri: String, version: Option<i32>, text: String, is_open: bool) -> Self {
        let content_hash = hash_str(&text);
        let line_index = LineIndex::new(&text);
        Self {
            uri,
            version,
            text,
            content_hash,
            line_index,
            is_open,
        }
    }
}

/// Memoized per-file parse result, invalidated only when `content_hash` changes.
#[derive(Debug, Clone)]
pub struct ParsedFile {
    pub content_hash: u64,
    pub tokens: Vec<Token>,
    pub program: Program,
    pub lex_parse_diagnostics: Vec<Diagnostic>,
    pub imports: Vec<(Vec<String>, Span)>,
    pub mod_decls: Vec<(String, Span)>,
    pub folding_ranges: Vec<FoldingRange>,
}

/// Memoized per-file semantic analysis result (merged with transitive imports).
#[derive(Debug, Clone)]
pub struct AnalyzedFile {
    pub uri: String,
    pub dep_fingerprint: u64,
    pub typed: TypedProgram,
    pub diagnostics: Vec<Diagnostic>,
    pub index: FileIndex,
    pub resolved_imports: HashMap<Vec<String>, String>,
}

/// Incremental analysis database sharing Ichor's lexer, parser, typeck, borrowck,
/// `ichor-manifest` package graph, and `ichor-query` incremental frontend.
pub struct AnalysisDb {
    pub workspace_roots: Vec<PathBuf>,
    pub documents: HashMap<String, DocumentState>,
    parse_cache: HashMap<String, ParsedFile>,
    exports_cache: HashMap<String, FileExports>,
    analysis_cache: HashMap<String, AnalyzedFile>,
    package_graphs: HashMap<PathBuf, PackageGraph>,
    frontend: IncrementalFrontend,
    pub revision: u64,
    pub parse_count: u64,
    pub analyze_count: u64,
}

impl std::fmt::Debug for AnalysisDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnalysisDb")
            .field("workspace_roots", &self.workspace_roots)
            .field("documents_len", &self.documents.len())
            .field("package_graphs_len", &self.package_graphs.len())
            .field("revision", &self.revision)
            .field("parse_count", &self.parse_count)
            .field("analyze_count", &self.analyze_count)
            .finish()
    }
}

impl Default for AnalysisDb {
    fn default() -> Self {
        Self::new()
    }
}

impl AnalysisDb {
    pub fn new() -> Self {
        Self {
            workspace_roots: Vec::new(),
            documents: HashMap::new(),
            parse_cache: HashMap::new(),
            exports_cache: HashMap::new(),
            analysis_cache: HashMap::new(),
            package_graphs: HashMap::new(),
            frontend: IncrementalFrontend::new(env!("CARGO_PKG_VERSION")),
            revision: 0,
            parse_count: 0,
            analyze_count: 0,
        }
    }

    pub fn set_workspace_roots(&mut self, roots: Vec<PathBuf>) {
        self.workspace_roots = roots
            .into_iter()
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
            .collect();
        self.package_graphs.clear();
        let roots_clone = self.workspace_roots.clone();
        for root in &roots_clone {
            let manifest = root.join(ichor_manifest::MANIFEST_FILENAME);
            if manifest.is_file() {
                let _ = self.load_package_graph(&manifest);
            }
        }
        self.scan_workspace_files();
        self.revision += 1;
        self.analysis_cache.clear();
        self.frontend.next_revision();
    }

    /// Loads (or retrieves from cache) the `PackageGraph` for `manifest_path` using
    /// `PackageGraph::resolve_with_options`.
    fn load_package_graph(&mut self, manifest_path: &Path) -> Option<PackageGraph> {
        let canon = std::fs::canonicalize(manifest_path)
            .unwrap_or_else(|_| manifest_path.to_path_buf());
        if let Some(existing) = self.package_graphs.get(&canon) {
            return Some(existing.clone());
        }
        let opts = ResolveOptions {
            offline: true,
            ..Default::default()
        };
        let graph = PackageGraph::resolve_with_options(&canon, &opts)
            .or_else(|_| PackageGraph::resolve_with_options(&canon, &ResolveOptions::default()))
            .ok()?;
        self.package_graphs.insert(canon, graph.clone());
        Some(graph)
    }

    /// Discovers and returns the active `PackageGraph` for `file_path` (if an `ichor.toml` exists).
    pub fn package_graph_for_path(&mut self, file_path: &Path) -> Option<PackageGraph> {
        if let Some(manifest) = discover_manifest(file_path) {
            if let Some(graph) = self.load_package_graph(&manifest) {
                return Some(graph);
            }
        }
        let roots = self.workspace_roots.clone();
        for root in roots {
            let manifest = root.join(ichor_manifest::MANIFEST_FILENAME);
            if manifest.is_file() {
                if let Some(graph) = self.load_package_graph(&manifest) {
                    return Some(graph);
                }
            }
        }
        None
    }

    /// Discovers `.ichor` files under all workspace roots so cross-file references and
    /// `workspace/symbol` work even for files not yet opened in the editor.
    pub fn scan_workspace_files(&mut self) {
        let roots = self.workspace_roots.clone();
        for root in roots {
            if !root.exists() {
                continue;
            }
            if let Ok(files) = discover_source_files(&root) {
                for path in files {
                    let uri = path_to_uri(&path);
                    if self.documents.contains_key(&uri) {
                        continue;
                    }
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        self.documents
                            .insert(uri.clone(), DocumentState::new(uri, None, text, false));
                    }
                }
            }
        }
    }

    pub fn open_document(&mut self, uri: String, version: i32, text: String) {
        if let Some(path) = uri_to_path(&uri) {
            self.frontend.set_source_overlay(&path, text.clone());
            self.frontend.next_revision();
        }
        let doc = DocumentState::new(uri.clone(), Some(version), text, true);
        self.documents.insert(uri, doc);
        self.revision += 1;
        self.analysis_cache.clear();
    }

    pub fn update_document(&mut self, uri: &str, version: i32, new_text: String) {
        let new_hash = hash_str(&new_text);
        let changed = self
            .documents
            .get(uri)
            .map(|d| d.content_hash != new_hash)
            .unwrap_or(true);
        if let Some(path) = uri_to_path(uri) {
            self.frontend.set_source_overlay(&path, new_text.clone());
            if changed {
                self.frontend.next_revision();
            }
        }
        let doc = DocumentState::new(uri.to_string(), Some(version), new_text, true);
        self.documents.insert(uri.to_string(), doc);
        if changed {
            self.revision += 1;
            // Only invalidate parse & export cache for the edited URI; other files keep their parsed ASTs!
            self.parse_cache.remove(uri);
            self.exports_cache.remove(uri);
            self.analysis_cache.clear();
        }
    }

    pub fn close_document(&mut self, uri: &str) {
        if let Some(path) = uri_to_path(uri) {
            self.frontend.remove_source_overlay(&path);
            self.frontend.next_revision();
            if let Ok(disk_text) = std::fs::read_to_string(&path) {
                self.documents.insert(
                    uri.to_string(),
                    DocumentState::new(uri.to_string(), None, disk_text, false),
                );
                self.parse_cache.remove(uri);
                self.exports_cache.remove(uri);
                self.analysis_cache.clear();
                self.revision += 1;
                return;
            }
        }
        self.documents.remove(uri);
        self.parse_cache.remove(uri);
        self.exports_cache.remove(uri);
        self.analysis_cache.clear();
        self.revision += 1;
    }

    /// Invalidates cached document, parse, analysis, and manifest state in response to
    /// `workspace/didChangeWatchedFiles` notifications for external disk changes.
    pub fn handle_watched_file_change(&mut self, uri: &str, change_type: u32) -> bool {
        let mut uris_to_invalidate = vec![uri.to_string()];
        let path_opt = uri_to_path(uri);
        let canon_uri_opt = path_opt.as_ref().map(|p| {
            let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            path_to_uri(&canon)
        });
        if let Some(ref cu) = canon_uri_opt {
            if cu != uri {
                uris_to_invalidate.push(cu.clone());
            }
        }

        // If `ichor.toml` changed, drop cached package graphs so dependencies re-resolve.
        if let Some(ref path) = path_opt {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == ichor_manifest::MANIFEST_FILENAME)
            {
                self.package_graphs.clear();
            }
        }

        // If the document is currently open in the editor, keep its in-memory text authoritative,
        // but still invalidate analysis caches if needed.
        let is_open = uris_to_invalidate
            .iter()
            .any(|u| self.documents.get(u).is_some_and(|d| d.is_open));

        if !is_open {
            for u in &uris_to_invalidate {
                self.parse_cache.remove(u);
                self.exports_cache.remove(u);
                self.documents.remove(u);
            }
            if change_type != crate::protocol::FILE_CHANGE_TYPE_DELETED {
                if let Some(ref path) = path_opt {
                    let is_ichor = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e == SOURCE_EXTENSION);
                    if is_ichor {
                        if let Ok(disk_text) = std::fs::read_to_string(path) {
                            let target_uri = canon_uri_opt.unwrap_or_else(|| uri.to_string());
                            self.documents.insert(
                                target_uri.clone(),
                                DocumentState::new(target_uri, None, disk_text, false),
                            );
                        }
                    }
                }
            }
        }

        self.analysis_cache.clear();
        self.revision += 1;
        self.frontend.next_revision();
        true
    }

    pub fn get_document(&self, uri: &str) -> Option<&DocumentState> {
        self.documents.get(uri)
    }

    /// Returns `true` if `uri` is outside all active workspace roots (e.g. external read-only dependency).
    pub fn is_external_uri(&self, uri: &str) -> bool {
        if self.workspace_roots.is_empty() {
            return false;
        }
        let Some(path) = uri_to_path(uri) else {
            return false;
        };
        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
        !self
            .workspace_roots
            .iter()
            .any(|root| canonical.starts_with(root))
    }

    /// Ensures a URI is loaded into `self.documents` (from memory or disk).
    pub fn ensure_loaded(&mut self, uri: &str) -> bool {
        if self.documents.contains_key(uri) {
            return true;
        }
        if let Some(path) = uri_to_path(uri) {
            if let Ok(text) = self.frontend.read_source(&path) {
                self.documents.insert(
                    uri.to_string(),
                    DocumentState::new(uri.to_string(), None, text, false),
                );
                return true;
            }
        }
        false
    }

    /// Returns the memoized `ParsedFile` for `uri`, lexing & parsing only on cache miss.
    pub fn parsed_file(&mut self, uri: &str) -> Option<ParsedFile> {
        if !self.ensure_loaded(uri) {
            return None;
        }
        let doc = self.documents.get(uri)?;
        if let Some(cached) = self.parse_cache.get(uri) {
            if cached.content_hash == doc.content_hash {
                return Some(cached.clone());
            }
        }

        self.parse_count += 1;
        let (tokens, mut diags) = ichor_lexer::lex_lossy(&doc.text);
        let (program, parse_diags) =
            ichor_parser::parse_lossy_with_module_id(&tokens, ichor_ast::ModuleId::ROOT);
        diags.extend(parse_diags);

        let mut imports = Vec::new();
        let mut mod_decls = Vec::new();
        collect_item_imports(&program.items, &mut imports, &mut mod_decls);
        let folding_ranges = compute_folding_ranges(&doc.text, &doc.line_index, &program);

        let parsed = ParsedFile {
            content_hash: doc.content_hash,
            tokens,
            program,
            lex_parse_diagnostics: diags,
            imports,
            mod_decls,
            folding_ranges,
        };
        let exports = FileExports::from_program(parsed.content_hash, &parsed.program);
        self.exports_cache.insert(uri.to_string(), exports);
        self.parse_cache.insert(uri.to_string(), parsed.clone());
        Some(parsed)
    }

    /// Returns the cached lightweight per-file export table derived from `ParsedFile`
    /// without running workspace typechecking.
    pub fn file_exports(&mut self, uri: &str) -> Option<FileExports> {
        if !self.ensure_loaded(uri) {
            return None;
        }
        let content_hash = self.documents.get(uri)?.content_hash;
        if let Some(cached) = self.exports_cache.get(uri) {
            if cached.content_hash == content_hash {
                return Some(cached.clone());
            }
        }
        let parsed = self.parsed_file(uri)?;
        if let Some(cached) = self.exports_cache.get(uri) {
            if cached.content_hash == parsed.content_hash {
                return Some(cached.clone());
            }
        }
        let exports = FileExports::from_program(parsed.content_hash, &parsed.program);
        self.exports_cache.insert(uri.to_string(), exports.clone());
        Some(exports)
    }

    /// Resolves an `import`, `use`, or `mod` path relative to `current_uri`, `PackageGraph`
    /// dependencies, workspace roots, or trusted `std/` discovery.
    pub fn resolve_import_uri(
        &mut self,
        current_uri: &str,
        module_path: &[String],
        span: Span,
    ) -> Result<String, Diagnostic> {
        let cur_path = uri_to_path(current_uri).unwrap_or_else(|| PathBuf::from(current_uri));
        let graph = self.package_graph_for_path(&cur_path);
        resolve_module_path_flexible(
            &cur_path,
            module_path,
            span,
            graph.as_ref(),
            &self.workspace_roots,
            &self.documents,
        )
        .map(|p| path_to_uri(&p))
    }

    /// Incrementally analyzes `uri` together with its transitive imports via `ichor-manifest`
    /// and `ichor-query` (`IncrementalFrontend`).
    /// Returns `Err(Cancelled)` if cancelled via `token`.
    pub fn analyze_file(
        &mut self,
        uri: &str,
        token: &CancellationToken,
    ) -> Result<Option<AnalyzedFile>, Cancelled> {
        if token.is_cancelled() {
            return Err(Cancelled);
        }
        if !self.ensure_loaded(uri) {
            return Ok(None);
        }

        let Some(root_parsed) = self.parsed_file(uri) else {
            return Ok(None);
        };

        if token.is_cancelled() {
            return Err(Cancelled);
        }

        let entry_path = uri_to_path(uri).unwrap_or_else(|| PathBuf::from(uri));
        let entry_canon = std::fs::canonicalize(&entry_path).unwrap_or_else(|_| entry_path.clone());
        let graph = self.package_graph_for_path(&entry_path);

        // Ensure the entry document is mirrored in the frontend overlay if it is in memory.
        if let Some(doc) = self.documents.get(uri) {
            if doc.is_open {
                self.frontend
                    .set_source_overlay(&entry_path, doc.text.clone());
            }
        }

        let workspace_roots = self.workspace_roots.clone();
        let docs_snapshot = self.documents.clone();
        let graph_ref = graph.as_ref();
        let resolver = |cur_file: &Path, mod_path: &[String], span: Span| {
            resolve_module_path_flexible(
                cur_file,
                mod_path,
                span,
                graph_ref,
                &workspace_roots,
                &docs_snapshot,
            )
        };

        let discovery = self
            .frontend
            .discover_module_graph(&entry_path, &resolver);

        if token.is_cancelled() {
            return Err(Cancelled);
        }

        let mut dep_uris: Vec<String> = Vec::new();
        for mod_file in &discovery.module_files {
            let mod_canon = std::fs::canonicalize(mod_file).unwrap_or_else(|_| mod_file.clone());
            if mod_canon == entry_canon {
                continue;
            }
            let dep_uri = path_to_uri(&mod_canon);
            if !dep_uris.contains(&dep_uri) {
                self.ensure_loaded(&dep_uri);
                dep_uris.push(dep_uri);
            }
        }

        // Map direct imports, `use`, and external `mod` declarations in the root file to their URIs.
        let mut resolved_imports: HashMap<Vec<String>, String> = HashMap::new();
        for (mod_path, span) in &root_parsed.imports {
            if let Ok(target_path) = resolver(&entry_path, mod_path, *span) {
                let target_canon = std::fs::canonicalize(&target_path).unwrap_or(target_path);
                let target_uri = path_to_uri(&target_canon);
                self.ensure_loaded(&target_uri);
                resolved_imports.insert(mod_path.clone(), target_uri);
            }
        }
        for (mod_name, span) in &root_parsed.mod_decls {
            let seg = vec![mod_name.clone()];
            if let Ok(target_path) = resolver(&entry_path, &seg, *span) {
                let target_canon = std::fs::canonicalize(&target_path).unwrap_or(target_path);
                let target_uri = path_to_uri(&target_canon);
                self.ensure_loaded(&target_uri);
                resolved_imports.insert(seg, target_uri);
            }
        }

        let mut import_diags = discovery.entry_import_diagnostics;
        import_diags.extend(discovery.cycle_diagnostics);

        // Compute dependency fingerprint across all transitive files + root
        let mut fp = root_parsed.content_hash;
        for dep_uri in &dep_uris {
            let dep_hash = if let Some(doc) = self.documents.get(dep_uri) {
                doc.content_hash
            } else if let Some(p) = uri_to_path(dep_uri) {
                self.frontend
                    .read_source(&p)
                    .map(|s| hash_str(&s))
                    .unwrap_or(0)
            } else {
                0
            };
            fp = fp.wrapping_mul(0x100000001b3) ^ dep_hash;
        }
        for d in &import_diags {
            fp = fp.wrapping_mul(0x100000001b3) ^ hash_str(&d.message);
        }

        if let Some(cached) = self.analysis_cache.get(uri) {
            if cached.dep_fingerprint == fp {
                return Ok(Some(cached.clone()));
            }
        }

        self.analyze_count += 1;

        // Build merged Program with distinct ModuleIds for imported files,
        // keeping the root file's parsed AST & module-local expression IDs intact (ModuleId::ROOT).
        let mut merged_items: Vec<Item> = Vec::new();
        let mut item_mask: Vec<bool> = Vec::new();
        let mut dep_fn_spans: HashMap<(String, Span), String> = HashMap::new();

        for (dep_idx, dep_uri) in dep_uris.iter().enumerate() {
            if token.is_cancelled() {
                return Err(Cancelled);
            }
            let dep_text = if let Some(doc) = self.documents.get(dep_uri) {
                Some(doc.text.clone())
            } else if let Some(p) = uri_to_path(dep_uri) {
                self.frontend.read_source(&p).ok()
            } else {
                None
            };
            if let Some(src) = dep_text {
                let (dep_tokens, _) = ichor_lexer::lex_lossy(&src);
                let dep_mod_id = ichor_ast::ModuleId((dep_idx as u32) + 1);
                let (dep_prog, _) =
                    ichor_parser::parse_lossy_with_module_id(&dep_tokens, dep_mod_id);
                for it in dep_prog.items {
                    match it {
                        Item::Import(_) => {}
                        Item::Mod(m) if m.items.is_none() => {}
                        other => {
                            if let Item::Function(ref f) = other {
                                dep_fn_spans
                                    .insert((f.name.clone(), f.span), dep_uri.clone());
                            }
                            merged_items.push(other);
                            item_mask.push(false);
                        }
                    }
                }
            }
        }

        let mut root_fn_spans: std::collections::HashSet<(String, Span)> =
            std::collections::HashSet::new();
        for it in &root_parsed.program.items {
            match it {
                Item::Import(_) => {}
                Item::Mod(m) if m.items.is_none() => {}
                other => {
                    if let Item::Function(ref f) = other {
                        root_fn_spans.insert((f.name.clone(), f.span));
                    }
                    merged_items.push(other.clone());
                    item_mask.push(true);
                }
            }
        }

        inject_builtin_prelude(&mut merged_items, &mut item_mask);

        let merged_program = Program {
            items: merged_items,
        };

        let mut diagnostics = root_parsed.lex_parse_diagnostics.clone();
        diagnostics.extend(import_diags);

        if token.is_cancelled() {
            return Err(Cancelled);
        }

        let (typed, type_diags) =
            ichor_typeck::check_program_lossy_filtered(&merged_program, &item_mask);
        diagnostics.extend(type_diags);

        if token.is_cancelled() {
            return Err(Cancelled);
        }

        let borrow_diags =
            ichor_borrowck::check_borrows_filtered(&merged_program, &typed, &item_mask);
        diagnostics.extend(borrow_diags);

        // Annotate cross-file secondary spans from imported functions when `file` was omitted.
        if !dep_fn_spans.is_empty() {
            for diag in &mut diagnostics {
                for sec in &mut diag.secondary_spans {
                    if sec.file.is_none() {
                        if let Some(rest) = sec.label.strip_prefix("function `") {
                            if let Some(end_bt) = rest.find('`') {
                                let fname = &rest[..end_bt];
                                let key = (fname.to_string(), sec.span);
                                if !root_fn_spans.contains(&key) {
                                    if let Some(dep_uri) = dep_fn_spans.get(&key) {
                                        sec.file = Some(dep_uri.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Collect lightweight export summaries for the current file and all imported dependencies
        // so `build_file_index` can qualify every symbol with its defining module URI.
        let mut exports_by_uri: HashMap<String, FileExports> = HashMap::new();
        if let Some(root_exports) = self.file_exports(uri) {
            exports_by_uri.insert(uri.to_string(), root_exports);
        }
        for dep_uri in &dep_uris {
            if !exports_by_uri.contains_key(dep_uri) {
                if let Some(ex) = self.file_exports(dep_uri) {
                    exports_by_uri.insert(dep_uri.clone(), ex);
                }
            }
        }
        for target_uri in resolved_imports.values() {
            if !exports_by_uri.contains_key(target_uri) {
                if let Some(ex) = self.file_exports(target_uri) {
                    exports_by_uri.insert(target_uri.clone(), ex);
                }
            }
        }

        let is_external = self.is_external_uri(uri);
        let index = build_file_index(
            uri,
            &root_parsed.program,
            &root_parsed.tokens,
            &typed,
            is_external,
            &resolved_imports,
            &exports_by_uri,
        );

        let analyzed = AnalyzedFile {
            uri: uri.to_string(),
            dep_fingerprint: fp,
            typed,
            diagnostics,
            index,
            resolved_imports,
        };
        self.analysis_cache.insert(uri.to_string(), analyzed.clone());
        Ok(Some(analyzed))
    }

    /// Returns all known URIs (open documents + scanned workspace files) in deterministic order.
    pub fn all_uris(&self) -> Vec<String> {
        let mut uris: Vec<String> = self.documents.keys().cloned().collect();
        uris.sort();
        uris
    }

    /// Returns all workspace URIs that define or import (directly or transitively) `target_uri`.
    /// Uses cached `ParsedFile` imports without running full workspace typechecking on unrelated files.
    pub fn candidate_uris_for_module(&mut self, target_uri: &str) -> Vec<String> {
        let all = self.all_uris();
        // Build reverse adjacency map: imported_uri -> Vec<importer_uri>
        let mut reverse_deps: HashMap<String, Vec<String>> = HashMap::new();
        for u in &all {
            let Some(parsed) = self.parsed_file(u) else {
                continue;
            };
            let cur_path = uri_to_path(u).unwrap_or_else(|| PathBuf::from(u));
            let graph = self.package_graph_for_path(&cur_path);
            let mut direct_targets: Vec<String> = Vec::new();
            for (mod_path, span) in &parsed.imports {
                if let Ok(resolved) = resolve_module_path_flexible(
                    &cur_path,
                    mod_path,
                    *span,
                    graph.as_ref(),
                    &self.workspace_roots,
                    &self.documents,
                ) {
                    let canon = std::fs::canonicalize(&resolved).unwrap_or(resolved);
                    let dep_uri = path_to_uri(&canon);
                    if !direct_targets.contains(&dep_uri) {
                        direct_targets.push(dep_uri);
                    }
                }
            }
            for (mod_name, span) in &parsed.mod_decls {
                let seg = vec![mod_name.clone()];
                if let Ok(resolved) = resolve_module_path_flexible(
                    &cur_path,
                    &seg,
                    *span,
                    graph.as_ref(),
                    &self.workspace_roots,
                    &self.documents,
                ) {
                    let canon = std::fs::canonicalize(&resolved).unwrap_or(resolved);
                    let dep_uri = path_to_uri(&canon);
                    if !direct_targets.contains(&dep_uri) {
                        direct_targets.push(dep_uri);
                    }
                }
            }
            for dep in direct_targets {
                reverse_deps.entry(dep).or_default().push(u.clone());
            }
        }

        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        visited.insert(target_uri.to_string());
        queue.push_back(target_uri.to_string());
        while let Some(cur) = queue.pop_front() {
            if let Some(importers) = reverse_deps.get(&cur) {
                for imp in importers {
                    if visited.insert(imp.clone()) {
                        queue.push_back(imp.clone());
                    }
                }
            }
        }

        let mut result: Vec<String> = visited.into_iter().collect();
        result.sort();
        result
    }

    /// Searches for the defining `SymbolDef` of `key`, preferring direct lookup in the defining URI
    /// encoded in `SymbolKey` before using any fallback search.
    pub fn find_definition(
        &mut self,
        origin_uri: &str,
        key: &SymbolKey,
        token: &CancellationToken,
    ) -> Result<Option<SymbolDef>, Cancelled> {
        if key.is_builtin() {
            return Ok(None);
        }

        let matches_key = |def: &SymbolDef| -> bool {
            if &def.key == key {
                return true;
            }
            // Allow type references (`SymbolKey::Struct`) to match `Enum`, `TypeAlias`, or `Trait`
            // definitions in the same module (or any module when unresolved, e.g. auto-import).
            if let SymbolKey::Struct {
                module: target_mod,
                name: target_name,
            } = key
            {
                return match &def.key {
                    SymbolKey::Struct { module, name }
                    | SymbolKey::Enum { module, name }
                    | SymbolKey::TypeAlias { module, name }
                    | SymbolKey::Trait { module, name } => {
                        name == target_name
                            && (module == target_mod || target_mod.is_unresolved())
                    }
                    _ => false,
                };
            }
            // Allow unresolved function keys (e.g. E0227 auto-import code actions) to match any defining module.
            if let SymbolKey::Function {
                module: target_mod,
                name: target_name,
            } = key
            {
                if target_mod.is_unresolved() {
                    if let SymbolKey::Function { name, .. } = &def.key {
                        return name == target_name;
                    }
                }
            }
            false
        };

        // 0. Direct lookup in the defining URI encoded in `SymbolKey`.
        if let Some(target_uri) = key.defining_uri() {
            if let Some(analyzed) = self.analyze_file(target_uri, token)? {
                if let Some(def) = analyzed.index.defs.iter().find(|d| matches_key(d)) {
                    return Ok(Some(def.clone()));
                }
            }
            // Methods may be defined in an `impl` block in another file (e.g. origin or its imports).
            if matches!(key, SymbolKey::Method { .. }) && origin_uri != target_uri {
                if let Some(analyzed) = self.analyze_file(origin_uri, token)? {
                    if let Some(def) = analyzed.index.defs.iter().find(|d| matches_key(d)) {
                        return Ok(Some(def.clone()));
                    }
                    let imported_uris: Vec<String> =
                        analyzed.resolved_imports.values().cloned().collect();
                    for dep_uri in imported_uris {
                        if dep_uri == target_uri {
                            continue;
                        }
                        if let Some(dep_analyzed) = self.analyze_file(&dep_uri, token)? {
                            if let Some(def) =
                                dep_analyzed.index.defs.iter().find(|d| matches_key(d))
                            {
                                return Ok(Some(def.clone()));
                            }
                        }
                    }
                }
            }
            return Ok(None);
        }

        // Fallback search for `ModuleScope::Unresolved` (e.g. auto-import quickfixes or incomplete buffers):
        // 1. Check origin file first
        if let Some(analyzed) = self.analyze_file(origin_uri, token)? {
            if let Some(def) = analyzed.index.defs.iter().find(|d| matches_key(d)) {
                return Ok(Some(def.clone()));
            }
            // 2. Check imported files
            let imported_uris: Vec<String> = analyzed.resolved_imports.values().cloned().collect();
            for dep_uri in imported_uris {
                if let Some(dep_analyzed) = self.analyze_file(&dep_uri, token)? {
                    if let Some(def) = dep_analyzed.index.defs.iter().find(|d| matches_key(d)) {
                        return Ok(Some(def.clone()));
                    }
                }
            }
        }

        // 3. Check all workspace files
        for uri in self.all_uris() {
            if uri == origin_uri {
                continue;
            }
            if let Some(analyzed) = self.analyze_file(&uri, token)? {
                if let Some(def) = analyzed.index.defs.iter().find(|d| matches_key(d)) {
                    return Ok(Some(def.clone()));
                }
            }
        }

        Ok(None)
    }

    /// Collects all method `SymbolDef`s implemented for `type_name` across the current file,
    /// its imports, and the workspace (used for dot-method completion).
    pub fn find_methods_for_type(
        &mut self,
        origin_uri: &str,
        type_name: &str,
        token: &CancellationToken,
    ) -> Result<Vec<SymbolDef>, Cancelled> {
        let mut methods: Vec<SymbolDef> = Vec::new();
        let mut seen_names = std::collections::HashSet::new();

        let mut candidate_uris = vec![origin_uri.to_string()];
        if let Some(analyzed) = self.analyze_file(origin_uri, token)? {
            for dep_uri in analyzed.resolved_imports.values() {
                if !candidate_uris.contains(dep_uri) {
                    candidate_uris.push(dep_uri.clone());
                }
            }
        }
        for uri in self.all_uris() {
            if !candidate_uris.contains(&uri) {
                candidate_uris.push(uri);
            }
        }

        for uri in candidate_uris {
            if token.is_cancelled() {
                return Err(Cancelled);
            }
            let Some(analyzed) = self.analyze_file(&uri, token)? else {
                continue;
            };
            for def in &analyzed.index.defs {
                if let SymbolKey::Method {
                    type_name: ref tn,
                    method_name: ref mn,
                    ..
                } = def.key
                {
                    if tn == type_name && seen_names.insert(mn.clone()) {
                        methods.push(def.clone());
                    }
                }
            }
        }

        methods.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(methods)
    }

    /// Discovers candidate module segment names for `import <prefix>::` / `use <prefix>::` completion.
    pub fn discover_import_segments(&self, current_uri: &str, prefix: &[String]) -> Vec<(String, bool)> {
        let mut found: HashMap<String, bool> = HashMap::new(); // name -> is_module_file
        let mut search_roots: Vec<PathBuf> = Vec::new();

        if prefix.first().map(|s| s.as_str()) == Some("std") {
            if let Some(std_root) = locate_trusted_std_dir() {
                let mut dir = std_root;
                for seg in &prefix[1..] {
                    dir.push(seg);
                }
                collect_dir_segments(&dir, &mut found);
            }
        } else if prefix.is_empty() && locate_trusted_std_dir().is_some() {
            found.entry("std".to_string()).or_insert(false);
        }

        if let Some(cur_path) = uri_to_path(current_uri) {
            if let Some(p) = cur_path.parent() {
                search_roots.push(p.to_path_buf());
            }
        }
        for r in &self.workspace_roots {
            search_roots.push(r.clone());
        }
        if let Ok(std_root) = std::env::var("ICHOR_STD_PATH") {
            search_roots.push(PathBuf::from(std_root));
        }
        if let Ok(cwd) = std::env::current_dir() {
            search_roots.push(cwd);
        }

        for root in search_roots {
            let mut dir = root;
            for seg in prefix {
                dir.push(seg);
            }
            collect_dir_segments(&dir, &mut found);
        }

        // Also expose direct dependency package names from loaded PackageGraphs when prefix is empty
        if prefix.is_empty() {
            for graph in self.package_graphs.values() {
                for pkg in graph.packages.values() {
                    if !pkg.is_root {
                        found.entry(pkg.name.clone()).or_insert(true);
                    }
                }
            }
        }

        let mut list: Vec<(String, bool)> = found.into_iter().collect();
        list.sort_by(|a, b| a.0.cmp(&b.0));
        list
    }
}

/// Prepends built-in `Option<T>` and `Result<T, E>` enums unless already declared in `items`.
fn inject_builtin_prelude(
    items: &mut Vec<Item>,
    item_mask: &mut Vec<bool>,
) {
    let has_option = items
        .iter()
        .any(|it| matches!(it, Item::Enum(e) if e.name == "Option"));
    let has_result = items
        .iter()
        .any(|it| matches!(it, Item::Enum(e) if e.name == "Result"));
    if has_option && has_result {
        return;
    }
    let (tokens, _) = ichor_lexer::lex_lossy(BUILTIN_PRELUDE_SRC);
    let (prelude_prog, _) =
        ichor_parser::parse_lossy_with_module_id(&tokens, ichor_ast::ModuleId::PRELUDE);

    let mut to_prepend = Vec::new();
    for item in prelude_prog.items {
        if let Item::Enum(ref e) = item {
            if (e.name == "Option" && has_option) || (e.name == "Result" && has_result) {
                continue;
            }
        }
        to_prepend.push(item);
    }
    if to_prepend.is_empty() {
        return;
    }
    let count = to_prepend.len();
    let old_items = std::mem::take(items);
    *items = to_prepend;
    items.extend(old_items);

    let old_mask = std::mem::take(item_mask);
    item_mask.resize(count, false);
    item_mask.extend(old_mask);
}

fn candidate_exists(candidate: &Path, docs: &HashMap<String, DocumentState>) -> bool {
    if candidate.is_file() {
        return true;
    }
    docs.contains_key(&path_to_uri(candidate))
}

fn collect_item_imports(
    items: &[Item],
    imports: &mut Vec<(Vec<String>, Span)>,
    mod_decls: &mut Vec<(String, Span)>,
) {
    for it in items {
        match it {
            Item::Import(imp) => {
                collect_import_paths(&[], imp, imports);
            }
            Item::Mod(m) => {
                if let Some(sub) = &m.items {
                    collect_item_imports(sub, imports, mod_decls);
                } else {
                    mod_decls.push((m.name.clone(), m.span));
                }
            }
            _ => {}
        }
    }
}

fn collect_import_paths(
    prefix: &[String],
    decl: &ImportDecl,
    out: &mut Vec<(Vec<String>, Span)>,
) {
    let mut full_path = prefix.to_vec();
    full_path.extend(decl.path.iter().cloned());
    if !full_path.is_empty() {
        out.push((full_path.clone(), decl.span));
    }
    if let ImportKind::Group(children) = &decl.kind {
        for child in children {
            collect_import_paths(&full_path, child, out);
        }
    }
}

/// Resolves an `import`, `use`, or `mod` path flexibly, matching `ichor-driver`:
/// tries progressively shorter prefixes from `module_path.len()` down to 1 so
/// `use module::Symbol` and `use module::inline_mod::Symbol` both resolve to `module.ichor`.
fn resolve_module_path_flexible(
    current_file: &Path,
    module_path: &[String],
    span: Span,
    graph: Option<&PackageGraph>,
    workspace_roots: &[PathBuf],
    docs: &HashMap<String, DocumentState>,
) -> Result<PathBuf, Diagnostic> {
    for prefix_len in (1..=module_path.len()).rev() {
        if let Ok(p) = resolve_module_path_exact(
            current_file,
            &module_path[..prefix_len],
            span,
            graph,
            workspace_roots,
            docs,
        ) {
            return Ok(p);
        }
    }
    resolve_module_path_exact(
        current_file,
        module_path,
        span,
        graph,
        workspace_roots,
        docs,
    )
}

fn resolve_module_path_exact(
    current_file: &Path,
    module_path: &[String],
    span: Span,
    graph: Option<&PackageGraph>,
    workspace_roots: &[PathBuf],
    docs: &HashMap<String, DocumentState>,
) -> Result<PathBuf, Diagnostic> {
    if module_path.is_empty() {
        return Err(Diagnostic::error("E0120", "empty import path", span));
    }

    // Strict canonical provenance for `std::` imports via trusted `std/` root discovery
    if module_path.first().map(|s| s.as_str()) == Some("std") {
        let tail = &module_path[1..];
        let mut stripped = PathBuf::new();
        let mut valid_segments = !tail.is_empty();
        for seg in tail {
            if seg.is_empty()
                || seg == "."
                || seg == ".."
                || seg.contains('/')
                || seg.contains('\\')
            {
                valid_segments = false;
                break;
            }
            stripped.push(seg);
        }
        let mut stripped_mod = stripped.clone();
        stripped_mod.push("mod");
        stripped_mod.set_extension(SOURCE_EXTENSION);
        stripped.set_extension(SOURCE_EXTENSION);

        if valid_segments {
            if let Some(trusted_std_root) = locate_trusted_std_dir() {
                for candidate in [
                    trusted_std_root.join(&stripped),
                    trusted_std_root.join(&stripped_mod),
                ] {
                    if candidate.is_file() {
                        if let Ok(canon) = std::fs::canonicalize(&candidate) {
                            if canon.starts_with(&trusted_std_root) {
                                return Ok(canon);
                            }
                        }
                    }
                }
            }
        }

        return Err(Diagnostic::error(
            "E0121",
            format!(
                "cannot resolve standard library module `{}` in trusted `std/` root",
                module_path.join("::"),
            ),
            span,
        ));
    }

    // 0. Check declared package dependencies in the active PackageGraph (`ichor.toml`)
    if let Some(g) = graph {
        if let Some(dep_file) = g.resolve_dependency_import(current_file, module_path) {
            return Ok(dep_file);
        }
    }

    let mut rel = PathBuf::new();
    for seg in module_path {
        rel.push(seg);
    }
    let mut rel_mod = rel.clone();
    rel_mod.push("mod");
    rel_mod.set_extension(SOURCE_EXTENSION);
    rel.set_extension(SOURCE_EXTENSION);

    // 1. Check relative to current file's directory and ancestor directories (both `<m>.ichor` and `<m>/mod.ichor`)
    let mut dir_opt = current_file.parent();
    while let Some(dir) = dir_opt {
        let candidate = dir.join(&rel);
        if candidate_exists(&candidate, docs) {
            return Ok(candidate);
        }
        let candidate_mod = dir.join(&rel_mod);
        if candidate_exists(&candidate_mod, docs) {
            return Ok(candidate_mod);
        }
        dir_opt = dir.parent();
    }

    // 2. Check workspace roots
    for root in workspace_roots {
        let candidate = root.join(&rel);
        if candidate_exists(&candidate, docs) {
            return Ok(candidate);
        }
        let candidate_mod = root.join(&rel_mod);
        if candidate_exists(&candidate_mod, docs) {
            return Ok(candidate_mod);
        }
    }

    // 3. Check ICHOR_STD_PATH
    if let Ok(std_root) = std::env::var("ICHOR_STD_PATH") {
        let candidate = PathBuf::from(&std_root).join(&rel);
        if candidate.is_file() {
            return Ok(candidate);
        }
        let candidate_mod = PathBuf::from(&std_root).join(&rel_mod);
        if candidate_mod.is_file() {
            return Ok(candidate_mod);
        }
    }

    // 4. Check relative to current working directory and ancestors
    if let Ok(cwd) = std::env::current_dir() {
        let mut dir_opt: Option<&Path> = Some(&cwd);
        while let Some(dir) = dir_opt {
            let candidate = dir.join(&rel);
            if candidate.is_file() {
                return Ok(candidate);
            }
            let candidate_mod = dir.join(&rel_mod);
            if candidate_mod.is_file() {
                return Ok(candidate_mod);
            }
            dir_opt = dir.parent();
        }
    }

    // 5. Check relative to executable ancestors
    if let Ok(exe) = std::env::current_exe() {
        let mut dir_opt = exe.parent();
        while let Some(dir) = dir_opt {
            let candidate = dir.join(&rel);
            if candidate.is_file() {
                return Ok(candidate);
            }
            let candidate_mod = dir.join(&rel_mod);
            if candidate_mod.is_file() {
                return Ok(candidate_mod);
            }
            dir_opt = dir.parent();
        }
    }

    Err(Diagnostic::error(
        "E0121",
        format!(
            "cannot resolve module `{}` (looked for `{}`)",
            module_path.join("::"),
            rel.display()
        ),
        span,
    ))
}

fn collect_dir_segments(dir: &Path, out: &mut HashMap<String, bool>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                if !name.starts_with('.') && name != "target" && name != "node_modules" {
                    let has_mod = path.join(format!("mod.{}", SOURCE_EXTENSION)).is_file();
                    out.entry(name.to_string()).or_insert(has_mod);
                }
            }
        } else if path.extension().and_then(|s| s.to_str()) == Some(SOURCE_EXTENSION) {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if stem != "mod" {
                    out.insert(stem.to_string(), true);
                }
            }
        }
    }
}
