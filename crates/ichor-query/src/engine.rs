use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};

use ichor_span::Diagnostic;

use crate::fingerprint::Fingerprint;

/// Monotonically increasing revision number for the red-green query database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Revision(pub u64);

impl Revision {
    pub const ZERO: Revision = Revision(0);

    pub fn next(self) -> Revision {
        Revision(self.0.saturating_add(1))
    }
}

/// Stable identifier for a `.ichor` module within a query session / disk cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(pub u32);

/// Every pure frontend compilation stage modeled as an addressable query.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QueryKey {
    /// Input query: reads `.ichor` source text and computes its content fingerprint.
    FileSource(ModuleId),
    /// Lexes a module's source into tokens and lex diagnostics.
    LexModule(ModuleId),
    /// Parses a module's tokens into its AST and parse diagnostics.
    ParseModule(ModuleId),
    /// Resolves `import` declarations to target `ModuleId`s.
    ModuleImports(ModuleId),
    /// Extracts a module's exported signatures (structs, fn headers, extern fns, statics, trait impls)
    /// WITHOUT function bodies, enabling early cutoff on body-only edits.
    ModuleSignature(ModuleId),
    /// Resolves all visible types, functions, statics, and trait impls for a module and its
    /// transitive imports, checking for duplicate definitions and circular struct type cycles.
    NameResolution(ModuleId),
    /// Resolves symbols scoped to a single module and its transitive imports, depending only on
    /// `ModuleImports(m)` and `ModuleSignature(m)` for that transitive closure.
    ModuleNameResolution(ModuleId),
    /// Extracts a single function's AST and computes its semantic body fingerprint.
    FnBodyAst(ModuleId, String),
    /// Type-checks and borrow-checks a single function body against `ModuleNameResolution(ModuleId)`.
    TypecheckFnBody(ModuleId, String),
    /// Type-checks all `static` initializers in a module.
    TypecheckModuleStatics(ModuleId),
}

/// Memoized metadata for a single query in the red-green dependency graph.
#[derive(Debug, Clone)]
pub struct MemoMeta {
    pub value_fingerprint: Fingerprint,
    pub verified_at: Revision,
    pub changed_at: Revision,
    pub dependencies: Vec<QueryKey>,
    pub diagnostics: Vec<Diagnostic>,
    /// Auxiliary byte offset (e.g., `FnDef.span.start`) used to invalidate cached non-empty
    /// diagnostics when preceding edits shift source byte offsets.
    pub extra_span_start: usize,
}

/// Error returned when a cyclic query dependency is detected at runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryCycleError {
    pub cycle: Vec<QueryKey>,
}

/// Execution telemetry for a query session, used for verification and profiling.
#[derive(Debug, Clone, Default)]
pub struct QueryStats {
    pub executed: usize,
    pub green_hits: usize,
    pub early_cutoffs: usize,
    pub disk_cache_loaded: bool,
    pub disk_cache_fallback: bool,
    pub reexecuted_queries: Vec<QueryKey>,
}

impl QueryStats {
    /// Returns all `TypecheckFnBody` queries that actually re-executed during this session.
    pub fn reexecuted_typecheck_fns(&self) -> Vec<(ModuleId, String)> {
        self.reexecuted_queries
            .iter()
            .filter_map(|k| match k {
                QueryKey::TypecheckFnBody(m, name) => Some((*m, name.clone())),
                _ => None,
            })
            .collect()
    }

    /// Returns all `ParseModule` queries that actually re-executed during this session.
    pub fn reexecuted_parses(&self) -> Vec<ModuleId> {
        self.reexecuted_queries
            .iter()
            .filter_map(|k| match k {
                QueryKey::ParseModule(m) => Some(*m),
                _ => None,
            })
            .collect()
    }
}

struct ActiveFrame {
    key: QueryKey,
    deps: Vec<QueryKey>,
}

thread_local! {
    static ACTIVE_STACK: RefCell<Vec<ActiveFrame>> = const { RefCell::new(Vec::new()) };
}

struct FrameGuard;

impl Drop for FrameGuard {
    fn drop(&mut self) {
        ACTIVE_STACK.with(|stack| {
            let _ = stack.borrow_mut().pop();
        });
    }
}

/// Thread-safe red-green query runtime.
///
/// Tracks query memos, dependency edges, revisions, early cutoffs, and per-thread active stacks
/// for cycle detection and dependency recording across parallel worker threads.
pub struct QueryRuntime {
    revision: RwLock<Revision>,
    memos: RwLock<HashMap<QueryKey, MemoMeta>>,
    stats: Mutex<QueryStats>,
    dirty: AtomicBool,
}

impl Default for QueryRuntime {
    fn default() -> Self {
        Self::new(Revision(1))
    }
}

impl QueryRuntime {
    pub fn new(initial_revision: Revision) -> Self {
        Self {
            revision: RwLock::new(initial_revision),
            memos: RwLock::new(HashMap::new()),
            stats: Mutex::new(QueryStats::default()),
            dirty: AtomicBool::new(true),
        }
    }

    pub fn from_loaded_memos(
        revision: Revision,
        memos: HashMap<QueryKey, MemoMeta>,
        disk_cache_loaded: bool,
        disk_cache_fallback: bool,
    ) -> Self {
        let mut stats = QueryStats::default();
        stats.disk_cache_loaded = disk_cache_loaded;
        stats.disk_cache_fallback = disk_cache_fallback;
        Self {
            revision: RwLock::new(revision),
            memos: RwLock::new(memos),
            stats: Mutex::new(stats),
            dirty: AtomicBool::new(false),
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Relaxed)
    }

    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn clear_dirty(&self) {
        self.dirty.store(false, Ordering::Relaxed);
    }

    pub fn current_revision(&self) -> Revision {
        *self.revision.read().unwrap()
    }

    pub fn bump_revision(&self) -> Revision {
        let mut rev = self.revision.write().unwrap();
        *rev = rev.next();
        let next = *rev;
        let mut st = self.stats.lock().unwrap();
        st.executed = 0;
        st.green_hits = 0;
        st.early_cutoffs = 0;
        st.reexecuted_queries.clear();
        next
    }

    pub fn get_memo(&self, key: &QueryKey) -> Option<MemoMeta> {
        self.memos.read().unwrap().get(key).cloned()
    }

    pub fn snapshot_memos(&self) -> HashMap<QueryKey, MemoMeta> {
        self.memos.read().unwrap().clone()
    }

    pub fn snapshot_stats(&self) -> QueryStats {
        let mut st = self.stats.lock().unwrap().clone();
        st.reexecuted_queries.sort();
        st
    }

    pub fn mark_disk_cache_fallback(&self) {
        let mut st = self.stats.lock().unwrap();
        st.disk_cache_fallback = true;
    }

    /// Records a dependency edge from the currently executing query (on this thread) to `dep`.
    pub fn record_dependency(dep: QueryKey) {
        ACTIVE_STACK.with(|stack| {
            let mut s = stack.borrow_mut();
            if let Some(top) = s.last_mut() {
                if !top.deps.contains(&dep) {
                    top.deps.push(dep);
                }
            }
        });
    }

    /// Runs `f` inside a tracked query frame on the current thread, detecting cyclic query
    /// dependencies before execution and returning the ordered list of dependencies read.
    pub fn with_query_frame<T>(
        key: QueryKey,
        f: impl FnOnce() -> Result<T, QueryCycleError>,
    ) -> Result<(T, Vec<QueryKey>), QueryCycleError> {
        ACTIVE_STACK.with(|stack| {
            let mut s = stack.borrow_mut();
            if let Some(pos) = s.iter().position(|frame| frame.key == key) {
                let mut cycle: Vec<QueryKey> = s[pos..].iter().map(|fr| fr.key.clone()).collect();
                cycle.push(key.clone());
                return Err(QueryCycleError { cycle });
            }
            s.push(ActiveFrame {
                key,
                deps: Vec::new(),
            });
            Ok(())
        })?;

        let _guard = FrameGuard;
        let result = f()?;

        let deps = ACTIVE_STACK.with(|stack| {
            stack
                .borrow()
                .last()
                .map(|fr| fr.deps.clone())
                .unwrap_or_default()
        });
        Ok((result, deps))
    }

    /// Red-green verification: attempts to prove `key` is unchanged (green) at `current_revision`
    /// without re-executing it, by recursively verifying each recorded dependency.
    ///
    /// Returns:
    /// - `Ok(Some(changed_at))` if `key` is verified **Green** (no re-execution needed).
    /// - `Ok(None)` if `key` is **Red** or not yet cached (caller must re-execute).
    pub fn try_mark_green<F>(
        &self,
        key: &QueryKey,
        verify_dep: &F,
    ) -> Result<Option<Revision>, QueryCycleError>
    where
        F: Fn(&QueryKey) -> Result<Revision, QueryCycleError>,
    {
        let cur_rev = self.current_revision();
        let memo = {
            let guard = self.memos.read().unwrap();
            match guard.get(key) {
                Some(m) => m.clone(),
                None => return Ok(None),
            }
        };

        if memo.verified_at == cur_rev {
            Self::record_dependency(key.clone());
            return Ok(Some(memo.changed_at));
        }

        // Input queries (no dependencies) are verified by their caller directly.
        if matches!(key, QueryKey::FileSource(_)) {
            return Ok(None);
        }

        // Check every recorded dependency in order.
        for dep in &memo.dependencies {
            let dep_changed_at = verify_dep(dep)?;
            if dep_changed_at > memo.verified_at {
                // At least one input actually changed since we were last verified -> RED.
                return Ok(None);
            }
        }

        // All dependencies are unchanged since `memo.verified_at` -> mark GREEN!
        {
            let mut guard = self.memos.write().unwrap();
            if let Some(m) = guard.get_mut(key) {
                m.verified_at = cur_rev;
            }
        }
        {
            let mut st = self.stats.lock().unwrap();
            st.green_hits += 1;
        }
        Self::record_dependency(key.clone());
        Ok(Some(memo.changed_at))
    }

    /// Commits a freshly executed query result to the memo table, applying **early cutoff**:
    /// if the newly computed `value_fingerprint` matches the previous memo's fingerprint,
    /// `changed_at` is preserved so downstream dependents stay green.
    pub fn record_execution(
        &self,
        key: QueryKey,
        value_fingerprint: Fingerprint,
        dependencies: Vec<QueryKey>,
        diagnostics: Vec<Diagnostic>,
        extra_span_start: usize,
    ) -> (Revision, bool) {
        let cur_rev = self.current_revision();
        let mut guard = self.memos.write().unwrap();

        let (changed_at, early_cutoff) = if let Some(prev) = guard.get(&key) {
            if prev.value_fingerprint == value_fingerprint
                && prev.diagnostics.is_empty()
                && diagnostics.is_empty()
            {
                // Semantic output is identical -> EARLY CUTOFF!
                (prev.changed_at, true)
            } else if prev.value_fingerprint == value_fingerprint
                && prev.extra_span_start == extra_span_start
                && prev.diagnostics == diagnostics
            {
                (prev.changed_at, true)
            } else {
                (cur_rev, false)
            }
        } else {
            (cur_rev, false)
        };

        guard.insert(
            key.clone(),
            MemoMeta {
                value_fingerprint,
                verified_at: cur_rev,
                changed_at,
                dependencies,
                diagnostics,
                extra_span_start,
            },
        );
        drop(guard);
        self.dirty.store(true, Ordering::Relaxed);

        {
            let mut st = self.stats.lock().unwrap();
            st.executed += 1;
            if early_cutoff {
                st.early_cutoffs += 1;
            }
            st.reexecuted_queries.push(key.clone());
        }
        Self::record_dependency(key);
        (changed_at, early_cutoff)
    }

    /// Commits a `FileSource` input query, preserving `changed_at` when content fingerprint
    /// matches the previous revision (early cutoff at the root input).
    pub fn set_file_source_fingerprint(
        &self,
        module_id: ModuleId,
        content_fp: Fingerprint,
        diagnostics: Vec<Diagnostic>,
    ) -> (Revision, bool) {
        let key = QueryKey::FileSource(module_id);
        let cur_rev = self.current_revision();
        let mut guard = self.memos.write().unwrap();

        let (changed_at, unchanged) = if let Some(prev) = guard.get(&key) {
            if prev.value_fingerprint == content_fp && prev.diagnostics == diagnostics {
                (prev.changed_at, true)
            } else {
                (cur_rev, false)
            }
        } else {
            (cur_rev, false)
        };

        guard.insert(
            key.clone(),
            MemoMeta {
                value_fingerprint: content_fp,
                verified_at: cur_rev,
                changed_at,
                dependencies: Vec::new(),
                diagnostics,
                extra_span_start: 0,
            },
        );
        drop(guard);
        if !unchanged {
            self.dirty.store(true, Ordering::Relaxed);
        }

        {
            let mut st = self.stats.lock().unwrap();
            if unchanged {
                st.green_hits += 1;
            } else {
                st.executed += 1;
                st.reexecuted_queries.push(key.clone());
            }
        }
        Self::record_dependency(key);
        (changed_at, unchanged)
    }
}
