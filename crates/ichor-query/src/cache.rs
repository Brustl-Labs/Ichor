use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ichor_ast::*;
use ichor_span::{
    lookup_code, Diagnostic, DiagnosticFix, DiagnosticNote, FixApplicability, LabeledSpan,
    Severity, Span,
};

use crate::engine::{MemoMeta, ModuleId, QueryKey, Revision};
use crate::fingerprint::Fingerprint;

pub const CACHE_MAGIC: &[u8; 8] = b"ICHORQRY";
pub const MODULE_SHARD_MAGIC: &[u8; 8] = b"ICHORMOD";
pub const CACHE_DELTA_MAGIC: &[u8; 8] = b"ICHORDLT";
pub const CACHE_FORMAT_VERSION: u32 = 10;
pub const CACHE_INDEX_FILENAME: &str = "query-index.bin";
pub const CACHE_DELTA_FILENAME: &str = "query-cache.delta";
pub const CACHE_MODULES_DIR: &str = "query-modules";
pub const LEGACY_CACHE_FILENAME: &str = "query-cache.bin";
pub const CACHE_FILENAME: &str = CACHE_INDEX_FILENAME;

/// Compact `query-cache.delta` back into `query-index.bin` after this many delta revisions.
pub const DELTA_COMPACT_MAX_REVISIONS: u32 = 8;
/// Compact `query-cache.delta` when changed modules reach `NUM / DEN` (50%) of total modules.
pub const DELTA_COMPACT_MODULE_RATIO_NUM: usize = 1;
pub const DELTA_COMPACT_MODULE_RATIO_DEN: usize = 2;

pub const CAP_FLAG_SYS_INTRINSICS: u8 = 1 << 0;
pub const CAP_FLAG_SYNC_INTRINSICS: u8 = 1 << 1;
pub const CAP_FLAG_MEM_INTRINSICS: u8 = 1 << 2;
pub const CAP_FLAG_RT_BRIDGE: u8 = 1 << 3;
pub const CAP_FLAG_ECO_INTRINSICS: u8 = 1 << 4;
pub const CAP_FLAG_HAS_EXTERNAL_MOD: u8 = 1 << 5;

const PAYLOAD_KIND_MONOLITHIC: u8 = 0;
const PAYLOAD_KIND_SHARDED_INDEX: u8 = 1;

/// Exported function signature (without body) cached per module.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedFnSig {
    pub attrs: Vec<Attribute>,
    pub visibility: Visibility,
    pub is_unsafe: bool,
    pub is_async: bool,
    pub is_const: bool,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub return_type: Option<TypeExpr>,
    pub fails: Vec<TypeExpr>,
    pub needs: Vec<Vec<String>>,
    pub where_bounds: Vec<(String, Vec<Vec<String>>)>,
    pub span: Span,
}

/// Exported static signature (without initializer expression) cached per module.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedStaticSig {
    pub name: String,
    pub mutable: bool,
    pub ty: TypeExpr,
    pub span: Span,
}

/// Exported const signature (with semantic initializer fingerprint) cached per module.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedConstSig {
    pub name: String,
    pub ty: TypeExpr,
    pub init_fingerprint: Fingerprint,
    pub span: Span,
}

/// Exported trait method signature (without default body AST) cached per module.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedTraitMethodSig {
    pub sig: FnSigDef,
    pub has_default_body: bool,
    pub span: Span,
}

/// Exported trait signature (without default method bodies) cached per module.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedTraitSig {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub supertraits: Vec<Vec<String>>,
    pub assoc_types: Vec<String>,
    pub methods: Vec<CachedTraitMethodSig>,
    pub span: Span,
}

/// Exported impl block signature (method headers only, without method bodies or const inits).
#[derive(Debug, Clone, PartialEq)]
pub struct CachedImplSig {
    pub is_unsafe: bool,
    pub generics: Vec<GenericParam>,
    pub trait_ref: Option<TypeExpr>,
    pub target_type: TypeExpr,
    pub assoc_types: Vec<TypeAliasDef>,
    pub methods: Vec<CachedFnSig>,
    pub span: Span,
}

/// Cached capability-relevant events and C-runtime slice hints extracted from a module's AST
/// so capability checks (`E0501`–`E0503`) and hybrid link planning run without re-parsing green modules.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CachedCapabilitySummary {
    /// Unsafe operations found in this module: `(action_description, span)`.
    pub unsafe_uses: Vec<(String, Span)>,
    /// Direct `ExprKind::Call` sites in this module: `(callee_name, span)`.
    pub call_sites: Vec<(String, Span)>,
    /// Per-function direct callees `(fn_name, callees)` used to compute transitive `std` capability summaries.
    pub fn_call_edges: Vec<(String, Vec<String>)>,
    /// Runtime slice hints for hybrid C+Cranelift object linking on warm builds.
    pub uses_sys_intrinsics: bool,
    pub uses_sync_intrinsics: bool,
    pub uses_mem_intrinsics: bool,
    pub uses_rt_bridge: bool,
    pub uses_eco_intrinsics: bool,
}

impl CachedCapabilitySummary {
    /// Packs the 5 boolean runtime-slice intrinsic hints into a compact `u8` bitmask.
    pub fn intrinsic_flags(&self) -> u8 {
        let mut flags = 0u8;
        if self.uses_sys_intrinsics {
            flags |= CAP_FLAG_SYS_INTRINSICS;
        }
        if self.uses_sync_intrinsics {
            flags |= CAP_FLAG_SYNC_INTRINSICS;
        }
        if self.uses_mem_intrinsics {
            flags |= CAP_FLAG_MEM_INTRINSICS;
        }
        if self.uses_rt_bridge {
            flags |= CAP_FLAG_RT_BRIDGE;
        }
        if self.uses_eco_intrinsics {
            flags |= CAP_FLAG_ECO_INTRINSICS;
        }
        flags
    }
}

/// Semantic signature interface of a single `.ichor` module (excludes function bodies and static/const inits).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CachedModuleSignature {
    pub uses_normative: bool,
    pub needs_lowering: bool,
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
    pub type_aliases: Vec<TypeAliasDef>,
    pub traits: Vec<CachedTraitSig>,
    pub impls: Vec<CachedImplSig>,
    pub effects: Vec<EffectDef>,
    pub consts: Vec<CachedConstSig>,
    pub fn_sigs: Vec<CachedFnSig>,
    pub extern_fns: Vec<ExternFnDecl>,
    pub statics: Vec<CachedStaticSig>,
    pub trait_impls: Vec<TraitImplDef>,
    pub cap_summary: CachedCapabilitySummary,
    /// Exact source snippets of generic `fn`, generic `impl`, and `trait` definitions with
    /// default method bodies, cached so dirty dependent modules can lower/monomorphize
    /// cross-module templates without re-parsing green modules.
    pub generic_template_sources: Vec<String>,
    /// Semantic fingerprint over generic template bodies and trait default bodies,
    /// invalidating dependent modules when template implementations change while keeping
    /// early cutoff on whitespace/comment edits.
    pub generic_template_fingerprint: Fingerprint,
}

/// Nanosecond-precision `(mtime, size)` metadata cached per source file for fast-path
/// unchanged detection without reading or hashing disk bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachedFileMeta {
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub size: u64,
}

impl CachedFileMeta {
    /// Extracts nanosecond-precision `(mtime, size)` from filesystem metadata.
    pub fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?;
        let (mtime_secs, mtime_nanos) = match modified.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
            Err(e) => {
                let d = e.duration();
                let secs = d.as_secs() as i64;
                let nanos = d.subsec_nanos();
                if nanos == 0 {
                    (-secs, 0)
                } else {
                    (-secs - 1, 1_000_000_000 - nanos)
                }
            }
        };
        Some(Self {
            mtime_secs,
            mtime_nanos,
            size: meta.len(),
        })
    }

    /// Reconstructs the `SystemTime` corresponding to the recorded `mtime`.
    pub fn modified_system_time(&self) -> Option<SystemTime> {
        if self.mtime_secs >= 0 {
            UNIX_EPOCH.checked_add(Duration::new(self.mtime_secs as u64, self.mtime_nanos))
        } else if self.mtime_nanos == 0 {
            UNIX_EPOCH.checked_sub(Duration::new(self.mtime_secs.unsigned_abs(), 0))
        } else {
            let secs_before = (-(self.mtime_secs + 1)) as u64;
            let nanos_before = 1_000_000_000 - self.mtime_nanos;
            UNIX_EPOCH.checked_sub(Duration::new(secs_before, nanos_before))
        }
    }
}

/// Lightweight summary of a module's shard (`query-modules/<id>.bin`) stored in `query-index.bin`
/// so green modules can skip loading their shard unless full signatures are needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModuleShardSummary {
    pub verified_at: Revision,
    pub has_diagnostics: bool,
    pub query_count: u32,
    /// Packed `CAP_FLAG_*` runtime-slice intrinsic bits so link planning avoids loading green shards.
    pub cap_intrinsic_flags: u8,
}

/// Compact incremental delta persisted to `query-cache.delta` on top of `query-index.bin`.
/// Contains only dirty module metadata and changed index-level memos since `base_revision`.
#[derive(Debug, Clone, Default)]
pub struct QueryDeltaData {
    pub compiler_version: String,
    pub base_revision: Revision,
    pub revision: Revision,
    pub delta_count: u32,
    pub modules: Vec<(ModuleId, String)>,
    pub module_file_meta: HashMap<ModuleId, CachedFileMeta>,
    pub module_imports: HashMap<ModuleId, Vec<ModuleId>>,
    pub module_has_statics: HashMap<ModuleId, bool>,
    pub module_uses_normative: HashMap<ModuleId, bool>,
    pub module_needs_lowering: HashMap<ModuleId, bool>,
    pub module_has_non_cranelift_sig: HashMap<ModuleId, bool>,
    pub module_spec_deps: HashMap<ModuleId, Vec<String>>,
    pub module_shard_summaries: HashMap<ModuleId, ModuleShardSummary>,
    pub index_memos: HashMap<QueryKey, MemoMeta>,
}

/// Lightweight global query index persisted to `query-index.bin`.
#[derive(Debug, Clone)]
pub struct QueryIndexData {
    pub compiler_version: String,
    pub revision: Revision,
    pub modules: Vec<(ModuleId, String)>,
    pub module_file_meta: HashMap<ModuleId, CachedFileMeta>,
    pub module_imports: HashMap<ModuleId, Vec<ModuleId>>,
    pub module_has_statics: HashMap<ModuleId, bool>,
    pub module_uses_normative: HashMap<ModuleId, bool>,
    pub module_needs_lowering: HashMap<ModuleId, bool>,
    pub module_has_non_cranelift_sig: HashMap<ModuleId, bool>,
    pub module_spec_deps: HashMap<ModuleId, Vec<String>>,
    pub module_shard_summaries: HashMap<ModuleId, ModuleShardSummary>,
    pub index_memos: HashMap<QueryKey, MemoMeta>,
}

/// Per-module query cache shard persisted to `query-modules/<module_id>.bin`.
#[derive(Debug, Clone)]
pub struct ModuleShardData {
    pub compiler_version: String,
    pub module_id: ModuleId,
    pub signature: Option<CachedModuleSignature>,
    pub fn_names: Vec<String>,
    pub memos: HashMap<QueryKey, MemoMeta>,
}

/// Returns the on-disk path for a module's shard file (`<cache_dir>/query-modules/<id>.bin`).
pub fn module_shard_path(cache_dir: &Path, mod_id: ModuleId) -> PathBuf {
    cache_dir
        .join(CACHE_MODULES_DIR)
        .join(format!("{}.bin", mod_id.0))
}

/// Complete serialized snapshot of the incremental query database on disk.
#[derive(Debug, Clone)]
pub struct DiskCacheData {
    pub compiler_version: String,
    pub revision: Revision,
    pub modules: Vec<(ModuleId, String)>,
    pub memos: HashMap<QueryKey, MemoMeta>,
    pub module_imports: HashMap<ModuleId, Vec<ModuleId>>,
    pub module_signatures: HashMap<ModuleId, CachedModuleSignature>,
    pub module_fn_names: HashMap<ModuleId, Vec<String>>,
    pub module_has_statics: HashMap<ModuleId, bool>,
    pub module_uses_normative: HashMap<ModuleId, bool>,
    /// Per-module list of canonical mangled generic specialization function names required
    /// at link time, persisted so green modules retain their specialization object links.
    pub module_spec_deps: HashMap<ModuleId, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheLoadError {
    NotFound,
    Io(String),
    InvalidMagic,
    FormatVersionMismatch { expected: u32, found: u32 },
    CompilerVersionMismatch { expected: String, found: String },
    ChecksumMismatch,
    CorruptData(String),
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

struct BinWriter {
    buf: Vec<u8>,
}

impl BinWriter {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(16 * 1024),
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn write_bool(&mut self, v: bool) {
        self.write_u8(if v { 1 } else { 0 });
    }

    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }

    fn write_str(&mut self, s: &str) {
        self.write_u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
    }

    fn write_opt_str(&mut self, s: &Option<String>) {
        match s {
            Some(v) => {
                self.write_u8(1);
                self.write_str(v);
            }
            None => self.write_u8(0),
        }
    }

    fn write_span(&mut self, span: Span) {
        self.write_usize(span.start);
        self.write_usize(span.end);
    }

    fn write_opt_span(&mut self, span: Option<Span>) {
        match span {
            Some(s) => {
                self.write_u8(1);
                self.write_span(s);
            }
            None => self.write_u8(0),
        }
    }

    fn write_query_key(&mut self, key: &QueryKey) {
        match key {
            QueryKey::FileSource(m) => {
                self.write_u8(0);
                self.write_u32(m.0);
            }
            QueryKey::LexModule(m) => {
                self.write_u8(1);
                self.write_u32(m.0);
            }
            QueryKey::ParseModule(m) => {
                self.write_u8(2);
                self.write_u32(m.0);
            }
            QueryKey::ModuleImports(m) => {
                self.write_u8(3);
                self.write_u32(m.0);
            }
            QueryKey::ModuleSignature(m) => {
                self.write_u8(4);
                self.write_u32(m.0);
            }
            QueryKey::NameResolution(m) => {
                self.write_u8(5);
                self.write_u32(m.0);
            }
            QueryKey::FnBodyAst(m, name) => {
                self.write_u8(6);
                self.write_u32(m.0);
                self.write_str(name);
            }
            QueryKey::TypecheckFnBody(m, name) => {
                self.write_u8(7);
                self.write_u32(m.0);
                self.write_str(name);
            }
            QueryKey::TypecheckModuleStatics(m) => {
                self.write_u8(8);
                self.write_u32(m.0);
            }
            QueryKey::ModuleNameResolution(m) => {
                self.write_u8(9);
                self.write_u32(m.0);
            }
            QueryKey::TypecheckLoweredModule(m) => {
                self.write_u8(10);
                self.write_u32(m.0);
            }
        }
    }

    fn write_diagnostic(&mut self, d: &Diagnostic) {
        self.write_str(d.code);
        self.write_u8(match d.severity {
            Severity::Error => 0,
            Severity::Warning => 1,
            Severity::Note => 2,
        });
        self.write_str(&d.message);
        self.write_span(d.span);
        self.write_opt_str(&d.file);
        self.write_opt_str(&d.primary_label);

        self.write_u32(d.secondary_spans.len() as u32);
        for s in &d.secondary_spans {
            self.write_span(s.span);
            self.write_str(&s.label);
            self.write_opt_str(&s.file);
        }

        self.write_u32(d.notes.len() as u32);
        for n in &d.notes {
            self.write_str(&n.message);
            self.write_opt_span(n.span);
            self.write_opt_str(&n.file);
        }

        self.write_u32(d.fixes.len() as u32);
        for f in &d.fixes {
            self.write_str(&f.message);
            self.write_opt_str(&f.file);
            self.write_span(f.span);
            self.write_str(&f.replacement);
            self.write_u8(match f.applicability {
                FixApplicability::MachineApplicable => 0,
                FixApplicability::MaybeIncorrect => 1,
            });
        }
    }

    fn write_type_expr(&mut self, ty: &TypeExpr) {
        self.write_span(ty.span);
        match &ty.kind {
            TypeExprKind::Named(n) => {
                self.write_u8(0);
                self.write_str(n);
            }
            TypeExprKind::Unit => self.write_u8(1),
            TypeExprKind::Ref { mutable, inner } => {
                self.write_u8(2);
                self.write_bool(*mutable);
                self.write_type_expr(inner);
            }
            TypeExprKind::RawPtr { mutable, inner } => {
                self.write_u8(3);
                self.write_bool(*mutable);
                self.write_type_expr(inner);
            }
            TypeExprKind::Box(inner) => {
                self.write_u8(4);
                self.write_type_expr(inner);
            }
            TypeExprKind::Array { elem, len } => {
                self.write_u8(5);
                self.write_usize(*len);
                self.write_type_expr(elem);
            }
            TypeExprKind::Simd { elem, lanes } => {
                self.write_u8(6);
                self.write_usize(*lanes);
                self.write_type_expr(elem);
            }
            TypeExprKind::Error => self.write_u8(7),
            TypeExprKind::Path(segs) => {
                self.write_u8(8);
                self.write_u32(segs.len() as u32);
                for s in segs {
                    self.write_str(s);
                }
            }
            TypeExprKind::Generic { name, args } => {
                self.write_u8(9);
                self.write_str(name);
                self.write_u32(args.len() as u32);
                for arg in args {
                    match arg {
                        TypeArg::Type(t) => {
                            self.write_u8(0);
                            self.write_type_expr(t);
                        }
                        TypeArg::ConstInt(v) => {
                            self.write_u8(1);
                            self.write_i64(*v);
                        }
                    }
                }
            }
            TypeExprKind::Tuple(elems) => {
                self.write_u8(10);
                self.write_u32(elems.len() as u32);
                for e in elems {
                    self.write_type_expr(e);
                }
            }
            TypeExprKind::Slice(inner) => {
                self.write_u8(11);
                self.write_type_expr(inner);
            }
            TypeExprKind::FnPtr {
                params,
                ret,
                is_unsafe,
            } => {
                self.write_u8(12);
                self.write_u8(u8::from(*is_unsafe));
                self.write_u32(params.len() as u32);
                for p in params {
                    self.write_type_expr(p);
                }
                match ret {
                    Some(r) => {
                        self.write_u8(1);
                        self.write_type_expr(r);
                    }
                    None => self.write_u8(0),
                }
            }
        }
    }

    fn write_opt_type_expr(&mut self, ty: &Option<TypeExpr>) {
        match ty {
            Some(t) => {
                self.write_u8(1);
                self.write_type_expr(t);
            }
            None => self.write_u8(0),
        }
    }

    fn write_param(&mut self, p: &Param) {
        self.write_str(&p.name);
        self.write_bool(p.mutable);
        self.write_u8(match p.mode {
            ParamMode::Borrow => 0,
            ParamMode::Mut => 1,
            ParamMode::Move => 2,
        });
        self.write_type_expr(&p.ty);
        self.write_span(p.span);
    }

    fn write_attr(&mut self, a: &Attribute) {
        self.write_str(&a.name);
        self.write_u32(a.args.len() as u32);
        for arg in &a.args {
            self.write_str(arg);
        }
        self.write_span(a.span);
    }

    fn write_path_segs(&mut self, segs: &[String]) {
        self.write_u32(segs.len() as u32);
        for s in segs {
            self.write_str(s);
        }
    }

    fn write_generic_param(&mut self, g: &GenericParam) {
        match g {
            GenericParam::Type { name, bounds, span } => {
                self.write_u8(0);
                self.write_str(name);
                self.write_u32(bounds.len() as u32);
                for b in bounds {
                    self.write_path_segs(b);
                }
                self.write_span(*span);
            }
            GenericParam::Const { name, ty, span } => {
                self.write_u8(1);
                self.write_str(name);
                self.write_type_expr(ty);
                self.write_span(*span);
            }
        }
    }

    fn write_struct_attrs(&mut self, attrs: &StructAttrs) {
        self.write_u8(match attrs.repr {
            ReprKind::Ichor => 0,
            ReprKind::C => 1,
            ReprKind::Packed => 2,
        });
        match attrs.align {
            Some(a) => {
                self.write_u8(1);
                self.write_usize(a);
            }
            None => self.write_u8(0),
        }
        self.write_bool(attrs.layout_soa);
        self.write_u32(attrs.derives.len() as u32);
        for d in &attrs.derives {
            self.write_str(d);
        }
    }

    fn write_field_def(&mut self, f: &FieldDef) {
        self.write_str(&f.name);
        self.write_type_expr(&f.ty);
        self.write_span(f.span);
    }

    fn write_type_alias(&mut self, ta: &TypeAliasDef) {
        self.write_str(&ta.name);
        self.write_u32(ta.generics.len() as u32);
        for g in &ta.generics {
            self.write_generic_param(g);
        }
        self.write_type_expr(&ta.ty);
        self.write_span(ta.span);
    }

    fn write_fn_sig_def(&mut self, f: &FnSigDef) {
        self.write_u32(f.attrs.len() as u32);
        for a in &f.attrs {
            self.write_attr(a);
        }
        self.write_bool(f.is_unsafe);
        self.write_bool(f.is_async);
        self.write_bool(f.is_const);
        self.write_str(&f.name);
        self.write_u32(f.generics.len() as u32);
        for g in &f.generics {
            self.write_generic_param(g);
        }
        self.write_u32(f.params.len() as u32);
        for p in &f.params {
            self.write_param(p);
        }
        self.write_opt_type_expr(&f.return_type);
        self.write_u32(f.fails.len() as u32);
        for ft in &f.fails {
            self.write_type_expr(ft);
        }
        self.write_u32(f.needs.len() as u32);
        for n in &f.needs {
            self.write_path_segs(n);
        }
        self.write_span(f.span);
    }

    fn write_visibility(&mut self, vis: Visibility) {
        self.write_u8(match vis {
            Visibility::Private => 0,
            Visibility::Pub => 1,
            Visibility::PubPkg => 2,
            Visibility::PubSuper => 3,
        });
    }

    fn write_cached_fn_sig(&mut self, f: &CachedFnSig) {
        self.write_u32(f.attrs.len() as u32);
        for a in &f.attrs {
            self.write_attr(a);
        }
        self.write_visibility(f.visibility);
        self.write_bool(f.is_unsafe);
        self.write_bool(f.is_async);
        self.write_bool(f.is_const);
        self.write_str(&f.name);
        self.write_u32(f.generics.len() as u32);
        for g in &f.generics {
            self.write_generic_param(g);
        }
        self.write_u32(f.params.len() as u32);
        for p in &f.params {
            self.write_param(p);
        }
        self.write_opt_type_expr(&f.return_type);
        self.write_u32(f.fails.len() as u32);
        for ft in &f.fails {
            self.write_type_expr(ft);
        }
        self.write_u32(f.needs.len() as u32);
        for n in &f.needs {
            self.write_path_segs(n);
        }
        self.write_u32(f.where_bounds.len() as u32);
        for (param, bounds) in &f.where_bounds {
            self.write_str(param);
            self.write_u32(bounds.len() as u32);
            for b in bounds {
                self.write_path_segs(b);
            }
        }
        self.write_span(f.span);
    }

    fn write_capability_summary(&mut self, cs: &CachedCapabilitySummary) {
        self.write_u32(cs.unsafe_uses.len() as u32);
        for (action, span) in &cs.unsafe_uses {
            self.write_str(action);
            self.write_span(*span);
        }
        self.write_u32(cs.call_sites.len() as u32);
        for (callee, span) in &cs.call_sites {
            self.write_str(callee);
            self.write_span(*span);
        }
        self.write_u32(cs.fn_call_edges.len() as u32);
        for (fn_name, callees) in &cs.fn_call_edges {
            self.write_str(fn_name);
            self.write_u32(callees.len() as u32);
            for callee in callees {
                self.write_str(callee);
            }
        }
        self.write_bool(cs.uses_sys_intrinsics);
        self.write_bool(cs.uses_sync_intrinsics);
        self.write_bool(cs.uses_mem_intrinsics);
        self.write_bool(cs.uses_rt_bridge);
        self.write_bool(cs.uses_eco_intrinsics);
    }

    fn write_module_signature_core(&mut self, sig: &CachedModuleSignature) {
        self.write_bool(sig.uses_normative);
        self.write_bool(sig.needs_lowering);

        self.write_u32(sig.structs.len() as u32);
        for s in &sig.structs {
            self.write_str(&s.name);
            self.write_u32(s.generics.len() as u32);
            for g in &s.generics {
                self.write_generic_param(g);
            }
            self.write_struct_attrs(&s.attrs);
            match &s.kind {
                StructKind::Named => self.write_u8(0),
                StructKind::Tuple(tys) => {
                    self.write_u8(1);
                    self.write_u32(tys.len() as u32);
                    for t in tys {
                        self.write_type_expr(t);
                    }
                }
                StructKind::Unit => self.write_u8(2),
            }
            self.write_u32(s.fields.len() as u32);
            for f in &s.fields {
                self.write_field_def(f);
            }
            self.write_span(s.span);
        }

        self.write_u32(sig.enums.len() as u32);
        for e in &sig.enums {
            self.write_str(&e.name);
            self.write_u32(e.generics.len() as u32);
            for g in &e.generics {
                self.write_generic_param(g);
            }
            self.write_struct_attrs(&e.attrs);
            self.write_u32(e.variants.len() as u32);
            for v in &e.variants {
                self.write_str(&v.name);
                match &v.kind {
                    VariantKind::Unit => self.write_u8(0),
                    VariantKind::Tuple(tys) => {
                        self.write_u8(1);
                        self.write_u32(tys.len() as u32);
                        for t in tys {
                            self.write_type_expr(t);
                        }
                    }
                    VariantKind::Struct(fields) => {
                        self.write_u8(2);
                        self.write_u32(fields.len() as u32);
                        for f in fields {
                            self.write_field_def(f);
                        }
                    }
                }
                self.write_span(v.span);
            }
            self.write_span(e.span);
        }

        self.write_u32(sig.type_aliases.len() as u32);
        for ta in &sig.type_aliases {
            self.write_type_alias(ta);
        }

        self.write_u32(sig.traits.len() as u32);
        for t in &sig.traits {
            self.write_str(&t.name);
            self.write_u32(t.generics.len() as u32);
            for g in &t.generics {
                self.write_generic_param(g);
            }
            self.write_u32(t.supertraits.len() as u32);
            for st in &t.supertraits {
                self.write_path_segs(st);
            }
            self.write_u32(t.assoc_types.len() as u32);
            for at in &t.assoc_types {
                self.write_str(at);
            }
            self.write_u32(t.methods.len() as u32);
            for tm in &t.methods {
                self.write_fn_sig_def(&tm.sig);
                self.write_bool(tm.has_default_body);
                self.write_span(tm.span);
            }
            self.write_span(t.span);
        }

        self.write_u32(sig.impls.len() as u32);
        for imp in &sig.impls {
            self.write_bool(imp.is_unsafe);
            self.write_u32(imp.generics.len() as u32);
            for g in &imp.generics {
                self.write_generic_param(g);
            }
            self.write_opt_type_expr(&imp.trait_ref);
            self.write_type_expr(&imp.target_type);
            self.write_u32(imp.assoc_types.len() as u32);
            for ta in &imp.assoc_types {
                self.write_type_alias(ta);
            }
            self.write_u32(imp.methods.len() as u32);
            for m in &imp.methods {
                self.write_cached_fn_sig(m);
            }
            self.write_span(imp.span);
        }

        self.write_u32(sig.effects.len() as u32);
        for ef in &sig.effects {
            self.write_str(&ef.name);
            self.write_u32(ef.generics.len() as u32);
            for g in &ef.generics {
                self.write_generic_param(g);
            }
            self.write_u32(ef.operations.len() as u32);
            for op in &ef.operations {
                self.write_fn_sig_def(op);
            }
            self.write_span(ef.span);
        }

        self.write_u32(sig.consts.len() as u32);
        for c in &sig.consts {
            self.write_str(&c.name);
            self.write_type_expr(&c.ty);
            self.buf
                .extend_from_slice(&c.init_fingerprint.to_le_bytes());
            self.write_span(c.span);
        }

        self.write_u32(sig.fn_sigs.len() as u32);
        for f in &sig.fn_sigs {
            self.write_cached_fn_sig(f);
        }

        self.write_u32(sig.extern_fns.len() as u32);
        for ef in &sig.extern_fns {
            self.write_str(&ef.abi);
            self.write_str(&ef.name);
            self.write_u32(ef.params.len() as u32);
            for p in &ef.params {
                self.write_param(p);
            }
            self.write_opt_type_expr(&ef.return_type);
            self.write_span(ef.span);
        }

        self.write_u32(sig.statics.len() as u32);
        for st in &sig.statics {
            self.write_str(&st.name);
            self.write_bool(st.mutable);
            self.write_type_expr(&st.ty);
            self.write_span(st.span);
        }

        self.write_u32(sig.trait_impls.len() as u32);
        for ti in &sig.trait_impls {
            self.write_bool(ti.is_unsafe);
            self.write_bool(ti.is_negative);
            self.write_u8(match ti.trait_kind {
                MarkerTrait::Send => 0,
                MarkerTrait::Sync => 1,
            });
            self.write_str(&ti.target_type);
            self.write_span(ti.span);
        }

        self.write_u32(sig.generic_template_sources.len() as u32);
        for src in &sig.generic_template_sources {
            self.write_str(src);
        }
        self.buf
            .extend_from_slice(&sig.generic_template_fingerprint.to_le_bytes());
    }

    fn write_module_signature(&mut self, sig: &CachedModuleSignature) {
        self.write_module_signature_core(sig);
        self.write_capability_summary(&sig.cap_summary);
    }
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_exact(&mut self, n: usize) -> Result<&'a [u8], CacheLoadError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| CacheLoadError::CorruptData("length overflow".into()))?;
        if end > self.data.len() {
            return Err(CacheLoadError::CorruptData("unexpected EOF".into()));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, CacheLoadError> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_bool(&mut self) -> Result<bool, CacheLoadError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(CacheLoadError::CorruptData(format!(
                "invalid bool tag {}",
                other
            ))),
        }
    }

    fn read_u32(&mut self) -> Result<u32, CacheLoadError> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes(b.try_into().unwrap()))
    }

    fn read_u64(&mut self) -> Result<u64, CacheLoadError> {
        let b = self.read_exact(8)?;
        Ok(u64::from_le_bytes(b.try_into().unwrap()))
    }

    fn read_i64(&mut self) -> Result<i64, CacheLoadError> {
        let b = self.read_exact(8)?;
        Ok(i64::from_le_bytes(b.try_into().unwrap()))
    }

    fn read_usize(&mut self) -> Result<usize, CacheLoadError> {
        Ok(self.read_u64()? as usize)
    }

    fn read_str(&mut self) -> Result<String, CacheLoadError> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_exact(len)?;
        std::str::from_utf8(bytes)
            .map(|s| s.to_string())
            .map_err(|_| CacheLoadError::CorruptData("invalid UTF-8 string".into()))
    }

    fn read_opt_str(&mut self) -> Result<Option<String>, CacheLoadError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_str()?)),
            other => Err(CacheLoadError::CorruptData(format!(
                "invalid option tag {}",
                other
            ))),
        }
    }

    fn read_span(&mut self) -> Result<Span, CacheLoadError> {
        let start = self.read_usize()?;
        let end = self.read_usize()?;
        Ok(Span::new(start, end))
    }

    fn read_opt_span(&mut self) -> Result<Option<Span>, CacheLoadError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_span()?)),
            other => Err(CacheLoadError::CorruptData(format!(
                "invalid opt_span tag {}",
                other
            ))),
        }
    }

    fn read_query_key(&mut self) -> Result<QueryKey, CacheLoadError> {
        let tag = self.read_u8()?;
        let m = ModuleId(self.read_u32()?);
        match tag {
            0 => Ok(QueryKey::FileSource(m)),
            1 => Ok(QueryKey::LexModule(m)),
            2 => Ok(QueryKey::ParseModule(m)),
            3 => Ok(QueryKey::ModuleImports(m)),
            4 => Ok(QueryKey::ModuleSignature(m)),
            5 => Ok(QueryKey::NameResolution(m)),
            6 => Ok(QueryKey::FnBodyAst(m, self.read_str()?)),
            7 => Ok(QueryKey::TypecheckFnBody(m, self.read_str()?)),
            8 => Ok(QueryKey::TypecheckModuleStatics(m)),
            9 => Ok(QueryKey::ModuleNameResolution(m)),
            10 => Ok(QueryKey::TypecheckLoweredModule(m)),
            other => Err(CacheLoadError::CorruptData(format!(
                "invalid QueryKey tag {}",
                other
            ))),
        }
    }

    fn read_diagnostic(&mut self) -> Result<Diagnostic, CacheLoadError> {
        let code_str = self.read_str()?;
        let code = lookup_code(&code_str)
            .map(|c| c.code)
            .ok_or_else(|| CacheLoadError::CorruptData(format!("unknown diag code {}", code_str)))?;
        let severity = match self.read_u8()? {
            0 => Severity::Error,
            1 => Severity::Warning,
            2 => Severity::Note,
            other => {
                return Err(CacheLoadError::CorruptData(format!(
                    "invalid severity tag {}",
                    other
                )))
            }
        };
        let message = self.read_str()?;
        let span = self.read_span()?;
        let file = self.read_opt_str()?;
        let primary_label = self.read_opt_str()?;

        let sec_len = self.read_u32()? as usize;
        let mut secondary_spans = Vec::with_capacity(sec_len.min(1024));
        for _ in 0..sec_len {
            let s = self.read_span()?;
            let label = self.read_str()?;
            let f = self.read_opt_str()?;
            secondary_spans.push(LabeledSpan {
                span: s,
                label,
                file: f,
            });
        }

        let notes_len = self.read_u32()? as usize;
        let mut notes = Vec::with_capacity(notes_len.min(1024));
        for _ in 0..notes_len {
            let msg = self.read_str()?;
            let s = self.read_opt_span()?;
            let f = self.read_opt_str()?;
            notes.push(DiagnosticNote {
                message: msg,
                span: s,
                file: f,
            });
        }

        let fixes_len = self.read_u32()? as usize;
        let mut fixes = Vec::with_capacity(fixes_len.min(1024));
        for _ in 0..fixes_len {
            let msg = self.read_str()?;
            let f = self.read_opt_str()?;
            let s = self.read_span()?;
            let replacement = self.read_str()?;
            let applicability = match self.read_u8()? {
                0 => FixApplicability::MachineApplicable,
                1 => FixApplicability::MaybeIncorrect,
                other => {
                    return Err(CacheLoadError::CorruptData(format!(
                        "invalid fix applicability tag {}",
                        other
                    )))
                }
            };
            fixes.push(DiagnosticFix {
                message: msg,
                file: f,
                span: s,
                replacement,
                applicability,
            });
        }

        let mut diag = Diagnostic::new(code, severity, message, span);
        diag.file = file;
        diag.primary_label = primary_label;
        diag.secondary_spans = secondary_spans;
        diag.notes = notes;
        diag.fixes = fixes;
        Ok(diag)
    }

    fn read_type_expr(&mut self, depth: usize) -> Result<TypeExpr, CacheLoadError> {
        if depth > 64 {
            return Err(CacheLoadError::CorruptData("type nesting too deep".into()));
        }
        let span = self.read_span()?;
        let kind = match self.read_u8()? {
            0 => TypeExprKind::Named(self.read_str()?),
            1 => TypeExprKind::Unit,
            2 => TypeExprKind::Ref {
                mutable: self.read_bool()?,
                inner: Box::new(self.read_type_expr(depth + 1)?),
            },
            3 => TypeExprKind::RawPtr {
                mutable: self.read_bool()?,
                inner: Box::new(self.read_type_expr(depth + 1)?),
            },
            4 => TypeExprKind::Box(Box::new(self.read_type_expr(depth + 1)?)),
            5 => {
                let len = self.read_usize()?;
                let elem = Box::new(self.read_type_expr(depth + 1)?);
                TypeExprKind::Array { elem, len }
            }
            6 => {
                let lanes = self.read_usize()?;
                let elem = Box::new(self.read_type_expr(depth + 1)?);
                TypeExprKind::Simd { elem, lanes }
            }
            7 => TypeExprKind::Error,
            8 => {
                let count = self.read_u32()? as usize;
                let mut segs = Vec::with_capacity(count.min(64));
                for _ in 0..count {
                    segs.push(self.read_str()?);
                }
                TypeExprKind::Path(segs)
            }
            9 => {
                let name = self.read_str()?;
                let count = self.read_u32()? as usize;
                let mut args = Vec::with_capacity(count.min(64));
                for _ in 0..count {
                    match self.read_u8()? {
                        0 => args.push(TypeArg::Type(self.read_type_expr(depth + 1)?)),
                        1 => args.push(TypeArg::ConstInt(self.read_i64()?)),
                        other => {
                            return Err(CacheLoadError::CorruptData(format!(
                                "invalid TypeArg tag {}",
                                other
                            )))
                        }
                    }
                }
                TypeExprKind::Generic { name, args }
            }
            10 => {
                let count = self.read_u32()? as usize;
                let mut elems = Vec::with_capacity(count.min(64));
                for _ in 0..count {
                    elems.push(self.read_type_expr(depth + 1)?);
                }
                TypeExprKind::Tuple(elems)
            }
            11 => TypeExprKind::Slice(Box::new(self.read_type_expr(depth + 1)?)),
            12 => {
                let is_unsafe = match self.read_u8()? {
                    0 => false,
                    1 => true,
                    other => {
                        return Err(CacheLoadError::CorruptData(format!(
                            "invalid FnPtr is_unsafe tag {}",
                            other
                        )))
                    }
                };
                let count = self.read_u32()? as usize;
                let mut params = Vec::with_capacity(count.min(64));
                for _ in 0..count {
                    params.push(self.read_type_expr(depth + 1)?);
                }
                let ret = match self.read_u8()? {
                    0 => None,
                    1 => Some(Box::new(self.read_type_expr(depth + 1)?)),
                    other => {
                        return Err(CacheLoadError::CorruptData(format!(
                            "invalid FnPtr ret tag {}",
                            other
                        )))
                    }
                };
                TypeExprKind::FnPtr {
                    params,
                    ret,
                    is_unsafe,
                }
            }
            other => {
                return Err(CacheLoadError::CorruptData(format!(
                    "invalid TypeExprKind tag {}",
                    other
                )))
            }
        };
        Ok(TypeExpr { kind, span })
    }

    fn read_opt_type_expr(&mut self) -> Result<Option<TypeExpr>, CacheLoadError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_type_expr(0)?)),
            other => Err(CacheLoadError::CorruptData(format!(
                "invalid opt_type_expr tag {}",
                other
            ))),
        }
    }

    fn read_param(&mut self) -> Result<Param, CacheLoadError> {
        let name = self.read_str()?;
        let mutable = self.read_bool()?;
        let mode = match self.read_u8()? {
            0 => ParamMode::Borrow,
            1 => ParamMode::Mut,
            2 => ParamMode::Move,
            other => {
                return Err(CacheLoadError::CorruptData(format!(
                    "invalid ParamMode tag {}",
                    other
                )))
            }
        };
        let ty = self.read_type_expr(0)?;
        let span = self.read_span()?;
        Ok(Param {
            name,
            mutable,
            mode,
            ty,
            span,
        })
    }

    fn read_attr(&mut self) -> Result<Attribute, CacheLoadError> {
        let name = self.read_str()?;
        let argc = self.read_u32()? as usize;
        let mut args = Vec::with_capacity(argc.min(64));
        for _ in 0..argc {
            args.push(self.read_str()?);
        }
        let span = self.read_span()?;
        Ok(Attribute { name, args, span })
    }

    fn read_path_segs(&mut self) -> Result<Vec<String>, CacheLoadError> {
        let count = self.read_u32()? as usize;
        let mut segs = Vec::with_capacity(count.min(64));
        for _ in 0..count {
            segs.push(self.read_str()?);
        }
        Ok(segs)
    }

    fn read_generic_param(&mut self) -> Result<GenericParam, CacheLoadError> {
        match self.read_u8()? {
            0 => {
                let name = self.read_str()?;
                let bcount = self.read_u32()? as usize;
                let mut bounds = Vec::with_capacity(bcount.min(64));
                for _ in 0..bcount {
                    bounds.push(self.read_path_segs()?);
                }
                let span = self.read_span()?;
                Ok(GenericParam::Type { name, bounds, span })
            }
            1 => {
                let name = self.read_str()?;
                let ty = self.read_type_expr(0)?;
                let span = self.read_span()?;
                Ok(GenericParam::Const { name, ty, span })
            }
            other => Err(CacheLoadError::CorruptData(format!(
                "invalid GenericParam tag {}",
                other
            ))),
        }
    }

    fn read_struct_attrs(&mut self) -> Result<StructAttrs, CacheLoadError> {
        let repr = match self.read_u8()? {
            0 => ReprKind::Ichor,
            1 => ReprKind::C,
            2 => ReprKind::Packed,
            other => {
                return Err(CacheLoadError::CorruptData(format!(
                    "invalid repr tag {}",
                    other
                )))
            }
        };
        let align = match self.read_u8()? {
            0 => None,
            1 => Some(self.read_usize()?),
            other => {
                return Err(CacheLoadError::CorruptData(format!(
                    "invalid align tag {}",
                    other
                )))
            }
        };
        let layout_soa = self.read_bool()?;
        let dcount = self.read_u32()? as usize;
        let mut derives = Vec::with_capacity(dcount.min(64));
        for _ in 0..dcount {
            derives.push(self.read_str()?);
        }
        Ok(StructAttrs {
            repr,
            align,
            layout_soa,
            derives,
        })
    }

    fn read_field_def(&mut self) -> Result<FieldDef, CacheLoadError> {
        let name = self.read_str()?;
        let ty = self.read_type_expr(0)?;
        let span = self.read_span()?;
        Ok(FieldDef {
            visibility: Visibility::Private,
            name,
            ty,
            span,
        })
    }

    fn read_type_alias(&mut self) -> Result<TypeAliasDef, CacheLoadError> {
        let name = self.read_str()?;
        let gcount = self.read_u32()? as usize;
        let mut generics = Vec::with_capacity(gcount.min(64));
        for _ in 0..gcount {
            generics.push(self.read_generic_param()?);
        }
        let ty = self.read_type_expr(0)?;
        let span = self.read_span()?;
        Ok(TypeAliasDef {
            visibility: Visibility::Private,
            name,
            generics,
            ty,
            span,
        })
    }

    fn read_fn_sig_def(&mut self) -> Result<FnSigDef, CacheLoadError> {
        let attr_count = self.read_u32()? as usize;
        let mut attrs = Vec::with_capacity(attr_count.min(64));
        for _ in 0..attr_count {
            attrs.push(self.read_attr()?);
        }
        let is_unsafe = self.read_bool()?;
        let is_async = self.read_bool()?;
        let is_const = self.read_bool()?;
        let name = self.read_str()?;
        let gcount = self.read_u32()? as usize;
        let mut generics = Vec::with_capacity(gcount.min(64));
        for _ in 0..gcount {
            generics.push(self.read_generic_param()?);
        }
        let param_count = self.read_u32()? as usize;
        let mut params = Vec::with_capacity(param_count.min(256));
        for _ in 0..param_count {
            params.push(self.read_param()?);
        }
        let return_type = self.read_opt_type_expr()?;
        let fail_count = self.read_u32()? as usize;
        let mut fails = Vec::with_capacity(fail_count.min(64));
        for _ in 0..fail_count {
            fails.push(self.read_type_expr(0)?);
        }
        let need_count = self.read_u32()? as usize;
        let mut needs = Vec::with_capacity(need_count.min(64));
        for _ in 0..need_count {
            needs.push(self.read_path_segs()?);
        }
        let span = self.read_span()?;
        Ok(FnSigDef {
            attrs,
            visibility: Visibility::Private,
            is_unsafe,
            is_async,
            is_const,
            name,
            generics,
            params,
            return_type,
            fails,
            needs,
            where_bounds: Vec::new(),
            span,
        })
    }

    fn read_visibility(&mut self) -> Result<Visibility, CacheLoadError> {
        match self.read_u8()? {
            0 => Ok(Visibility::Private),
            1 => Ok(Visibility::Pub),
            2 => Ok(Visibility::PubPkg),
            3 => Ok(Visibility::PubSuper),
            tag => Err(CacheLoadError::CorruptData(format!(
                "invalid visibility tag {}",
                tag
            ))),
        }
    }

    fn read_cached_fn_sig(&mut self) -> Result<CachedFnSig, CacheLoadError> {
        let attr_count = self.read_u32()? as usize;
        let mut attrs = Vec::with_capacity(attr_count.min(64));
        for _ in 0..attr_count {
            attrs.push(self.read_attr()?);
        }
        let visibility = self.read_visibility()?;
        let is_unsafe = self.read_bool()?;
        let is_async = self.read_bool()?;
        let is_const = self.read_bool()?;
        let name = self.read_str()?;
        let gcount = self.read_u32()? as usize;
        let mut generics = Vec::with_capacity(gcount.min(64));
        for _ in 0..gcount {
            generics.push(self.read_generic_param()?);
        }
        let param_count = self.read_u32()? as usize;
        let mut params = Vec::with_capacity(param_count.min(256));
        for _ in 0..param_count {
            params.push(self.read_param()?);
        }
        let return_type = self.read_opt_type_expr()?;
        let fail_count = self.read_u32()? as usize;
        let mut fails = Vec::with_capacity(fail_count.min(64));
        for _ in 0..fail_count {
            fails.push(self.read_type_expr(0)?);
        }
        let need_count = self.read_u32()? as usize;
        let mut needs = Vec::with_capacity(need_count.min(64));
        for _ in 0..need_count {
            needs.push(self.read_path_segs()?);
        }
        let wb_count = self.read_u32()? as usize;
        let mut where_bounds = Vec::with_capacity(wb_count.min(64));
        for _ in 0..wb_count {
            let param = self.read_str()?;
            let b_count = self.read_u32()? as usize;
            let mut bounds = Vec::with_capacity(b_count.min(64));
            for _ in 0..b_count {
                bounds.push(self.read_path_segs()?);
            }
            where_bounds.push((param, bounds));
        }
        let span = self.read_span()?;
        Ok(CachedFnSig {
            attrs,
            visibility,
            is_unsafe,
            is_async,
            is_const,
            name,
            generics,
            params,
            return_type,
            fails,
            needs,
            where_bounds,
            span,
        })
    }

    fn read_capability_summary(&mut self) -> Result<CachedCapabilitySummary, CacheLoadError> {
        let unsafe_count = self.read_u32()? as usize;
        let mut unsafe_uses = Vec::with_capacity(unsafe_count.min(4096));
        for _ in 0..unsafe_count {
            let action = self.read_str()?;
            let span = self.read_span()?;
            unsafe_uses.push((action, span));
        }

        let call_site_count = self.read_u32()? as usize;
        let mut call_sites = Vec::with_capacity(call_site_count.min(8192));
        for _ in 0..call_site_count {
            let callee = self.read_str()?;
            let span = self.read_span()?;
            call_sites.push((callee, span));
        }

        let edge_count = self.read_u32()? as usize;
        let mut fn_call_edges = Vec::with_capacity(edge_count.min(4096));
        for _ in 0..edge_count {
            let fn_name = self.read_str()?;
            let ccount = self.read_u32()? as usize;
            let mut callees = Vec::with_capacity(ccount.min(4096));
            for _ in 0..ccount {
                callees.push(self.read_str()?);
            }
            fn_call_edges.push((fn_name, callees));
        }

        let uses_sys_intrinsics = self.read_bool()?;
        let uses_sync_intrinsics = self.read_bool()?;
        let uses_mem_intrinsics = self.read_bool()?;
        let uses_rt_bridge = self.read_bool()?;
        let uses_eco_intrinsics = self.read_bool()?;

        Ok(CachedCapabilitySummary {
            unsafe_uses,
            call_sites,
            fn_call_edges,
            uses_sys_intrinsics,
            uses_sync_intrinsics,
            uses_mem_intrinsics,
            uses_rt_bridge,
            uses_eco_intrinsics,
        })
    }

    fn read_module_signature_core(&mut self) -> Result<CachedModuleSignature, CacheLoadError> {
        let uses_normative = self.read_bool()?;
        let needs_lowering = self.read_bool()?;

        let struct_count = self.read_u32()? as usize;
        let mut structs = Vec::with_capacity(struct_count.min(4096));
        for _ in 0..struct_count {
            let name = self.read_str()?;
            let gcount = self.read_u32()? as usize;
            let mut generics = Vec::with_capacity(gcount.min(64));
            for _ in 0..gcount {
                generics.push(self.read_generic_param()?);
            }
            let attrs = self.read_struct_attrs()?;
            let kind = match self.read_u8()? {
                0 => StructKind::Named,
                1 => {
                    let tcount = self.read_u32()? as usize;
                    let mut tys = Vec::with_capacity(tcount.min(256));
                    for _ in 0..tcount {
                        tys.push(self.read_type_expr(0)?);
                    }
                    StructKind::Tuple(tys)
                }
                2 => StructKind::Unit,
                other => {
                    return Err(CacheLoadError::CorruptData(format!(
                        "invalid StructKind tag {}",
                        other
                    )))
                }
            };
            let field_count = self.read_u32()? as usize;
            let mut fields = Vec::with_capacity(field_count.min(4096));
            for _ in 0..field_count {
                fields.push(self.read_field_def()?);
            }
            let span = self.read_span()?;
            structs.push(StructDef {
                visibility: Visibility::Private,
                name,
                generics,
                attrs,
                kind,
                fields,
                span,
            });
        }

        let enum_count = self.read_u32()? as usize;
        let mut enums = Vec::with_capacity(enum_count.min(4096));
        for _ in 0..enum_count {
            let name = self.read_str()?;
            let gcount = self.read_u32()? as usize;
            let mut generics = Vec::with_capacity(gcount.min(64));
            for _ in 0..gcount {
                generics.push(self.read_generic_param()?);
            }
            let attrs = self.read_struct_attrs()?;
            let vcount = self.read_u32()? as usize;
            let mut variants = Vec::with_capacity(vcount.min(4096));
            for _ in 0..vcount {
                let vname = self.read_str()?;
                let vkind = match self.read_u8()? {
                    0 => VariantKind::Unit,
                    1 => {
                        let tcount = self.read_u32()? as usize;
                        let mut tys = Vec::with_capacity(tcount.min(256));
                        for _ in 0..tcount {
                            tys.push(self.read_type_expr(0)?);
                        }
                        VariantKind::Tuple(tys)
                    }
                    2 => {
                        let fcount = self.read_u32()? as usize;
                        let mut fields = Vec::with_capacity(fcount.min(256));
                        for _ in 0..fcount {
                            fields.push(self.read_field_def()?);
                        }
                        VariantKind::Struct(fields)
                    }
                    other => {
                        return Err(CacheLoadError::CorruptData(format!(
                            "invalid VariantKind tag {}",
                            other
                        )))
                    }
                };
                let vspan = self.read_span()?;
                variants.push(VariantDef {
                    name: vname,
                    kind: vkind,
                    span: vspan,
                });
            }
            let span = self.read_span()?;
            enums.push(EnumDef {
                visibility: Visibility::Private,
                name,
                generics,
                attrs,
                variants,
                span,
            });
        }

        let ta_count = self.read_u32()? as usize;
        let mut type_aliases = Vec::with_capacity(ta_count.min(4096));
        for _ in 0..ta_count {
            type_aliases.push(self.read_type_alias()?);
        }

        let trait_count = self.read_u32()? as usize;
        let mut traits = Vec::with_capacity(trait_count.min(4096));
        for _ in 0..trait_count {
            let name = self.read_str()?;
            let gcount = self.read_u32()? as usize;
            let mut generics = Vec::with_capacity(gcount.min(64));
            for _ in 0..gcount {
                generics.push(self.read_generic_param()?);
            }
            let st_count = self.read_u32()? as usize;
            let mut supertraits = Vec::with_capacity(st_count.min(64));
            for _ in 0..st_count {
                supertraits.push(self.read_path_segs()?);
            }
            let at_count = self.read_u32()? as usize;
            let mut assoc_types = Vec::with_capacity(at_count.min(64));
            for _ in 0..at_count {
                assoc_types.push(self.read_str()?);
            }
            let m_count = self.read_u32()? as usize;
            let mut methods = Vec::with_capacity(m_count.min(1024));
            for _ in 0..m_count {
                let sig = self.read_fn_sig_def()?;
                let has_default_body = self.read_bool()?;
                let mspan = self.read_span()?;
                methods.push(CachedTraitMethodSig {
                    sig,
                    has_default_body,
                    span: mspan,
                });
            }
            let span = self.read_span()?;
            traits.push(CachedTraitSig {
                name,
                generics,
                supertraits,
                assoc_types,
                methods,
                span,
            });
        }

        let imp_count = self.read_u32()? as usize;
        let mut impls = Vec::with_capacity(imp_count.min(4096));
        for _ in 0..imp_count {
            let is_unsafe = self.read_bool()?;
            let gcount = self.read_u32()? as usize;
            let mut generics = Vec::with_capacity(gcount.min(64));
            for _ in 0..gcount {
                generics.push(self.read_generic_param()?);
            }
            let trait_ref = self.read_opt_type_expr()?;
            let target_type = self.read_type_expr(0)?;
            let at_count = self.read_u32()? as usize;
            let mut assoc_types = Vec::with_capacity(at_count.min(64));
            for _ in 0..at_count {
                assoc_types.push(self.read_type_alias()?);
            }
            let m_count = self.read_u32()? as usize;
            let mut methods = Vec::with_capacity(m_count.min(1024));
            for _ in 0..m_count {
                methods.push(self.read_cached_fn_sig()?);
            }
            let span = self.read_span()?;
            impls.push(CachedImplSig {
                is_unsafe,
                generics,
                trait_ref,
                target_type,
                assoc_types,
                methods,
                span,
            });
        }

        let eff_count = self.read_u32()? as usize;
        let mut effects = Vec::with_capacity(eff_count.min(4096));
        for _ in 0..eff_count {
            let name = self.read_str()?;
            let gcount = self.read_u32()? as usize;
            let mut generics = Vec::with_capacity(gcount.min(64));
            for _ in 0..gcount {
                generics.push(self.read_generic_param()?);
            }
            let op_count = self.read_u32()? as usize;
            let mut operations = Vec::with_capacity(op_count.min(1024));
            for _ in 0..op_count {
                operations.push(self.read_fn_sig_def()?);
            }
            let span = self.read_span()?;
            effects.push(EffectDef {
                visibility: Visibility::Private,
                name,
                generics,
                operations,
                span,
            });
        }

        let const_count = self.read_u32()? as usize;
        let mut consts = Vec::with_capacity(const_count.min(4096));
        for _ in 0..const_count {
            let name = self.read_str()?;
            let ty = self.read_type_expr(0)?;
            let init_fp_bytes: [u8; 16] = self.read_exact(16)?.try_into().unwrap();
            let init_fingerprint = Fingerprint::from_le_bytes(init_fp_bytes);
            let span = self.read_span()?;
            consts.push(CachedConstSig {
                name,
                ty,
                init_fingerprint,
                span,
            });
        }

        let fn_count = self.read_u32()? as usize;
        let mut fn_sigs = Vec::with_capacity(fn_count.min(16384));
        for _ in 0..fn_count {
            fn_sigs.push(self.read_cached_fn_sig()?);
        }

        let extern_count = self.read_u32()? as usize;
        let mut extern_fns = Vec::with_capacity(extern_count.min(4096));
        for _ in 0..extern_count {
            let abi = self.read_str()?;
            let name = self.read_str()?;
            let param_count = self.read_u32()? as usize;
            let mut params = Vec::with_capacity(param_count.min(256));
            for _ in 0..param_count {
                params.push(self.read_param()?);
            }
            let return_type = self.read_opt_type_expr()?;
            let span = self.read_span()?;
            extern_fns.push(ExternFnDecl {
                abi,
                name,
                params,
                return_type,
                span,
            });
        }

        let static_count = self.read_u32()? as usize;
        let mut statics = Vec::with_capacity(static_count.min(4096));
        for _ in 0..static_count {
            let name = self.read_str()?;
            let mutable = self.read_bool()?;
            let ty = self.read_type_expr(0)?;
            let span = self.read_span()?;
            statics.push(CachedStaticSig {
                name,
                mutable,
                ty,
                span,
            });
        }

        let impl_count = self.read_u32()? as usize;
        let mut trait_impls = Vec::with_capacity(impl_count.min(4096));
        for _ in 0..impl_count {
            let is_unsafe = self.read_bool()?;
            let is_negative = self.read_bool()?;
            let trait_kind = match self.read_u8()? {
                0 => MarkerTrait::Send,
                1 => MarkerTrait::Sync,
                other => {
                    return Err(CacheLoadError::CorruptData(format!(
                        "invalid MarkerTrait tag {}",
                        other
                    )))
                }
            };
            let target_type = self.read_str()?;
            let span = self.read_span()?;
            trait_impls.push(TraitImplDef {
                is_unsafe,
                is_negative,
                trait_kind,
                target_type,
                span,
            });
        }

        let tmpl_count = self.read_u32()? as usize;
        let mut generic_template_sources = Vec::with_capacity(tmpl_count.min(4096));
        for _ in 0..tmpl_count {
            generic_template_sources.push(self.read_str()?);
        }
        let gfp_bytes: [u8; 16] = self.read_exact(16)?.try_into().unwrap();
        let generic_template_fingerprint = Fingerprint::from_le_bytes(gfp_bytes);

        Ok(CachedModuleSignature {
            uses_normative,
            needs_lowering,
            structs,
            enums,
            type_aliases,
            traits,
            impls,
            effects,
            consts,
            fn_sigs,
            extern_fns,
            statics,
            trait_impls,
            cap_summary: CachedCapabilitySummary::default(),
            generic_template_sources,
            generic_template_fingerprint,
        })
    }

    fn read_module_signature(&mut self) -> Result<CachedModuleSignature, CacheLoadError> {
        let mut sig = self.read_module_signature_core()?;
        sig.cap_summary = self.read_capability_summary()?;
        Ok(sig)
    }
}

fn write_memos(w: &mut BinWriter, memos_map: &HashMap<QueryKey, MemoMeta>) {
    let mut memos: Vec<(&QueryKey, &MemoMeta)> = memos_map.iter().collect();
    memos.sort_by_key(|(a, _)| *a);
    w.write_u32(memos.len() as u32);
    for (k, m) in memos {
        w.write_query_key(k);
        w.buf.extend_from_slice(&m.value_fingerprint.to_le_bytes());
        w.write_u64(m.verified_at.0);
        w.write_u64(m.changed_at.0);
        w.write_u32(m.dependencies.len() as u32);
        for dep in &m.dependencies {
            w.write_query_key(dep);
        }
        w.write_u32(m.diagnostics.len() as u32);
        for d in &m.diagnostics {
            w.write_diagnostic(d);
        }
        w.write_usize(m.extra_span_start);
    }
}

fn read_memos(r: &mut BinReader<'_>) -> Result<HashMap<QueryKey, MemoMeta>, CacheLoadError> {
    let memo_count = r.read_u32()? as usize;
    let mut memos = HashMap::with_capacity(memo_count.min(65536));
    for _ in 0..memo_count {
        let key = r.read_query_key()?;
        let fp_bytes: [u8; 16] = r.read_exact(16)?.try_into().unwrap();
        let value_fingerprint = Fingerprint::from_le_bytes(fp_bytes);
        let verified_at = Revision(r.read_u64()?);
        let changed_at = Revision(r.read_u64()?);
        let dep_count = r.read_u32()? as usize;
        let mut dependencies = Vec::with_capacity(dep_count.min(4096));
        for _ in 0..dep_count {
            dependencies.push(r.read_query_key()?);
        }
        let diag_count = r.read_u32()? as usize;
        let mut diagnostics = Vec::with_capacity(diag_count.min(4096));
        for _ in 0..diag_count {
            diagnostics.push(r.read_diagnostic()?);
        }
        let extra_span_start = r.read_usize()?;
        memos.insert(
            key,
            MemoMeta {
                value_fingerprint,
                verified_at,
                changed_at,
                dependencies,
                diagnostics,
                extra_span_start,
            },
        );
    }
    Ok(memos)
}

fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create cache dir `{}`: {}", parent.display(), e))?;
    }
    let pid = std::process::id();
    let tid = format!("{:?}", std::thread::current().id())
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cache.bin");
    let tmp_path = path.with_file_name(format!(".{}.{}.{}.tmp", file_name, pid, tid));
    std::fs::write(&tmp_path, bytes)
        .map_err(|e| format!("failed to write temp cache `{}`: {}", tmp_path.display(), e))?;
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("failed to commit cache `{}`: {}", path.display(), e));
    }
    Ok(())
}

/// Serializes the lightweight global query index and writes it atomically to `path` (`query-index.bin`).
pub fn save_query_index(path: &Path, data: &QueryIndexData) -> Result<(), String> {
    let mut w = BinWriter::new();
    w.buf.extend_from_slice(CACHE_MAGIC);
    w.write_u32(CACHE_FORMAT_VERSION);
    w.write_str(&data.compiler_version);
    w.write_u8(PAYLOAD_KIND_SHARDED_INDEX);
    w.write_u64(data.revision.0);

    // Modules table (sorted by ModuleId for deterministic output)
    let mut mods = data.modules.clone();
    mods.sort_by_key(|(id, _)| *id);
    w.write_u32(mods.len() as u32);
    for (id, p) in &mods {
        w.write_u32(id.0);
        w.write_str(p);
    }

    // Per-module (mtime, size) metadata
    let mut metas: Vec<(&ModuleId, &CachedFileMeta)> = data.module_file_meta.iter().collect();
    metas.sort_by_key(|(id, _)| **id);
    w.write_u32(metas.len() as u32);
    for (id, fm) in metas {
        w.write_u32(id.0);
        w.write_i64(fm.mtime_secs);
        w.write_u32(fm.mtime_nanos);
        w.write_u64(fm.size);
    }

    // Module imports
    let mut imports: Vec<(&ModuleId, &Vec<ModuleId>)> = data.module_imports.iter().collect();
    imports.sort_by_key(|(id, _)| **id);
    w.write_u32(imports.len() as u32);
    for (m, deps) in imports {
        w.write_u32(m.0);
        w.write_u32(deps.len() as u32);
        for dep in deps {
            w.write_u32(dep.0);
        }
    }

    // Per-module boolean flags
    let write_bool_map = |w: &mut BinWriter, map: &HashMap<ModuleId, bool>| {
        let mut entries: Vec<(&ModuleId, &bool)> = map.iter().collect();
        entries.sort_by_key(|(id, _)| **id);
        w.write_u32(entries.len() as u32);
        for (m, flag) in entries {
            w.write_u32(m.0);
            w.write_bool(*flag);
        }
    };
    write_bool_map(&mut w, &data.module_has_statics);
    write_bool_map(&mut w, &data.module_uses_normative);
    write_bool_map(&mut w, &data.module_needs_lowering);
    write_bool_map(&mut w, &data.module_has_non_cranelift_sig);

    // Per-module shard summaries
    let mut summaries: Vec<(&ModuleId, &ModuleShardSummary)> =
        data.module_shard_summaries.iter().collect();
    summaries.sort_by_key(|(id, _)| **id);
    w.write_u32(summaries.len() as u32);
    for (m, s) in summaries {
        w.write_u32(m.0);
        w.write_u64(s.verified_at.0);
        w.write_bool(s.has_diagnostics);
        w.write_u32(s.query_count);
        w.write_u8(s.cap_intrinsic_flags);
    }

    // Module specialization dependencies
    let mut spec_deps: Vec<(&ModuleId, &Vec<String>)> = data.module_spec_deps.iter().collect();
    spec_deps.sort_by_key(|(id, _)| **id);
    w.write_u32(spec_deps.len() as u32);
    for (m, specs) in spec_deps {
        w.write_u32(m.0);
        w.write_u32(specs.len() as u32);
        for s in specs {
            w.write_str(s);
        }
    }

    // Index-level memos (non-shard memos)
    write_memos(&mut w, &data.index_memos);

    let checksum = fnv1a_64(&w.buf);
    w.write_u64(checksum);
    write_atomic_bytes(path, &w.buf)
}

/// Loads and validates `query-index.bin`, returning a typed error (never panicking).
pub fn load_query_index(
    path: &Path,
    expected_compiler_version: &str,
) -> Result<QueryIndexData, CacheLoadError> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CacheLoadError::NotFound
        } else {
            CacheLoadError::Io(e.to_string())
        }
    })?;
    decode_query_index(&bytes, expected_compiler_version)
}

fn decode_query_index_body(
    r: &mut BinReader<'_>,
    compiler_version: String,
    payload_len: usize,
) -> Result<QueryIndexData, CacheLoadError> {
    let revision = Revision(r.read_u64()?);

    let mod_count = r.read_u32()? as usize;
    let mut modules = Vec::with_capacity(mod_count.min(4096));
    for _ in 0..mod_count {
        let id = ModuleId(r.read_u32()?);
        let p = r.read_str()?;
        modules.push((id, p));
    }

    let meta_count = r.read_u32()? as usize;
    let mut module_file_meta = HashMap::with_capacity(meta_count.min(4096));
    for _ in 0..meta_count {
        let id = ModuleId(r.read_u32()?);
        let mtime_secs = r.read_i64()?;
        let mtime_nanos = r.read_u32()?;
        let size = r.read_u64()?;
        module_file_meta.insert(
            id,
            CachedFileMeta {
                mtime_secs,
                mtime_nanos,
                size,
            },
        );
    }

    let imp_count = r.read_u32()? as usize;
    let mut module_imports = HashMap::with_capacity(imp_count.min(4096));
    for _ in 0..imp_count {
        let id = ModuleId(r.read_u32()?);
        let dep_count = r.read_u32()? as usize;
        let mut deps = Vec::with_capacity(dep_count.min(1024));
        for _ in 0..dep_count {
            deps.push(ModuleId(r.read_u32()?));
        }
        module_imports.insert(id, deps);
    }

    let read_bool_map = |r: &mut BinReader<'_>| -> Result<HashMap<ModuleId, bool>, CacheLoadError> {
        let count = r.read_u32()? as usize;
        let mut map = HashMap::with_capacity(count.min(4096));
        for _ in 0..count {
            let id = ModuleId(r.read_u32()?);
            let flag = r.read_bool()?;
            map.insert(id, flag);
        }
        Ok(map)
    };

    let module_has_statics = read_bool_map(r)?;
    let module_uses_normative = read_bool_map(r)?;
    let module_needs_lowering = read_bool_map(r)?;
    let module_has_non_cranelift_sig = read_bool_map(r)?;

    let sum_count = r.read_u32()? as usize;
    let mut module_shard_summaries = HashMap::with_capacity(sum_count.min(4096));
    for _ in 0..sum_count {
        let id = ModuleId(r.read_u32()?);
        let verified_at = Revision(r.read_u64()?);
        let has_diagnostics = r.read_bool()?;
        let query_count = r.read_u32()?;
        let cap_intrinsic_flags = r.read_u8()?;
        module_shard_summaries.insert(
            id,
            ModuleShardSummary {
                verified_at,
                has_diagnostics,
                query_count,
                cap_intrinsic_flags,
            },
        );
    }

    let spec_mod_count = r.read_u32()? as usize;
    let mut module_spec_deps = HashMap::with_capacity(spec_mod_count.min(4096));
    for _ in 0..spec_mod_count {
        let id = ModuleId(r.read_u32()?);
        let scount = r.read_u32()? as usize;
        let mut specs = Vec::with_capacity(scount.min(4096));
        for _ in 0..scount {
            specs.push(r.read_str()?);
        }
        module_spec_deps.insert(id, specs);
    }

    let index_memos = read_memos(r)?;

    if r.pos != payload_len {
        return Err(CacheLoadError::CorruptData(
            "trailing unconsumed bytes in query index payload".into(),
        ));
    }

    Ok(QueryIndexData {
        compiler_version,
        revision,
        modules,
        module_file_meta,
        module_imports,
        module_has_statics,
        module_uses_normative,
        module_needs_lowering,
        module_has_non_cranelift_sig,
        module_spec_deps,
        module_shard_summaries,
        index_memos,
    })
}

/// Decodes and validates a `query-index.bin` payload in memory.
pub fn decode_query_index(
    bytes: &[u8],
    expected_compiler_version: &str,
) -> Result<QueryIndexData, CacheLoadError> {
    if bytes.len() < CACHE_MAGIC.len() + 4 + 8 {
        return Err(CacheLoadError::CorruptData("cache file too short".into()));
    }
    let payload_len = bytes.len() - 8;
    let expected_checksum = u64::from_le_bytes(bytes[payload_len..].try_into().unwrap());
    let actual_checksum = fnv1a_64(&bytes[..payload_len]);
    if expected_checksum != actual_checksum {
        return Err(CacheLoadError::ChecksumMismatch);
    }

    let mut r = BinReader::new(&bytes[..payload_len]);
    let magic = r.read_exact(CACHE_MAGIC.len())?;
    if magic != CACHE_MAGIC {
        return Err(CacheLoadError::InvalidMagic);
    }
    let fmt_ver = r.read_u32()?;
    if fmt_ver != CACHE_FORMAT_VERSION {
        return Err(CacheLoadError::FormatVersionMismatch {
            expected: CACHE_FORMAT_VERSION,
            found: fmt_ver,
        });
    }
    let compiler_version = r.read_str()?;
    if compiler_version != expected_compiler_version {
        return Err(CacheLoadError::CompilerVersionMismatch {
            expected: expected_compiler_version.to_string(),
            found: compiler_version,
        });
    }
    let kind = r.read_u8()?;
    if kind != PAYLOAD_KIND_SHARDED_INDEX {
        return Err(CacheLoadError::CorruptData(format!(
            "expected sharded index payload kind {}, found {}",
            PAYLOAD_KIND_SHARDED_INDEX, kind
        )));
    }
    decode_query_index_body(&mut r, compiler_version, payload_len)
}

/// Serializes a single module's shard (`query-modules/<id>.bin`) with a section byte-offset table
/// (`sig_core`, `cap_summary`, `fn_names + memos`) so green-module signature loading can skip
/// deserializing `CachedCapabilitySummary` and memo payloads, and writes it atomically.
pub fn save_module_shard(path: &Path, data: &ModuleShardData) -> Result<(), String> {
    let mut sig_writer = BinWriter::new();
    let mut cap_writer = BinWriter::new();
    let has_sig = if let Some(sig) = &data.signature {
        sig_writer.write_module_signature_core(sig);
        cap_writer.write_capability_summary(&sig.cap_summary);
        1u8
    } else {
        0u8
    };

    let mut memos_writer = BinWriter::new();
    memos_writer.write_u32(data.fn_names.len() as u32);
    for name in &data.fn_names {
        memos_writer.write_str(name);
    }
    write_memos(&mut memos_writer, &data.memos);

    let mut w = BinWriter::new();
    w.buf.extend_from_slice(MODULE_SHARD_MAGIC);
    w.write_u32(CACHE_FORMAT_VERSION);
    w.write_str(&data.compiler_version);
    w.write_u32(data.module_id.0);
    w.write_u8(has_sig);

    // Reserve section offset table: (sig_offset, sig_len, cap_offset, cap_len, memos_offset, memos_len)
    let table_start = w.buf.len();
    let sections_start = table_start + 6 * 4;
    let sig_offset = sections_start as u32;
    let sig_len = sig_writer.buf.len() as u32;
    let cap_offset = sig_offset.saturating_add(sig_len);
    let cap_len = cap_writer.buf.len() as u32;
    let memos_offset = cap_offset.saturating_add(cap_len);
    let memos_len = memos_writer.buf.len() as u32;

    w.write_u32(sig_offset);
    w.write_u32(sig_len);
    w.write_u32(cap_offset);
    w.write_u32(cap_len);
    w.write_u32(memos_offset);
    w.write_u32(memos_len);

    w.buf.extend_from_slice(&sig_writer.buf);
    w.buf.extend_from_slice(&cap_writer.buf);
    w.buf.extend_from_slice(&memos_writer.buf);

    let checksum = fnv1a_64(&w.buf);
    w.write_u64(checksum);
    write_atomic_bytes(path, &w.buf)
}

struct ModuleShardHeader {
    compiler_version: String,
    module_id: ModuleId,
    has_sig: bool,
    sig_offset: usize,
    sig_len: usize,
    cap_offset: usize,
    cap_len: usize,
    memos_offset: usize,
    memos_len: usize,
    payload_len: usize,
}

fn parse_module_shard_header(
    bytes: &[u8],
    expected_compiler_version: &str,
    expected_module_id: ModuleId,
) -> Result<ModuleShardHeader, CacheLoadError> {
    if bytes.len() < MODULE_SHARD_MAGIC.len() + 4 + 8 {
        return Err(CacheLoadError::CorruptData("module shard too short".into()));
    }
    let payload_len = bytes.len() - 8;
    let expected_checksum = u64::from_le_bytes(bytes[payload_len..].try_into().unwrap());
    let actual_checksum = fnv1a_64(&bytes[..payload_len]);
    if expected_checksum != actual_checksum {
        return Err(CacheLoadError::ChecksumMismatch);
    }

    let mut r = BinReader::new(&bytes[..payload_len]);
    let magic = r.read_exact(MODULE_SHARD_MAGIC.len())?;
    if magic != MODULE_SHARD_MAGIC {
        return Err(CacheLoadError::InvalidMagic);
    }
    let fmt_ver = r.read_u32()?;
    if fmt_ver != CACHE_FORMAT_VERSION {
        return Err(CacheLoadError::FormatVersionMismatch {
            expected: CACHE_FORMAT_VERSION,
            found: fmt_ver,
        });
    }
    let compiler_version = r.read_str()?;
    if compiler_version != expected_compiler_version {
        return Err(CacheLoadError::CompilerVersionMismatch {
            expected: expected_compiler_version.to_string(),
            found: compiler_version,
        });
    }
    let module_id = ModuleId(r.read_u32()?);
    if module_id != expected_module_id {
        return Err(CacheLoadError::CorruptData(format!(
            "module shard id mismatch: expected {}, found {}",
            expected_module_id.0, module_id.0
        )));
    }

    let has_sig = match r.read_u8()? {
        0 => false,
        1 => true,
        other => {
            return Err(CacheLoadError::CorruptData(format!(
                "invalid shard signature tag {}",
                other
            )))
        }
    };

    let sig_offset = r.read_u32()? as usize;
    let sig_len = r.read_u32()? as usize;
    let cap_offset = r.read_u32()? as usize;
    let cap_len = r.read_u32()? as usize;
    let memos_offset = r.read_u32()? as usize;
    let memos_len = r.read_u32()? as usize;

    let validate_range = |off: usize, len: usize, name: &str| -> Result<(), CacheLoadError> {
        let end = off
            .checked_add(len)
            .ok_or_else(|| CacheLoadError::CorruptData(format!("{} offset overflow", name)))?;
        if off < r.pos || end > payload_len {
            return Err(CacheLoadError::CorruptData(format!(
                "{} section out of bounds",
                name
            )));
        }
        Ok(())
    };
    validate_range(sig_offset, sig_len, "sig")?;
    validate_range(cap_offset, cap_len, "cap_summary")?;
    validate_range(memos_offset, memos_len, "memos")?;

    Ok(ModuleShardHeader {
        compiler_version,
        module_id,
        has_sig,
        sig_offset,
        sig_len,
        cap_offset,
        cap_len,
        memos_offset,
        memos_len,
        payload_len,
    })
}

/// Loads ONLY the core `CachedModuleSignature` (excluding `CachedCapabilitySummary`, `fn_names`,
/// and `memos`) from a module shard using its byte-offset table.
pub fn load_module_shard_signature_only(
    path: &Path,
    expected_compiler_version: &str,
    expected_module_id: ModuleId,
) -> Result<Option<CachedModuleSignature>, CacheLoadError> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CacheLoadError::NotFound
        } else {
            CacheLoadError::Io(e.to_string())
        }
    })?;
    decode_module_shard_signature_only(&bytes, expected_compiler_version, expected_module_id)
}

/// Decodes ONLY the core `CachedModuleSignature` from a module shard buffer via its byte-offset table.
pub fn decode_module_shard_signature_only(
    bytes: &[u8],
    expected_compiler_version: &str,
    expected_module_id: ModuleId,
) -> Result<Option<CachedModuleSignature>, CacheLoadError> {
    let hdr = parse_module_shard_header(bytes, expected_compiler_version, expected_module_id)?;
    if !hdr.has_sig {
        return Ok(None);
    }
    let slice = &bytes[hdr.sig_offset..hdr.sig_offset + hdr.sig_len];
    let mut r = BinReader::new(slice);
    let sig = r.read_module_signature_core()?;
    if r.pos != slice.len() {
        return Err(CacheLoadError::CorruptData(
            "trailing unconsumed bytes in module shard signature section".into(),
        ));
    }
    Ok(Some(sig))
}

/// Loads ONLY the `CachedCapabilitySummary` from a module shard using its byte-offset table.
pub fn load_module_shard_cap_summary(
    path: &Path,
    expected_compiler_version: &str,
    expected_module_id: ModuleId,
) -> Result<Option<CachedCapabilitySummary>, CacheLoadError> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CacheLoadError::NotFound
        } else {
            CacheLoadError::Io(e.to_string())
        }
    })?;
    decode_module_shard_cap_summary(&bytes, expected_compiler_version, expected_module_id)
}

/// Decodes ONLY the `CachedCapabilitySummary` from a module shard buffer via its byte-offset table.
pub fn decode_module_shard_cap_summary(
    bytes: &[u8],
    expected_compiler_version: &str,
    expected_module_id: ModuleId,
) -> Result<Option<CachedCapabilitySummary>, CacheLoadError> {
    let hdr = parse_module_shard_header(bytes, expected_compiler_version, expected_module_id)?;
    if !hdr.has_sig {
        return Ok(None);
    }
    let slice = &bytes[hdr.cap_offset..hdr.cap_offset + hdr.cap_len];
    let mut r = BinReader::new(slice);
    let cap = r.read_capability_summary()?;
    if r.pos != slice.len() {
        return Err(CacheLoadError::CorruptData(
            "trailing unconsumed bytes in module shard cap_summary section".into(),
        ));
    }
    Ok(Some(cap))
}

/// Loads ONLY `fn_names` and `memos` from a module shard using its byte-offset table.
pub fn load_module_shard_memos(
    path: &Path,
    expected_compiler_version: &str,
    expected_module_id: ModuleId,
) -> Result<(Vec<String>, HashMap<QueryKey, MemoMeta>), CacheLoadError> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CacheLoadError::NotFound
        } else {
            CacheLoadError::Io(e.to_string())
        }
    })?;
    decode_module_shard_memos(&bytes, expected_compiler_version, expected_module_id)
}

/// Decodes ONLY `fn_names` and `memos` from a module shard buffer via its byte-offset table.
pub fn decode_module_shard_memos(
    bytes: &[u8],
    expected_compiler_version: &str,
    expected_module_id: ModuleId,
) -> Result<(Vec<String>, HashMap<QueryKey, MemoMeta>), CacheLoadError> {
    let hdr = parse_module_shard_header(bytes, expected_compiler_version, expected_module_id)?;
    let slice = &bytes[hdr.memos_offset..hdr.memos_offset + hdr.memos_len];
    let mut r = BinReader::new(slice);
    let fn_count = r.read_u32()? as usize;
    let mut fn_names = Vec::with_capacity(fn_count.min(16384));
    for _ in 0..fn_count {
        fn_names.push(r.read_str()?);
    }
    let memos = read_memos(&mut r)?;
    if r.pos != slice.len() {
        return Err(CacheLoadError::CorruptData(
            "trailing unconsumed bytes in module shard memos section".into(),
        ));
    }
    Ok((fn_names, memos))
}

/// Loads and validates a single module's complete shard (`query-modules/<id>.bin`).
pub fn load_module_shard(
    path: &Path,
    expected_compiler_version: &str,
    expected_module_id: ModuleId,
) -> Result<ModuleShardData, CacheLoadError> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CacheLoadError::NotFound
        } else {
            CacheLoadError::Io(e.to_string())
        }
    })?;
    decode_module_shard(&bytes, expected_compiler_version, expected_module_id)
}

/// Decodes and validates a single module shard payload in memory.
pub fn decode_module_shard(
    bytes: &[u8],
    expected_compiler_version: &str,
    expected_module_id: ModuleId,
) -> Result<ModuleShardData, CacheLoadError> {
    let hdr = parse_module_shard_header(bytes, expected_compiler_version, expected_module_id)?;
    let signature = if hdr.has_sig {
        let sig_slice = &bytes[hdr.sig_offset..hdr.sig_offset + hdr.sig_len];
        let mut r_sig = BinReader::new(sig_slice);
        let mut sig = r_sig.read_module_signature_core()?;
        if r_sig.pos != sig_slice.len() {
            return Err(CacheLoadError::CorruptData(
                "trailing unconsumed bytes in module shard signature section".into(),
            ));
        }
        let cap_slice = &bytes[hdr.cap_offset..hdr.cap_offset + hdr.cap_len];
        let mut r_cap = BinReader::new(cap_slice);
        sig.cap_summary = r_cap.read_capability_summary()?;
        if r_cap.pos != cap_slice.len() {
            return Err(CacheLoadError::CorruptData(
                "trailing unconsumed bytes in module shard cap_summary section".into(),
            ));
        }
        Some(sig)
    } else {
        None
    };

    let memos_slice = &bytes[hdr.memos_offset..hdr.memos_offset + hdr.memos_len];
    let mut r_mem = BinReader::new(memos_slice);
    let fn_count = r_mem.read_u32()? as usize;
    let mut fn_names = Vec::with_capacity(fn_count.min(16384));
    for _ in 0..fn_count {
        fn_names.push(r_mem.read_str()?);
    }
    let memos = read_memos(&mut r_mem)?;
    if r_mem.pos != memos_slice.len() {
        return Err(CacheLoadError::CorruptData(
            "trailing unconsumed bytes in module shard memos section".into(),
        ));
    }
    if hdr.memos_offset + hdr.memos_len != hdr.payload_len {
        return Err(CacheLoadError::CorruptData(
            "trailing unconsumed bytes in module shard payload".into(),
        ));
    }

    Ok(ModuleShardData {
        compiler_version: hdr.compiler_version,
        module_id: hdr.module_id,
        signature,
        fn_names,
        memos,
    })
}

/// Serializes incremental index updates and writes them atomically to `query-cache.delta`.
pub fn save_query_delta(path: &Path, data: &QueryDeltaData) -> Result<(), String> {
    let mut w = BinWriter::new();
    w.buf.extend_from_slice(CACHE_DELTA_MAGIC);
    w.write_u32(CACHE_FORMAT_VERSION);
    w.write_str(&data.compiler_version);
    w.write_u64(data.base_revision.0);
    w.write_u64(data.revision.0);
    w.write_u32(data.delta_count);

    let mut mods = data.modules.clone();
    mods.sort_by_key(|(id, _)| *id);
    w.write_u32(mods.len() as u32);
    for (id, p) in &mods {
        w.write_u32(id.0);
        w.write_str(p);
    }

    let mut metas: Vec<(&ModuleId, &CachedFileMeta)> = data.module_file_meta.iter().collect();
    metas.sort_by_key(|(id, _)| **id);
    w.write_u32(metas.len() as u32);
    for (id, fm) in metas {
        w.write_u32(id.0);
        w.write_i64(fm.mtime_secs);
        w.write_u32(fm.mtime_nanos);
        w.write_u64(fm.size);
    }

    let mut imports: Vec<(&ModuleId, &Vec<ModuleId>)> = data.module_imports.iter().collect();
    imports.sort_by_key(|(id, _)| **id);
    w.write_u32(imports.len() as u32);
    for (m, deps) in imports {
        w.write_u32(m.0);
        w.write_u32(deps.len() as u32);
        for dep in deps {
            w.write_u32(dep.0);
        }
    }

    let write_bool_map = |w: &mut BinWriter, map: &HashMap<ModuleId, bool>| {
        let mut entries: Vec<(&ModuleId, &bool)> = map.iter().collect();
        entries.sort_by_key(|(id, _)| **id);
        w.write_u32(entries.len() as u32);
        for (m, flag) in entries {
            w.write_u32(m.0);
            w.write_bool(*flag);
        }
    };
    write_bool_map(&mut w, &data.module_has_statics);
    write_bool_map(&mut w, &data.module_uses_normative);
    write_bool_map(&mut w, &data.module_needs_lowering);
    write_bool_map(&mut w, &data.module_has_non_cranelift_sig);

    let mut summaries: Vec<(&ModuleId, &ModuleShardSummary)> =
        data.module_shard_summaries.iter().collect();
    summaries.sort_by_key(|(id, _)| **id);
    w.write_u32(summaries.len() as u32);
    for (m, s) in summaries {
        w.write_u32(m.0);
        w.write_u64(s.verified_at.0);
        w.write_bool(s.has_diagnostics);
        w.write_u32(s.query_count);
        w.write_u8(s.cap_intrinsic_flags);
    }

    let mut spec_deps: Vec<(&ModuleId, &Vec<String>)> = data.module_spec_deps.iter().collect();
    spec_deps.sort_by_key(|(id, _)| **id);
    w.write_u32(spec_deps.len() as u32);
    for (m, specs) in spec_deps {
        w.write_u32(m.0);
        w.write_u32(specs.len() as u32);
        for s in specs {
            w.write_str(s);
        }
    }

    write_memos(&mut w, &data.index_memos);

    let checksum = fnv1a_64(&w.buf);
    w.write_u64(checksum);
    write_atomic_bytes(path, &w.buf)
}

/// Loads and validates `query-cache.delta`, returning a typed error (never panicking).
pub fn load_query_delta(
    path: &Path,
    expected_compiler_version: &str,
) -> Result<QueryDeltaData, CacheLoadError> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CacheLoadError::NotFound
        } else {
            CacheLoadError::Io(e.to_string())
        }
    })?;
    decode_query_delta(&bytes, expected_compiler_version)
}

/// Decodes and validates a `query-cache.delta` payload in memory.
pub fn decode_query_delta(
    bytes: &[u8],
    expected_compiler_version: &str,
) -> Result<QueryDeltaData, CacheLoadError> {
    if bytes.len() < CACHE_DELTA_MAGIC.len() + 4 + 8 {
        return Err(CacheLoadError::CorruptData("delta cache file too short".into()));
    }
    let payload_len = bytes.len() - 8;
    let expected_checksum = u64::from_le_bytes(bytes[payload_len..].try_into().unwrap());
    let actual_checksum = fnv1a_64(&bytes[..payload_len]);
    if expected_checksum != actual_checksum {
        return Err(CacheLoadError::ChecksumMismatch);
    }

    let mut r = BinReader::new(&bytes[..payload_len]);
    let magic = r.read_exact(CACHE_DELTA_MAGIC.len())?;
    if magic != CACHE_DELTA_MAGIC {
        return Err(CacheLoadError::InvalidMagic);
    }
    let fmt_ver = r.read_u32()?;
    if fmt_ver != CACHE_FORMAT_VERSION {
        return Err(CacheLoadError::FormatVersionMismatch {
            expected: CACHE_FORMAT_VERSION,
            found: fmt_ver,
        });
    }
    let compiler_version = r.read_str()?;
    if compiler_version != expected_compiler_version {
        return Err(CacheLoadError::CompilerVersionMismatch {
            expected: expected_compiler_version.to_string(),
            found: compiler_version,
        });
    }

    let base_revision = Revision(r.read_u64()?);
    let revision = Revision(r.read_u64()?);
    let delta_count = r.read_u32()?;

    let mod_count = r.read_u32()? as usize;
    let mut modules = Vec::with_capacity(mod_count.min(4096));
    for _ in 0..mod_count {
        let id = ModuleId(r.read_u32()?);
        let p = r.read_str()?;
        modules.push((id, p));
    }

    let meta_count = r.read_u32()? as usize;
    let mut module_file_meta = HashMap::with_capacity(meta_count.min(4096));
    for _ in 0..meta_count {
        let id = ModuleId(r.read_u32()?);
        let mtime_secs = r.read_i64()?;
        let mtime_nanos = r.read_u32()?;
        let size = r.read_u64()?;
        module_file_meta.insert(
            id,
            CachedFileMeta {
                mtime_secs,
                mtime_nanos,
                size,
            },
        );
    }

    let imp_count = r.read_u32()? as usize;
    let mut module_imports = HashMap::with_capacity(imp_count.min(4096));
    for _ in 0..imp_count {
        let id = ModuleId(r.read_u32()?);
        let dep_count = r.read_u32()? as usize;
        let mut deps = Vec::with_capacity(dep_count.min(1024));
        for _ in 0..dep_count {
            deps.push(ModuleId(r.read_u32()?));
        }
        module_imports.insert(id, deps);
    }

    let read_bool_map = |r: &mut BinReader<'_>| -> Result<HashMap<ModuleId, bool>, CacheLoadError> {
        let count = r.read_u32()? as usize;
        let mut map = HashMap::with_capacity(count.min(4096));
        for _ in 0..count {
            let id = ModuleId(r.read_u32()?);
            let flag = r.read_bool()?;
            map.insert(id, flag);
        }
        Ok(map)
    };

    let module_has_statics = read_bool_map(&mut r)?;
    let module_uses_normative = read_bool_map(&mut r)?;
    let module_needs_lowering = read_bool_map(&mut r)?;
    let module_has_non_cranelift_sig = read_bool_map(&mut r)?;

    let sum_count = r.read_u32()? as usize;
    let mut module_shard_summaries = HashMap::with_capacity(sum_count.min(4096));
    for _ in 0..sum_count {
        let id = ModuleId(r.read_u32()?);
        let verified_at = Revision(r.read_u64()?);
        let has_diagnostics = r.read_bool()?;
        let query_count = r.read_u32()?;
        let cap_intrinsic_flags = r.read_u8()?;
        module_shard_summaries.insert(
            id,
            ModuleShardSummary {
                verified_at,
                has_diagnostics,
                query_count,
                cap_intrinsic_flags,
            },
        );
    }

    let spec_mod_count = r.read_u32()? as usize;
    let mut module_spec_deps = HashMap::with_capacity(spec_mod_count.min(4096));
    for _ in 0..spec_mod_count {
        let id = ModuleId(r.read_u32()?);
        let scount = r.read_u32()? as usize;
        let mut specs = Vec::with_capacity(scount.min(4096));
        for _ in 0..scount {
            specs.push(r.read_str()?);
        }
        module_spec_deps.insert(id, specs);
    }

    let index_memos = read_memos(&mut r)?;

    if r.pos != payload_len {
        return Err(CacheLoadError::CorruptData(
            "trailing unconsumed bytes in delta cache payload".into(),
        ));
    }

    Ok(QueryDeltaData {
        compiler_version,
        base_revision,
        revision,
        delta_count,
        modules,
        module_file_meta,
        module_imports,
        module_has_statics,
        module_uses_normative,
        module_needs_lowering,
        module_has_non_cranelift_sig,
        module_spec_deps,
        module_shard_summaries,
        index_memos,
    })
}

/// Replays a validated `QueryDeltaData` on top of a base `QueryIndexData`.
pub fn apply_query_delta(index: &mut QueryIndexData, delta: QueryDeltaData) {
    if delta.revision > index.revision {
        index.revision = delta.revision;
    }
    if !delta.modules.is_empty() {
        let mut by_id: HashMap<ModuleId, String> = index.modules.drain(..).collect();
        for (id, p) in delta.modules {
            by_id.insert(id, p);
        }
        index.modules = by_id.into_iter().collect();
    }
    index.module_file_meta.extend(delta.module_file_meta);
    index.module_imports.extend(delta.module_imports);
    index.module_has_statics.extend(delta.module_has_statics);
    index
        .module_uses_normative
        .extend(delta.module_uses_normative);
    index
        .module_needs_lowering
        .extend(delta.module_needs_lowering);
    index
        .module_has_non_cranelift_sig
        .extend(delta.module_has_non_cranelift_sig);
    index.module_spec_deps.extend(delta.module_spec_deps);
    index
        .module_shard_summaries
        .extend(delta.module_shard_summaries);
    index.index_memos.extend(delta.index_memos);
}

/// Serializes the query database and writes it atomically to `path`.
pub fn save_disk_cache(path: &Path, data: &DiskCacheData) -> Result<(), String> {
    let mut w = BinWriter::new();
    w.buf.extend_from_slice(CACHE_MAGIC);
    w.write_u32(CACHE_FORMAT_VERSION);
    w.write_str(&data.compiler_version);
    w.write_u8(PAYLOAD_KIND_MONOLITHIC);
    w.write_u64(data.revision.0);

    // Modules table (sorted by ModuleId for deterministic cache output)
    let mut mods = data.modules.clone();
    mods.sort_by_key(|(id, _)| *id);
    w.write_u32(mods.len() as u32);
    for (id, p) in &mods {
        w.write_u32(id.0);
        w.write_str(p);
    }

    // Memos (sorted by QueryKey)
    write_memos(&mut w, &data.memos);

    // Module imports
    let mut imports: Vec<(&ModuleId, &Vec<ModuleId>)> = data.module_imports.iter().collect();
    imports.sort_by_key(|(id, _)| **id);
    w.write_u32(imports.len() as u32);
    for (m, deps) in imports {
        w.write_u32(m.0);
        w.write_u32(deps.len() as u32);
        for dep in deps {
            w.write_u32(dep.0);
        }
    }

    // Module signatures
    let mut sigs: Vec<(&ModuleId, &CachedModuleSignature)> = data.module_signatures.iter().collect();
    sigs.sort_by_key(|(id, _)| **id);
    w.write_u32(sigs.len() as u32);
    for (m, sig) in sigs {
        w.write_u32(m.0);
        w.write_module_signature(sig);
    }

    // Module function names
    let mut fn_names: Vec<(&ModuleId, &Vec<String>)> = data.module_fn_names.iter().collect();
    fn_names.sort_by_key(|(id, _)| **id);
    w.write_u32(fn_names.len() as u32);
    for (m, names) in fn_names {
        w.write_u32(m.0);
        w.write_u32(names.len() as u32);
        for name in names {
            w.write_str(name);
        }
    }

    // Module has_statics flags
    let mut has_statics: Vec<(&ModuleId, &bool)> = data.module_has_statics.iter().collect();
    has_statics.sort_by_key(|(id, _)| **id);
    w.write_u32(has_statics.len() as u32);
    for (m, flag) in has_statics {
        w.write_u32(m.0);
        w.write_bool(*flag);
    }

    // Module uses_normative flags
    let mut uses_normative: Vec<(&ModuleId, &bool)> = data.module_uses_normative.iter().collect();
    uses_normative.sort_by_key(|(id, _)| **id);
    w.write_u32(uses_normative.len() as u32);
    for (m, flag) in uses_normative {
        w.write_u32(m.0);
        w.write_bool(*flag);
    }

    // Module specialization dependencies
    let mut spec_deps: Vec<(&ModuleId, &Vec<String>)> = data.module_spec_deps.iter().collect();
    spec_deps.sort_by_key(|(id, _)| **id);
    w.write_u32(spec_deps.len() as u32);
    for (m, specs) in spec_deps {
        w.write_u32(m.0);
        w.write_u32(specs.len() as u32);
        for s in specs {
            w.write_str(s);
        }
    }

    // Append integrity checksum over all preceding bytes
    let checksum = fnv1a_64(&w.buf);
    w.write_u64(checksum);

    write_atomic_bytes(path, &w.buf)
}

/// Loads and validates a disk query cache (either sharded `query-index.bin` + `query-modules/`
/// or standalone monolithic snapshot), returning a typed error (never panicking)
/// if the cache is missing, corrupt, truncated, or from a different compiler version.
pub fn load_disk_cache(
    path: &Path,
    expected_compiler_version: &str,
) -> Result<DiskCacheData, CacheLoadError> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CacheLoadError::NotFound
        } else {
            CacheLoadError::Io(e.to_string())
        }
    })?;
    let mut data = decode_disk_cache(&bytes, expected_compiler_version)?;
    // If this was a sharded query-index.bin, hydrate module shards from sibling `query-modules/`.
    if let Some(cache_dir) = path.parent() {
        let modules_dir = cache_dir.join(CACHE_MODULES_DIR);
        if modules_dir.is_dir() && data.module_signatures.is_empty() && !data.modules.is_empty() {
            for &(mid, _) in &data.modules {
                let sp = module_shard_path(cache_dir, mid);
                if let Ok(shard) = load_module_shard(&sp, expected_compiler_version, mid) {
                    if let Some(sig) = shard.signature {
                        data.module_signatures.insert(mid, sig);
                    }
                    data.module_fn_names.insert(mid, shard.fn_names);
                    data.memos.extend(shard.memos);
                }
            }
        }
    }
    Ok(data)
}

/// Decodes and validates a binary query cache payload in memory without touching the filesystem.
pub fn decode_disk_cache(
    bytes: &[u8],
    expected_compiler_version: &str,
) -> Result<DiskCacheData, CacheLoadError> {
    if bytes.len() < CACHE_MAGIC.len() + 4 + 8 {
        return Err(CacheLoadError::CorruptData("cache file too short".into()));
    }

    let payload_len = bytes.len() - 8;
    let expected_checksum = u64::from_le_bytes(bytes[payload_len..].try_into().unwrap());
    let actual_checksum = fnv1a_64(&bytes[..payload_len]);
    if expected_checksum != actual_checksum {
        return Err(CacheLoadError::ChecksumMismatch);
    }

    let mut r = BinReader::new(&bytes[..payload_len]);
    let magic = r.read_exact(CACHE_MAGIC.len())?;
    if magic != CACHE_MAGIC {
        return Err(CacheLoadError::InvalidMagic);
    }

    let fmt_ver = r.read_u32()?;
    if fmt_ver != CACHE_FORMAT_VERSION {
        return Err(CacheLoadError::FormatVersionMismatch {
            expected: CACHE_FORMAT_VERSION,
            found: fmt_ver,
        });
    }

    let compiler_version = r.read_str()?;
    if compiler_version != expected_compiler_version {
        return Err(CacheLoadError::CompilerVersionMismatch {
            expected: expected_compiler_version.to_string(),
            found: compiler_version,
        });
    }

    let kind = r.read_u8()?;
    if kind == PAYLOAD_KIND_SHARDED_INDEX {
        let idx = decode_query_index_body(&mut r, compiler_version, payload_len)?;
        return Ok(DiskCacheData {
            compiler_version: idx.compiler_version,
            revision: idx.revision,
            modules: idx.modules,
            memos: idx.index_memos,
            module_imports: idx.module_imports,
            module_signatures: HashMap::new(),
            module_fn_names: HashMap::new(),
            module_has_statics: idx.module_has_statics,
            module_uses_normative: idx.module_uses_normative,
            module_spec_deps: idx.module_spec_deps,
        });
    }
    if kind != PAYLOAD_KIND_MONOLITHIC {
        return Err(CacheLoadError::CorruptData(format!(
            "invalid cache payload kind {}",
            kind
        )));
    }

    let revision = Revision(r.read_u64()?);

    let mod_count = r.read_u32()? as usize;
    let mut modules = Vec::with_capacity(mod_count.min(4096));
    for _ in 0..mod_count {
        let id = ModuleId(r.read_u32()?);
        let p = r.read_str()?;
        modules.push((id, p));
    }

    let memos = read_memos(&mut r)?;

    let imp_count = r.read_u32()? as usize;
    let mut module_imports = HashMap::with_capacity(imp_count.min(4096));
    for _ in 0..imp_count {
        let id = ModuleId(r.read_u32()?);
        let dep_count = r.read_u32()? as usize;
        let mut deps = Vec::with_capacity(dep_count.min(1024));
        for _ in 0..dep_count {
            deps.push(ModuleId(r.read_u32()?));
        }
        module_imports.insert(id, deps);
    }

    let sig_count = r.read_u32()? as usize;
    let mut module_signatures = HashMap::with_capacity(sig_count.min(4096));
    for _ in 0..sig_count {
        let id = ModuleId(r.read_u32()?);
        let sig = r.read_module_signature()?;
        module_signatures.insert(id, sig);
    }

    let fn_mod_count = r.read_u32()? as usize;
    let mut module_fn_names = HashMap::with_capacity(fn_mod_count.min(4096));
    for _ in 0..fn_mod_count {
        let id = ModuleId(r.read_u32()?);
        let name_count = r.read_u32()? as usize;
        let mut names = Vec::with_capacity(name_count.min(16384));
        for _ in 0..name_count {
            names.push(r.read_str()?);
        }
        module_fn_names.insert(id, names);
    }

    let static_mod_count = r.read_u32()? as usize;
    let mut module_has_statics = HashMap::with_capacity(static_mod_count.min(4096));
    for _ in 0..static_mod_count {
        let id = ModuleId(r.read_u32()?);
        let flag = r.read_bool()?;
        module_has_statics.insert(id, flag);
    }

    let norm_mod_count = r.read_u32()? as usize;
    let mut module_uses_normative = HashMap::with_capacity(norm_mod_count.min(4096));
    for _ in 0..norm_mod_count {
        let id = ModuleId(r.read_u32()?);
        let flag = r.read_bool()?;
        module_uses_normative.insert(id, flag);
    }

    let spec_mod_count = r.read_u32()? as usize;
    let mut module_spec_deps = HashMap::with_capacity(spec_mod_count.min(4096));
    for _ in 0..spec_mod_count {
        let id = ModuleId(r.read_u32()?);
        let scount = r.read_u32()? as usize;
        let mut specs = Vec::with_capacity(scount.min(4096));
        for _ in 0..scount {
            specs.push(r.read_str()?);
        }
        module_spec_deps.insert(id, specs);
    }

    if r.pos != payload_len {
        return Err(CacheLoadError::CorruptData(
            "trailing unconsumed bytes in cache payload".into(),
        ));
    }

    Ok(DiskCacheData {
        compiler_version,
        revision,
        modules,
        memos,
        module_imports,
        module_signatures,
        module_fn_names,
        module_has_statics,
        module_uses_normative,
        module_spec_deps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static CACHE_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_cache_path(name: &str) -> std::path::PathBuf {
        let seq = CACHE_TEST_SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "ichor_query_cache_test_{}_{}_{}",
            name,
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(CACHE_FILENAME)
    }

    fn named_ty(name: &str, span: Span) -> TypeExpr {
        TypeExpr {
            kind: TypeExprKind::Named(name.to_string()),
            span,
        }
    }

    #[test]
    fn type_expr_kind_and_param_mode_round_trip_losslessly() {
        let cache_path = temp_cache_path("lossless_round_trip");

        let generic_ty = TypeExpr {
            kind: TypeExprKind::Generic {
                name: "Matrix".to_string(),
                args: vec![
                    TypeArg::Type(named_ty("f64", Span::new(10, 13))),
                    TypeArg::ConstInt(4),
                    TypeArg::ConstInt(-16),
                    TypeArg::ConstInt(i64::MAX),
                    TypeArg::ConstInt(i64::MIN),
                ],
            },
            span: Span::new(1, 20),
        };

        let tuple_ty = TypeExpr {
            kind: TypeExprKind::Tuple(vec![
                named_ty("i64", Span::new(21, 24)),
                TypeExpr {
                    kind: TypeExprKind::Slice(Box::new(named_ty("u8", Span::new(25, 27)))),
                    span: Span::new(24, 28),
                },
                TypeExpr {
                    kind: TypeExprKind::Unit,
                    span: Span::new(28, 30),
                },
            ]),
            span: Span::new(20, 31),
        };

        let slice_ty = TypeExpr {
            kind: TypeExprKind::Slice(Box::new(generic_ty.clone())),
            span: Span::new(32, 45),
        };

        let fn_ptr_with_ret = TypeExpr {
            kind: TypeExprKind::FnPtr {
                params: vec![named_ty("i32", Span::new(50, 53)), slice_ty.clone()],
                ret: Some(Box::new(tuple_ty.clone())),
                is_unsafe: true,
            },
            span: Span::new(46, 70),
        };

        let fn_ptr_no_ret = TypeExpr {
            kind: TypeExprKind::FnPtr {
                params: vec![named_ty("bool", Span::new(71, 75))],
                ret: None,
                is_unsafe: false,
            },
            span: Span::new(70, 80),
        };

        let fn_sig = CachedFnSig {
            attrs: Vec::new(),
            visibility: Visibility::PubPkg,
            is_unsafe: false,
            is_async: false,
            is_const: false,
            name: "complex_sig".to_string(),
            generics: Vec::new(),
            params: vec![
                Param {
                    name: "a".to_string(),
                    mutable: false,
                    mode: ParamMode::Borrow,
                    ty: generic_ty.clone(),
                    span: Span::new(100, 110),
                },
                Param {
                    name: "b".to_string(),
                    mutable: true,
                    mode: ParamMode::Mut,
                    ty: tuple_ty.clone(),
                    span: Span::new(111, 120),
                },
                Param {
                    name: "c".to_string(),
                    mutable: false,
                    mode: ParamMode::Move,
                    ty: slice_ty.clone(),
                    span: Span::new(121, 130),
                },
                Param {
                    name: "cb".to_string(),
                    mutable: false,
                    mode: ParamMode::Move,
                    ty: fn_ptr_with_ret.clone(),
                    span: Span::new(131, 145),
                },
            ],
            return_type: Some(fn_ptr_no_ret.clone()),
            fails: vec![named_ty("MyError", Span::new(146, 153))],
            needs: Vec::new(),
            where_bounds: vec![(
                "T".to_string(),
                vec![vec!["std".to_string(), "Display".to_string()]],
            )],
            span: Span::new(90, 160),
        };

        let mut module_signatures = HashMap::new();
        module_signatures.insert(
            ModuleId(0),
            CachedModuleSignature {
                fn_sigs: vec![fn_sig.clone()],
                ..Default::default()
            },
        );

        let data = DiskCacheData {
            compiler_version: "0.1.0-test".to_string(),
            revision: Revision(3),
            modules: vec![(ModuleId(0), "main.ichor".to_string())],
            memos: HashMap::new(),
            module_imports: HashMap::new(),
            module_signatures,
            module_fn_names: HashMap::new(),
            module_has_statics: HashMap::new(),
            module_uses_normative: HashMap::new(),
            module_spec_deps: HashMap::new(),
        };

        save_disk_cache(&cache_path, &data).expect("save_disk_cache should succeed");
        let loaded = load_disk_cache(&cache_path, "0.1.0-test")
            .expect("load_disk_cache should round-trip cleanly");

        let loaded_sig = &loaded.module_signatures[&ModuleId(0)].fn_sigs[0];
        assert_eq!(loaded_sig, &fn_sig);
        assert_eq!(loaded_sig.visibility, Visibility::PubPkg);
        assert_eq!(
            loaded_sig.where_bounds,
            vec![(
                "T".to_string(),
                vec![vec!["std".to_string(), "Display".to_string()]],
            )]
        );
        assert_eq!(loaded_sig.params[0].mode, ParamMode::Borrow);
        assert_eq!(loaded_sig.params[1].mode, ParamMode::Mut);
        assert_eq!(loaded_sig.params[2].mode, ParamMode::Move);
        assert_eq!(loaded_sig.params[3].mode, ParamMode::Move);
        assert_eq!(loaded_sig.params[0].ty, generic_ty);
        assert_eq!(loaded_sig.params[1].ty, tuple_ty);
        assert_eq!(loaded_sig.params[2].ty, slice_ty);
        assert_eq!(loaded_sig.params[3].ty, fn_ptr_with_ret);
        assert_eq!(loaded_sig.return_type, Some(fn_ptr_no_ret));

        let _ = std::fs::remove_dir_all(cache_path.parent().unwrap());
    }

    #[test]
    fn type_expr_depth_limit_rejects_excessive_nesting() {
        // Build a nested Slice type 66 levels deep (exceeds depth > 64 limit)
        let mut ty = named_ty("i64", Span::new(0, 3));
        for _ in 0..66 {
            ty = TypeExpr {
                kind: TypeExprKind::Slice(Box::new(ty)),
                span: Span::new(0, 10),
            };
        }

        let mut w = BinWriter::new();
        w.write_type_expr(&ty);

        let mut r = BinReader::new(&w.buf);
        let err = r.read_type_expr(0).unwrap_err();
        match err {
            CacheLoadError::CorruptData(msg) => {
                assert!(
                    msg.contains("nesting too deep"),
                    "unexpected error message: {}",
                    msg
                );
            }
            other => panic!("expected CorruptData for excessive nesting, got {:?}", other),
        }
    }

    #[test]
    fn load_disk_cache_rejects_v1_format_version() {
        let cache_path = temp_cache_path("reject_v1");

        let mut w = BinWriter::new();
        w.buf.extend_from_slice(CACHE_MAGIC);
        w.write_u32(1); // v1 format
        w.write_str("0.1.0-test");
        let checksum = fnv1a_64(&w.buf);
        w.write_u64(checksum);
        std::fs::write(&cache_path, &w.buf).unwrap();

        let err = load_disk_cache(&cache_path, "0.1.0-test").unwrap_err();
        assert_eq!(
            err,
            CacheLoadError::FormatVersionMismatch {
                expected: CACHE_FORMAT_VERSION,
                found: 1,
            }
        );

        let _ = std::fs::remove_dir_all(cache_path.parent().unwrap());
    }

    #[test]
    fn cached_fn_sig_visibility_and_where_bounds_round_trip() {
        let cache_path = temp_cache_path("vis_and_where_bounds");

        let visibilities = [
            Visibility::Private,
            Visibility::Pub,
            Visibility::PubPkg,
            Visibility::PubSuper,
        ];

        let fn_sigs: Vec<CachedFnSig> = visibilities
            .iter()
            .enumerate()
            .map(|(idx, &vis)| CachedFnSig {
                attrs: Vec::new(),
                visibility: vis,
                is_unsafe: false,
                is_async: false,
                is_const: false,
                name: format!("fn_{idx}"),
                generics: Vec::new(),
                params: Vec::new(),
                return_type: None,
                fails: Vec::new(),
                needs: Vec::new(),
                where_bounds: if idx % 2 == 0 {
                    vec![
                        ("T".to_string(), vec![vec!["Clone".to_string()]]),
                        (
                            "U".to_string(),
                            vec![
                                vec!["core".to_string(), "Debug".to_string()],
                                vec!["Send".to_string()],
                            ],
                        ),
                    ]
                } else {
                    Vec::new()
                },
                span: Span::new(idx * 10, idx * 10 + 5),
            })
            .collect();

        let mut module_signatures = HashMap::new();
        module_signatures.insert(
            ModuleId(0),
            CachedModuleSignature {
                fn_sigs: fn_sigs.clone(),
                ..Default::default()
            },
        );

        let data = DiskCacheData {
            compiler_version: "0.1.0-test".to_string(),
            revision: Revision(1),
            modules: vec![(ModuleId(0), "main.ichor".to_string())],
            memos: HashMap::new(),
            module_imports: HashMap::new(),
            module_signatures,
            module_fn_names: HashMap::new(),
            module_has_statics: HashMap::new(),
            module_uses_normative: HashMap::new(),
            module_spec_deps: HashMap::new(),
        };

        save_disk_cache(&cache_path, &data).expect("save_disk_cache should succeed");
        let loaded = load_disk_cache(&cache_path, "0.1.0-test")
            .expect("load_disk_cache should round-trip cleanly");

        assert_eq!(loaded.module_signatures[&ModuleId(0)].fn_sigs, fn_sigs);

        let _ = std::fs::remove_dir_all(cache_path.parent().unwrap());
    }

    #[test]
    fn load_disk_cache_rejects_previous_format_version() {
        let cache_path = temp_cache_path("reject_prev_version");

        let prev_version = CACHE_FORMAT_VERSION - 1;
        let mut w = BinWriter::new();
        w.buf.extend_from_slice(CACHE_MAGIC);
        w.write_u32(prev_version);
        w.write_str("0.1.0-test");
        let checksum = fnv1a_64(&w.buf);
        w.write_u64(checksum);
        std::fs::write(&cache_path, &w.buf).unwrap();

        let err = load_disk_cache(&cache_path, "0.1.0-test").unwrap_err();
        assert_eq!(
            err,
            CacheLoadError::FormatVersionMismatch {
                expected: CACHE_FORMAT_VERSION,
                found: prev_version,
            }
        );

        let _ = std::fs::remove_dir_all(cache_path.parent().unwrap());
    }

    #[test]
    fn cached_const_sig_init_fingerprint_round_trip() {
        let cache_path = temp_cache_path("const_sig_init_fp");

        let consts = vec![
            CachedConstSig {
                name: "MAGIC".to_string(),
                ty: named_ty("i64", Span::new(13, 16)),
                init_fingerprint: Fingerprint::from_le_bytes([
                    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
                ]),
                span: Span::new(0, 22),
            },
            CachedConstSig {
                name: "FLAG".to_string(),
                ty: named_ty("bool", Span::new(35, 39)),
                init_fingerprint: Fingerprint::from_le_bytes([
                    16, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1,
                ]),
                span: Span::new(23, 45),
            },
        ];

        let mut module_signatures = HashMap::new();
        module_signatures.insert(
            ModuleId(0),
            CachedModuleSignature {
                consts: consts.clone(),
                ..Default::default()
            },
        );

        let data = DiskCacheData {
            compiler_version: "0.1.0-test".to_string(),
            revision: Revision(1),
            modules: vec![(ModuleId(0), "main.ichor".to_string())],
            memos: HashMap::new(),
            module_imports: HashMap::new(),
            module_signatures,
            module_fn_names: HashMap::new(),
            module_has_statics: HashMap::new(),
            module_uses_normative: HashMap::new(),
            module_spec_deps: HashMap::new(),
        };

        save_disk_cache(&cache_path, &data).expect("save_disk_cache should succeed");
        let loaded = load_disk_cache(&cache_path, "0.1.0-test")
            .expect("load_disk_cache should round-trip CachedConstSig cleanly");

        assert_eq!(loaded.module_signatures[&ModuleId(0)].consts, consts);

        let _ = std::fs::remove_dir_all(cache_path.parent().unwrap());
    }
}

