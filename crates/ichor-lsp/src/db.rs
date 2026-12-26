use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ichor_ast::{Item, Program};
use ichor_driver::{discover_source_files, SOURCE_EXTENSION};
use ichor_lexer::Token;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::TypedProgram;

use crate::index::{build_file_index, compute_folding_ranges, FileIndex, SymbolDef, SymbolKey};
use crate::protocol::FoldingRange;
use crate::text::{hash_str, path_to_uri, uri_to_path, LineIndex};

/// Cooperative cancellation handle checked between incremental analysis stages.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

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
    pub next_expr_id: usize,
    pub lex_parse_diagnostics: Vec<Diagnostic>,
    pub imports: Vec<(Vec<String>, Span)>,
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

/// Incremental analysis database sharing Ichor's lexer, parser, typeck, and borrowck.
#[derive(Debug, Default)]
pub struct AnalysisDb {
    pub workspace_roots: Vec<PathBuf>,
    pub documents: HashMap<String, DocumentState>,
    parse_cache: HashMap<String, ParsedFile>,
    analysis_cache: HashMap<String, AnalyzedFile>,
    pub revision: u64,
    pub parse_count: u64,
    pub analyze_count: u64,
}

impl AnalysisDb {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_workspace_roots(&mut self, roots: Vec<PathBuf>) {
        self.workspace_roots = roots
            .into_iter()
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
            .collect();
        self.scan_workspace_files();
        self.revision += 1;
        self.analysis_cache.clear();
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
        let doc = DocumentState::new(uri.to_string(), Some(version), new_text, true);
        self.documents.insert(uri.to_string(), doc);
        if changed {
            self.revision += 1;
            // Only invalidate parse cache for the edited URI; other files keep their parsed ASTs!
            self.parse_cache.remove(uri);
            self.analysis_cache.clear();
        }
    }

    pub fn close_document(&mut self, uri: &str) {
        if let Some(path) = uri_to_path(uri) {
            if let Ok(disk_text) = std::fs::read_to_string(&path) {
                self.documents.insert(
                    uri.to_string(),
                    DocumentState::new(uri.to_string(), None, disk_text, false),
                );
                self.parse_cache.remove(uri);
                self.analysis_cache.clear();
                self.revision += 1;
                return;
            }
        }
        self.documents.remove(uri);
        self.parse_cache.remove(uri);
        self.analysis_cache.clear();
        self.revision += 1;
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
            if let Ok(text) = std::fs::read_to_string(&path) {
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
        let (program, next_expr_id, parse_diags) = ichor_parser::parse_lossy_with_id_offset(&tokens, 0);
        diags.extend(parse_diags);

        let imports = program
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Import(imp) => Some((imp.path.clone(), imp.span)),
                _ => None,
            })
            .collect();
        let folding_ranges = compute_folding_ranges(&doc.text, &doc.line_index, &program);

        let parsed = ParsedFile {
            content_hash: doc.content_hash,
            tokens,
            program,
            next_expr_id,
            lex_parse_diagnostics: diags,
            imports,
            folding_ranges,
        };
        self.parse_cache.insert(uri.to_string(), parsed.clone());
        Some(parsed)
    }

    /// Resolves an `import a::b::c;` path relative to `current_uri`, workspace roots, or `ICHOR_STD_PATH`.
    pub fn resolve_import_uri(
        &self,
        current_uri: &str,
        module_path: &[String],
        span: Span,
    ) -> Result<String, Diagnostic> {
        if module_path.is_empty() {
            return Err(Diagnostic::error("E0120", "empty import path", span));
        }

        let mut rel = PathBuf::new();
        for seg in module_path {
            rel.push(seg);
        }
        rel.set_extension(SOURCE_EXTENSION);

        // 0. Check open/known in-memory documents first (supports unsaved multi-file edits)
        if let Some(cur_path) = uri_to_path(current_uri) {
            let mut dir_opt = cur_path.parent();
            while let Some(dir) = dir_opt {
                let candidate = dir.join(&rel);
                let cand_uri = path_to_uri(&candidate);
                if self.documents.contains_key(&cand_uri) || candidate.is_file() {
                    return Ok(cand_uri);
                }
                dir_opt = dir.parent();
            }
        }

        // 1. Check workspace roots
        for root in &self.workspace_roots {
            let candidate = root.join(&rel);
            let cand_uri = path_to_uri(&candidate);
            if self.documents.contains_key(&cand_uri) || candidate.is_file() {
                return Ok(cand_uri);
            }
        }

        // 2. Check ICHOR_STD_PATH
        if let Ok(std_root) = std::env::var("ICHOR_STD_PATH") {
            let candidate = PathBuf::from(&std_root).join(&rel);
            if candidate.is_file() {
                return Ok(path_to_uri(&candidate));
            }
            if module_path.first().map(|s| s.as_str()) == Some("std") {
                let mut stripped = PathBuf::new();
                for seg in &module_path[1..] {
                    stripped.push(seg);
                }
                stripped.set_extension(SOURCE_EXTENSION);
                let candidate2 = PathBuf::from(&std_root).join(&stripped);
                if candidate2.is_file() {
                    return Ok(path_to_uri(&candidate2));
                }
            }
        }

        // 3. Check relative to current working directory
        if let Ok(cwd) = std::env::current_dir() {
            let candidate = cwd.join(&rel);
            if candidate.is_file() {
                return Ok(path_to_uri(&candidate));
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

    /// Incrementally analyzes `uri` together with its transitive imports.
    /// Returns `Err(())` if cancelled via `token`.
    pub fn analyze_file(
        &mut self,
        uri: &str,
        token: &CancellationToken,
    ) -> Result<Option<AnalyzedFile>, ()> {
        if token.is_cancelled() {
            return Err(());
        }
        if !self.ensure_loaded(uri) {
            return Ok(None);
        }

        let Some(root_parsed) = self.parsed_file(uri) else {
            return Ok(None);
        };

        // Collect transitive imports in dependency order
        let mut visited: HashSet<String> = HashSet::new();
        let mut active: HashSet<String> = HashSet::new();
        let mut dep_uris: Vec<String> = Vec::new();
        let mut import_diags: Vec<Diagnostic> = Vec::new();
        let mut resolved_imports: HashMap<Vec<String>, String> = HashMap::new();

        self.collect_deps(
            uri,
            true,
            &mut visited,
            &mut active,
            &mut dep_uris,
            &mut import_diags,
            &mut resolved_imports,
            token,
        )?;

        if token.is_cancelled() {
            return Err(());
        }

        // Compute dependency fingerprint across all transitive files + root
        let mut fp = root_parsed.content_hash;
        for dep_uri in &dep_uris {
            if let Some(doc) = self.documents.get(dep_uri) {
                fp = fp.wrapping_mul(0x100000001b3) ^ doc.content_hash;
            }
        }

        if let Some(cached) = self.analysis_cache.get(uri) {
            if cached.dep_fingerprint == fp {
                return Ok(Some(cached.clone()));
            }
        }

        self.analyze_count += 1;

        // Build merged Program with exact expression-ID offsets for imported files,
        // and keep root file's parsed AST & expression IDs intact (starting at 0 for root!).
        let mut merged_items: Vec<Item> = Vec::new();
        let mut item_mask: Vec<bool> = Vec::new();
        let mut next_expr_id = root_parsed.next_expr_id;

        for dep_uri in &dep_uris {
            if token.is_cancelled() {
                return Err(());
            }
            if let Some(dep_doc) = self.documents.get(dep_uri).cloned() {
                let (dep_tokens, _) = ichor_lexer::lex_lossy(&dep_doc.text);
                let (dep_prog, updated_id, _) =
                    ichor_parser::parse_lossy_with_id_offset(&dep_tokens, next_expr_id);
                next_expr_id = updated_id;
                for it in dep_prog.items {
                    if !matches!(it, Item::Import(_)) {
                        merged_items.push(it);
                        item_mask.push(false);
                    }
                }
            }
        }

        for it in &root_parsed.program.items {
            if !matches!(it, Item::Import(_)) {
                merged_items.push(it.clone());
                item_mask.push(true);
            }
        }

        let merged_program = Program {
            items: merged_items,
        };

        let mut diagnostics = root_parsed.lex_parse_diagnostics.clone();
        diagnostics.extend(import_diags);

        if token.is_cancelled() {
            return Err(());
        }

        let (typed, type_diags) =
            ichor_typeck::check_program_lossy_filtered(&merged_program, &item_mask);
        diagnostics.extend(type_diags);

        if token.is_cancelled() {
            return Err(());
        }

        let borrow_diags =
            ichor_borrowck::check_borrows_filtered(&merged_program, &typed, &item_mask);
        diagnostics.extend(borrow_diags);

        let is_external = self.is_external_uri(uri);
        let index = build_file_index(
            uri,
            &root_parsed.program,
            &root_parsed.tokens,
            &typed,
            is_external,
            &resolved_imports,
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

    #[allow(clippy::too_many_arguments)]
    fn collect_deps(
        &mut self,
        uri: &str,
        is_root: bool,
        visited: &mut HashSet<String>,
        active: &mut HashSet<String>,
        dep_uris: &mut Vec<String>,
        root_import_diags: &mut Vec<Diagnostic>,
        root_resolved_imports: &mut HashMap<Vec<String>, String>,
        token: &CancellationToken,
    ) -> Result<(), ()> {
        if token.is_cancelled() {
            return Err(());
        }
        if visited.contains(uri) {
            return Ok(());
        }
        if active.contains(uri) {
            if is_root {
                root_import_diags.push(Diagnostic::error(
                    "E0122",
                    format!("circular module import involving `{}`", uri),
                    Span::dummy(),
                ));
            }
            return Ok(());
        }
        active.insert(uri.to_string());

        let Some(parsed) = self.parsed_file(uri) else {
            active.remove(uri);
            return Ok(());
        };

        for (mod_path, span) in parsed.imports {
            match self.resolve_import_uri(uri, &mod_path, span) {
                Ok(target_uri) => {
                    if is_root {
                        root_resolved_imports.insert(mod_path.clone(), target_uri.clone());
                    }
                    if active.contains(&target_uri) {
                        if is_root {
                            root_import_diags.push(Diagnostic::error(
                                "E0122",
                                format!("circular module import involving `{}`", target_uri),
                                span,
                            ));
                        }
                        continue;
                    }
                    self.collect_deps(
                        &target_uri,
                        false,
                        visited,
                        active,
                        dep_uris,
                        root_import_diags,
                        root_resolved_imports,
                        token,
                    )?;
                    if !dep_uris.contains(&target_uri) {
                        dep_uris.push(target_uri);
                    }
                }
                Err(diag) => {
                    if is_root {
                        root_import_diags.push(diag);
                    }
                }
            }
        }

        active.remove(uri);
        visited.insert(uri.to_string());
        Ok(())
    }

    /// Returns all known URIs (open documents + scanned workspace files) in deterministic order.
    pub fn all_uris(&self) -> Vec<String> {
        let mut uris: Vec<String> = self.documents.keys().cloned().collect();
        uris.sort();
        uris
    }

    /// Searches for the defining `SymbolDef` of `key` across the current file, its transitive
    /// imports, and all workspace files.
    pub fn find_definition(
        &mut self,
        origin_uri: &str,
        key: &SymbolKey,
        token: &CancellationToken,
    ) -> Result<Option<SymbolDef>, ()> {
        // 1. Check origin file first
        if let Some(analyzed) = self.analyze_file(origin_uri, token)? {
            if let Some(def) = analyzed.index.defs.iter().find(|d| &d.key == key) {
                return Ok(Some(def.clone()));
            }
            // 2. Check imported files
            let imported_uris: Vec<String> = analyzed.resolved_imports.values().cloned().collect();
            for dep_uri in imported_uris {
                if let Some(dep_analyzed) = self.analyze_file(&dep_uri, token)? {
                    if let Some(def) = dep_analyzed.index.defs.iter().find(|d| &d.key == key) {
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
                if let Some(def) = analyzed.index.defs.iter().find(|d| &d.key == key) {
                    return Ok(Some(def.clone()));
                }
            }
        }

        Ok(None)
    }

    /// Discovers candidate module segment names for `import <prefix>::` completion.
    pub fn discover_import_segments(&self, current_uri: &str, prefix: &[String]) -> Vec<(String, bool)> {
        let mut found: HashMap<String, bool> = HashMap::new(); // name -> is_module_file
        let mut search_roots: Vec<PathBuf> = Vec::new();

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

        let mut list: Vec<(String, bool)> = found.into_iter().collect();
        list.sort_by(|a, b| a.0.cmp(&b.0));
        list
    }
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
                    out.entry(name.to_string()).or_insert(false);
                }
            }
        } else if path.extension().and_then(|s| s.to_str()) == Some(SOURCE_EXTENSION) {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                out.insert(stem.to_string(), true);
            }
        }
    }
}
