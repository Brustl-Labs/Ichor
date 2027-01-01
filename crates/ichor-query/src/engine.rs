use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, RwLock};

pub use ichor_ast::ModuleId;
use ichor_span::Diagnostic;

use crate::fingerprint::Fingerprint;

const MEMO_SHARDS: usize = 64;
const STATS_SHARDS: usize = 16;

#[inline]
fn query_key_hash(key: &QueryKey) -> usize {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    h.finish() as usize
}

/// Monotonically increasing revision number for the red-green query database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Revision(pub u64);

impl Revision {
    pub const ZERO: Revision = Revision(0);

    pub fn next(self) -> Revision {
        Revision(self.0.saturating_add(1))
    }
}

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
    /// Lowers, type-checks, and borrow-checks a single module containing generics or inline `mod`
    /// against `ModuleNameResolution(ModuleId)` without re-parsing green modules.
    TypecheckLoweredModule(ModuleId),
}

impl QueryKey {
    /// Returns the `ModuleId` associated with this query key.
    #[inline]
    pub fn module_id(&self) -> ModuleId {
        match *self {
            QueryKey::FileSource(m)
            | QueryKey::LexModule(m)
            | QueryKey::ParseModule(m)
            | QueryKey::ModuleImports(m)
            | QueryKey::ModuleSignature(m)
            | QueryKey::NameResolution(m)
            | QueryKey::ModuleNameResolution(m)
            | QueryKey::FnBodyAst(m, _)
            | QueryKey::TypecheckFnBody(m, _)
            | QueryKey::TypecheckModuleStatics(m)
            | QueryKey::TypecheckLoweredModule(m) => m,
        }
    }

    /// Returns `true` if this query memo is persisted inside per-module shard files
    /// (`query-modules/<id>.bin`) rather than the global `query-index.bin`.
    #[inline]
    pub fn is_shard_query(&self) -> bool {
        matches!(
            self,
            QueryKey::FnBodyAst(_, _)
                | QueryKey::TypecheckFnBody(_, _)
                | QueryKey::TypecheckModuleStatics(_)
                | QueryKey::TypecheckLoweredModule(_)
        )
    }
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

    /// Returns all `TypecheckLoweredModule` queries that actually re-executed during this session.
    pub fn reexecuted_lowered_modules(&self) -> Vec<ModuleId> {
        self.reexecuted_queries
            .iter()
            .filter_map(|k| match k {
                QueryKey::TypecheckLoweredModule(m) => Some(*m),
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

struct AtomicQueryStats {
    executed: AtomicUsize,
    green_hits: AtomicUsize,
    early_cutoffs: AtomicUsize,
    disk_cache_loaded: AtomicBool,
    disk_cache_fallback: AtomicBool,
    reexecuted_shards: [Mutex<Vec<QueryKey>>; STATS_SHARDS],
}

impl AtomicQueryStats {
    fn new(disk_cache_loaded: bool, disk_cache_fallback: bool) -> Self {
        Self {
            executed: AtomicUsize::new(0),
            green_hits: AtomicUsize::new(0),
            early_cutoffs: AtomicUsize::new(0),
            disk_cache_loaded: AtomicBool::new(disk_cache_loaded),
            disk_cache_fallback: AtomicBool::new(disk_cache_fallback),
            reexecuted_shards: std::array::from_fn(|_| Mutex::new(Vec::new())),
        }
    }

    fn reset_counters(&self) {
        self.executed.store(0, Ordering::Relaxed);
        self.green_hits.store(0, Ordering::Relaxed);
        self.early_cutoffs.store(0, Ordering::Relaxed);
        for shard in &self.reexecuted_shards {
            shard.lock().unwrap().clear();
        }
    }

    #[inline]
    fn push_reexecuted(&self, hash: usize, key: QueryKey) {
        let shard = &self.reexecuted_shards[hash & (STATS_SHARDS - 1)];
        shard.lock().unwrap().push(key);
    }

    fn snapshot(&self) -> QueryStats {
        let mut reexecuted_queries = Vec::new();
        for shard in &self.reexecuted_shards {
            reexecuted_queries.extend(shard.lock().unwrap().iter().cloned());
        }
        reexecuted_queries.sort();
        QueryStats {
            executed: self.executed.load(Ordering::Relaxed),
            green_hits: self.green_hits.load(Ordering::Relaxed),
            early_cutoffs: self.early_cutoffs.load(Ordering::Relaxed),
            disk_cache_loaded: self.disk_cache_loaded.load(Ordering::Relaxed),
            disk_cache_fallback: self.disk_cache_fallback.load(Ordering::Relaxed),
            reexecuted_queries,
        }
    }
}

/// Thread-safe red-green query runtime.
///
/// Tracks query memos (sharded across 64 buckets), dependency edges, revisions, early cutoffs,
/// atomic execution counters, and per-thread active stacks for cycle detection and dependency
/// recording across parallel worker threads.
pub struct QueryRuntime {
    revision: AtomicU64,
    memos: [RwLock<HashMap<QueryKey, MemoMeta>>; MEMO_SHARDS],
    stats: AtomicQueryStats,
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
            revision: AtomicU64::new(initial_revision.0),
            memos: std::array::from_fn(|_| RwLock::new(HashMap::new())),
            stats: AtomicQueryStats::new(false, false),
            dirty: AtomicBool::new(true),
        }
    }

    pub fn from_loaded_memos(
        revision: Revision,
        memos: HashMap<QueryKey, MemoMeta>,
        disk_cache_loaded: bool,
        disk_cache_fallback: bool,
    ) -> Self {
        let mut buckets: [HashMap<QueryKey, MemoMeta>; MEMO_SHARDS] =
            std::array::from_fn(|_| HashMap::new());
        for (k, v) in memos {
            let idx = query_key_hash(&k) & (MEMO_SHARDS - 1);
            buckets[idx].insert(k, v);
        }
        Self {
            revision: AtomicU64::new(revision.0),
            memos: buckets.map(RwLock::new),
            stats: AtomicQueryStats::new(disk_cache_loaded, disk_cache_fallback),
            dirty: AtomicBool::new(false),
        }
    }

    #[inline]
    fn memo_shard(&self, hash: usize) -> &RwLock<HashMap<QueryKey, MemoMeta>> {
        &self.memos[hash & (MEMO_SHARDS - 1)]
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
        Revision(self.revision.load(Ordering::Acquire))
    }

    pub fn bump_revision(&self) -> Revision {
        let next = self.revision.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        self.stats.reset_counters();
        Revision(next)
    }

    pub fn get_memo(&self, key: &QueryKey) -> Option<MemoMeta> {
        let h = query_key_hash(key);
        self.memo_shard(h).read().unwrap().get(key).cloned()
    }

    pub fn snapshot_memos(&self) -> HashMap<QueryKey, MemoMeta> {
        let mut all = HashMap::new();
        for shard in &self.memos {
            let guard = shard.read().unwrap();
            all.extend(guard.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        all
    }

    /// Snapshots only index-level (non-shard) query memos for `query-index.bin`.
    pub fn snapshot_index_memos(&self) -> HashMap<QueryKey, MemoMeta> {
        let mut out = HashMap::new();
        for shard in &self.memos {
            let guard = shard.read().unwrap();
            for (k, v) in guard.iter() {
                if !k.is_shard_query() {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
        out
    }

    /// Snapshots only shard-level query memos belonging to `mod_id` for `query-modules/<id>.bin`.
    pub fn snapshot_module_shard_memos(&self, mod_id: ModuleId) -> HashMap<QueryKey, MemoMeta> {
        let mut out = HashMap::new();
        for shard in &self.memos {
            let guard = shard.read().unwrap();
            for (k, v) in guard.iter() {
                if k.is_shard_query() && k.module_id() == mod_id {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
        out
    }

    /// Inserts memos hydrated from a lazily loaded module shard without marking the runtime dirty.
    pub fn insert_loaded_memos(&self, memos: HashMap<QueryKey, MemoMeta>) {
        for (k, v) in memos {
            let h = query_key_hash(&k);
            self.memo_shard(h).write().unwrap().entry(k).or_insert(v);
        }
    }

    /// Removes all shard-level memos for `mod_id` (used when recovering from a corrupt shard).
    pub fn remove_module_shard_memos(&self, mod_id: ModuleId) {
        for shard in &self.memos {
            let mut guard = shard.write().unwrap();
            guard.retain(|k, _| !(k.is_shard_query() && k.module_id() == mod_id));
        }
    }

    /// Records `count` additional green query hits (used by module-level green shortcuts).
    pub fn add_green_hits(&self, count: usize) {
        if count > 0 {
            self.stats.green_hits.fetch_add(count, Ordering::Relaxed);
        }
    }

    pub fn snapshot_stats(&self) -> QueryStats {
        self.stats.snapshot()
    }

    pub fn mark_disk_cache_fallback(&self) {
        self.stats
            .disk_cache_fallback
            .store(true, Ordering::Relaxed);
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
        let h = query_key_hash(key);
        let memo = {
            let guard = self.memo_shard(h).read().unwrap();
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
            let mut guard = self.memo_shard(h).write().unwrap();
            if let Some(m) = guard.get_mut(key) {
                m.verified_at = cur_rev;
            }
        }
        self.stats.green_hits.fetch_add(1, Ordering::Relaxed);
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
        let h = query_key_hash(&key);
        let mut guard = self.memo_shard(h).write().unwrap();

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

        self.stats.executed.fetch_add(1, Ordering::Relaxed);
        if early_cutoff {
            self.stats.early_cutoffs.fetch_add(1, Ordering::Relaxed);
        }
        self.stats.push_reexecuted(h, key.clone());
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
        let h = query_key_hash(&key);
        let mut guard = self.memo_shard(h).write().unwrap();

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

        if unchanged {
            self.stats.green_hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.stats.executed.fetch_add(1, Ordering::Relaxed);
            self.stats.push_reexecuted(h, key.clone());
        }
        Self::record_dependency(key);
        (changed_at, unchanged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn sharded_query_runtime_concurrent_writes_and_reads_are_exact() {
        let rt = Arc::new(QueryRuntime::new(Revision(1)));
        let threads = 8u32;
        let per_thread = 100u32;

        std::thread::scope(|s| {
            for t in 0..threads {
                let rt = Arc::clone(&rt);
                s.spawn(move || {
                    for i in 0..per_thread {
                        let mid = ModuleId(t * 1000 + i);
                        let key = QueryKey::ParseModule(mid);
                        let fp = Fingerprint(mid.0 as u64 + 1, 0);
                        rt.record_execution(key.clone(), fp, Vec::new(), Vec::new(), i as usize);
                        let memo = rt.get_memo(&key).expect("memo must exist");
                        assert_eq!(memo.value_fingerprint, fp);
                        assert_eq!(memo.extra_span_start, i as usize);
                    }
                });
            }
        });

        let stats = rt.snapshot_stats();
        assert_eq!(stats.executed, (threads * per_thread) as usize);
        assert_eq!(stats.reexecuted_queries.len(), (threads * per_thread) as usize);
        assert_eq!(rt.snapshot_memos().len(), (threads * per_thread) as usize);
    }
}

