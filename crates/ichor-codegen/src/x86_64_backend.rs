use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static ELF_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

use ichor_ir_types::{BinaryOp, StructInfo, Type, UnaryOp};
use ichor_mir::*;
use ichor_span::{Diagnostic, Span};

const ELF_BASE_VADDR: u64 = 0x0040_0000;
const ELF_HEADER_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;
const CODE_OFFSET: usize = ELF_HEADER_SIZE + PHDR_SIZE; // 120 = 0x78
const ALLOC_STATE_SIZE: usize = 160; // heap_cur(8) + heap_end(8) + 16 free_heads(128) + pad(16)

pub const NATIVE_MODULE_MAGIC: &[u8; 8] = b"ICHORNAT";
pub const NATIVE_MODULE_VERSION: u32 = 1;

/// Relocatable per-module x86_64 machine code artifact for incremental `native-elf64` builds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeModuleArtifact {
    /// Position-independent x86_64 machine code for all functions in this module.
    /// Each function entry is 16-byte aligned relative to the start of `code`.
    pub code: Vec<u8>,
    /// Exported function entry offsets `(symbol_name, byte_offset_in_code)`.
    pub exports: Vec<(String, usize)>,
    /// Unresolved `rel32` call fixups `(displacement_offset_in_code, callee_symbol_name)`.
    pub call_fixups: Vec<(usize, String)>,
    /// True if any function in this module allocates or frees heap memory.
    pub uses_heap: bool,
    /// If this module defines `main`, `Some(true)` if `main` returns `()`, `Some(false)` otherwise.
    pub main_returns_unit: Option<bool>,
}

fn native_fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl NativeModuleArtifact {
    /// Serializes this relocatable module artifact into a self-validating binary blob
    /// with magic header, format version, and trailing FNV-1a 64-bit checksum.
    pub fn to_bytes(&self) -> Vec<u8> {
        let est = 32
            + self.code.len()
            + self.exports.len() * 24
            + self.call_fixups.len() * 24;
        let mut buf = Vec::with_capacity(est);
        buf.extend_from_slice(NATIVE_MODULE_MAGIC);
        buf.extend_from_slice(&NATIVE_MODULE_VERSION.to_le_bytes());
        buf.push(if self.uses_heap { 1 } else { 0 });
        buf.push(match self.main_returns_unit {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        });

        buf.extend_from_slice(&(self.code.len() as u32).to_le_bytes());
        buf.extend_from_slice(&self.code);

        buf.extend_from_slice(&(self.exports.len() as u32).to_le_bytes());
        for (name, off) in &self.exports {
            buf.extend_from_slice(&(name.len() as u32).to_le_bytes());
            buf.extend_from_slice(name.as_bytes());
            buf.extend_from_slice(&(*off as u32).to_le_bytes());
        }

        buf.extend_from_slice(&(self.call_fixups.len() as u32).to_le_bytes());
        for (pos, callee) in &self.call_fixups {
            buf.extend_from_slice(&(*pos as u32).to_le_bytes());
            buf.extend_from_slice(&(callee.len() as u32).to_le_bytes());
            buf.extend_from_slice(callee.as_bytes());
        }

        let checksum = native_fnv1a_64(&buf);
        buf.extend_from_slice(&checksum.to_le_bytes());
        buf
    }

    /// Deserializes and validates a cached native module blob, returning `Err` without panicking
    /// on magic mismatch, version mismatch, checksum mismatch, truncation, or invalid offsets.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        // Minimum header (8 + 4 + 1 + 1 + 4 + 4 + 4) + checksum (8) = 34 bytes
        if bytes.len() < 34 {
            return Err("native module artifact truncated".into());
        }
        let payload_len = bytes.len() - 8;
        let expected_checksum = u64::from_le_bytes(bytes[payload_len..].try_into().unwrap());
        let actual_checksum = native_fnv1a_64(&bytes[..payload_len]);
        if expected_checksum != actual_checksum {
            return Err("native module artifact checksum mismatch".into());
        }

        let payload = &bytes[..payload_len];
        let mut pos = 0usize;

        let read_exact = |pos: &mut usize, n: usize| -> Result<&[u8], String> {
            if *pos + n > payload.len() {
                return Err("unexpected EOF in native module artifact".into());
            }
            let slice = &payload[*pos..*pos + n];
            *pos += n;
            Ok(slice)
        };
        let read_u32 = |pos: &mut usize| -> Result<u32, String> {
            let b = read_exact(pos, 4)?;
            Ok(u32::from_le_bytes(b.try_into().unwrap()))
        };
        let read_str = |pos: &mut usize| -> Result<String, String> {
            let len = read_u32(pos)? as usize;
            let b = read_exact(pos, len)?;
            std::str::from_utf8(b)
                .map(|s| s.to_string())
                .map_err(|_| "invalid UTF-8 in native module artifact".into())
        };

        let magic = read_exact(&mut pos, NATIVE_MODULE_MAGIC.len())?;
        if magic != NATIVE_MODULE_MAGIC {
            return Err("invalid native module artifact magic".into());
        }

        let version = read_u32(&mut pos)?;
        if version != NATIVE_MODULE_VERSION {
            return Err(format!(
                "native module artifact version mismatch: expected {}, found {}",
                NATIVE_MODULE_VERSION, version
            ));
        }

        let uses_heap = match read_exact(&mut pos, 1)?[0] {
            0 => false,
            1 => true,
            other => return Err(format!("invalid uses_heap tag {}", other)),
        };

        let main_returns_unit = match read_exact(&mut pos, 1)?[0] {
            0 => None,
            1 => Some(false),
            2 => Some(true),
            other => return Err(format!("invalid main_returns_unit tag {}", other)),
        };

        let code_len = read_u32(&mut pos)? as usize;
        let code = read_exact(&mut pos, code_len)?.to_vec();

        let exports_count = read_u32(&mut pos)? as usize;
        let mut exports = Vec::with_capacity(exports_count.min(4096));
        for _ in 0..exports_count {
            let name = read_str(&mut pos)?;
            let off = read_u32(&mut pos)? as usize;
            if off > code.len() {
                return Err("export offset out of bounds in native module artifact".into());
            }
            exports.push((name, off));
        }

        let fixups_count = read_u32(&mut pos)? as usize;
        let mut call_fixups = Vec::with_capacity(fixups_count.min(16384));
        for _ in 0..fixups_count {
            let fixup_pos = read_u32(&mut pos)? as usize;
            if fixup_pos.checked_add(4).is_none_or(|end| end > code.len()) {
                return Err("call fixup offset out of bounds in native module artifact".into());
            }
            let callee = read_str(&mut pos)?;
            call_fixups.push((fixup_pos, callee));
        }

        if pos != payload.len() {
            return Err("trailing unconsumed bytes in native module artifact".into());
        }

        Ok(Self {
            code,
            exports,
            call_fixups,
            uses_heap,
            main_returns_unit,
        })
    }
}

struct BackendCtx<'a> {
    structs: &'a HashMap<String, StructInfo>,
    layouts: &'a HashMap<String, StructLayout>,
}

fn resolve_layouts<'a>(
    mir: &'a MirProgram,
    computed: &'a mut Option<HashMap<String, StructLayout>>,
) -> &'a HashMap<String, StructLayout> {
    if mir.layouts.is_empty() && !mir.structs.is_empty() {
        computed.insert(compute_struct_layouts(&mir.structs))
    } else {
        &mir.layouts
    }
}

fn is_aggregate_ty(ty: &Type) -> bool {
    matches!(ty, Type::Struct(_) | Type::Enum(_) | Type::Array { .. })
}

/// Returns true if the given target architecture and OS are supported by the direct
/// native ELF64 backend (`x86_64` Linux only).
pub fn is_supported_target_arch_os(arch: &str, os: &str) -> bool {
    arch == "x86_64" && os == "linux"
}

/// Returns true if the current host architecture and OS are supported by the direct
/// native ELF64 backend.
pub fn is_host_supported() -> bool {
    is_supported_target_arch_os(std::env::consts::ARCH, std::env::consts::OS)
}

/// Validates that the given target architecture and OS are supported by `--backend=native`,
/// returning `E0400` with a clear diagnostic and alternative backend suggestions otherwise.
pub fn validate_target_for_arch_os(arch: &str, os: &str) -> Result<(), Diagnostic> {
    if is_supported_target_arch_os(arch, os) {
        return Ok(());
    }
    Err(Diagnostic::error(
        "E0400",
        format!(
            "`--backend=native` currently only supports `x86_64` Linux targets (current target: `{}-{}`); use `--backend=auto`, `--backend=cranelift`, `--backend=llvm`, or `--backend=c` instead",
            arch, os
        ),
        Span::dummy(),
    ))
}

/// Validates that the current host target is supported by `--backend=native`.
pub fn validate_host_target() -> Result<(), Diagnostic> {
    validate_target_for_arch_os(std::env::consts::ARCH, std::env::consts::OS)
}

/// Validates target architecture/OS first, then MIR feature/ABI eligibility for the
/// direct x86_64 ELF64 backend. Ensures `E0410` is only emitted on supported `x86_64`
/// Linux targets for genuine MIR/ABI eligibility failures.
pub fn validate_program_for_target(
    mir: &MirProgram,
    arch: &str,
    os: &str,
) -> Result<(), Diagnostic> {
    validate_target_for_arch_os(arch, os)?;
    if !supports_program_mir(mir) {
        return Err(Diagnostic::error(
            "E0410",
            "program uses features (e.g. f64 or >8B by-value structs) not yet supported by the direct x86_64 backend; use `--backend=c`",
            Span::dummy(),
        ));
    }
    Ok(())
}

/// Returns true if the direct x86_64 ELF64 backend can natively compile this MIR program
/// on the current host target.
pub fn supports_program(mir: &MirProgram) -> bool {
    if !is_host_supported() {
        return false;
    }
    supports_program_mir(mir)
}

/// Returns true if this MIR program's types, ABI, and operations are supported by the
/// direct x86_64 ELF64 backend (independent of host architecture/OS).
pub fn supports_program_mir(mir: &MirProgram) -> bool {
    if !mir.statics.is_empty() || !mir.extern_fns.is_empty() {
        return false;
    }
    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();
    let mut computed_layouts = None;
    let layouts = resolve_layouts(mir, &mut computed_layouts);
    let mut visiting = Vec::new();

    for func in &mir.functions {
        if func.multiversion.is_some() {
            return false;
        }
        if !supports_type(&func.return_type, &struct_map, &mut visiting) {
            return false;
        }
        let ret_sz = type_size_bytes(&func.return_type, layouts);
        if ret_sz > 8 || (is_aggregate_ty(&func.return_type) && !matches!(ret_sz, 1 | 4 | 8)) {
            return false;
        }
        for &pid in &func.params {
            let pty = &func.locals[pid].ty;
            let psz = type_size_bytes(pty, layouts);
            if psz > 8 || (is_aggregate_ty(pty) && !matches!(psz, 1 | 4 | 8)) {
                return false;
            }
        }
        for l in &func.locals {
            if !supports_type(&l.ty, &struct_map, &mut visiting) {
                return false;
            }
        }
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    MirStmt::SimdStore { .. } | MirStmt::CallIndirect { .. } => return false,
                    MirStmt::Assign(place, rval) => {
                        if !supports_place(place)
                            || !supports_rvalue(place, rval, &struct_map, &mut visiting)
                        {
                            return false;
                        }
                    }
                    MirStmt::Call { callee, args, .. } => {
                        if matches!(
                            callee.as_str(),
                            "print_f64"
                                | "println_f64"
                                | "print_f32"
                                | "println_f32"
                                | "print_str"
                                | "println_str"
                                | "cpu_has_avx2"
                                | "cpu_has_fma"
                                | "cpu_has_sse4_2"
                                | "mem_alloc"
                                | "mem_realloc"
                                | "mem_dealloc"
                                | "mem_read_i64"
                                | "mem_write_i64"
                                | "mem_read_u64"
                                | "mem_write_u64"
                                | "mem_read_u8"
                                | "mem_write_u8"
                                | "mem_copy_bytes"
                                | "mem_zero_bytes"
                        ) || callee.starts_with("sys_")
                            || callee.starts_with("rt_")
                            || callee.starts_with("str_")
                        {
                            return false;
                        }
                        if !args.iter().all(supports_operand) {
                            return false;
                        }
                    }
                    MirStmt::BoundsCheck { index, .. } => {
                        if !supports_operand(index) {
                            return false;
                        }
                    }
                    MirStmt::Drop { place, ty, .. } => {
                        if !supports_place(place) || !supports_type(ty, &struct_map, &mut visiting)
                        {
                            return false;
                        }
                    }
                }
            }
            match &bb.terminator {
                Terminator::Goto(_)
                | Terminator::Unreachable
                | Terminator::Trap
                | Terminator::Return(None) => {}
                Terminator::Branch { cond, .. } => {
                    if !supports_operand(cond) {
                        return false;
                    }
                }
                Terminator::Return(Some(op)) => {
                    if !supports_operand(op) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn supports_place(place: &Place) -> bool {
    match place {
        Place::Local(_) | Place::Deref(_) => true,
        Place::Static(_) => false,
        Place::Field { base, .. } => supports_place(base),
        Place::Index { base, index, .. } => supports_place(base) && supports_operand(index),
    }
}

fn supports_operand(op: &Operand) -> bool {
    match op {
        Operand::ConstInt(_, ty) => matches!(ty, Type::I64 | Type::I32 | Type::U64 | Type::U32),
        Operand::ConstBool(_) | Operand::Unit | Operand::Move(_) => true,
        Operand::Copy(place) => supports_place(place),
        Operand::ConstFloat(_, _)
        | Operand::ConstStr(_)
        | Operand::ConstCStr(_)
        | Operand::FnAddr(_) => false,
    }
}

fn supports_rvalue(
    place: &Place,
    rval: &Rvalue,
    structs: &HashMap<String, StructInfo>,
    visiting: &mut Vec<String>,
) -> bool {
    match rval {
        Rvalue::Use(op) | Rvalue::Unary(_, op) => supports_operand(op),
        Rvalue::Binary(_, l, r) => supports_operand(l) && supports_operand(r),
        Rvalue::Ref { place: rp, .. } => supports_place(rp),
        Rvalue::Cast(op, target_ty) => {
            supports_operand(op) && supports_type(target_ty, structs, visiting)
        }
        Rvalue::BoxNew { value, inner_ty } => {
            supports_operand(value) && supports_type(inner_ty, structs, visiting)
        }
        Rvalue::StructInit { name, fields } => {
            matches!(place, Place::Local(_))
                && structs.contains_key(name)
                && fields.iter().all(|(_, op)| supports_operand(op))
        }
        Rvalue::ArrayInit { elems, elem_ty } => {
            matches!(place, Place::Local(_))
                && supports_type(elem_ty, structs, visiting)
                && elems.iter().all(supports_operand)
        }
        Rvalue::ArrayRepeat { value, elem_ty, .. } => {
            matches!(place, Place::Local(_))
                && supports_type(elem_ty, structs, visiting)
                && supports_operand(value)
        }
        Rvalue::SimdOp(_) => false,
    }
}

fn supports_type(
    ty: &Type,
    structs: &HashMap<String, StructInfo>,
    visiting: &mut Vec<String>,
) -> bool {
    match ty {
        Type::I64 | Type::I32 | Type::U64 | Type::U32 | Type::Bool | Type::Unit => true,
        Type::Ref { inner, .. } => supports_type(inner, structs, visiting),
        Type::Box(inner) => supports_type(inner, structs, visiting),
        Type::Array { elem, .. } => matches!(
            elem.as_ref(),
            Type::I64 | Type::I32 | Type::U64 | Type::U32 | Type::Bool
        ),
        Type::Struct(name) | Type::Enum(name) => {
            if visiting.iter().any(|v| v == name) {
                return true;
            }
            let Some(info) = structs.get(name) else {
                return false;
            };
            visiting.push(name.clone());
            let ok = info
                .fields
                .iter()
                .all(|(_, fty)| supports_type(fty, structs, visiting));
            visiting.pop();
            ok
        }
        Type::I8
        | Type::U8
        | Type::I16
        | Type::U16
        | Type::F32
        | Type::F64
        | Type::Str
        | Type::FnPtr { .. }
        | Type::Closure { .. }
        | Type::RawPtr { .. }
        | Type::Simd { .. }
        | Type::Char
        | Type::Never
        | Type::Generic { .. }
        | Type::Tuple(_)
        | Type::Slice(_)
        | Type::TypeParam(_)
        | Type::Error => false,
    }
}

fn program_uses_heap(mir: &MirProgram) -> bool {
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    MirStmt::Drop { .. } => return true,
                    MirStmt::Assign(_, Rvalue::BoxNew { .. }) => return true,
                    _ => {}
                }
            }
        }
    }
    false
}

/// Directly compiles Ichor MIR to a standalone static Linux x86_64 ELF64 executable
/// in memory with zero external assembler, linker, or disk I/O.
pub fn emit_elf64_bytes(mir: &MirProgram) -> Result<Vec<u8>, Diagnostic> {
    emit_elf64_bytes_with_options(mir, false)
}

pub fn emit_elf64_bytes_with_options(
    mir: &MirProgram,
    overflow_checks: bool,
) -> Result<Vec<u8>, Diagnostic> {
    validate_program_for_target(mir, std::env::consts::ARCH, std::env::consts::OS)?;
    let Some(main_fn) = mir.functions.iter().find(|f| f.name == "main") else {
        return Err(Diagnostic::error(
            "E0416",
            "no `main` function found",
            Span::dummy(),
        ));
    };

    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();
    let mut computed_layouts = None;
    let layouts = resolve_layouts(mir, &mut computed_layouts);
    let ctx = BackendCtx {
        structs: &struct_map,
        layouts,
    };

    let uses_heap = program_uses_heap(mir);
    let mut asm = X64Emitter::new();
    let mut state_vaddr_fixups: Vec<usize> = Vec::new();

    // 1. Emit _start entry stub
    let main_call_fixup = asm.emit_call_placeholder();
    if main_fn.return_type == Type::Unit {
        asm.emit_xor_r32_r32(Reg::Rdi, Reg::Rdi);
    } else {
        asm.emit_mov_rr(Reg::Rdi, Reg::Rax);
    }
    // mov eax, 60 (sys_exit); syscall
    asm.emit_mov_r_imm64(Reg::Rax, 60);
    asm.emit(&[0x0F, 0x05]);

    // 2. Emit built-in runtime routines
    let rt_print_i64 = asm.pos();
    emit_rt_print_i64(&mut asm, false);
    let rt_println_i64 = asm.pos();
    emit_rt_print_i64(&mut asm, true);
    let rt_print_bool = asm.pos();
    emit_rt_print_bool(&mut asm, false);
    let rt_println_bool = asm.pos();
    emit_rt_print_bool(&mut asm, true);
    let rt_assert = asm.pos();
    emit_rt_assert(&mut asm);
    let rt_assert_eq = asm.pos();
    emit_rt_assert_eq(&mut asm);
    let rt_panic = asm.pos();
    emit_rt_panic(&mut asm, b"explicit panic\n");

    let mut fn_offsets: HashMap<String, usize> = HashMap::new();
    fn_offsets.insert("print_i64".into(), rt_print_i64);
    fn_offsets.insert("println_i64".into(), rt_println_i64);
    fn_offsets.insert("print_bool".into(), rt_print_bool);
    fn_offsets.insert("println_bool".into(), rt_println_bool);
    fn_offsets.insert("assert".into(), rt_assert);
    fn_offsets.insert("assert_eq".into(), rt_assert_eq);
    fn_offsets.insert("panic".into(), rt_panic);

    if uses_heap {
        let rt_alloc = asm.pos();
        emit_rt_alloc(&mut asm, &mut state_vaddr_fixups);
        let rt_free = asm.pos();
        emit_rt_free(&mut asm, &mut state_vaddr_fixups);
        fn_offsets.insert("__ichor_alloc".into(), rt_alloc);
        fn_offsets.insert("__ichor_free".into(), rt_free);
    }

    // 3. Emit all user functions and record their offsets
    let mut call_fixups: Vec<(usize, String)> = Vec::new();
    call_fixups.push((main_call_fixup, "main".into()));

    const PARALLEL_MIN_FUNCS: usize = 16;
    let num_threads = if mir.functions.len() >= PARALLEL_MIN_FUNCS {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(mir.functions.len())
    } else {
        1
    };

    if num_threads <= 1 {
        for func in &mir.functions {
            // Align function entry to 16 bytes for better I-cache / branch prediction
            while !asm.pos().is_multiple_of(16) {
                asm.emit(&[0x90]); // nop
            }
            let off = asm.pos();
            fn_offsets.insert(func.name.clone(), off);
            emit_function(&mut asm, func, &ctx, &mut call_fixups, overflow_checks)?;
        }
    } else {
        let chunk_size = mir.functions.len().div_ceil(num_threads);
        let ctx_ref = &ctx;
        type ChunkOut = Result<(Vec<u8>, Vec<(String, usize)>, Vec<(usize, String)>), Diagnostic>;
        let chunk_results: Vec<ChunkOut> = std::thread::scope(|s| {
            let mut handles = Vec::new();
            for chunk in mir.functions.chunks(chunk_size) {
                handles.push(s.spawn(move || {
                    let mut local_asm = X64Emitter::new();
                    let mut local_offsets: Vec<(String, usize)> = Vec::with_capacity(chunk.len());
                    let mut local_fixups: Vec<(usize, String)> = Vec::new();
                    for func in chunk {
                        while !local_asm.pos().is_multiple_of(16) {
                            local_asm.emit(&[0x90]); // nop
                        }
                        let off = local_asm.pos();
                        local_offsets.push((func.name.clone(), off));
                        emit_function(
                            &mut local_asm,
                            func,
                            ctx_ref,
                            &mut local_fixups,
                            overflow_checks,
                        )?;
                    }
                    Ok((local_asm.code, local_offsets, local_fixups))
                }));
            }
            handles
                .into_iter()
                .map(|h| h.join().expect("x86_64 codegen thread panicked"))
                .collect()
        });

        for res in chunk_results {
            let (code, local_offsets, local_fixups) = res?;
            while !asm.pos().is_multiple_of(16) {
                asm.emit(&[0x90]); // nop
            }
            let base = asm.pos();
            asm.emit(&code);
            for (name, off) in local_offsets {
                fn_offsets.insert(name, base + off);
            }
            for (fixup_pos, callee) in local_fixups {
                call_fixups.push((base + fixup_pos, callee));
            }
        }
    }

    // 4. Patch all function call fixups
    for (fixup_pos, callee) in call_fixups {
        let Some(&target_off) = fn_offsets.get(&callee) else {
            return Err(Diagnostic::error(
                "E0417",
                format!("unresolved function `{}` in x86_64 codegen", callee),
                Span::dummy(),
            ));
        };
        asm.patch_rel32(fixup_pos, target_off);
    }

    // 5. Place BSS allocator state on its own 4KB-aligned page so writes to allocator metadata
    // never share a cache line or 4KB page with executable code (avoids x86_64 SMC stalls).
    let bss_size = if uses_heap {
        let code_end_vaddr = ELF_BASE_VADDR + (CODE_OFFSET + asm.pos()) as u64;
        let state_vaddr = (code_end_vaddr + 0xFFF) & !0xFFF;
        let pad = (state_vaddr - code_end_vaddr) as usize;
        for pos in state_vaddr_fixups {
            asm.patch_u64(pos, state_vaddr);
        }
        pad + ALLOC_STATE_SIZE
    } else {
        0
    };

    // 6. Wrap machine code in a minimal static ELF64 executable
    Ok(build_elf64(&asm.code, bss_size))
}

/// Directly compiles Ichor MIR to a standalone static Linux x86_64 ELF64 executable
/// with zero external assembler or linker invocations.
pub fn compile_elf64(mir: &MirProgram, output_path: &Path) -> Result<(), Diagnostic> {
    compile_elf64_with_options(mir, output_path, false)
}

fn write_elf64_atomic(output_path: &Path, elf_bytes: &[u8]) -> Result<(), Diagnostic> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Diagnostic::error(
                    "E0413",
                    format!("failed to create output directory: {}", e),
                    Span::dummy(),
                )
            })?;
        }
    }

    let pid = std::process::id();
    let seq = ELF_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = output_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("a.out");
    let tmp_path = output_path.with_file_name(format!(".{}.{}.{}.tmp", file_name, pid, seq));

    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| {
                Diagnostic::error(
                    "E0413",
                    format!("failed to create temporary ELF64 binary: {}", e),
                    Span::dummy(),
                )
            })?;
        if let Err(e) = file.write_all(elf_bytes) {
            drop(file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(Diagnostic::error(
                "E0413",
                format!("failed to write ELF64 binary: {}", e),
                Span::dummy(),
            ));
        }
        let mut perms = match file.metadata() {
            Ok(meta) => meta.permissions(),
            Err(e) => {
                drop(file);
                let _ = std::fs::remove_file(&tmp_path);
                return Err(Diagnostic::error("E0413", e.to_string(), Span::dummy()));
            }
        };
        perms.set_mode(0o755);
        if let Err(e) = file.set_permissions(perms) {
            drop(file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(Diagnostic::error("E0413", e.to_string(), Span::dummy()));
        }
        // `file` is dropped here so the write file descriptor is closed before rename.
    }

    if let Err(e) = std::fs::rename(&tmp_path, output_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(Diagnostic::error(
            "E0413",
            format!("failed to commit ELF64 binary: {}", e),
            Span::dummy(),
        ));
    }

    Ok(())
}

pub fn compile_elf64_with_options(
    mir: &MirProgram,
    output_path: &Path,
    overflow_checks: bool,
) -> Result<(), Diagnostic> {
    let elf_bytes = emit_elf64_bytes_with_options(mir, overflow_checks)?;
    write_elf64_atomic(output_path, &elf_bytes)
}

/// Emits a relocatable Linux x86_64 ELF64 object file (`ET_REL`) with `R_X86_64_PLT32`
/// relocations for external `ichor_eco_*` (and optional `malloc`/`free`) symbols.
pub fn emit_elf64_relocatable_with_eco(
    mir: &MirProgram,
    overflow_checks: bool,
) -> Result<Vec<u8>, Diagnostic> {
    validate_program_for_target(mir, std::env::consts::ARCH, std::env::consts::OS)?;
    let Some(main_fn) = mir.functions.iter().find(|f| f.name == "main") else {
        return Err(Diagnostic::error(
            "E0416",
            "no `main` function found",
            Span::dummy(),
        ));
    };

    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();
    let mut computed_layouts = None;
    let layouts = resolve_layouts(mir, &mut computed_layouts);
    let ctx = BackendCtx {
        structs: &struct_map,
        layouts,
    };

    let mut asm = X64Emitter::new();

    // 1. Emit C-ABI `main` entry wrapper (16-byte stack aligned before call)
    //    push rbp; mov rbp, rsp; call ichor_fn_main; [xor eax, eax]; pop rbp; ret
    asm.emit(&[0x55, 0x48, 0x89, 0xE5]);
    let main_call_fixup = asm.emit_call_placeholder();
    if main_fn.return_type == Type::Unit {
        asm.emit(&[0x31, 0xC0]); // xor eax, eax
    }
    asm.emit(&[0x5D, 0xC3]); // pop rbp; ret
    let main_stub_size = asm.pos();

    // 2. Emit position-independent built-in runtime routines
    let rt_print_i64 = asm.pos();
    emit_rt_print_i64(&mut asm, false);
    let rt_println_i64 = asm.pos();
    emit_rt_print_i64(&mut asm, true);
    let rt_print_bool = asm.pos();
    emit_rt_print_bool(&mut asm, false);
    let rt_println_bool = asm.pos();
    emit_rt_print_bool(&mut asm, true);
    let rt_assert = asm.pos();
    emit_rt_assert(&mut asm);
    let rt_assert_eq = asm.pos();
    emit_rt_assert_eq(&mut asm);
    let rt_panic = asm.pos();
    emit_rt_panic(&mut asm, b"explicit panic\n");

    let mut fn_offsets: HashMap<String, usize> = HashMap::new();
    fn_offsets.insert("print_i64".into(), rt_print_i64);
    fn_offsets.insert("println_i64".into(), rt_println_i64);
    fn_offsets.insert("print_bool".into(), rt_print_bool);
    fn_offsets.insert("println_bool".into(), rt_println_bool);
    fn_offsets.insert("assert".into(), rt_assert);
    fn_offsets.insert("assert_eq".into(), rt_assert_eq);
    fn_offsets.insert("panic".into(), rt_panic);

    // 3. Emit all user functions
    let mut call_fixups: Vec<(usize, String)> = Vec::new();
    call_fixups.push((main_call_fixup, "main".into()));

    for func in &mir.functions {
        while !asm.pos().is_multiple_of(16) {
            asm.emit(&[0x90]); // nop
        }
        let off = asm.pos();
        fn_offsets.insert(func.name.clone(), off);
        emit_function(&mut asm, func, &ctx, &mut call_fixups, overflow_checks)?;
    }

    // 4. Patch internal calls and collect external relocations (`ichor_eco_*`, `malloc`, `free`)
    let mut ext_relocs: Vec<(usize, String)> = Vec::new();
    for (fixup_pos, callee) in call_fixups {
        if let Some(&target_off) = fn_offsets.get(&callee) {
            asm.patch_rel32(fixup_pos, target_off);
        } else if callee.starts_with("eco_") {
            ext_relocs.push((fixup_pos, format!("ichor_{}", callee)));
        } else if callee == "__ichor_alloc" {
            ext_relocs.push((fixup_pos, "malloc".to_string()));
        } else if callee == "__ichor_free" {
            ext_relocs.push((fixup_pos, "free".to_string()));
        } else {
            return Err(Diagnostic::error(
                "E0417",
                format!("unresolved function `{}` in x86_64 codegen", callee),
                Span::dummy(),
            ));
        }
    }

    Ok(build_elf64_relocatable(&asm.code, main_stub_size, &ext_relocs))
}

/// Packages x86_64 machine code and external `R_X86_64_PLT32` call relocations into a
/// standard ELF64 relocatable object file (`.o`) exporting C-ABI `main`.
fn build_elf64_relocatable(
    text: &[u8],
    main_size: usize,
    ext_relocs: &[(usize, String)],
) -> Vec<u8> {
    // Build .strtab and symbol table (index 0 = STN_UNDEF, index 1 = global `main`, 2.. = UND externs)
    let mut strtab: Vec<u8> = vec![0];
    let add_str = |tbl: &mut Vec<u8>, s: &str| -> u32 {
        let off = tbl.len() as u32;
        tbl.extend_from_slice(s.as_bytes());
        tbl.push(0);
        off
    };

    let main_name_off = add_str(&mut strtab, "main");
    let mut ext_sym_indices: HashMap<&str, u32> = HashMap::new();
    let mut ext_sym_name_offs: Vec<u32> = Vec::new();
    for (_, sym) in ext_relocs {
        if !ext_sym_indices.contains_key(sym.as_str()) {
            let idx = (2 + ext_sym_name_offs.len()) as u32;
            let noff = add_str(&mut strtab, sym);
            ext_sym_indices.insert(sym.as_str(), idx);
            ext_sym_name_offs.push(noff);
        }
    }

    let mut symtab: Vec<u8> = Vec::with_capacity((2 + ext_sym_name_offs.len()) * 24);
    // Symbol 0: STN_UNDEF
    symtab.extend_from_slice(&[0u8; 24]);
    // Symbol 1: global STT_FUNC `main` at .text + 0
    symtab.extend_from_slice(&main_name_off.to_le_bytes()); // st_name
    symtab.push(0x12); // STB_GLOBAL (1 << 4) | STT_FUNC (2)
    symtab.push(0); // st_other
    symtab.extend_from_slice(&1u16.to_le_bytes()); // st_shndx = .text (1)
    symtab.extend_from_slice(&0u64.to_le_bytes()); // st_value = 0
    symtab.extend_from_slice(&(main_size as u64).to_le_bytes()); // st_size
    // Symbols 2..: UND global symbols
    for noff in ext_sym_name_offs {
        symtab.extend_from_slice(&noff.to_le_bytes()); // st_name
        symtab.push(0x10); // STB_GLOBAL (1 << 4) | STT_NOTYPE (0)
        symtab.push(0); // st_other
        symtab.extend_from_slice(&0u16.to_le_bytes()); // st_shndx = SHN_UNDEF (0)
        symtab.extend_from_slice(&0u64.to_le_bytes()); // st_value
        symtab.extend_from_slice(&0u64.to_le_bytes()); // st_size
    }

    // Build .rela.text (R_X86_64_PLT32 = 4, r_addend = -4)
    let mut rela_text: Vec<u8> = Vec::with_capacity(ext_relocs.len() * 24);
    for (fixup_pos, sym) in ext_relocs {
        let sym_idx = ext_sym_indices[sym.as_str()] as u64;
        let r_info: u64 = (sym_idx << 32) | 4; // R_X86_64_PLT32
        rela_text.extend_from_slice(&(*fixup_pos as u64).to_le_bytes());
        rela_text.extend_from_slice(&r_info.to_le_bytes());
        rela_text.extend_from_slice(&(-4i64).to_le_bytes());
    }

    // Build .shstrtab
    let mut shstrtab: Vec<u8> = vec![0];
    let sh_text_name = add_str(&mut shstrtab, ".text");
    let sh_rela_name = add_str(&mut shstrtab, ".rela.text");
    let sh_symtab_name = add_str(&mut shstrtab, ".symtab");
    let sh_strtab_name = add_str(&mut shstrtab, ".strtab");
    let sh_shstrtab_name = add_str(&mut shstrtab, ".shstrtab");
    let sh_gnustack_name = add_str(&mut shstrtab, ".note.GNU-stack");

    // Layout file sections
    let mut out: Vec<u8> = Vec::with_capacity(
        64 + text.len() + rela_text.len() + symtab.len() + strtab.len() + shstrtab.len() + 7 * 64 + 64,
    );
    out.resize(64, 0); // Reserve ELF64 header

    let align_up = |buf: &mut Vec<u8>, align: usize| {
        while !buf.len().is_multiple_of(align) {
            buf.push(0);
        }
    };

    align_up(&mut out, 16);
    let text_off = out.len() as u64;
    out.extend_from_slice(text);

    align_up(&mut out, 8);
    let rela_off = out.len() as u64;
    out.extend_from_slice(&rela_text);

    align_up(&mut out, 8);
    let symtab_off = out.len() as u64;
    out.extend_from_slice(&symtab);

    let strtab_off = out.len() as u64;
    out.extend_from_slice(&strtab);

    let shstrtab_off = out.len() as u64;
    out.extend_from_slice(&shstrtab);

    let gnustack_off = out.len() as u64;

    align_up(&mut out, 8);
    let shoff = out.len() as u64;

    // Emit 7 section headers
    let write_shdr = |buf: &mut Vec<u8>,
                      sh_name: u32,
                      sh_type: u32,
                      sh_flags: u64,
                      sh_offset: u64,
                      sh_size: u64,
                      sh_link: u32,
                      sh_info: u32,
                      sh_addralign: u64,
                      sh_entsize: u64| {
        buf.extend_from_slice(&sh_name.to_le_bytes());
        buf.extend_from_slice(&sh_type.to_le_bytes());
        buf.extend_from_slice(&sh_flags.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes()); // sh_addr
        buf.extend_from_slice(&sh_offset.to_le_bytes());
        buf.extend_from_slice(&sh_size.to_le_bytes());
        buf.extend_from_slice(&sh_link.to_le_bytes());
        buf.extend_from_slice(&sh_info.to_le_bytes());
        buf.extend_from_slice(&sh_addralign.to_le_bytes());
        buf.extend_from_slice(&sh_entsize.to_le_bytes());
    };

    // 0: SHT_NULL
    write_shdr(&mut out, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    // 1: .text (SHT_PROGBITS=1, SHF_ALLOC|SHF_EXECINSTR=6)
    write_shdr(&mut out, sh_text_name, 1, 6, text_off, text.len() as u64, 0, 0, 16, 0);
    // 2: .rela.text (SHT_RELA=4, SHF_INFO_LINK=0x40, sh_link=.symtab(3), sh_info=.text(1))
    write_shdr(
        &mut out,
        sh_rela_name,
        4,
        0x40,
        rela_off,
        rela_text.len() as u64,
        3,
        1,
        8,
        24,
    );
    // 3: .symtab (SHT_SYMTAB=2, sh_link=.strtab(4), sh_info=1 (first global symbol))
    write_shdr(
        &mut out,
        sh_symtab_name,
        2,
        0,
        symtab_off,
        symtab.len() as u64,
        4,
        1,
        8,
        24,
    );
    // 4: .strtab (SHT_STRTAB=3)
    write_shdr(&mut out, sh_strtab_name, 3, 0, strtab_off, strtab.len() as u64, 0, 0, 1, 0);
    // 5: .shstrtab (SHT_STRTAB=3)
    write_shdr(
        &mut out,
        sh_shstrtab_name,
        3,
        0,
        shstrtab_off,
        shstrtab.len() as u64,
        0,
        0,
        1,
        0,
    );
    // 6: .note.GNU-stack (SHT_PROGBITS=1, non-executable)
    write_shdr(&mut out, sh_gnustack_name, 1, 0, gnustack_off, 0, 0, 0, 1, 0);

    // Fill ELF64 header at offset 0
    out[0..4].copy_from_slice(b"\x7FELF");
    out[4] = 2; // ELFCLASS64
    out[5] = 1; // ELFDATA2LSB
    out[6] = 1; // EV_CURRENT
    out[7] = 0; // ELFOSABI_NONE
    out[16..18].copy_from_slice(&1u16.to_le_bytes()); // e_type = ET_REL
    out[18..20].copy_from_slice(&62u16.to_le_bytes()); // e_machine = EM_X86_64
    out[20..24].copy_from_slice(&1u32.to_le_bytes()); // e_version = 1
    out[40..48].copy_from_slice(&shoff.to_le_bytes()); // e_shoff
    out[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    out[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
    out[60..62].copy_from_slice(&7u16.to_le_bytes()); // e_shnum
    out[62..64].copy_from_slice(&5u16.to_le_bytes()); // e_shstrndx = .shstrtab

    out
}

/// Compiles a native x86_64 MIR program that calls `eco_*` intrinsics by emitting a
/// relocatable ELF64 `.o` object and linking it with the cached `libichor_eco_rt.a` static
/// library using `resolved_linker`. Returns `(codegen_us, link_us)`.
pub fn compile_native_with_eco(
    mir: &MirProgram,
    output_path: &Path,
    overflow_checks: bool,
    resolved_linker: &crate::linker::ResolvedLinker,
    sanitizer: crate::SanitizerMode,
) -> Result<(u128, u128), Diagnostic> {
    let codegen_start = std::time::Instant::now();
    let obj_bytes = emit_elf64_relocatable_with_eco(mir, overflow_checks)?;
    let tmp_obj = crate::cgu::unique_temp_path(output_path, "native_eco.o");
    std::fs::write(&tmp_obj, &obj_bytes).map_err(|e| {
        Diagnostic::error(
            "E0413",
            format!("failed to write native relocatable object file: {}", e),
            Span::dummy(),
        )
    })?;

    let eco_lib = crate::ecosystem_runtime_c::ensure_eco_runtime_static_lib(
        None,
        2,
        &crate::TargetConfig::default(),
        sanitizer,
        resolved_linker.platform,
    )?;
    let codegen_us = codegen_start.elapsed().as_micros();

    let link_start = std::time::Instant::now();
    let driver = crate::linker::find_link_driver(resolved_linker);
    let link_args =
        resolved_linker.build_driver_link_args(driver, crate::linker::default_link_threads());
    let mut cmd = std::process::Command::new(driver);
    for arg in &link_args {
        cmd.arg(arg);
    }
    cmd.arg(&tmp_obj).arg(&eco_lib);
    if resolved_linker.platform != crate::linker::TargetPlatform::Windows {
        cmd.arg("-pthread");
    }
    for flag in resolved_linker.build_eco_link_args() {
        cmd.arg(flag);
    }
    for flag in sanitizer.link_flags() {
        cmd.arg(flag);
    }
    let status = cmd.arg("-o").arg(output_path).output();
    let link_us = link_start.elapsed().as_micros();
    let _ = std::fs::remove_file(&tmp_obj);

    match status {
        Ok(out) if out.status.success() => Ok((codegen_us, link_us)),
        Ok(out) => Err(Diagnostic::error(
            "E0413",
            format!(
                "native x86_64 eco link failed ({} with {}): {}",
                driver,
                resolved_linker.display_name,
                String::from_utf8_lossy(&out.stderr)
            ),
            Span::dummy(),
        )),
        Err(e) => Err(Diagnostic::error(
            "E0413",
            format!("failed to invoke linker driver `{}`: {}", driver, e),
            Span::dummy(),
        )),
    }
}

/// Compiles a single module's MIR into a relocatable x86_64 `NativeModuleArtifact`
/// with 16-byte-aligned function entries and unresolved `rel32` call fixups.
pub fn compile_module_artifact(
    mir: &MirProgram,
    overflow_checks: bool,
) -> Result<NativeModuleArtifact, Diagnostic> {
    validate_program_for_target(mir, std::env::consts::ARCH, std::env::consts::OS)?;

    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();
    let mut computed_layouts = None;
    let layouts = resolve_layouts(mir, &mut computed_layouts);
    let ctx = BackendCtx {
        structs: &struct_map,
        layouts,
    };

    let uses_heap = program_uses_heap(mir);
    let mut asm = X64Emitter::new();
    let mut exports: Vec<(String, usize)> = Vec::with_capacity(mir.functions.len());
    let mut call_fixups: Vec<(usize, String)> = Vec::new();
    let mut main_returns_unit: Option<bool> = None;

    for func in &mir.functions {
        while !asm.pos().is_multiple_of(16) {
            asm.emit(&[0x90]); // nop
        }
        let off = asm.pos();
        exports.push((func.name.clone(), off));
        if func.name == "main" {
            main_returns_unit = Some(func.return_type == Type::Unit);
        }
        emit_function(&mut asm, func, &ctx, &mut call_fixups, overflow_checks)?;
    }

    Ok(NativeModuleArtifact {
        code: asm.code,
        exports,
        call_fixups,
        uses_heap,
        main_returns_unit,
    })
}

/// Links one or more cached/newly-compiled `NativeModuleArtifact`s completely in memory,
/// emitting `_start`, built-in runtime routines, 16-byte-aligned module code, patched
/// `rel32` call offsets, and a standalone static Linux x86_64 ELF64 executable.
pub fn link_module_artifacts(artifacts: &[NativeModuleArtifact]) -> Result<Vec<u8>, Diagnostic> {
    let Some(main_returns_unit) = artifacts.iter().find_map(|a| a.main_returns_unit) else {
        return Err(Diagnostic::error(
            "E0416",
            "no `main` function found",
            Span::dummy(),
        ));
    };

    let uses_heap = artifacts.iter().any(|a| a.uses_heap);
    let mut asm = X64Emitter::new();
    let mut state_vaddr_fixups: Vec<usize> = Vec::new();

    // 1. Emit _start entry stub
    let main_call_fixup = asm.emit_call_placeholder();
    if main_returns_unit {
        asm.emit_xor_r32_r32(Reg::Rdi, Reg::Rdi);
    } else {
        asm.emit_mov_rr(Reg::Rdi, Reg::Rax);
    }
    // mov eax, 60 (sys_exit); syscall
    asm.emit_mov_r_imm64(Reg::Rax, 60);
    asm.emit(&[0x0F, 0x05]);

    // 2. Emit built-in runtime routines
    let rt_print_i64 = asm.pos();
    emit_rt_print_i64(&mut asm, false);
    let rt_println_i64 = asm.pos();
    emit_rt_print_i64(&mut asm, true);
    let rt_print_bool = asm.pos();
    emit_rt_print_bool(&mut asm, false);
    let rt_println_bool = asm.pos();
    emit_rt_print_bool(&mut asm, true);
    let rt_assert = asm.pos();
    emit_rt_assert(&mut asm);
    let rt_assert_eq = asm.pos();
    emit_rt_assert_eq(&mut asm);
    let rt_panic = asm.pos();
    emit_rt_panic(&mut asm, b"explicit panic\n");

    let total_exports: usize = artifacts.iter().map(|a| a.exports.len()).sum();
    let mut fn_offsets: HashMap<String, usize> = HashMap::with_capacity(total_exports + 10);
    fn_offsets.insert("print_i64".into(), rt_print_i64);
    fn_offsets.insert("println_i64".into(), rt_println_i64);
    fn_offsets.insert("print_bool".into(), rt_print_bool);
    fn_offsets.insert("println_bool".into(), rt_println_bool);
    fn_offsets.insert("assert".into(), rt_assert);
    fn_offsets.insert("assert_eq".into(), rt_assert_eq);
    fn_offsets.insert("panic".into(), rt_panic);

    if uses_heap {
        let rt_alloc = asm.pos();
        emit_rt_alloc(&mut asm, &mut state_vaddr_fixups);
        let rt_free = asm.pos();
        emit_rt_free(&mut asm, &mut state_vaddr_fixups);
        fn_offsets.insert("__ichor_alloc".into(), rt_alloc);
        fn_offsets.insert("__ichor_free".into(), rt_free);
    }

    // 3. Append each module's relocatable code at a 16-byte aligned boundary
    let total_fixups: usize = artifacts.iter().map(|a| a.call_fixups.len()).sum();
    let mut call_fixups: Vec<(usize, String)> = Vec::with_capacity(total_fixups + 1);
    call_fixups.push((main_call_fixup, "main".into()));

    for art in artifacts {
        if art.code.is_empty() && art.exports.is_empty() {
            continue;
        }
        while !asm.pos().is_multiple_of(16) {
            asm.emit(&[0x90]); // nop
        }
        let base_off = asm.pos();
        asm.emit(&art.code);
        for (name, off) in &art.exports {
            fn_offsets.insert(name.clone(), base_off + *off);
        }
        for (fixup_pos, callee) in &art.call_fixups {
            call_fixups.push((base_off + *fixup_pos, callee.clone()));
        }
    }

    // 4. Patch all function call fixups in memory
    for (fixup_pos, callee) in call_fixups {
        let Some(&target_off) = fn_offsets.get(&callee) else {
            return Err(Diagnostic::error(
                "E0417",
                format!("unresolved function `{}` in x86_64 codegen", callee),
                Span::dummy(),
            ));
        };
        asm.patch_rel32(fixup_pos, target_off);
    }

    // 5. Place BSS allocator state on its own 4KB-aligned page
    let bss_size = if uses_heap {
        let code_end_vaddr = ELF_BASE_VADDR + (CODE_OFFSET + asm.pos()) as u64;
        let state_vaddr = (code_end_vaddr + 0xFFF) & !0xFFF;
        let pad = (state_vaddr - code_end_vaddr) as usize;
        for pos in state_vaddr_fixups {
            asm.patch_u64(pos, state_vaddr);
        }
        pad + ALLOC_STATE_SIZE
    } else {
        0
    };

    // 6. Emit minimal static ELF64 executable
    Ok(build_elf64(&asm.code, bss_size))
}

/// Links `NativeModuleArtifact`s in memory and atomically writes the static ELF64 executable
/// to `output_path` with `0o755` permissions (safe with hard-linked caches and concurrent runs).
pub fn link_module_artifacts_to_file(
    artifacts: &[NativeModuleArtifact],
    output_path: &Path,
) -> Result<(), Diagnostic> {
    let elf_bytes = link_module_artifacts(artifacts)?;
    write_elf64_atomic(output_path, &elf_bytes)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MemWidth {
    B1,
    B4,
    B8,
}

fn mem_width_for_size(sz: usize) -> MemWidth {
    match sz {
        1 => MemWidth::B1,
        4 => MemWidth::B4,
        _ => MemWidth::B8,
    }
}

fn mem_width_for_type(ty: &Type, layouts: &HashMap<String, StructLayout>) -> MemWidth {
    mem_width_for_size(type_size_bytes(ty, layouts))
}

fn type_size_bytes(ty: &Type, layouts: &HashMap<String, StructLayout>) -> usize {
    layout_of(ty, layouts).size
}

fn type_align_bytes(ty: &Type, layouts: &HashMap<String, StructLayout>) -> usize {
    layout_of(ty, layouts).align.max(1)
}

fn array_elem_stride(elem_ty: &Type, layouts: &HashMap<String, StructLayout>) -> usize {
    let elem_l = layout_of(elem_ty, layouts);
    let align = elem_l.align.max(1);
    (elem_l.size + align - 1) & !(align - 1)
}

fn field_layout<'a>(
    struct_name: &str,
    field: &str,
    layouts: &'a HashMap<String, StructLayout>,
) -> Option<&'a FieldLayout> {
    layouts
        .get(struct_name)
        .and_then(|s| s.fields.iter().find(|f| f.name == field))
}

fn field_byte_offset(
    struct_name: &str,
    field: &str,
    layouts: &HashMap<String, StructLayout>,
) -> usize {
    field_layout(struct_name, field, layouts)
        .map(|f| f.offset)
        .unwrap_or(0)
}

fn place_type(
    place: &Place,
    func: &MirFunction,
    layouts: &HashMap<String, StructLayout>,
) -> Option<Type> {
    match place {
        Place::Local(lid) => func.locals.get(*lid).map(|l| l.ty.clone()),
        Place::Static(_) => None,
        Place::Deref(lid) => match &func.locals.get(*lid)?.ty {
            Type::Ref { inner, .. } | Type::Box(inner) | Type::RawPtr { inner, .. } => {
                Some((**inner).clone())
            }
            _ => None,
        },
        Place::Field {
            struct_name, field, ..
        } => field_layout(struct_name, field, layouts).map(|f| f.ty.clone()),
        Place::Index {
            base, through_ptr, ..
        } => {
            let base_ty = place_type(base, func, layouts)?;
            if *through_ptr {
                match base_ty {
                    Type::Ref { inner, .. } | Type::Box(inner) | Type::RawPtr { inner, .. } => {
                        match *inner {
                            Type::Array { elem, .. } => Some(*elem),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            } else {
                match base_ty {
                    Type::Array { elem, .. } => Some(*elem),
                    _ => None,
                }
            }
        }
    }
}

fn operand_type(
    op: &Operand,
    func: &MirFunction,
    layouts: &HashMap<String, StructLayout>,
) -> Option<Type> {
    match op {
        Operand::ConstInt(_, ty) => Some(ty.clone()),
        Operand::ConstFloat(_, ty) => Some(ty.clone()),
        Operand::ConstBool(_) => Some(Type::Bool),
        Operand::Unit => Some(Type::Unit),
        Operand::Move(lid) => func.locals.get(*lid).map(|l| l.ty.clone()),
        Operand::Copy(place) => place_type(place, func, layouts),
        Operand::ConstStr(_) | Operand::ConstCStr(_) | Operand::FnAddr(_) => None,
    }
}

fn is_32bit_operand(
    op: &Operand,
    func: &MirFunction,
    layouts: &HashMap<String, StructLayout>,
) -> bool {
    matches!(operand_type(op, func, layouts), Some(Type::I32 | Type::U32))
}

// ============================================================================
// Register Allocation & Function Analysis
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Loc {
    Reg(Reg),
    Stack(i32), // offset relative to rbp
}

struct FnLayout {
    locs: Vec<Loc>,
    callee_saved_used: Vec<Reg>,
    use_frame_ptr: bool,
    frame_size: u32,
    local_reads: Vec<usize>,
}

const SYSV_ARG_REGS: [Reg; 6] = [Reg::Rdi, Reg::Rsi, Reg::Rdx, Reg::Rcx, Reg::R8, Reg::R9];

/// Returns `Some(lid)` only if taking `&place` requires `lid` itself to reside on the stack
/// (not when `place` dereferences a pointer held in `lid`).
fn direct_addr_taken_local(place: &Place) -> Option<LocalId> {
    match place {
        Place::Local(lid) => Some(*lid),
        Place::Static(_) | Place::Deref(_) => None,
        Place::Field {
            base, through_ptr, ..
        }
        | Place::Index {
            base, through_ptr, ..
        } => {
            if *through_ptr {
                None
            } else {
                direct_addr_taken_local(base)
            }
        }
    }
}

fn find_fused_cmp_local(bb: &BasicBlock, local_reads: &[usize]) -> Option<LocalId> {
    if let Terminator::Branch {
        cond: Operand::Copy(Place::Local(cid)) | Operand::Move(cid),
        ..
    } = &bb.terminator
    {
        if local_reads[*cid] == 1 {
            if let Some(MirStmt::Assign(Place::Local(dst), Rvalue::Binary(op, _, _))) =
                bb.stmts.last()
            {
                if dst == cid && is_comparison_op(*op) {
                    return Some(*cid);
                }
            }
        }
    }
    None
}

fn analyze_and_allocate(func: &MirFunction, ctx: &BackendCtx) -> FnLayout {
    let n_locals = func.locals.len();
    let mut addr_taken = vec![false; n_locals];
    let mut is_leaf = true;
    let mut max_call_args: usize = 0;
    let mut uses_div = false;
    let mut uses_rcx_special = false; // variable shift or rep movsb/stos*
    let mut uses_rep_string = false; // rep movsb/stos* clobbers rdi/rsi/rcx
    let mut is_param = vec![false; n_locals];
    for &pid in &func.params {
        is_param[pid] = true;
    }

    let local_sizes: Vec<usize> = func
        .locals
        .iter()
        .map(|d| type_size_bytes(&d.ty, ctx.layouts))
        .collect();

    // Estimate block weights (blocks inside loops get 16x weight)
    let mut block_weight = vec![1u64; func.blocks.len()];
    for bb in &func.blocks {
        let mut mark_loop = |target: BlockId| {
            if target <= bb.id {
                for weight in &mut block_weight[target..=bb.id] {
                    *weight = weight.saturating_mul(16).min(1 << 20);
                }
            }
        };
        match bb.terminator {
            Terminator::Goto(t) => mark_loop(t),
            Terminator::Branch {
                then_bb, else_bb, ..
            } => {
                mark_loop(then_bb);
                mark_loop(else_bb);
            }
            _ => {}
        }
    }

    struct LocalScanState {
        weights: Vec<u64>,
        reads: Vec<usize>,
        // None=unused, Some(Some(bb))=single bb, Some(None)=multi bb
        local_blocks: Vec<Option<Option<BlockId>>>,
        first_pos: Vec<Option<usize>>,
        last_pos: Vec<Option<usize>>,
        read_after_alloc: Vec<bool>,
    }

    impl LocalScanState {
        fn new(n_locals: usize) -> Self {
            Self {
                weights: vec![0u64; n_locals],
                reads: vec![0usize; n_locals],
                local_blocks: vec![None; n_locals],
                first_pos: vec![None; n_locals],
                last_pos: vec![None; n_locals],
                read_after_alloc: vec![false; n_locals],
            }
        }

        fn mark_bb(&mut self, lid: LocalId, bbid: BlockId) {
            self.local_blocks[lid] = match self.local_blocks[lid] {
                None => Some(Some(bbid)),
                Some(Some(prev)) if prev == bbid => Some(Some(bbid)),
                _ => Some(None),
            };
        }

        fn record_use(
            &mut self,
            lid: LocalId,
            w: u64,
            bbid: BlockId,
            pos: usize,
            is_read: bool,
            is_box_new_val: bool,
        ) {
            self.weights[lid] = self.weights[lid].saturating_add(w);
            self.mark_bb(lid, bbid);
            if self.first_pos[lid].is_none() {
                self.first_pos[lid] = Some(pos);
            }
            self.last_pos[lid] = Some(pos);
            if is_read {
                self.reads[lid] += 1;
            }
            if is_box_new_val {
                // `BoxNew` calls `__ichor_alloc` BEFORE reading `value`,
                // so `value` must survive across the allocation call.
                self.read_after_alloc[lid] = true;
            }
        }

        fn bump_place(
            &mut self,
            place: &Place,
            w: u64,
            bbid: BlockId,
            pos: usize,
            is_write: bool,
            is_box_new_val: bool,
        ) {
            match place {
                Place::Local(lid) => {
                    self.record_use(*lid, w, bbid, pos, !is_write, is_box_new_val);
                }
                Place::Static(_) => {}
                Place::Deref(lid) => {
                    self.record_use(*lid, w, bbid, pos, true, is_box_new_val);
                }
                Place::Field { base, .. } => {
                    self.bump_place(base, w, bbid, pos, is_write, is_box_new_val);
                }
                Place::Index { base, index, .. } => {
                    self.bump_place(base, w, bbid, pos, is_write, is_box_new_val);
                    self.bump_operand(index, w, bbid, pos, is_box_new_val);
                }
            }
        }

        fn bump_operand(
            &mut self,
            op: &Operand,
            w: u64,
            bbid: BlockId,
            pos: usize,
            is_box_new_val: bool,
        ) {
            match op {
                Operand::Copy(p) => self.bump_place(p, w, bbid, pos, false, is_box_new_val),
                Operand::Move(lid) => {
                    self.record_use(*lid, w, bbid, pos, true, is_box_new_val);
                }
                _ => {}
            }
        }
    }

    let mut scan = LocalScanState::new(n_locals);
    let mut block_calls: Vec<Vec<usize>> = vec![Vec::new(); func.blocks.len()];

    for &pid in &func.params {
        scan.mark_bb(pid, 0);
    }

    for bb in &func.blocks {
        let w = block_weight[bb.id];
        let calls = &mut block_calls[bb.id];
        for (stmt_idx, stmt) in bb.stmts.iter().enumerate() {
            match stmt {
                MirStmt::Drop { place, ty, .. } => {
                    is_leaf = false;
                    calls.push(stmt_idx);
                    max_call_args = max_call_args.max(1);
                    if !matches!(place, Place::Local(_))
                        || matches!(ty, Type::Struct(_) | Type::Array { .. })
                    {
                        if let Some(root_lid) = direct_addr_taken_local(place) {
                            addr_taken[root_lid] = true;
                        }
                    }
                    scan.bump_place(place, w, bb.id, stmt_idx, false, false);
                }
                MirStmt::Call { dest, args, .. } => {
                    is_leaf = false;
                    calls.push(stmt_idx);
                    max_call_args = max_call_args.max(args.len().min(6));
                    for a in args {
                        scan.bump_operand(a, w, bb.id, stmt_idx, false);
                    }
                    if let Some(d) = dest {
                        scan.record_use(*d, w, bb.id, stmt_idx, false, false);
                    }
                }
                MirStmt::CallIndirect {
                    dest, callee, args, ..
                } => {
                    is_leaf = false;
                    calls.push(stmt_idx);
                    max_call_args = max_call_args.max(args.len().min(6));
                    scan.bump_operand(callee, w, bb.id, stmt_idx, false);
                    for a in args {
                        scan.bump_operand(a, w, bb.id, stmt_idx, false);
                    }
                    if let Some(d) = dest {
                        scan.record_use(*d, w, bb.id, stmt_idx, false, false);
                    }
                }
                MirStmt::Assign(place, rval) => {
                    scan.bump_place(place, w, bb.id, stmt_idx, true, false);
                    match rval {
                        Rvalue::Use(op) | Rvalue::Unary(_, op) | Rvalue::Cast(op, _) => {
                            if let Some(pty) = place_type(place, func, ctx.layouts) {
                                if is_aggregate_ty(&pty) {
                                    uses_rcx_special = true;
                                    uses_rep_string = true;
                                }
                            }
                            if let Operand::Copy(Place::Local(src)) | Operand::Move(src) = op {
                                if local_sizes[*src] > 8 || is_aggregate_ty(&func.locals[*src].ty) {
                                    uses_rcx_special = true;
                                    uses_rep_string = true;
                                }
                            }
                            scan.bump_operand(op, w, bb.id, stmt_idx, false);
                        }
                        Rvalue::BoxNew { value, inner_ty } => {
                            is_leaf = false;
                            calls.push(stmt_idx);
                            max_call_args = max_call_args.max(1);
                            if is_aggregate_ty(inner_ty) {
                                uses_rcx_special = true;
                                uses_rep_string = true;
                            }
                            scan.bump_operand(value, w, bb.id, stmt_idx, true);
                        }
                        Rvalue::ArrayRepeat { value, .. } => {
                            uses_rcx_special = true;
                            uses_rep_string = true;
                            scan.bump_operand(value, w, bb.id, stmt_idx, false);
                        }
                        Rvalue::Binary(op, l, r) => {
                            if matches!(op, BinaryOp::Div | BinaryOp::Rem)
                                || (matches!(op, BinaryOp::Mul)
                                    && is_unsigned_operand(l, func, ctx.layouts))
                            {
                                uses_div = true;
                            }
                            if matches!(op, BinaryOp::Shl | BinaryOp::Shr)
                                && !matches!(r, Operand::ConstInt(_, _))
                            {
                                uses_rcx_special = true;
                            }
                            scan.bump_operand(l, w, bb.id, stmt_idx, false);
                            scan.bump_operand(r, w, bb.id, stmt_idx, false);
                        }
                        Rvalue::Ref { place: rp, .. } => {
                            if let Some(root) = direct_addr_taken_local(rp) {
                                addr_taken[root] = true;
                            }
                            scan.bump_place(rp, w, bb.id, stmt_idx, false, false);
                        }
                        Rvalue::StructInit { name, fields } => {
                            for (fname, fop) in fields {
                                if let Some(fl) = field_layout(name, fname, ctx.layouts) {
                                    if is_aggregate_ty(&fl.ty) {
                                        uses_rcx_special = true;
                                        uses_rep_string = true;
                                    }
                                }
                                scan.bump_operand(fop, w, bb.id, stmt_idx, false);
                            }
                        }
                        Rvalue::ArrayInit { elems, .. } => {
                            for e in elems {
                                scan.bump_operand(e, w, bb.id, stmt_idx, false);
                            }
                        }
                        Rvalue::SimdOp { .. } => {}
                    }
                }
                MirStmt::BoundsCheck { index, .. } => {
                    scan.bump_operand(index, w, bb.id, stmt_idx, false);
                }
                MirStmt::SimdStore { .. } => {}
            }
        }
        let term_pos = bb.stmts.len();
        match &bb.terminator {
            Terminator::Branch { cond, .. } => {
                scan.bump_operand(cond, w, bb.id, term_pos, false);
            }
            Terminator::Return(Some(op)) => {
                scan.bump_operand(op, w, bb.id, term_pos, false);
            }
            _ => {}
        }
    }

    let LocalScanState {
        weights,
        reads: local_reads,
        local_blocks,
        first_pos,
        last_pos,
        read_after_alloc,
    } = scan;

    // Identify fused-comparison locals that will never be materialized
    let mut fused_cmp_local = vec![false; n_locals];
    for bb in &func.blocks {
        if let Some(cid) = find_fused_cmp_local(bb, &local_reads) {
            fused_cmp_local[cid] = true;
        }
    }

    // For non-leaf functions, determine which locals are NOT live across any call/BoxNew/Drop
    let mut live_across_call = vec![!is_leaf; n_locals];
    if !is_leaf {
        for lid in 0..n_locals {
            if is_param[lid] {
                continue;
            }
            if let Some(Some(bbid)) = local_blocks[lid] {
                if let (Some(f), Some(l)) = (first_pos[lid], last_pos[lid]) {
                    // A call at `c == f` defines `lid` (dest of Call), and a call at `c == l`
                    // consumes `lid` as an argument; neither requires `lid` to survive ACROSS `c`
                    // (except `BoxNew`, which evaluates `value` AFTER calling `__ichor_alloc`).
                    let calls = &block_calls[bbid];
                    let next_call_idx = calls.partition_point(|&c| c <= f);
                    let crosses = read_after_alloc[lid]
                        || calls.get(next_call_idx).is_some_and(|&c| c < l);
                    if !crosses {
                        live_across_call[lid] = false;
                    }
                }
            }
        }
    }

    // Build allocatable register pools
    let callee_saved_pool = [Reg::Rbx, Reg::R12, Reg::R13, Reg::R14, Reg::R15];
    let mut caller_saved_pool: Vec<Reg> = Vec::with_capacity(7);
    if is_leaf {
        caller_saved_pool.extend_from_slice(&[Reg::R8, Reg::R9, Reg::R10]);
        if !uses_rep_string {
            caller_saved_pool.extend_from_slice(&[Reg::Rdi, Reg::Rsi]);
        }
        if !uses_div {
            caller_saved_pool.push(Reg::Rdx);
        }
        if !uses_rcx_special {
            caller_saved_pool.push(Reg::Rcx);
        }
    } else {
        // In non-leaf functions, R10 is NEVER a SysV arg reg, and any SysV arg reg
        // with index >= max_call_args is never clobbered during call arg marshaling!
        let min_free_arg_idx = if uses_rep_string {
            max_call_args.max(2)
        } else {
            max_call_args
        };
        caller_saved_pool.push(Reg::R10);
        for (i, &r) in SYSV_ARG_REGS.iter().enumerate().rev() {
            if i >= min_free_arg_idx {
                if r == Reg::Rdx && uses_div {
                    continue;
                }
                if r == Reg::Rcx && uses_rcx_special {
                    continue;
                }
                caller_saved_pool.push(r);
            }
        }
    }

    let is_reg_eligible = |lid: LocalId| -> bool {
        if fused_cmp_local[lid] || addr_taken[lid] || local_sizes[lid] > 8 {
            return false;
        }
        !is_aggregate_ty(&func.locals[lid].ty)
    };

    let mut locs: Vec<Option<Loc>> = vec![None; n_locals];
    let mut used_regs: Vec<Reg> = Vec::new();

    // For leaf functions, prefer assigning incoming params 0..6 directly to their SysV ABI register!
    if is_leaf {
        for (idx, &pid) in func.params.iter().enumerate() {
            if idx < 6 && is_reg_eligible(pid) && weights[pid] > 0 {
                let natural = SYSV_ARG_REGS[idx];
                if caller_saved_pool.contains(&natural) && !used_regs.contains(&natural) {
                    locs[pid] = Some(Loc::Reg(natural));
                    used_regs.push(natural);
                }
            }
        }
    }

    // Rank remaining eligible locals by descending weight
    let mut candidates: Vec<LocalId> = (0..n_locals)
        .filter(|&lid| locs[lid].is_none() && is_reg_eligible(lid) && weights[lid] > 0)
        .collect();
    candidates.sort_by(|&a, &b| weights[b].cmp(&weights[a]).then_with(|| a.cmp(&b)));

    // First pass: allocate live-across-call locals to callee-saved registers
    for &lid in &candidates {
        if live_across_call[lid] {
            if let Some(&reg) = callee_saved_pool.iter().find(|r| !used_regs.contains(r)) {
                locs[lid] = Some(Loc::Reg(reg));
                used_regs.push(reg);
            }
        }
    }
    // Second pass: allocate non-call-crossing locals to caller-saved first, then callee-saved
    for &lid in &candidates {
        if locs[lid].is_none() && !live_across_call[lid] {
            if let Some(&reg) = caller_saved_pool
                .iter()
                .chain(callee_saved_pool.iter())
                .find(|r| !used_regs.contains(r))
            {
                locs[lid] = Some(Loc::Reg(reg));
                used_regs.push(reg);
            }
        }
    }

    // Collect callee-saved registers actually used
    let callee_saved_used: Vec<Reg> = callee_saved_pool
        .into_iter()
        .filter(|r| used_regs.contains(r))
        .collect();

    // Assign stack slots for all non-register locals (skipping fused-cmp and dead locals)
    let mut total_stack: usize = 0;
    let mut final_locs: Vec<Loc> = Vec::with_capacity(n_locals);
    for lid in 0..n_locals {
        if let Some(loc) = locs[lid] {
            final_locs.push(loc);
        } else if !fused_cmp_local[lid] && (weights[lid] > 0 || is_param[lid]) {
            let sz = local_sizes[lid].max(1);
            let align = type_align_bytes(&func.locals[lid].ty, ctx.layouts);
            total_stack = (total_stack + sz + align - 1) & !(align - 1);
            final_locs.push(Loc::Stack(-(total_stack as i32)));
        } else {
            final_locs.push(Loc::Stack(0));
        }
    }

    let has_stack_params = func.params.len() > 6;
    let use_frame_ptr = total_stack > 0 || has_stack_params;

    let frame_size: u32 = if use_frame_ptr {
        let mut fs = (total_stack + 15) & !15;
        if !is_leaf && !(fs / 8 + callee_saved_used.len()).is_multiple_of(2) {
            fs += 8;
        }
        fs as u32
    } else if !is_leaf && callee_saved_used.len().is_multiple_of(2) {
        8
    } else {
        0
    };

    FnLayout {
        locs: final_locs,
        callee_saved_used,
        use_frame_ptr,
        frame_size,
        local_reads,
    }
}

fn emit_prologue(asm: &mut X64Emitter, layout: &FnLayout) {
    if layout.use_frame_ptr {
        asm.emit_push(Reg::Rbp);
        asm.emit_mov_rr(Reg::Rbp, Reg::Rsp);
        if layout.frame_size > 0 {
            asm.emit_alu_ri(5, Reg::Rsp, layout.frame_size as i64); // sub rsp, frame_size
        }
        for &reg in &layout.callee_saved_used {
            asm.emit_push(reg);
        }
    } else {
        for &reg in &layout.callee_saved_used {
            asm.emit_push(reg);
        }
        if layout.frame_size > 0 {
            asm.emit_alu_ri(5, Reg::Rsp, layout.frame_size as i64); // sub rsp, 8
        }
    }
}

fn emit_epilogue(asm: &mut X64Emitter, layout: &FnLayout) {
    if layout.use_frame_ptr {
        for &reg in layout.callee_saved_used.iter().rev() {
            asm.emit_pop(reg);
        }
        if layout.frame_size > 0 {
            asm.emit_mov_rr(Reg::Rsp, Reg::Rbp);
        }
        asm.emit_pop(Reg::Rbp);
        asm.emit(&[0xC3]); // ret
    } else {
        if layout.frame_size > 0 {
            asm.emit_alu_ri(0, Reg::Rsp, layout.frame_size as i64); // add rsp, 8
        }
        for &reg in layout.callee_saved_used.iter().rev() {
            asm.emit_pop(reg);
        }
        asm.emit(&[0xC3]); // ret
    }
}

/// Safe parallel register-to-register move using `Reg::R11` as cycle-breaking scratch.
fn emit_parallel_reg_moves(asm: &mut X64Emitter, moves: &[(Reg, Reg)]) {
    let mut pending: Vec<(Reg, Reg)> = moves
        .iter()
        .copied()
        .filter(|&(src, dst)| src != dst)
        .collect();

    while !pending.is_empty() {
        // Find a move whose destination is not read by any other pending move
        if let Some(pos) = pending
            .iter()
            .position(|&(_, dst)| !pending.iter().any(|&(s, _)| s == dst))
        {
            let (src, dst) = pending.swap_remove(pos);
            asm.emit_mov_rr(dst, src);
        } else {
            // Pure cycle: break it with R11
            let (src, dst) = pending.swap_remove(0);
            asm.emit_mov_rr(Reg::R11, dst);
            for (s, _) in &mut pending {
                if *s == dst {
                    *s = Reg::R11;
                }
            }
            asm.emit_mov_rr(dst, src);
        }
    }
}

fn param_sysv_reg(op: &Operand, func: &MirFunction) -> Option<Reg> {
    match op {
        Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => {
            func.params.iter().position(|&p| p == *lid).and_then(|idx| {
                if idx < 6 {
                    Some(SYSV_ARG_REGS[idx])
                } else {
                    None
                }
            })
        }
        _ => None,
    }
}

fn try_emit_shrink_wrapped_entry(
    asm: &mut X64Emitter,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
) -> Option<BlockId> {
    // Only beneficial when prologue has work to skip (callee-saved pushes or frame setup)
    if layout.use_frame_ptr || layout.callee_saved_used.is_empty() || func.blocks.len() < 2 {
        return None;
    }
    let bb0 = &func.blocks[0];
    if bb0.is_loop_header || bb0.stmts.len() != 1 {
        return None;
    }
    // Ensure no block jumps back to bb0
    for bb in &func.blocks {
        match bb.terminator {
            Terminator::Goto(0) => return None,
            Terminator::Branch {
                then_bb, else_bb, ..
            } if then_bb == 0 || else_bb == 0 => return None,
            _ => {}
        }
    }
    let cid = find_fused_cmp_local(bb0, &layout.local_reads)?;
    let (cmp_op, lhs, rhs) = match &bb0.stmts[0] {
        MirStmt::Assign(Place::Local(d), Rvalue::Binary(op, l, r)) if *d == cid => (*op, l, r),
        _ => return None,
    };
    let (then_bb, else_bb) = match bb0.terminator {
        Terminator::Branch {
            then_bb, else_bb, ..
        } => (then_bb, else_bb),
        _ => return None,
    };
    let lhs_reg = param_sysv_reg(lhs, func)?;
    let rhs_imm = operand_imm32(rhs);
    let rhs_reg = if rhs_imm.is_none() {
        Some(param_sysv_reg(rhs, func)?)
    } else {
        None
    };

    // Check if then_bb is a pure early-return block
    let tb = &func.blocks[then_bb];
    if !tb.stmts.is_empty() {
        return None;
    }
    let ret_op = match &tb.terminator {
        Terminator::Return(opt) => opt,
        _ => return None,
    };
    // Validate return operand can be materialized from raw SysV param regs or imm
    match ret_op {
        None => {}
        Some(Operand::ConstInt(_, _) | Operand::ConstBool(_)) => {}
        Some(op) => {
            param_sysv_reg(op, func)?;
        }
    }

    // Emit fast early-return guard BEFORE prologue!
    let is_unsigned = is_unsigned_operand(lhs, func, ctx.layouts);
    let is_32bit = is_32bit_operand(lhs, func, ctx.layouts);
    if let Some(imm) = rhs_imm {
        if is_32bit {
            asm.emit_alu_ri32(7, lhs_reg, imm);
        } else {
            asm.emit_alu_ri(7, lhs_reg, imm as i64);
        }
    } else if let Some(rr) = rhs_reg {
        if is_32bit {
            asm.emit_alu_rr32(0x39, lhs_reg, rr);
        } else {
            asm.emit_alu_rr(0x39, lhs_reg, rr);
        }
    }
    let jcc = cmp_op_to_jcc(cmp_op, is_unsigned);
    let j_prologue = asm.emit_jcc_placeholder(jcc ^ 1);

    // Fast early return: 0 pushes, 0 pops!
    match ret_op {
        None => asm.emit_xor_r32_r32(Reg::Rax, Reg::Rax),
        Some(Operand::ConstInt(v, Type::I32 | Type::U32)) => {
            asm.emit_mov_r_imm64(Reg::Rax, (*v as u32) as u64)
        }
        Some(Operand::ConstInt(v, _)) => asm.emit_mov_r_imm64(Reg::Rax, *v as u64),
        Some(Operand::ConstBool(b)) => asm.emit_mov_r_imm64(Reg::Rax, if *b { 1 } else { 0 }),
        Some(op) => {
            let rr = param_sysv_reg(op, func).unwrap();
            asm.emit_mov_rr(Reg::Rax, rr);
        }
    }
    asm.emit(&[0xC3]); // ret

    let prologue_pos = asm.pos();
    asm.patch_rel32(j_prologue, prologue_pos);
    Some(else_bb)
}

fn emit_function(
    asm: &mut X64Emitter,
    func: &MirFunction,
    ctx: &BackendCtx,
    call_fixups: &mut Vec<(usize, String)>,
    overflow_checks: bool,
) -> Result<(), Diagnostic> {
    let layout = analyze_and_allocate(func, ctx);
    let shrink_target = try_emit_shrink_wrapped_entry(asm, func, &layout, ctx);
    emit_prologue(asm, &layout);

    // Move incoming SysV register arguments into their allocated locations.
    // First store stack-bound register params (so we don't clobber them), then parallel-move reg params.
    let mut reg_moves: Vec<(Reg, Reg)> = Vec::new();
    for (idx, &pid) in func.params.iter().enumerate() {
        if idx < 6 {
            let src_reg = SYSV_ARG_REGS[idx];
            match layout.locs[pid] {
                Loc::Stack(off) => {
                    let w = mem_width_for_type(&func.locals[pid].ty, ctx.layouts);
                    asm.emit_mov_mem_r_w(w, Reg::Rbp, off, src_reg);
                }
                Loc::Reg(dst_reg) => {
                    reg_moves.push((src_reg, dst_reg));
                }
            }
        }
    }
    emit_parallel_reg_moves(asm, &reg_moves);

    // Incoming stack arguments (> 6) live at [rbp + 16 + (n-6)*8]
    for (idx, &pid) in func.params.iter().enumerate().skip(6) {
        let arg_off = 16 + ((idx - 6) as i32) * 8;
        let w = mem_width_for_type(&func.locals[pid].ty, ctx.layouts);
        match layout.locs[pid] {
            Loc::Reg(dst_reg) => asm.emit_mov_r_mem_w(w, dst_reg, Reg::Rbp, arg_off),
            Loc::Stack(off) => {
                asm.emit_mov_r_mem_w(w, Reg::Rax, Reg::Rbp, arg_off);
                asm.emit_mov_mem_r_w(w, Reg::Rbp, off, Reg::Rax);
            }
        }
    }

    let mut bb_offsets: Vec<usize> = vec![0; func.blocks.len()];
    let mut jmp_fixups: Vec<(usize, BlockId)> = Vec::new();
    let mut trap_fixups: Vec<usize> = Vec::new();

    if let Some(target_bb) = shrink_target {
        if target_bb != 1 {
            let fp = asm.emit_jmp_placeholder();
            jmp_fixups.push((fp, target_bb));
        }
    }

    let start_idx = if shrink_target.is_some() { 1 } else { 0 };
    for (bb_idx, bb) in func.blocks.iter().enumerate().skip(start_idx) {
        bb_offsets[bb.id] = asm.pos();
        let next_bb_id = func.blocks.get(bb_idx + 1).map(|b| b.id);

        // Check if we can fuse the last statement (comparison into single-use temp) with Branch terminator!
        let fused_cmp: Option<(BinaryOp, &Operand, &Operand, bool)> =
            if let Terminator::Branch {
                cond: Operand::Copy(Place::Local(cid)) | Operand::Move(cid),
                ..
            } = &bb.terminator
            {
                if layout.local_reads[*cid] == 1 {
                    if let Some(MirStmt::Assign(
                        Place::Local(dst),
                        Rvalue::Binary(op, lhs, rhs),
                    )) = bb.stmts.last()
                    {
                        if dst == cid && is_comparison_op(*op) {
                            let is_unsigned = is_unsigned_operand(lhs, func, ctx.layouts);
                            Some((*op, lhs, rhs, is_unsigned))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

        let emit_len = if fused_cmp.is_some() {
            bb.stmts.len() - 1
        } else {
            bb.stmts.len()
        };

        for stmt in &bb.stmts[..emit_len] {
            emit_stmt(
                asm,
                stmt,
                func,
                &layout,
                ctx,
                call_fixups,
                &mut trap_fixups,
                overflow_checks,
            )?;
        }

        match &bb.terminator {
            Terminator::Goto(target) => {
                if Some(*target) != next_bb_id {
                    let fp = asm.emit_jmp_placeholder();
                    jmp_fixups.push((fp, *target));
                }
            }
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => {
                if let Some((cmp_op, lhs, rhs, is_unsigned)) = fused_cmp {
                    emit_cmp_operands(asm, lhs, rhs, func, &layout, ctx);
                    let jcc = cmp_op_to_jcc(cmp_op, is_unsigned);
                    if Some(*then_bb) == next_bb_id {
                        // Fall through to then_bb, jump to else_bb on inverted condition
                        let fp = asm.emit_jcc_placeholder(jcc ^ 1);
                        jmp_fixups.push((fp, *else_bb));
                    } else if Some(*else_bb) == next_bb_id {
                        // Jump to then_bb on condition, fall through to else_bb
                        let fp = asm.emit_jcc_placeholder(jcc);
                        jmp_fixups.push((fp, *then_bb));
                    } else {
                        let then_fp = asm.emit_jcc_placeholder(jcc);
                        jmp_fixups.push((then_fp, *then_bb));
                        let else_fp = asm.emit_jmp_placeholder();
                        jmp_fixups.push((else_fp, *else_bb));
                    }
                } else {
                    let reg =
                        eval_operand_to_reg_or_scratch(asm, cond, Reg::Rax, func, &layout, ctx);
                    asm.emit_test_rr(reg, reg);
                    if Some(*then_bb) == next_bb_id {
                        let fp = asm.emit_jcc_placeholder(0x84); // je else_bb
                        jmp_fixups.push((fp, *else_bb));
                    } else if Some(*else_bb) == next_bb_id {
                        let fp = asm.emit_jcc_placeholder(0x85); // jne then_bb
                        jmp_fixups.push((fp, *then_bb));
                    } else {
                        let then_fp = asm.emit_jcc_placeholder(0x85); // jne then_bb
                        jmp_fixups.push((then_fp, *then_bb));
                        let else_fp = asm.emit_jmp_placeholder();
                        jmp_fixups.push((else_fp, *else_bb));
                    }
                }
            }
            Terminator::Return(opt) => {
                if let Some(op) = opt {
                    emit_load_operand_into(asm, op, Reg::Rax, func, &layout, ctx);
                } else {
                    asm.emit_xor_r32_r32(Reg::Rax, Reg::Rax);
                }
                emit_epilogue(asm, &layout);
            }
            Terminator::Unreachable => {
                if func.return_type == Type::Unit {
                    asm.emit_xor_r32_r32(Reg::Rax, Reg::Rax);
                    emit_epilogue(asm, &layout);
                } else {
                    asm.emit_ud2();
                }
            }
            Terminator::Trap => {
                asm.emit_ud2();
            }
        }
    }

    for (fp, target_bb) in jmp_fixups {
        asm.patch_rel32(fp, bb_offsets[target_bb]);
    }

    if !trap_fixups.is_empty() {
        let trap_pos = asm.pos();
        asm.emit_ud2();
        for fp in trap_fixups {
            asm.patch_rel32(fp, trap_pos);
        }
    }

    Ok(())
}

fn is_comparison_op(op: BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
    )
}

fn cmp_op_to_jcc(op: BinaryOp, unsigned: bool) -> u8 {
    match (op, unsigned) {
        (BinaryOp::Eq, _) => 0x84,      // je
        (BinaryOp::Ne, _) => 0x85,      // jne
        (BinaryOp::Lt, false) => 0x8C,  // jl
        (BinaryOp::Ge, false) => 0x8D,  // jge
        (BinaryOp::Le, false) => 0x8E,  // jle
        (BinaryOp::Gt, false) => 0x8F,  // jg
        (BinaryOp::Lt, true) => 0x82,   // jb
        (BinaryOp::Ge, true) => 0x83,   // jae
        (BinaryOp::Le, true) => 0x86,   // jbe
        (BinaryOp::Gt, true) => 0x87,   // ja
        _ => 0x85,
    }
}

fn is_unsigned_operand(
    op: &Operand,
    func: &MirFunction,
    layouts: &HashMap<String, StructLayout>,
) -> bool {
    operand_type(op, func, layouts).is_some_and(|ty| ty.is_unsigned())
}

fn emit_cmp_operands(
    asm: &mut X64Emitter,
    lhs: &Operand,
    rhs: &Operand,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
) {
    let is_32bit = is_32bit_operand(lhs, func, ctx.layouts);
    let lhs_reg = eval_operand_to_reg_or_scratch(asm, lhs, Reg::Rax, func, layout, ctx);
    if let Some(imm) = operand_imm32(rhs) {
        if is_32bit {
            asm.emit_alu_ri32(7, lhs_reg, imm); // cmp lhs_reg32, imm32
        } else {
            asm.emit_alu_ri(7, lhs_reg, imm as i64); // cmp lhs_reg64, imm32
        }
    } else {
        let rhs_reg = eval_operand_to_reg_or_scratch(asm, rhs, Reg::R11, func, layout, ctx);
        if is_32bit {
            asm.emit_alu_rr32(0x39, lhs_reg, rhs_reg); // cmp lhs_reg32, rhs_reg32
        } else {
            asm.emit_alu_rr(0x39, lhs_reg, rhs_reg); // cmp lhs_reg64, rhs_reg64
        }
    }
}

fn operand_imm32(op: &Operand) -> Option<i32> {
    match op {
        Operand::ConstInt(v, Type::I32) => Some(*v as i32),
        Operand::ConstInt(v, _) if *v >= i32::MIN as i64 && *v <= i32::MAX as i64 => Some(*v as i32),
        Operand::ConstBool(b) => Some(if *b { 1 } else { 0 }),
        _ => None,
    }
}

/// If `op` is already in a physical register, return that register directly (0 instructions).
/// Otherwise load it into `scratch` and return `scratch`.
fn eval_operand_to_reg_or_scratch(
    asm: &mut X64Emitter,
    op: &Operand,
    scratch: Reg,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
) -> Reg {
    match op {
        Operand::Move(lid) | Operand::Copy(Place::Local(lid)) => {
            if let Loc::Reg(r) = layout.locs[*lid] {
                return r;
            }
        }
        _ => {}
    }
    emit_load_operand_into(asm, op, scratch, func, layout, ctx);
    scratch
}

fn emit_copy_bytes(asm: &mut X64Emitter, size: usize) {
    if size == 0 {
        return;
    }
    asm.emit_mov_r_imm64(Reg::Rcx, size as u64);
    asm.emit(&[0xFC, 0xF3, 0xA4]); // cld; rep movsb
}

fn emit_operand_addr_into(
    asm: &mut X64Emitter,
    op: &Operand,
    dst: Reg,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
) {
    match op {
        Operand::Move(lid) => {
            if let Loc::Stack(off) = layout.locs[*lid] {
                asm.emit_lea_r_mem(dst, Reg::Rbp, off);
            }
        }
        Operand::Copy(place) => {
            emit_place_addr_into(asm, place, dst, func, layout, ctx);
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_stmt(
    asm: &mut X64Emitter,
    stmt: &MirStmt,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
    call_fixups: &mut Vec<(usize, String)>,
    trap_fixups: &mut Vec<usize>,
    overflow_checks: bool,
) -> Result<(), Diagnostic> {
    match stmt {
        MirStmt::Drop { place, ty, shallow } => match place {
            Place::Local(lid) => {
                if *shallow {
                    match layout.locs[*lid] {
                        Loc::Reg(r) => asm.emit_mov_rr(Reg::Rdi, r),
                        Loc::Stack(off) => asm.emit_mov_r_mem(Reg::Rdi, Reg::Rbp, off),
                    }
                    let fp = asm.emit_call_placeholder();
                    call_fixups.push((fp, "__ichor_free".into()));
                } else {
                    emit_drop_local(asm, *lid, ty, layout, ctx, call_fixups);
                }
            }
            _ => {
                emit_place_addr_into(asm, place, Reg::Rax, func, layout, ctx);
                if *shallow {
                    asm.emit_mov_r_mem(Reg::Rdi, Reg::Rax, 0);
                    let fp = asm.emit_call_placeholder();
                    call_fixups.push((fp, "__ichor_free".into()));
                } else {
                    emit_drop_ptr_value(asm, Reg::Rax, ty, ctx, call_fixups);
                }
            }
        },
        MirStmt::BoundsCheck { index, len } => {
            let idx_reg = eval_operand_to_reg_or_scratch(asm, index, Reg::Rax, func, layout, ctx);
            if *len <= i32::MAX as usize {
                asm.emit_alu_ri(7, idx_reg, *len as i64); // cmp idx_reg, len
            } else {
                asm.emit_mov_r_imm64(Reg::R11, *len as u64);
                asm.emit_alu_rr(0x39, idx_reg, Reg::R11); // cmp idx_reg, r11
            }
            let fp = asm.emit_jcc_placeholder(0x83); // jae trap_ud2
            trap_fixups.push(fp);
        }
        MirStmt::SimdStore { .. } | MirStmt::CallIndirect { .. } => {}
        MirStmt::Call { dest, callee, args } => {
            let extra_stack = args.len().saturating_sub(6);
            // If extra_stack is odd, push 8-byte alignment pad so rsp stays 16-byte aligned!
            let pad_bytes = if extra_stack % 2 == 1 { 8 } else { 0 };
            if pad_bytes > 0 {
                asm.emit_alu_ri(5, Reg::Rsp, pad_bytes as i64);
            }
            // Push extra stack args in reverse order
            for arg in args.iter().skip(6).rev() {
                let r = eval_operand_to_reg_or_scratch(asm, arg, Reg::Rax, func, layout, ctx);
                asm.emit_push(r);
            }

            // Marshal first 6 args directly into SysV arg regs without push/pop!
            // Since non-leaf functions only allocate callee-saved regs (rbx, r12-r15),
            // NONE of the allocated locals live in rdi/rsi/rdx/rcx/r8/r9!
            // That means we can load each arg directly into its target SysV register!
            let reg_count = args.len().min(6);
            for (i, arg) in args.iter().take(reg_count).enumerate() {
                let target = SYSV_ARG_REGS[i];
                emit_load_operand_into(asm, arg, target, func, layout, ctx);
            }

            let fp = asm.emit_call_placeholder();
            call_fixups.push((fp, callee.clone()));

            let total_cleanup = extra_stack * 8 + pad_bytes;
            if total_cleanup > 0 {
                asm.emit_alu_ri(0, Reg::Rsp, total_cleanup as i64); // add rsp, total_cleanup
            }

            if let Some(d) = dest {
                match layout.locs[*d] {
                    Loc::Reg(r) => asm.emit_mov_rr(r, Reg::Rax),
                    Loc::Stack(off) => {
                        let w = mem_width_for_type(&func.locals[*d].ty, ctx.layouts);
                        asm.emit_mov_mem_r_w(w, Reg::Rbp, off, Reg::Rax);
                    }
                }
            }
        }
        MirStmt::Assign(place, rval) => match rval {
            Rvalue::BoxNew { value, inner_ty } => {
                let sz = type_size_bytes(inner_ty, ctx.layouts);
                // Allocate `sz` bytes via __ichor_alloc
                asm.emit_mov_r_imm64(Reg::Rdi, sz.max(1) as u64);
                let fp = asm.emit_call_placeholder();
                call_fixups.push((fp, "__ichor_alloc".into()));
                // rax = newly allocated pointer
                if is_aggregate_ty(inner_ty) {
                    if let Operand::Copy(Place::Local(src)) | Operand::Move(src) = value {
                        if let Loc::Stack(src_off) = layout.locs[*src] {
                            asm.emit_mov_rr(Reg::Rdi, Reg::Rax);
                            asm.emit_lea_r_mem(Reg::Rsi, Reg::Rbp, src_off);
                            emit_copy_bytes(asm, sz);
                            // Note: rax still holds the original pointer!
                        }
                    } else {
                        asm.emit_push(Reg::Rax);
                        emit_operand_addr_into(asm, value, Reg::Rsi, func, layout, ctx);
                        asm.emit_pop(Reg::Rax);
                        asm.emit_mov_rr(Reg::Rdi, Reg::Rax);
                        emit_copy_bytes(asm, sz);
                    }
                } else {
                    let val_r =
                        eval_operand_to_reg_or_scratch(asm, value, Reg::R11, func, layout, ctx);
                    let w = mem_width_for_type(inner_ty, ctx.layouts);
                    asm.emit_mov_mem_r_w(w, Reg::Rax, 0, val_r);
                }
                emit_store_place_reg(asm, place, Reg::Rax, func, layout, ctx);
            }
            Rvalue::ArrayRepeat {
                value,
                len,
                elem_ty,
            } => {
                if let Place::Local(lid) = place {
                    if let Loc::Stack(off) = layout.locs[*lid] {
                        emit_load_operand_into(asm, value, Reg::Rax, func, layout, ctx);
                        asm.emit_lea_r_mem(Reg::Rdi, Reg::Rbp, off);
                        asm.emit_mov_r_imm64(Reg::Rcx, *len as u64);
                        match array_elem_stride(elem_ty, ctx.layouts) {
                            1 => asm.emit(&[0xFC, 0xF3, 0xAA]),       // cld; rep stosb
                            4 => asm.emit(&[0xFC, 0xF3, 0xAB]),       // cld; rep stosd
                            _ => asm.emit(&[0xFC, 0xF3, 0x48, 0xAB]), // cld; rep stosq
                        }
                    }
                }
            }
            Rvalue::ArrayInit { elems, elem_ty } => {
                if let Place::Local(lid) = place {
                    if let Loc::Stack(base_off) = layout.locs[*lid] {
                        let stride = array_elem_stride(elem_ty, ctx.layouts) as i32;
                        let w = mem_width_for_type(elem_ty, ctx.layouts);
                        for (i, e) in elems.iter().enumerate() {
                            let disp = base_off + (i as i32) * stride;
                            if let Some(imm) = operand_imm32(e) {
                                asm.emit_mov_mem_imm_w(w, Reg::Rbp, disp, imm);
                            } else {
                                let r = eval_operand_to_reg_or_scratch(
                                    asm, e, Reg::Rax, func, layout, ctx,
                                );
                                asm.emit_mov_mem_r_w(w, Reg::Rbp, disp, r);
                            }
                        }
                    }
                }
            }
            Rvalue::StructInit { name, fields } => {
                if let Place::Local(lid) = place {
                    if let Loc::Stack(base_off) = layout.locs[*lid] {
                        for (fname, fop) in fields {
                            let Some(fl) = field_layout(name, fname, ctx.layouts) else {
                                continue;
                            };
                            let foff = fl.offset as i32;
                            if is_aggregate_ty(&fl.ty) {
                                emit_operand_addr_into(asm, fop, Reg::Rsi, func, layout, ctx);
                                asm.emit_lea_r_mem(Reg::Rdi, Reg::Rbp, base_off + foff);
                                emit_copy_bytes(asm, fl.size);
                            } else {
                                let w = mem_width_for_type(&fl.ty, ctx.layouts);
                                if let Some(imm) = operand_imm32(fop) {
                                    asm.emit_mov_mem_imm_w(w, Reg::Rbp, base_off + foff, imm);
                                } else {
                                    let r = eval_operand_to_reg_or_scratch(
                                        asm, fop, Reg::Rax, func, layout, ctx,
                                    );
                                    asm.emit_mov_mem_r_w(w, Reg::Rbp, base_off + foff, r);
                                }
                            }
                        }
                    } else if let Loc::Reg(dst_reg) = layout.locs[*lid] {
                        if let Some((_, fop)) = fields.first() {
                            emit_load_operand_into(asm, fop, dst_reg, func, layout, ctx);
                        }
                    }
                }
            }
            Rvalue::Use(op)
                if place_type(place, func, ctx.layouts)
                    .as_ref()
                    .is_some_and(is_aggregate_ty) =>
            {
                let dst_ty = place_type(place, func, ctx.layouts).unwrap();
                let sz = type_size_bytes(&dst_ty, ctx.layouts);
                if let (
                    Place::Local(dst),
                    Operand::Copy(Place::Local(src)) | Operand::Move(src),
                ) = (place, op)
                {
                    if let (Loc::Stack(dst_off), Loc::Stack(src_off)) =
                        (layout.locs[*dst], layout.locs[*src])
                    {
                        asm.emit_lea_r_mem(Reg::Rdi, Reg::Rbp, dst_off);
                        asm.emit_lea_r_mem(Reg::Rsi, Reg::Rbp, src_off);
                        emit_copy_bytes(asm, sz);
                        return Ok(());
                    }
                }
                emit_operand_addr_into(asm, op, Reg::Rax, func, layout, ctx);
                asm.emit_push(Reg::Rax);
                emit_place_addr_into(asm, place, Reg::Rdi, func, layout, ctx);
                asm.emit_pop(Reg::Rsi);
                emit_copy_bytes(asm, sz);
            }
            _ => {
                // Fast path: destination is a register local
                if let Place::Local(dst_lid) = place {
                    if let Loc::Reg(dst_reg) = layout.locs[*dst_lid] {
                        emit_rvalue_into(
                            asm,
                            rval,
                            dst_reg,
                            func,
                            layout,
                            ctx,
                            trap_fixups,
                            overflow_checks,
                        );
                        return Ok(());
                    }
                }
                // Fast path: storing an immediate directly to an indexed array or stack slot
                if let Rvalue::Use(op) = rval {
                    if let Some(imm) = operand_imm32(op) {
                        if try_emit_store_place_imm32(asm, place, imm, func, layout, ctx) {
                            return Ok(());
                        }
                    }
                    if let Operand::Copy(Place::Local(src_lid)) | Operand::Move(src_lid) = op {
                        if let Loc::Reg(src_reg) = layout.locs[*src_lid] {
                            emit_store_place_reg(asm, place, src_reg, func, layout, ctx);
                            return Ok(());
                        }
                    }
                }
                emit_rvalue_into(
                    asm,
                    rval,
                    Reg::Rax,
                    func,
                    layout,
                    ctx,
                    trap_fixups,
                    overflow_checks,
                );
                emit_store_place_reg(asm, place, Reg::Rax, func, layout, ctx);
            }
        },
    }
    Ok(())
}

fn emit_drop_local(
    asm: &mut X64Emitter,
    lid: LocalId,
    ty: &Type,
    layout: &FnLayout,
    ctx: &BackendCtx,
    call_fixups: &mut Vec<(usize, String)>,
) {
    match ty {
        Type::Box(inner) => {
            if !inner.needs_drop(ctx.structs) {
                match layout.locs[lid] {
                    Loc::Reg(r) => asm.emit_mov_rr(Reg::Rdi, r),
                    Loc::Stack(off) => asm.emit_mov_r_mem(Reg::Rdi, Reg::Rbp, off),
                }
                let fp = asm.emit_call_placeholder();
                call_fixups.push((fp, "__ichor_free".into()));
            } else {
                // Load box ptr into rax, drop inner, then free box ptr
                match layout.locs[lid] {
                    Loc::Reg(r) => asm.emit_mov_rr(Reg::Rax, r),
                    Loc::Stack(off) => asm.emit_mov_r_mem(Reg::Rax, Reg::Rbp, off),
                }
                // Push ptr across inner drop
                asm.emit_push(Reg::Rax);
                asm.emit_alu_ri(5, Reg::Rsp, 8); // align 16
                emit_drop_ptr_value(asm, Reg::Rax, inner, ctx, call_fixups);
                asm.emit_alu_ri(0, Reg::Rsp, 8);
                asm.emit_pop(Reg::Rdi);
                let fp = asm.emit_call_placeholder();
                call_fixups.push((fp, "__ichor_free".into()));
            }
        }
        Type::Struct(name) => {
            if let Loc::Stack(base_off) = layout.locs[lid] {
                if let Some(info) = ctx.structs.get(name) {
                    for (fname, fty) in &info.fields {
                        if fty.needs_drop(ctx.structs) {
                            let foff = field_byte_offset(name, fname, ctx.layouts) as i32;
                            asm.emit_lea_r_mem(Reg::Rax, Reg::Rbp, base_off + foff);
                            emit_drop_ptr_value(asm, Reg::Rax, fty, ctx, call_fixups);
                        }
                    }
                }
            }
        }
        Type::Array { elem, len } if elem.needs_drop(ctx.structs) => {
            if let Loc::Stack(base_off) = layout.locs[lid] {
                let elem_sz = array_elem_stride(elem, ctx.layouts) as i32;
                for i in 0..*len {
                    let eoff = (i as i32) * elem_sz;
                    asm.emit_lea_r_mem(Reg::Rax, Reg::Rbp, base_off + eoff);
                    emit_drop_ptr_value(asm, Reg::Rax, elem, ctx, call_fixups);
                }
            }
        }
        _ => {}
    }
}

fn emit_drop_ptr_value(
    asm: &mut X64Emitter,
    addr_reg: Reg,
    ty: &Type,
    ctx: &BackendCtx,
    call_fixups: &mut Vec<(usize, String)>,
) {
    match ty {
        Type::Box(inner) => {
            // [addr_reg] holds the heap pointer
            asm.emit_mov_r_mem(Reg::Rdi, addr_reg, 0);
            if inner.needs_drop(ctx.structs) {
                asm.emit_push(Reg::Rdi);
                asm.emit_alu_ri(5, Reg::Rsp, 8);
                emit_drop_ptr_value(asm, Reg::Rdi, inner, ctx, call_fixups);
                asm.emit_alu_ri(0, Reg::Rsp, 8);
                asm.emit_pop(Reg::Rdi);
            }
            let fp = asm.emit_call_placeholder();
            call_fixups.push((fp, "__ichor_free".into()));
        }
        Type::Struct(name) => {
            if let Some(info) = ctx.structs.get(name) {
                for (fname, fty) in &info.fields {
                    if fty.needs_drop(ctx.structs) {
                        let foff = field_byte_offset(name, fname, ctx.layouts) as i32;
                        asm.emit_push(addr_reg);
                        asm.emit_alu_ri(5, Reg::Rsp, 8);
                        if foff > 0 {
                            asm.emit_lea_r_mem(Reg::Rax, addr_reg, foff);
                        } else {
                            asm.emit_mov_rr(Reg::Rax, addr_reg);
                        }
                        emit_drop_ptr_value(asm, Reg::Rax, fty, ctx, call_fixups);
                        asm.emit_alu_ri(0, Reg::Rsp, 8);
                        asm.emit_pop(addr_reg);
                    }
                }
            }
        }
        Type::Array { elem, len } if elem.needs_drop(ctx.structs) => {
            let elem_sz = array_elem_stride(elem, ctx.layouts) as i32;
            for i in 0..*len {
                let eoff = (i as i32) * elem_sz;
                asm.emit_push(addr_reg);
                asm.emit_alu_ri(5, Reg::Rsp, 8);
                if eoff > 0 {
                    asm.emit_lea_r_mem(Reg::Rax, addr_reg, eoff);
                } else {
                    asm.emit_mov_rr(Reg::Rax, addr_reg);
                }
                emit_drop_ptr_value(asm, Reg::Rax, elem, ctx, call_fixups);
                asm.emit_alu_ri(0, Reg::Rsp, 8);
                asm.emit_pop(addr_reg);
            }
        }
        _ => {}
    }
}

/// Evaluates `rval` directly into `dst` (which may be a local's register or `Reg::Rax`).
#[allow(clippy::too_many_arguments)]
fn emit_rvalue_into(
    asm: &mut X64Emitter,
    rval: &Rvalue,
    dst: Reg,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
    trap_fixups: &mut Vec<usize>,
    overflow_checks: bool,
) {
    match rval {
        Rvalue::Use(op) => {
            emit_load_operand_into(asm, op, dst, func, layout, ctx);
        }
        Rvalue::Cast(op, target_ty) => {
            let src_ty = operand_type(op, func, ctx.layouts);
            emit_load_operand_into(asm, op, dst, func, layout, ctx);
            match (src_ty.as_ref(), target_ty) {
                (Some(s), t) if s == t => {}
                (Some(Type::I64 | Type::U64), Type::I32 | Type::U32) => {
                    asm.emit_mov_rr32(dst, dst);
                }
                (Some(Type::I32), Type::I64 | Type::U64) => {
                    asm.emit_movsxd_rr(dst, dst);
                }
                (Some(Type::U32), Type::I64 | Type::U64) => {
                    asm.emit_mov_rr32(dst, dst);
                }
                (Some(Type::I32), Type::U32) | (Some(Type::U32), Type::I32) => {
                    asm.emit_mov_rr32(dst, dst);
                }
                (Some(Type::Bool), Type::I32 | Type::U32 | Type::I64 | Type::U64) => {
                    asm.emit_movzx_r_r8(dst, dst);
                }
                (Some(Type::I32 | Type::U32), Type::Bool) => {
                    asm.emit_test_rr32(dst, dst);
                    asm.emit_setcc_movzx(0x95, dst);
                }
                (Some(Type::I64 | Type::U64), Type::Bool) => {
                    asm.emit_test_rr(dst, dst);
                    asm.emit_setcc_movzx(0x95, dst);
                }
                (Some(Type::I64), Type::U64) | (Some(Type::U64), Type::I64) => {}
                _ => {}
            }
        }
        Rvalue::Unary(op, inner) => {
            let op_ty = operand_type(inner, func, ctx.layouts);
            let is_32bit = matches!(op_ty, Some(Type::I32 | Type::U32));
            emit_load_operand_into(asm, inner, dst, func, layout, ctx);
            let emit_bitnot = |asm: &mut X64Emitter, ty: Option<&Type>| match ty {
                Some(Type::U8) => {
                    asm.emit_alu_ri32(6, dst, -1); // xor dst32, -1
                    asm.emit_alu_ri32(4, dst, 0xff); // and dst32, 0xff
                }
                Some(Type::U16) => {
                    asm.emit_alu_ri32(6, dst, -1); // xor dst32, -1
                    asm.emit_alu_ri32(4, dst, 0xffff); // and dst32, 0xffff
                }
                Some(Type::I32 | Type::U32) => {
                    asm.emit_alu_ri32(6, dst, -1); // xor dst32, -1
                }
                _ => {
                    asm.emit_alu_ri(6, dst, -1); // xor dst64, -1
                }
            };
            match op {
                UnaryOp::Neg => {
                    if is_32bit {
                        asm.emit_neg_r32(dst);
                    } else {
                        asm.emit_neg_r(dst);
                    }
                    if overflow_checks {
                        let jcc = if is_unsigned_operand(inner, func, ctx.layouts) {
                            0x82 // jc (CF=1 iff operand != 0)
                        } else {
                            0x80 // jo (OF=1 iff operand == i32::MIN or i64::MIN)
                        };
                        trap_fixups.push(asm.emit_jcc_placeholder(jcc));
                    }
                }
                UnaryOp::Not => {
                    if matches!(op_ty, Some(ref ty) if ty.is_integer()) {
                        emit_bitnot(asm, op_ty.as_ref());
                    } else {
                        asm.emit_alu_ri32(6, dst, 1); // xor dst32, 1
                    }
                }
                UnaryOp::BitNot => emit_bitnot(asm, op_ty.as_ref()),
            }
        }
        Rvalue::Binary(op, lhs, rhs) => {
            emit_binary_into(
                asm,
                *op,
                lhs,
                rhs,
                dst,
                func,
                layout,
                ctx,
                trap_fixups,
                overflow_checks,
            );
        }
        Rvalue::Ref { place, .. } => {
            emit_place_addr_into(asm, place, dst, func, layout, ctx);
        }
        _ => {
            asm.emit_xor_r32_r32(dst, dst);
        }
    }
}

fn operand_is_reg(op: &Operand, reg: Reg, layout: &FnLayout) -> bool {
    matches!(op, Operand::Copy(Place::Local(l)) | Operand::Move(l) if layout.locs[*l] == Loc::Reg(reg))
}

#[allow(clippy::too_many_arguments)]
fn emit_binary_into(
    asm: &mut X64Emitter,
    op: BinaryOp,
    lhs: &Operand,
    rhs: &Operand,
    dst: Reg,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
    trap_fixups: &mut Vec<usize>,
    overflow_checks: bool,
) {
    let is_unsigned = is_unsigned_operand(lhs, func, ctx.layouts);
    let is_32bit = is_32bit_operand(lhs, func, ctx.layouts);

    // Special case: unsigned Mul with overflow checks uses one-operand `mul r32`/`mul r64`
    // (edx:eax = eax * r32 or rdx:rax = rax * r64, sets CF/OF if high half != 0)
    if overflow_checks && is_unsigned && matches!(op, BinaryOp::Mul) {
        emit_load_operand_into(asm, rhs, Reg::R11, func, layout, ctx);
        emit_load_operand_into(asm, lhs, Reg::Rax, func, layout, ctx);
        if is_32bit {
            asm.emit_mul_r32(Reg::R11);
            trap_fixups.push(asm.emit_jcc_placeholder(0x82)); // jc trap_ud2
            asm.emit_mov_rr32(dst, Reg::Rax);
        } else {
            asm.emit_mul_r(Reg::R11);
            trap_fixups.push(asm.emit_jcc_placeholder(0x82)); // jc trap_ud2
            asm.emit_mov_rr(dst, Reg::Rax);
        }
        return;
    }

    // Special case: imul dst, lhs, imm32 (3-operand non-destructive multiply!)
    if matches!(op, BinaryOp::Mul) {
        if let Some(imm) = operand_imm32(rhs) {
            if !overflow_checks && imm > 1 && (imm as u32).is_power_of_two() {
                emit_load_operand_into(asm, lhs, dst, func, layout, ctx);
                if is_32bit {
                    asm.emit_shift_ri32(4, dst, imm.trailing_zeros() as u8);
                } else {
                    asm.emit_shift_ri(4, dst, imm.trailing_zeros() as u8);
                }
                return;
            }
            let lhs_r = eval_operand_to_reg_or_scratch(asm, lhs, Reg::Rax, func, layout, ctx);
            if is_32bit {
                asm.emit_imul_rri32(dst, lhs_r, imm);
            } else {
                asm.emit_imul_rri(dst, lhs_r, imm as i64);
            }
            if overflow_checks {
                trap_fixups.push(asm.emit_jcc_placeholder(0x80)); // jo trap_ud2
            }
            return;
        }
        if let Some(imm) = operand_imm32(lhs) {
            if !overflow_checks && imm > 1 && (imm as u32).is_power_of_two() {
                emit_load_operand_into(asm, rhs, dst, func, layout, ctx);
                if is_32bit {
                    asm.emit_shift_ri32(4, dst, imm.trailing_zeros() as u8);
                } else {
                    asm.emit_shift_ri(4, dst, imm.trailing_zeros() as u8);
                }
                return;
            }
            let rhs_r = eval_operand_to_reg_or_scratch(asm, rhs, Reg::Rax, func, layout, ctx);
            if is_32bit {
                asm.emit_imul_rri32(dst, rhs_r, imm);
            } else {
                asm.emit_imul_rri(dst, rhs_r, imm as i64);
            }
            if overflow_checks {
                trap_fixups.push(asm.emit_jcc_placeholder(0x80)); // jo trap_ud2
            }
            return;
        }
    }

    // Special case: comparisons (materialized boolean)
    if is_comparison_op(op) {
        emit_cmp_operands(asm, lhs, rhs, func, layout, ctx);
        let setcc = cmp_op_to_jcc(op, is_unsigned) + 0x10;
        asm.emit_setcc_movzx(setcc, dst);
        return;
    }

    // Special case: Div / Rem (uses rax:rdx)
    if matches!(op, BinaryOp::Div | BinaryOp::Rem) {
        // Strength reduction for unsigned power-of-two div/rem
        if is_unsigned {
            if let Operand::ConstInt(v, _) = rhs {
                let u = if is_32bit {
                    (*v as u32) as u64
                } else {
                    *v as u64
                };
                if u > 0 && u.is_power_of_two() {
                    emit_load_operand_into(asm, lhs, dst, func, layout, ctx);
                    if matches!(op, BinaryOp::Div) {
                        if is_32bit {
                            let shift = u.trailing_zeros() as u8;
                            if shift != 0 {
                                asm.emit_shift_ri32(5, dst, shift); // shr dst32, shift
                            } else {
                                asm.emit_mov_rr32(dst, dst);
                            }
                        } else {
                            asm.emit_shift_ri(5, dst, u.trailing_zeros() as u8); // shr
                        }
                    } else if is_32bit {
                        let mask = (u - 1) as u32;
                        if mask <= i32::MAX as u32 {
                            asm.emit_alu_ri32(4, dst, mask as i32); // and dst32, mask
                        } else {
                            asm.emit_mov_r_imm64(Reg::R11, mask as u64);
                            asm.emit_alu_rr32(0x21, dst, Reg::R11);
                        }
                    } else if (u - 1) <= i32::MAX as u64 {
                        asm.emit_alu_ri(4, dst, (u - 1) as i64); // and
                    } else {
                        asm.emit_mov_r_imm64(Reg::R11, u - 1);
                        asm.emit_alu_rr(0x21, dst, Reg::R11);
                    }
                    return;
                }
            }
        }
        // Load divisor into R11 first (before clobbering rax/rdx), then dividend into Rax
        emit_load_operand_into(asm, rhs, Reg::R11, func, layout, ctx);
        emit_load_operand_into(asm, lhs, Reg::Rax, func, layout, ctx);
        if is_32bit {
            if is_unsigned {
                asm.emit_xor_r32_r32(Reg::Rdx, Reg::Rdx);
                asm.emit_div_r32(Reg::R11);
            } else {
                asm.emit_cdq();
                asm.emit_idiv_r32(Reg::R11);
            }
            let res_reg = if matches!(op, BinaryOp::Div) {
                Reg::Rax
            } else {
                Reg::Rdx
            };
            asm.emit_mov_rr32(dst, res_reg);
            return;
        }
        if is_unsigned {
            asm.emit_xor_r32_r32(Reg::Rdx, Reg::Rdx);
            asm.emit_div_r(Reg::R11);
        } else {
            asm.emit(&[0x48, 0x99]); // cqo
            asm.emit_idiv_r(Reg::R11);
        }
        let res_reg = if matches!(op, BinaryOp::Div) {
            Reg::Rax
        } else {
            Reg::Rdx
        };
        asm.emit_mov_rr(dst, res_reg);
        return;
    }

    // Special case: Shifts
    if matches!(op, BinaryOp::Shl | BinaryOp::Shr) {
        let ext = match (op, is_unsigned) {
            (BinaryOp::Shl, _) => 4,       // shl
            (BinaryOp::Shr, true) => 5,    // shr
            (BinaryOp::Shr, false) => 7,   // sar
            _ => unreachable!(),
        };
        if let Operand::ConstInt(sh, _) = rhs {
            emit_load_operand_into(asm, lhs, dst, func, layout, ctx);
            if is_32bit {
                let sh32 = (*sh as u8) & 31;
                if sh32 != 0 {
                    asm.emit_shift_ri32(ext, dst, sh32);
                } else {
                    asm.emit_mov_rr32(dst, dst);
                }
            } else {
                asm.emit_shift_ri(ext, dst, (*sh as u8) & 63);
            }
            return;
        }
        // Variable shift: load rhs into Rcx first if dst might alias rhs
        let tmp_dst = if dst == Reg::Rcx { Reg::Rax } else { dst };
        if operand_is_reg(rhs, tmp_dst, layout) {
            emit_load_operand_into(asm, rhs, Reg::Rcx, func, layout, ctx);
            emit_load_operand_into(asm, lhs, tmp_dst, func, layout, ctx);
        } else {
            emit_load_operand_into(asm, lhs, tmp_dst, func, layout, ctx);
            emit_load_operand_into(asm, rhs, Reg::Rcx, func, layout, ctx);
        }
        if is_32bit {
            asm.emit_shift_rcl32(ext, tmp_dst);
            asm.emit_mov_rr32(dst, tmp_dst);
        } else {
            asm.emit_shift_rcl(ext, tmp_dst);
            asm.emit_mov_rr(dst, tmp_dst);
        }
        return;
    }

    // Immediate ALU fast path for Add, Sub, BitAnd/And, BitOr/Or, BitXor
    let alu_ext = match op {
        BinaryOp::Add => Some((0u8, 0x01u8)),
        BinaryOp::Sub => Some((5u8, 0x29u8)),
        BinaryOp::BitAnd | BinaryOp::And => Some((4u8, 0x21u8)),
        BinaryOp::BitOr | BinaryOp::Or => Some((1u8, 0x09u8)),
        BinaryOp::BitXor => Some((6u8, 0x31u8)),
        _ => None,
    };

    let check_add_sub_ovf = |asm: &mut X64Emitter, trap_fixups: &mut Vec<usize>| {
        if overflow_checks && matches!(op, BinaryOp::Add | BinaryOp::Sub) {
            let jcc = if is_unsigned { 0x82 } else { 0x80 }; // jc (unsigned) / jo (signed)
            trap_fixups.push(asm.emit_jcc_placeholder(jcc));
        }
    };

    if let Some((ext, rr_op)) = alu_ext {
        if let Some(imm) = operand_imm32(rhs) {
            // Fast 1-instruction `lea dst, [lhs + imm]` when lhs != dst and op is 64-bit Add/Sub!
            // Disabled when overflow_checks is enabled because `lea` does not update OF/CF.
            if !overflow_checks && !is_32bit && matches!(op, BinaryOp::Add | BinaryOp::Sub) {
                if let Operand::Copy(Place::Local(l)) | Operand::Move(l) = lhs {
                    if let Loc::Reg(lr) = layout.locs[*l] {
                        if lr != dst {
                            let disp = if matches!(op, BinaryOp::Add) {
                                imm
                            } else {
                                imm.wrapping_neg()
                            };
                            if disp != i32::MIN {
                                asm.emit_lea_r_mem(dst, lr, disp);
                                return;
                            }
                        }
                    }
                }
            }
            emit_load_operand_into(asm, lhs, dst, func, layout, ctx);
            if is_32bit {
                asm.emit_alu_ri32(ext, dst, imm);
            } else {
                asm.emit_alu_ri(ext, dst, imm as i64);
            }
            check_add_sub_ovf(asm, trap_fixups);
            return;
        }
        // Commutative: imm on lhs
        if matches!(
            op,
            BinaryOp::Add
                | BinaryOp::BitAnd
                | BinaryOp::And
                | BinaryOp::BitOr
                | BinaryOp::Or
                | BinaryOp::BitXor
        ) {
            if let Some(imm) = operand_imm32(lhs) {
                emit_load_operand_into(asm, rhs, dst, func, layout, ctx);
                if is_32bit {
                    asm.emit_alu_ri32(ext, dst, imm);
                } else {
                    asm.emit_alu_ri(ext, dst, imm as i64);
                }
                check_add_sub_ovf(asm, trap_fixups);
                return;
            }
        }

        // General register-register ALU:
        // Be careful if `rhs` lives in `dst` (and `lhs` does not)!
        if operand_is_reg(rhs, dst, layout) && !operand_is_reg(lhs, dst, layout) {
            if matches!(
                op,
                BinaryOp::Add
                    | BinaryOp::BitAnd
                    | BinaryOp::And
                    | BinaryOp::BitOr
                    | BinaryOp::Or
                    | BinaryOp::BitXor
            ) {
                // Commutative! Just apply lhs onto dst!
                let lhs_r = eval_operand_to_reg_or_scratch(asm, lhs, Reg::R11, func, layout, ctx);
                if is_32bit {
                    asm.emit_alu_rr32(rr_op, dst, lhs_r);
                } else {
                    asm.emit_alu_rr(rr_op, dst, lhs_r);
                }
                check_add_sub_ovf(asm, trap_fixups);
                return;
            } else {
                // Non-commutative (Sub): compute in Rax then move to dst
                emit_load_operand_into(asm, lhs, Reg::Rax, func, layout, ctx);
                if is_32bit {
                    asm.emit_alu_rr32(rr_op, Reg::Rax, dst);
                    check_add_sub_ovf(asm, trap_fixups);
                    asm.emit_mov_rr32(dst, Reg::Rax);
                } else {
                    asm.emit_alu_rr(rr_op, Reg::Rax, dst);
                    check_add_sub_ovf(asm, trap_fixups);
                    asm.emit_mov_rr(dst, Reg::Rax);
                }
                return;
            }
        }

        // Otherwise load lhs into dst, then op with rhs (in its reg or R11)
        emit_load_operand_into(asm, lhs, dst, func, layout, ctx);
        let rhs_r = eval_operand_to_reg_or_scratch(asm, rhs, Reg::R11, func, layout, ctx);
        if is_32bit {
            asm.emit_alu_rr32(rr_op, dst, rhs_r);
        } else {
            asm.emit_alu_rr(rr_op, dst, rhs_r);
        }
        check_add_sub_ovf(asm, trap_fixups);
        return;
    }

    // Mul register-register (signed, or unsigned without overflow_checks)
    if matches!(op, BinaryOp::Mul) {
        if operand_is_reg(rhs, dst, layout) && !operand_is_reg(lhs, dst, layout) {
            let lhs_r = eval_operand_to_reg_or_scratch(asm, lhs, Reg::R11, func, layout, ctx);
            if is_32bit {
                asm.emit_imul_rr32(dst, lhs_r);
            } else {
                asm.emit_imul_rr(dst, lhs_r);
            }
        } else {
            emit_load_operand_into(asm, lhs, dst, func, layout, ctx);
            let rhs_r = eval_operand_to_reg_or_scratch(asm, rhs, Reg::R11, func, layout, ctx);
            if is_32bit {
                asm.emit_imul_rr32(dst, rhs_r);
            } else {
                asm.emit_imul_rr(dst, rhs_r);
            }
        }
        if overflow_checks {
            trap_fixups.push(asm.emit_jcc_placeholder(0x80)); // jo trap_ud2
        }
    }
}

/// Attempts to recognize direct indexed/local memory addressing for 1-instruction load/store.
enum DirectAddr {
    BaseDisp(Reg, i32),
    BaseIdxDisp(Reg, Reg, u8, i32), // base, idx, scale_shift (0=1x, 1=2x, 2=4x, 3=8x), disp
}

fn stride_to_scale_shift(stride: usize) -> Option<u8> {
    match stride {
        1 => Some(0),
        2 => Some(1),
        4 => Some(2),
        8 => Some(3),
        _ => None,
    }
}

fn try_resolve_direct_addr(
    asm: &mut X64Emitter,
    place: &Place,
    idx_scratch: Reg,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
) -> Option<DirectAddr> {
    match place {
        Place::Local(lid) => match layout.locs[*lid] {
            Loc::Stack(off) => Some(DirectAddr::BaseDisp(Reg::Rbp, off)),
            Loc::Reg(_) => None,
        },
        Place::Static(_) => None,
        Place::Deref(lid) => match layout.locs[*lid] {
            Loc::Reg(r) => Some(DirectAddr::BaseDisp(r, 0)),
            Loc::Stack(_) => None,
        },
        Place::Field {
            base,
            struct_name,
            field,
            through_ptr,
        } => {
            let foff = field_byte_offset(struct_name, field, ctx.layouts) as i32;
            match (base.as_ref(), *through_ptr) {
                (Place::Local(lid), false) => {
                    if let Loc::Stack(base_off) = layout.locs[*lid] {
                        return Some(DirectAddr::BaseDisp(Reg::Rbp, base_off + foff));
                    }
                    None
                }
                (Place::Local(lid), true) => {
                    if let Loc::Reg(ptr_r) = layout.locs[*lid] {
                        return Some(DirectAddr::BaseDisp(ptr_r, foff));
                    }
                    None
                }
                _ => None,
            }
        }
        Place::Index {
            base,
            index,
            through_ptr,
            ..
        } => {
            let elem_ty = place_type(place, func, ctx.layouts)?;
            let stride = array_elem_stride(&elem_ty, ctx.layouts);
            // Fast path 1: local stack array `arr[i]`
            if !*through_ptr {
                if let Place::Local(lid) = base.as_ref() {
                    if let Loc::Stack(base_off) = layout.locs[*lid] {
                        if let Operand::ConstInt(k, _) = index.as_ref() {
                            if let Some(byte_off) = k.checked_mul(stride as i64) {
                                if let Some(total) = (base_off as i64).checked_add(byte_off) {
                                    if total >= i32::MIN as i64 && total <= i32::MAX as i64 {
                                        return Some(DirectAddr::BaseDisp(Reg::Rbp, total as i32));
                                    }
                                }
                            }
                        }
                        let scale_shift = stride_to_scale_shift(stride)?;
                        let idx_r = eval_operand_to_reg_or_scratch(
                            asm,
                            index,
                            idx_scratch,
                            func,
                            layout,
                            ctx,
                        );
                        return Some(DirectAddr::BaseIdxDisp(
                            Reg::Rbp,
                            idx_r,
                            scale_shift,
                            base_off,
                        ));
                    }
                }
            } else {
                // Fast path 2: pointer/ref to array `arr_ref[i]` where `arr_ref` is in a register!
                if let Place::Local(lid) = base.as_ref() {
                    if let Loc::Reg(ptr_r) = layout.locs[*lid] {
                        if let Operand::ConstInt(k, _) = index.as_ref() {
                            if let Some(byte_off) = k.checked_mul(stride as i64) {
                                if byte_off >= i32::MIN as i64 && byte_off <= i32::MAX as i64 {
                                    return Some(DirectAddr::BaseDisp(ptr_r, byte_off as i32));
                                }
                            }
                        }
                        let scale_shift = stride_to_scale_shift(stride)?;
                        let idx_r = eval_operand_to_reg_or_scratch(
                            asm,
                            index,
                            idx_scratch,
                            func,
                            layout,
                            ctx,
                        );
                        return Some(DirectAddr::BaseIdxDisp(ptr_r, idx_r, scale_shift, 0));
                    }
                }
            }
            None
        }
    }
}

fn try_emit_store_place_imm32(
    asm: &mut X64Emitter,
    place: &Place,
    imm: i32,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
) -> bool {
    let w = place_type(place, func, ctx.layouts)
        .map(|t| mem_width_for_type(&t, ctx.layouts))
        .unwrap_or(MemWidth::B8);
    if let Some(addr) = try_resolve_direct_addr(asm, place, Reg::R11, func, layout, ctx) {
        match addr {
            DirectAddr::BaseDisp(base, disp) => asm.emit_mov_mem_imm_w(w, base, disp, imm),
            DirectAddr::BaseIdxDisp(base, idx, scale_shift, disp) => {
                asm.emit_mov_sib_imm_w(w, base, idx, scale_shift, disp, imm)
            }
        }
        return true;
    }
    false
}

fn emit_place_addr_into(
    asm: &mut X64Emitter,
    place: &Place,
    dst: Reg,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
) {
    if let Some(addr) = try_resolve_direct_addr(asm, place, Reg::R11, func, layout, ctx) {
        match addr {
            DirectAddr::BaseDisp(base, 0) => asm.emit_mov_rr(dst, base),
            DirectAddr::BaseDisp(base, disp) => asm.emit_lea_r_mem(dst, base, disp),
            DirectAddr::BaseIdxDisp(base, idx, scale_shift, disp) => {
                asm.emit_lea_r_sib(dst, base, idx, scale_shift, disp)
            }
        }
        return;
    }

    match place {
        Place::Local(lid) => match layout.locs[*lid] {
            Loc::Stack(off) => asm.emit_lea_r_mem(dst, Reg::Rbp, off),
            Loc::Reg(_) => unreachable!("address-taken local must be on stack"),
        },
        Place::Static(_) => {
            unreachable!("statics are rejected by supports_program")
        }
        Place::Deref(lid) => match layout.locs[*lid] {
            Loc::Reg(r) => asm.emit_mov_rr(dst, r),
            Loc::Stack(off) => asm.emit_mov_r_mem(dst, Reg::Rbp, off),
        },
        Place::Field {
            base,
            struct_name,
            field,
            through_ptr,
        } => {
            emit_place_addr_into(asm, base, dst, func, layout, ctx);
            if *through_ptr {
                asm.emit_mov_r_mem(dst, dst, 0);
            }
            let foff = field_byte_offset(struct_name, field, ctx.layouts) as i32;
            if foff > 0 {
                asm.emit_alu_ri(0, dst, foff as i64);
            }
        }
        Place::Index {
            base,
            index,
            through_ptr,
            ..
        } => {
            let stride = place_type(place, func, ctx.layouts)
                .map(|t| array_elem_stride(&t, ctx.layouts))
                .unwrap_or(8);
            emit_place_addr_into(asm, base, dst, func, layout, ctx);
            if *through_ptr {
                asm.emit_mov_r_mem(dst, dst, 0);
            }
            if let Some(scale_shift) = stride_to_scale_shift(stride) {
                // Avoid clobbering dst when evaluating index
                if dst == Reg::R11 {
                    asm.emit_push(dst);
                    let idx_r =
                        eval_operand_to_reg_or_scratch(asm, index, Reg::Rax, func, layout, ctx);
                    asm.emit_pop(Reg::R11);
                    asm.emit_lea_r_sib(dst, Reg::R11, idx_r, scale_shift, 0);
                } else {
                    let idx_r =
                        eval_operand_to_reg_or_scratch(asm, index, Reg::R11, func, layout, ctx);
                    asm.emit_lea_r_sib(dst, dst, idx_r, scale_shift, 0);
                }
            } else if dst == Reg::R11 {
                asm.emit_push(dst);
                emit_load_operand_into(asm, index, Reg::Rax, func, layout, ctx);
                asm.emit_imul_rri(Reg::Rax, Reg::Rax, stride as i64);
                asm.emit_pop(Reg::R11);
                asm.emit_alu_rr(0x01, Reg::R11, Reg::Rax);
            } else {
                emit_load_operand_into(asm, index, Reg::R11, func, layout, ctx);
                asm.emit_imul_rri(Reg::R11, Reg::R11, stride as i64);
                asm.emit_alu_rr(0x01, dst, Reg::R11);
            }
        }
    }
}

fn emit_load_operand_into(
    asm: &mut X64Emitter,
    op: &Operand,
    dst: Reg,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
) {
    match op {
        Operand::ConstInt(v, Type::I32 | Type::U32) => {
            asm.emit_mov_r_imm64(dst, (*v as u32) as u64);
        }
        Operand::ConstInt(v, _) => asm.emit_mov_r_imm64(dst, *v as u64),
        Operand::ConstBool(b) => asm.emit_mov_r_imm64(dst, if *b { 1 } else { 0 }),
        Operand::Unit
        | Operand::ConstFloat(_, _)
        | Operand::ConstStr(_)
        | Operand::ConstCStr(_)
        | Operand::FnAddr(_) => asm.emit_xor_r32_r32(dst, dst),
        Operand::Move(lid) | Operand::Copy(Place::Local(lid)) => {
            let w = mem_width_for_type(&func.locals[*lid].ty, ctx.layouts);
            match layout.locs[*lid] {
                Loc::Reg(r) => asm.emit_mov_rr(dst, r),
                Loc::Stack(off) => asm.emit_mov_r_mem_w(w, dst, Reg::Rbp, off),
            }
        }
        Operand::Copy(place) => {
            let w = place_type(place, func, ctx.layouts)
                .map(|t| mem_width_for_type(&t, ctx.layouts))
                .unwrap_or(MemWidth::B8);
            if let Some(addr) = try_resolve_direct_addr(asm, place, Reg::R11, func, layout, ctx) {
                match addr {
                    DirectAddr::BaseDisp(base, disp) => asm.emit_mov_r_mem_w(w, dst, base, disp),
                    DirectAddr::BaseIdxDisp(base, idx, scale_shift, disp) => {
                        asm.emit_mov_r_sib_w(w, dst, base, idx, scale_shift, disp)
                    }
                }
            } else {
                emit_place_addr_into(asm, place, dst, func, layout, ctx);
                asm.emit_mov_r_mem_w(w, dst, dst, 0);
            }
        }
    }
}

fn emit_store_place_reg(
    asm: &mut X64Emitter,
    place: &Place,
    val_reg: Reg,
    func: &MirFunction,
    layout: &FnLayout,
    ctx: &BackendCtx,
) {
    let w = place_type(place, func, ctx.layouts)
        .map(|t| mem_width_for_type(&t, ctx.layouts))
        .unwrap_or(MemWidth::B8);
    if let Place::Local(lid) = place {
        match layout.locs[*lid] {
            Loc::Reg(r) => asm.emit_mov_rr(r, val_reg),
            Loc::Stack(off) => asm.emit_mov_mem_r_w(w, Reg::Rbp, off, val_reg),
        }
        return;
    }

    let idx_scratch = if val_reg == Reg::R11 {
        Reg::Rax
    } else {
        Reg::R11
    };
    if let Some(addr) = try_resolve_direct_addr(asm, place, idx_scratch, func, layout, ctx) {
        match addr {
            DirectAddr::BaseDisp(base, disp) => asm.emit_mov_mem_r_w(w, base, disp, val_reg),
            DirectAddr::BaseIdxDisp(base, idx, scale_shift, disp) => {
                asm.emit_mov_sib_r_w(w, base, idx, scale_shift, disp, val_reg)
            }
        }
        return;
    }

    // General fallback: push val_reg, compute address into Rax, pop into R11, store [Rax], R11
    asm.emit_push(val_reg);
    emit_place_addr_into(asm, place, Reg::Rax, func, layout, ctx);
    asm.emit_pop(Reg::R11);
    asm.emit_mov_mem_r_w(w, Reg::Rax, 0, Reg::R11);
}

// ============================================================================
// Built-in Runtime Routines (sys_write print + sys_mmap/free-list allocator)
// ============================================================================

/// Emits `__ichor_alloc(rdi = payload_size) -> rax = ptr`.
/// Uses a 16-bucket segregated free-list for blocks up to 256 bytes (8B header + payload)
/// and a 1 MiB `sys_mmap` bump arena for fresh memory.
fn emit_rt_alloc(asm: &mut X64Emitter, state_fixups: &mut Vec<usize>) {
    // total = (rdi + 23) & !15  (adds 8B header, rounds up to multiple of 16)
    asm.emit_lea_r_mem(Reg::Rdi, Reg::Rdi, 23);
    asm.emit_alu_ri(4, Reg::Rdi, -16); // and rdi, -16

    // Load allocator state base address into r10 (patched later)
    let fix1 = asm.emit_mov_r_imm64_placeholder(Reg::R10);
    state_fixups.push(fix1);

    // Check if total <= 256 (small bucket free-list fast path)
    asm.emit_alu_ri(7, Reg::Rdi, 256); // cmp rdi, 256
    let ja_bump = asm.emit_jcc_placeholder(0x87); // ja .bump

    // bucket = (total >> 4) - 1
    asm.emit_mov_rr(Reg::Rcx, Reg::Rdi);
    asm.emit_shift_ri(5, Reg::Rcx, 4); // shr rcx, 4
    asm.emit_alu_ri(5, Reg::Rcx, 1); // sub rcx, 1

    // rax = free_heads[bucket] = [r10 + rcx*8 + 16]
    asm.emit_mov_r_sib8(Reg::Rax, Reg::R10, Reg::Rcx, 16);
    asm.emit_test_rr(Reg::Rax, Reg::Rax);
    let je_bump = asm.emit_jcc_placeholder(0x84); // je .bump

    // Pop from free list: rdx = [rax]; free_heads[bucket] = rdx; ret
    asm.emit_mov_r_mem(Reg::Rdx, Reg::Rax, 0);
    asm.emit_mov_sib8_r(Reg::R10, Reg::Rcx, 16, Reg::Rdx);
    asm.emit(&[0xC3]); // ret

    // .bump:
    let bump_pos = asm.pos();
    asm.patch_rel32(ja_bump, bump_pos);
    asm.patch_rel32(je_bump, bump_pos);

    // rax = heap_cur = [r10]; rdx = rax + total; cmp rdx, [r10 + 8]; jbe .bump_ok
    asm.emit_mov_r_mem(Reg::Rax, Reg::R10, 0);
    asm.emit_mov_rr(Reg::Rdx, Reg::Rax);
    asm.emit_alu_rr(0x01, Reg::Rdx, Reg::Rdi); // add rdx, rdi
    asm.emit_cmp_r_mem(Reg::Rdx, Reg::R10, 8); // cmp rdx, [r10 + 8]
    let jbe_ok = asm.emit_jcc_placeholder(0x86); // jbe .bump_ok

    // Slow path: sys_mmap(0, max(total, 1MB), PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)
    asm.emit_push(Reg::Rdi); // save total
    asm.emit_mov_r_imm64(Reg::Rsi, 1 << 20); // 1 MiB
    asm.emit_alu_rr(0x39, Reg::Rdi, Reg::Rsi); // cmp total, 1MB
    let jbe_use_1mb = asm.emit_jcc_placeholder(0x86); // jbe
    asm.emit_mov_rr(Reg::Rsi, Reg::Rdi);
    let mmap_go = asm.pos();
    asm.patch_rel32(jbe_use_1mb, mmap_go);

    asm.emit_xor_r32_r32(Reg::Rdi, Reg::Rdi); // addr = NULL
    asm.emit_mov_r_imm64(Reg::Rdx, 3); // PROT_READ | PROT_WRITE
    asm.emit_mov_r_imm64(Reg::R10, 0x22); // MAP_PRIVATE | MAP_ANONYMOUS
    asm.emit_mov_r_imm64(Reg::R8, u64::MAX); // fd = -1
    asm.emit_xor_r32_r32(Reg::R9, Reg::R9); // offset = 0
    asm.emit_mov_r_imm64(Reg::Rax, 9); // sys_mmap
    asm.emit(&[0x0F, 0x05]); // syscall -> rax = base, rsi preserved

    asm.emit_pop(Reg::Rdi); // restore total
    let fix2 = asm.emit_mov_r_imm64_placeholder(Reg::R10);
    state_fixups.push(fix2);

    // heap_end = rax + rsi; [r10 + 8] = heap_end
    asm.emit_mov_rr(Reg::Rdx, Reg::Rax);
    asm.emit_alu_rr(0x01, Reg::Rdx, Reg::Rsi);
    asm.emit_mov_mem_r(Reg::R10, 8, Reg::Rdx);
    // rdx = rax + total
    asm.emit_mov_rr(Reg::Rdx, Reg::Rax);
    asm.emit_alu_rr(0x01, Reg::Rdx, Reg::Rdi);

    // .bump_ok:
    let ok_pos = asm.pos();
    asm.patch_rel32(jbe_ok, ok_pos);
    asm.emit_mov_mem_r(Reg::R10, 0, Reg::Rdx); // heap_cur = rax + total
    asm.emit_mov_mem_r(Reg::Rax, 0, Reg::Rdi); // [rax] = total (header)
    asm.emit_alu_ri(0, Reg::Rax, 8); // return rax + 8
    asm.emit(&[0xC3]); // ret
}

/// Emits `__ichor_free(rdi = ptr)`.
fn emit_rt_free(asm: &mut X64Emitter, state_fixups: &mut Vec<usize>) {
    asm.emit_test_rr(Reg::Rdi, Reg::Rdi);
    let je_done = asm.emit_jcc_placeholder(0x84); // je .done

    // rax = [rdi - 8] (block total size)
    asm.emit_mov_r_mem(Reg::Rax, Reg::Rdi, -8);
    asm.emit_alu_ri(7, Reg::Rax, 256); // cmp rax, 256
    let ja_done = asm.emit_jcc_placeholder(0x87); // ja .done

    // rcx = (rax >> 4) - 1
    asm.emit_mov_rr(Reg::Rcx, Reg::Rax);
    asm.emit_shift_ri(5, Reg::Rcx, 4);
    asm.emit_alu_ri(5, Reg::Rcx, 1);

    let fix = asm.emit_mov_r_imm64_placeholder(Reg::R10);
    state_fixups.push(fix);

    // rdx = free_heads[rcx]; [rdi] = rdx; free_heads[rcx] = rdi
    asm.emit_mov_r_sib8(Reg::Rdx, Reg::R10, Reg::Rcx, 16);
    asm.emit_mov_mem_r(Reg::Rdi, 0, Reg::Rdx);
    asm.emit_mov_sib8_r(Reg::R10, Reg::Rcx, 16, Reg::Rdi);

    let done_pos = asm.pos();
    asm.patch_rel32(je_done, done_pos);
    asm.patch_rel32(ja_done, done_pos);
    asm.emit(&[0xC3]); // ret
}

/// Emits an inline x86_64 sequence that formats signed i64 in `rdi` as decimal
/// and writes it to `fd` via Linux sys_write. Preserves `rbp` and `rsp`.
fn emit_rt_write_i64_fd(asm: &mut X64Emitter, fd: u64, newline: bool) {
    // push rbp; mov rbp, rsp; sub rsp, 48
    asm.emit(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xEC, 0x30]);
    // rsi = rbp - 1 (end of buffer, building digits backwards)
    asm.emit(&[0x48, 0x8D, 0x75, 0xFF]); // lea rsi, [rbp - 1]
    // r8 = 0 (byte count)
    asm.emit(&[0x4D, 0x31, 0xC0]); // xor r8, r8

    if newline {
        // mov byte ptr [rsi], 10 ('\n')
        asm.emit(&[0xC6, 0x06, 0x0A]);
        // dec rsi; inc r8
        asm.emit(&[0x48, 0xFF, 0xCE, 0x49, 0xFF, 0xC0]);
    }

    // r9 = 0 (is_negative)
    asm.emit(&[0x4D, 0x31, 0xC9]); // xor r9, r9
    // mov rax, rdi
    asm.emit(&[0x48, 0x89, 0xF8]);
    // test rax, rax; jge .non_neg
    asm.emit(&[0x48, 0x85, 0xC0]);
    let jge_fp = asm.emit_jcc_placeholder(0x8D);
    // r9 = 1; neg rax
    asm.emit(&[0x49, 0xC7, 0xC1, 0x01, 0x00, 0x00, 0x00]); // mov r9, 1
    asm.emit(&[0x48, 0xF7, 0xD8]); // neg rax
    let non_neg_pos = asm.pos();
    asm.patch_rel32(jge_fp, non_neg_pos);

    // rcx = 10
    asm.emit(&[0x48, 0xC7, 0xC1, 0x0A, 0x00, 0x00, 0x00]);

    // .loop: xor rdx, rdx; div rcx; add dl, '0'; mov [rsi], dl; dec rsi; inc r8; test rax, rax; jne .loop
    let loop_pos = asm.pos();
    asm.emit(&[0x48, 0x31, 0xD2]); // xor rdx, rdx
    asm.emit(&[0x48, 0xF7, 0xF1]); // div rcx (unsigned!)
    asm.emit(&[0x80, 0xC2, 0x30]); // add dl, '0'
    asm.emit(&[0x88, 0x16]); // mov [rsi], dl
    asm.emit(&[0x48, 0xFF, 0xCE]); // dec rsi
    asm.emit(&[0x49, 0xFF, 0xC0]); // inc r8
    asm.emit(&[0x48, 0x85, 0xC0]); // test rax, rax
    let jne_loop = asm.emit_jcc_placeholder(0x85);
    asm.patch_rel32(jne_loop, loop_pos);

    // if r9 != 0: write '-'
    asm.emit(&[0x4D, 0x85, 0xC9]); // test r9, r9
    let je_done = asm.emit_jcc_placeholder(0x84);
    asm.emit(&[0xC6, 0x06, 0x2D]); // mov byte ptr [rsi], '-'
    asm.emit(&[0x48, 0xFF, 0xCE]); // dec rsi
    asm.emit(&[0x49, 0xFF, 0xC0]); // inc r8
    let done_pos = asm.pos();
    asm.patch_rel32(je_done, done_pos);

    // inc rsi (point to first byte)
    asm.emit(&[0x48, 0xFF, 0xC6]);
    // sys_write(fd, rsi, r8)
    asm.emit_mov_r_imm64(Reg::Rax, 1);
    asm.emit_mov_r_imm64(Reg::Rdi, fd);
    asm.emit(&[0x4C, 0x89, 0xC2]); // mov rdx, r8
    asm.emit(&[0x0F, 0x05]); // syscall

    // restore rbp/rsp
    asm.emit(&[0x48, 0x89, 0xEC, 0x5D]);
}

/// Emits an inline x86_64 routine that prints signed i64 in `rdi` to stdout via Linux sys_write.
fn emit_rt_print_i64(asm: &mut X64Emitter, newline: bool) {
    emit_rt_write_i64_fd(asm, 1, newline);
    asm.emit(&[0xC3]); // ret
}

fn emit_rt_write_bytes_fd(asm: &mut X64Emitter, fd: u64, msg: &[u8]) {
    debug_assert!(msg.len() <= 48);
    // push rbp; mov rbp, rsp; sub rsp, 48
    asm.emit(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xEC, 0x30]);
    for (i, &b) in msg.iter().enumerate() {
        let disp = (-(48 - i as i8)) as u8;
        asm.emit(&[0xC6, 0x45, disp, b]);
    }
    // lea rsi, [rbp - 48]
    asm.emit(&[0x48, 0x8D, 0x75, 0xD0]);
    // sys_write(fd, rsi, msg.len())
    asm.emit_mov_r_imm64(Reg::Rax, 1);
    asm.emit_mov_r_imm64(Reg::Rdi, fd);
    asm.emit_mov_r_imm64(Reg::Rdx, msg.len() as u64);
    asm.emit(&[0x0F, 0x05]);
    // restore rbp/rsp
    asm.emit(&[0x48, 0x89, 0xEC, 0x5D]);
}

fn emit_rt_panic(asm: &mut X64Emitter, msg: &[u8]) {
    emit_rt_write_bytes_fd(asm, 2, msg);
    // sys_exit(101)
    asm.emit_mov_r_imm64(Reg::Rax, 60);
    asm.emit_mov_r_imm64(Reg::Rdi, 101);
    asm.emit(&[0x0F, 0x05]);
}

fn emit_rt_assert(asm: &mut X64Emitter) {
    // test rdi, rdi; jnz .ok
    asm.emit(&[0x48, 0x85, 0xFF]);
    let jnz_ok = asm.emit_jcc_placeholder(0x85);
    emit_rt_panic(asm, b"assertion failed\n");
    let ok_pos = asm.pos();
    asm.patch_rel32(jnz_ok, ok_pos);
    asm.emit(&[0xC3]); // ret
}

fn emit_rt_assert_eq(asm: &mut X64Emitter) {
    // cmp rdi, rsi; je .ok
    asm.emit(&[0x48, 0x39, 0xF7]);
    let je_ok = asm.emit_jcc_placeholder(0x84);
    // Save a (rdi) and b (rsi) across sys_write calls
    // push rbp; mov rbp, rsp; sub rsp, 16
    asm.emit(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xEC, 0x10]);
    asm.emit(&[0x48, 0x89, 0x7D, 0xF8]); // mov [rbp - 8], rdi (a)
    asm.emit(&[0x48, 0x89, 0x75, 0xF0]); // mov [rbp - 16], rsi (b)
    emit_rt_write_bytes_fd(asm, 2, b"assertion failed: ");
    asm.emit(&[0x48, 0x8B, 0x7D, 0xF8]); // mov rdi, [rbp - 8] (a)
    emit_rt_write_i64_fd(asm, 2, false);
    emit_rt_write_bytes_fd(asm, 2, b" != ");
    asm.emit(&[0x48, 0x8B, 0x7D, 0xF0]); // mov rdi, [rbp - 16] (b)
    emit_rt_write_i64_fd(asm, 2, true);
    // sys_exit(101)
    asm.emit_mov_r_imm64(Reg::Rax, 60);
    asm.emit_mov_r_imm64(Reg::Rdi, 101);
    asm.emit(&[0x0F, 0x05]);
    let ok_pos = asm.pos();
    asm.patch_rel32(je_ok, ok_pos);
    asm.emit(&[0xC3]); // ret
}

fn emit_rt_print_bool(asm: &mut X64Emitter, newline: bool) {
    // push rbp; mov rbp, rsp; sub rsp, 16
    asm.emit(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xEC, 0x10]);
    // test rdi, rdi; je .is_false
    asm.emit(&[0x48, 0x85, 0xFF]);
    let je_false = asm.emit_jcc_placeholder(0x84);

    // "true" or "true\n"
    let true_bytes: &[u8] = if newline { b"true\n" } else { b"true" };
    for (i, &b) in true_bytes.iter().enumerate() {
        asm.emit(&[0xC6, 0x45, (-(16 - i as i8)) as u8, b]);
    }
    asm.emit_mov_r_imm64(Reg::Rdx, true_bytes.len() as u64);
    let jmp_write = asm.emit_jmp_placeholder();

    let false_pos = asm.pos();
    asm.patch_rel32(je_false, false_pos);
    let false_bytes: &[u8] = if newline { b"false\n" } else { b"false" };
    for (i, &b) in false_bytes.iter().enumerate() {
        asm.emit(&[0xC6, 0x45, (-(16 - i as i8)) as u8, b]);
    }
    asm.emit_mov_r_imm64(Reg::Rdx, false_bytes.len() as u64);

    let write_pos = asm.pos();
    asm.patch_rel32(jmp_write, write_pos);
    // lea rsi, [rbp - 16]
    asm.emit(&[0x48, 0x8D, 0x75, 0xF0]);
    // mov rax, 1; mov rdi, 1; syscall
    asm.emit(&[0x48, 0xC7, 0xC0, 0x01, 0x00, 0x00, 0x00]);
    asm.emit(&[0x48, 0xC7, 0xC7, 0x01, 0x00, 0x00, 0x00]);
    asm.emit(&[0x0F, 0x05]);

    asm.emit(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]);
}

// ============================================================================
// x86_64 Machine Code Emitter (Full REX / ModRM / SIB support)
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Reg {
    Rax = 0,
    Rcx = 1,
    Rdx = 2,
    Rbx = 3,
    Rsp = 4,
    Rbp = 5,
    Rsi = 6,
    Rdi = 7,
    R8 = 8,
    R9 = 9,
    R10 = 10,
    R11 = 11,
    R12 = 12,
    R13 = 13,
    R14 = 14,
    R15 = 15,
}

impl Reg {
    #[inline]
    fn lo(self) -> u8 {
        (self as u8) & 7
    }
    #[inline]
    fn hi(self) -> u8 {
        ((self as u8) >> 3) & 1
    }
}

#[inline]
fn rex(w: bool, r: u8, x: u8, b: u8) -> u8 {
    0x40 | ((w as u8) << 3) | ((r & 1) << 2) | ((x & 1) << 1) | (b & 1)
}

struct X64Emitter {
    code: Vec<u8>,
}

impl X64Emitter {
    fn new() -> Self {
        Self {
            code: Vec::with_capacity(4096),
        }
    }

    fn pos(&self) -> usize {
        self.code.len()
    }

    fn emit(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }

    fn emit_u32(&mut self, v: u32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_i32(&mut self, v: i32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_u64(&mut self, v: u64) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_push(&mut self, r: Reg) {
        if r.hi() != 0 {
            self.code.push(0x41);
        }
        self.code.push(0x50 + r.lo());
    }

    fn emit_pop(&mut self, r: Reg) {
        if r.hi() != 0 {
            self.code.push(0x41);
        }
        self.code.push(0x58 + r.lo());
    }

    fn emit_mov_rr(&mut self, dst: Reg, src: Reg) {
        if dst == src {
            return;
        }
        self.emit(&[
            rex(true, src.hi(), 0, dst.hi()),
            0x89,
            0xC0 | (src.lo() << 3) | dst.lo(),
        ]);
    }

    fn emit_mov_rr32(&mut self, dst: Reg, src: Reg) {
        if src.hi() != 0 || dst.hi() != 0 {
            self.code.push(rex(false, src.hi(), 0, dst.hi()));
        }
        self.emit(&[0x89, 0xC0 | (src.lo() << 3) | dst.lo()]);
    }

    fn emit_movsxd_rr(&mut self, dst: Reg, src: Reg) {
        self.emit(&[
            rex(true, dst.hi(), 0, src.hi()),
            0x63,
            0xC0 | (dst.lo() << 3) | src.lo(),
        ]);
    }

    fn emit_movzx_r_r8(&mut self, dst: Reg, src: Reg) {
        if dst.hi() != 0 || (src as u8) >= 4 {
            self.code.push(rex(false, dst.hi(), 0, src.hi()));
        }
        self.emit(&[0x0F, 0xB6, 0xC0 | (dst.lo() << 3) | src.lo()]);
    }

    fn emit_xor_r32_r32(&mut self, dst: Reg, src: Reg) {
        if dst.hi() != 0 || src.hi() != 0 {
            self.code.push(rex(false, src.hi(), 0, dst.hi()));
        }
        self.emit(&[0x31, 0xC0 | (src.lo() << 3) | dst.lo()]);
    }

    fn emit_mov_r_imm64(&mut self, dst: Reg, v: u64) {
        if v == 0 {
            self.emit_xor_r32_r32(dst, dst);
        } else if v <= u32::MAX as u64 {
            if dst.hi() != 0 {
                self.code.push(0x41);
            }
            self.code.push(0xB8 + dst.lo());
            self.emit_u32(v as u32);
        } else if (v as i64) >= i32::MIN as i64 && (v as i64) <= i32::MAX as i64 {
            self.emit(&[rex(true, 0, 0, dst.hi()), 0xC7, 0xC0 | dst.lo()]);
            self.emit_i32(v as i32);
        } else {
            self.emit(&[rex(true, 0, 0, dst.hi()), 0xB8 + dst.lo()]);
            self.emit_u64(v);
        }
    }

    fn emit_mov_r_imm64_placeholder(&mut self, dst: Reg) -> usize {
        self.emit(&[rex(true, 0, 0, dst.hi()), 0xB8 + dst.lo()]);
        let pos = self.pos();
        self.emit_u64(0);
        pos
    }

    fn emit_alu_rr(&mut self, opcode: u8, dst: Reg, src: Reg) {
        self.emit(&[
            rex(true, src.hi(), 0, dst.hi()),
            opcode,
            0xC0 | (src.lo() << 3) | dst.lo(),
        ]);
    }

    fn emit_alu_rr32(&mut self, opcode: u8, dst: Reg, src: Reg) {
        if src.hi() != 0 || dst.hi() != 0 {
            self.code.push(rex(false, src.hi(), 0, dst.hi()));
        }
        self.emit(&[opcode, 0xC0 | (src.lo() << 3) | dst.lo()]);
    }

    fn emit_alu_ri(&mut self, ext: u8, dst: Reg, imm: i64) {
        if (-128..=127).contains(&imm) {
            self.emit(&[
                rex(true, 0, 0, dst.hi()),
                0x83,
                0xC0 | (ext << 3) | dst.lo(),
                imm as u8,
            ]);
        } else if imm >= i32::MIN as i64 && imm <= i32::MAX as i64 {
            self.emit(&[
                rex(true, 0, 0, dst.hi()),
                0x81,
                0xC0 | (ext << 3) | dst.lo(),
            ]);
            self.emit_i32(imm as i32);
        } else {
            debug_assert_ne!(dst, Reg::R11);
            self.emit_mov_r_imm64(Reg::R11, imm as u64);
            let rr_op = match ext {
                0 => 0x01,
                1 => 0x09,
                4 => 0x21,
                5 => 0x29,
                6 => 0x31,
                7 => 0x39,
                _ => unreachable!(),
            };
            self.emit_alu_rr(rr_op, dst, Reg::R11);
        }
    }

    fn emit_alu_ri32(&mut self, ext: u8, dst: Reg, imm: i32) {
        if (-128..=127).contains(&imm) {
            if dst.hi() != 0 {
                self.code.push(rex(false, 0, 0, dst.hi()));
            }
            self.emit(&[0x83, 0xC0 | (ext << 3) | dst.lo(), imm as u8]);
        } else {
            if dst.hi() != 0 {
                self.code.push(rex(false, 0, 0, dst.hi()));
            }
            self.emit(&[0x81, 0xC0 | (ext << 3) | dst.lo()]);
            self.emit_i32(imm);
        }
    }

    fn emit_imul_rr(&mut self, dst: Reg, src: Reg) {
        self.emit(&[
            rex(true, dst.hi(), 0, src.hi()),
            0x0F,
            0xAF,
            0xC0 | (dst.lo() << 3) | src.lo(),
        ]);
    }

    fn emit_imul_rr32(&mut self, dst: Reg, src: Reg) {
        if dst.hi() != 0 || src.hi() != 0 {
            self.code.push(rex(false, dst.hi(), 0, src.hi()));
        }
        self.emit(&[0x0F, 0xAF, 0xC0 | (dst.lo() << 3) | src.lo()]);
    }

    fn emit_imul_rri(&mut self, dst: Reg, src: Reg, imm: i64) {
        if (-128..=127).contains(&imm) {
            self.emit(&[
                rex(true, dst.hi(), 0, src.hi()),
                0x6B,
                0xC0 | (dst.lo() << 3) | src.lo(),
                imm as u8,
            ]);
        } else {
            self.emit(&[
                rex(true, dst.hi(), 0, src.hi()),
                0x69,
                0xC0 | (dst.lo() << 3) | src.lo(),
            ]);
            self.emit_i32(imm as i32);
        }
    }

    fn emit_imul_rri32(&mut self, dst: Reg, src: Reg, imm: i32) {
        if (-128..=127).contains(&imm) {
            if dst.hi() != 0 || src.hi() != 0 {
                self.code.push(rex(false, dst.hi(), 0, src.hi()));
            }
            self.emit(&[0x6B, 0xC0 | (dst.lo() << 3) | src.lo(), imm as u8]);
        } else {
            if dst.hi() != 0 || src.hi() != 0 {
                self.code.push(rex(false, dst.hi(), 0, src.hi()));
            }
            self.emit(&[0x69, 0xC0 | (dst.lo() << 3) | src.lo()]);
            self.emit_i32(imm);
        }
    }

    fn emit_shift_ri(&mut self, ext: u8, dst: Reg, imm8: u8) {
        let sh = imm8 & 63;
        if sh == 0 {
            return;
        }
        self.emit(&[
            rex(true, 0, 0, dst.hi()),
            0xC1,
            0xC0 | (ext << 3) | dst.lo(),
            sh,
        ]);
    }

    fn emit_shift_ri32(&mut self, ext: u8, dst: Reg, imm8: u8) {
        let sh = imm8 & 31;
        if sh == 0 {
            return;
        }
        if dst.hi() != 0 {
            self.code.push(rex(false, 0, 0, dst.hi()));
        }
        self.emit(&[0xC1, 0xC0 | (ext << 3) | dst.lo(), sh]);
    }

    fn emit_shift_rcl(&mut self, ext: u8, dst: Reg) {
        self.emit(&[
            rex(true, 0, 0, dst.hi()),
            0xD3,
            0xC0 | (ext << 3) | dst.lo(),
        ]);
    }

    fn emit_shift_rcl32(&mut self, ext: u8, dst: Reg) {
        if dst.hi() != 0 {
            self.code.push(rex(false, 0, 0, dst.hi()));
        }
        self.emit(&[0xD3, 0xC0 | (ext << 3) | dst.lo()]);
    }
    fn emit_neg_r(&mut self, dst: Reg) {
        self.emit(&[rex(true, 0, 0, dst.hi()), 0xF7, 0xD8 | dst.lo()]);
    }

    fn emit_neg_r32(&mut self, dst: Reg) {
        if dst.hi() != 0 {
            self.code.push(rex(false, 0, 0, dst.hi()));
        }
        self.emit(&[0xF7, 0xD8 | dst.lo()]);
    }

    fn emit_cdq(&mut self) {
        self.emit(&[0x99]);
    }

    fn emit_idiv_r(&mut self, divisor: Reg) {
        self.emit(&[rex(true, 0, 0, divisor.hi()), 0xF7, 0xF8 | divisor.lo()]);
    }

    fn emit_idiv_r32(&mut self, divisor: Reg) {
        if divisor.hi() != 0 {
            self.code.push(rex(false, 0, 0, divisor.hi()));
        }
        self.emit(&[0xF7, 0xF8 | divisor.lo()]);
    }

    fn emit_div_r(&mut self, divisor: Reg) {
        self.emit(&[rex(true, 0, 0, divisor.hi()), 0xF7, 0xF0 | divisor.lo()]);
    }

    fn emit_div_r32(&mut self, divisor: Reg) {
        if divisor.hi() != 0 {
            self.code.push(rex(false, 0, 0, divisor.hi()));
        }
        self.emit(&[0xF7, 0xF0 | divisor.lo()]);
    }

    fn emit_mul_r(&mut self, factor: Reg) {
        self.emit(&[rex(true, 0, 0, factor.hi()), 0xF7, 0xE0 | factor.lo()]);
    }

    fn emit_mul_r32(&mut self, factor: Reg) {
        if factor.hi() != 0 {
            self.code.push(rex(false, 0, 0, factor.hi()));
        }
        self.emit(&[0xF7, 0xE0 | factor.lo()]);
    }

    fn emit_ud2(&mut self) {
        self.emit(&[0x0F, 0x0B]);
    }

    fn emit_test_rr(&mut self, a: Reg, b: Reg) {
        self.emit(&[
            rex(true, b.hi(), 0, a.hi()),
            0x85,
            0xC0 | (b.lo() << 3) | a.lo(),
        ]);
    }

    fn emit_test_rr32(&mut self, a: Reg, b: Reg) {
        if b.hi() != 0 || a.hi() != 0 {
            self.code.push(rex(false, b.hi(), 0, a.hi()));
        }
        self.emit(&[0x85, 0xC0 | (b.lo() << 3) | a.lo()]);
    }

    fn emit_setcc_movzx(&mut self, setcc_op: u8, dst: Reg) {
        // Always include REX prefix so sil/dil/spl/bpl/r8b..r15b encode properly
        self.emit(&[0x40 | dst.hi(), 0x0F, setcc_op, 0xC0 | dst.lo()]);
        self.emit(&[
            rex(true, dst.hi(), 0, dst.hi()),
            0x0F,
            0xB6,
            0xC0 | (dst.lo() << 3) | dst.lo(),
        ]);
    }

    fn emit_modrm_disp(&mut self, reg_lo: u8, base: Reg, disp: i32) {
        let b_lo = base.lo();
        let needs_sib = b_lo == 4; // rsp or r12
        if disp == 0 && b_lo != 5 {
            self.code.push((reg_lo << 3) | b_lo);
            if needs_sib {
                self.code.push(0x24);
            }
        } else if (-128..=127).contains(&disp) {
            self.code.push(0x40 | (reg_lo << 3) | b_lo);
            if needs_sib {
                self.code.push(0x24);
            }
            self.code.push(disp as u8);
        } else {
            self.code.push(0x80 | (reg_lo << 3) | b_lo);
            if needs_sib {
                self.code.push(0x24);
            }
            self.emit_i32(disp);
        }
    }

    fn emit_modrm_sib(&mut self, reg_lo: u8, base: Reg, idx: Reg, scale_shift: u8, disp: i32) {
        debug_assert_ne!(idx, Reg::Rsp);
        let b_lo = base.lo();
        let sib = ((scale_shift & 3) << 6) | (idx.lo() << 3) | b_lo;
        if disp == 0 && b_lo != 5 {
            self.emit(&[(reg_lo << 3) | 4, sib]);
        } else if (-128..=127).contains(&disp) {
            self.emit(&[0x40 | (reg_lo << 3) | 4, sib, disp as u8]);
        } else {
            self.emit(&[0x80 | (reg_lo << 3) | 4, sib]);
            self.emit_i32(disp);
        }
    }

    fn emit_mov_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.emit(&[rex(true, dst.hi(), 0, base.hi()), 0x8B]);
        self.emit_modrm_disp(dst.lo(), base, disp);
    }

    fn emit_mov_r_mem_w(&mut self, w: MemWidth, dst: Reg, base: Reg, disp: i32) {
        match w {
            MemWidth::B8 => self.emit_mov_r_mem(dst, base, disp),
            MemWidth::B4 => {
                if dst.hi() != 0 || base.hi() != 0 {
                    self.code.push(rex(false, dst.hi(), 0, base.hi()));
                }
                self.code.push(0x8B);
                self.emit_modrm_disp(dst.lo(), base, disp);
            }
            MemWidth::B1 => {
                if dst.hi() != 0 || base.hi() != 0 {
                    self.code.push(rex(false, dst.hi(), 0, base.hi()));
                }
                self.emit(&[0x0F, 0xB6]);
                self.emit_modrm_disp(dst.lo(), base, disp);
            }
        }
    }

    fn emit_mov_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.emit(&[rex(true, src.hi(), 0, base.hi()), 0x89]);
        self.emit_modrm_disp(src.lo(), base, disp);
    }

    fn emit_mov_mem_r_w(&mut self, w: MemWidth, base: Reg, disp: i32, src: Reg) {
        match w {
            MemWidth::B8 => self.emit_mov_mem_r(base, disp, src),
            MemWidth::B4 => {
                if src.hi() != 0 || base.hi() != 0 {
                    self.code.push(rex(false, src.hi(), 0, base.hi()));
                }
                self.code.push(0x89);
                self.emit_modrm_disp(src.lo(), base, disp);
            }
            MemWidth::B1 => {
                if (src as u8) >= 4 || base.hi() != 0 {
                    self.code.push(rex(false, src.hi(), 0, base.hi()));
                }
                self.code.push(0x88);
                self.emit_modrm_disp(src.lo(), base, disp);
            }
        }
    }

    fn emit_mov_mem_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        self.emit(&[rex(true, 0, 0, base.hi()), 0xC7]);
        self.emit_modrm_disp(0, base, disp);
        self.emit_i32(imm);
    }

    fn emit_mov_mem_imm_w(&mut self, w: MemWidth, base: Reg, disp: i32, imm: i32) {
        match w {
            MemWidth::B8 => self.emit_mov_mem_imm32(base, disp, imm),
            MemWidth::B4 => {
                if base.hi() != 0 {
                    self.code.push(rex(false, 0, 0, base.hi()));
                }
                self.code.push(0xC7);
                self.emit_modrm_disp(0, base, disp);
                self.emit_i32(imm);
            }
            MemWidth::B1 => {
                if base.hi() != 0 {
                    self.code.push(rex(false, 0, 0, base.hi()));
                }
                self.code.push(0xC6);
                self.emit_modrm_disp(0, base, disp);
                self.code.push(imm as u8);
            }
        }
    }

    fn emit_cmp_r_mem(&mut self, reg: Reg, base: Reg, disp: i32) {
        self.emit(&[rex(true, reg.hi(), 0, base.hi()), 0x3B]);
        self.emit_modrm_disp(reg.lo(), base, disp);
    }

    fn emit_lea_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.emit(&[rex(true, dst.hi(), 0, base.hi()), 0x8D]);
        self.emit_modrm_disp(dst.lo(), base, disp);
    }

    fn emit_mov_r_sib_w(
        &mut self,
        w: MemWidth,
        dst: Reg,
        base: Reg,
        idx: Reg,
        scale_shift: u8,
        disp: i32,
    ) {
        match w {
            MemWidth::B8 => {
                self.emit(&[rex(true, dst.hi(), idx.hi(), base.hi()), 0x8B]);
                self.emit_modrm_sib(dst.lo(), base, idx, scale_shift, disp);
            }
            MemWidth::B4 => {
                if dst.hi() != 0 || idx.hi() != 0 || base.hi() != 0 {
                    self.code.push(rex(false, dst.hi(), idx.hi(), base.hi()));
                }
                self.code.push(0x8B);
                self.emit_modrm_sib(dst.lo(), base, idx, scale_shift, disp);
            }
            MemWidth::B1 => {
                if dst.hi() != 0 || idx.hi() != 0 || base.hi() != 0 {
                    self.code.push(rex(false, dst.hi(), idx.hi(), base.hi()));
                }
                self.emit(&[0x0F, 0xB6]);
                self.emit_modrm_sib(dst.lo(), base, idx, scale_shift, disp);
            }
        }
    }

    fn emit_mov_sib_r_w(
        &mut self,
        w: MemWidth,
        base: Reg,
        idx: Reg,
        scale_shift: u8,
        disp: i32,
        src: Reg,
    ) {
        match w {
            MemWidth::B8 => {
                self.emit(&[rex(true, src.hi(), idx.hi(), base.hi()), 0x89]);
                self.emit_modrm_sib(src.lo(), base, idx, scale_shift, disp);
            }
            MemWidth::B4 => {
                if src.hi() != 0 || idx.hi() != 0 || base.hi() != 0 {
                    self.code.push(rex(false, src.hi(), idx.hi(), base.hi()));
                }
                self.code.push(0x89);
                self.emit_modrm_sib(src.lo(), base, idx, scale_shift, disp);
            }
            MemWidth::B1 => {
                if (src as u8) >= 4 || idx.hi() != 0 || base.hi() != 0 {
                    self.code.push(rex(false, src.hi(), idx.hi(), base.hi()));
                }
                self.code.push(0x88);
                self.emit_modrm_sib(src.lo(), base, idx, scale_shift, disp);
            }
        }
    }

    fn emit_mov_sib_imm_w(
        &mut self,
        w: MemWidth,
        base: Reg,
        idx: Reg,
        scale_shift: u8,
        disp: i32,
        imm: i32,
    ) {
        match w {
            MemWidth::B8 => {
                self.emit(&[rex(true, 0, idx.hi(), base.hi()), 0xC7]);
                self.emit_modrm_sib(0, base, idx, scale_shift, disp);
                self.emit_i32(imm);
            }
            MemWidth::B4 => {
                if idx.hi() != 0 || base.hi() != 0 {
                    self.code.push(rex(false, 0, idx.hi(), base.hi()));
                }
                self.code.push(0xC7);
                self.emit_modrm_sib(0, base, idx, scale_shift, disp);
                self.emit_i32(imm);
            }
            MemWidth::B1 => {
                if idx.hi() != 0 || base.hi() != 0 {
                    self.code.push(rex(false, 0, idx.hi(), base.hi()));
                }
                self.code.push(0xC6);
                self.emit_modrm_sib(0, base, idx, scale_shift, disp);
                self.code.push(imm as u8);
            }
        }
    }

    fn emit_lea_r_sib(&mut self, dst: Reg, base: Reg, idx: Reg, scale_shift: u8, disp: i32) {
        self.emit(&[rex(true, dst.hi(), idx.hi(), base.hi()), 0x8D]);
        self.emit_modrm_sib(dst.lo(), base, idx, scale_shift, disp);
    }

    fn emit_mov_r_sib8(&mut self, dst: Reg, base: Reg, idx: Reg, disp: i32) {
        self.emit_mov_r_sib_w(MemWidth::B8, dst, base, idx, 3, disp);
    }

    fn emit_mov_sib8_r(&mut self, base: Reg, idx: Reg, disp: i32, src: Reg) {
        self.emit_mov_sib_r_w(MemWidth::B8, base, idx, 3, disp, src);
    }

    fn emit_call_placeholder(&mut self) -> usize {
        self.emit(&[0xE8]);
        let fp = self.pos();
        self.emit_i32(0);
        fp
    }

    fn emit_jmp_placeholder(&mut self) -> usize {
        self.emit(&[0xE9]);
        let fp = self.pos();
        self.emit_i32(0);
        fp
    }

    fn emit_jcc_placeholder(&mut self, opcode: u8) -> usize {
        self.emit(&[0x0F, opcode]);
        let fp = self.pos();
        self.emit_i32(0);
        fp
    }

    fn patch_rel32(&mut self, fixup_pos: usize, target_pos: usize) {
        let next_ip = (fixup_pos + 4) as i64;
        let rel = (target_pos as i64 - next_ip) as i32;
        self.code[fixup_pos..fixup_pos + 4].copy_from_slice(&rel.to_le_bytes());
    }

    fn patch_u64(&mut self, pos: usize, val: u64) {
        self.code[pos..pos + 8].copy_from_slice(&val.to_le_bytes());
    }
}

fn build_elf64(code: &[u8], bss_size: usize) -> Vec<u8> {
    let file_size = (CODE_OFFSET + code.len()) as u64;
    let mem_size = file_size + bss_size as u64;
    let entry_vaddr = ELF_BASE_VADDR + CODE_OFFSET as u64;
    let mut buf = Vec::with_capacity(file_size as usize);

    // ELF64 Header (64 bytes)
    buf.extend_from_slice(&[
        0x7F, b'E', b'L', b'F', // Magic
        2,                      // 64-bit
        1,                      // Little endian
        1,                      // ELF version
        0,                      // System V ABI
        0, 0, 0, 0, 0, 0, 0, 0, // Padding
    ]);
    buf.extend_from_slice(&2u16.to_le_bytes()); // e_type: ET_EXEC
    buf.extend_from_slice(&62u16.to_le_bytes()); // e_machine: EM_X86_64
    buf.extend_from_slice(&1u32.to_le_bytes()); // e_version
    buf.extend_from_slice(&entry_vaddr.to_le_bytes()); // e_entry
    buf.extend_from_slice(&(ELF_HEADER_SIZE as u64).to_le_bytes()); // e_phoff
    buf.extend_from_slice(&0u64.to_le_bytes()); // e_shoff
    buf.extend_from_slice(&0u32.to_le_bytes()); // e_flags
    buf.extend_from_slice(&(ELF_HEADER_SIZE as u16).to_le_bytes()); // e_ehsize
    buf.extend_from_slice(&(PHDR_SIZE as u16).to_le_bytes()); // e_phentsize
    buf.extend_from_slice(&1u16.to_le_bytes()); // e_phnum
    buf.extend_from_slice(&0u16.to_le_bytes()); // e_shentsize
    buf.extend_from_slice(&0u16.to_le_bytes()); // e_shnum
    buf.extend_from_slice(&0u16.to_le_bytes()); // e_shstrndx

    // Program Header (56 bytes): PT_LOAD
    buf.extend_from_slice(&1u32.to_le_bytes()); // p_type: PT_LOAD
    buf.extend_from_slice(&7u32.to_le_bytes()); // p_flags: PF_R | PF_W | PF_X
    buf.extend_from_slice(&0u64.to_le_bytes()); // p_offset
    buf.extend_from_slice(&ELF_BASE_VADDR.to_le_bytes()); // p_vaddr
    buf.extend_from_slice(&ELF_BASE_VADDR.to_le_bytes()); // p_paddr
    buf.extend_from_slice(&file_size.to_le_bytes()); // p_filesz
    buf.extend_from_slice(&mem_size.to_le_bytes()); // p_memsz
    buf.extend_from_slice(&0x1000u64.to_le_bytes()); // p_align

    debug_assert_eq!(buf.len(), CODE_OFFSET);
    buf.extend_from_slice(code);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_module_artifact_roundtrip_and_corruption_detection() {
        let art = NativeModuleArtifact {
            code: vec![0x55, 0x48, 0x89, 0xE5, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x5D, 0xC3],
            exports: vec![("helper".into(), 0)],
            call_fixups: vec![(5, "println_i64".into())],
            uses_heap: true,
            main_returns_unit: Some(true),
        };

        let bytes = art.to_bytes();
        let decoded = NativeModuleArtifact::from_bytes(&bytes).expect("valid artifact must decode");
        assert_eq!(decoded, art);

        // Truncation
        assert!(NativeModuleArtifact::from_bytes(&bytes[..bytes.len() / 2]).is_err());
        assert!(NativeModuleArtifact::from_bytes(&bytes[..10]).is_err());

        // Single-byte bit flip -> checksum mismatch
        let mut flipped = bytes.clone();
        flipped[15] ^= 0xFF;
        assert!(NativeModuleArtifact::from_bytes(&flipped).is_err());

        // Invalid magic with recomputed checksum
        let mut bad_magic = bytes.clone();
        bad_magic[0] = b'X';
        let payload_len = bad_magic.len() - 8;
        let csum = native_fnv1a_64(&bad_magic[..payload_len]);
        bad_magic[payload_len..].copy_from_slice(&csum.to_le_bytes());
        assert!(NativeModuleArtifact::from_bytes(&bad_magic).is_err());

        // Invalid version with recomputed checksum
        let mut bad_ver = bytes.clone();
        bad_ver[8..12].copy_from_slice(&999u32.to_le_bytes());
        let csum = native_fnv1a_64(&bad_ver[..payload_len]);
        bad_ver[payload_len..].copy_from_slice(&csum.to_le_bytes());
        assert!(NativeModuleArtifact::from_bytes(&bad_ver).is_err());
    }

    #[test]
    fn write_elf64_atomic_sets_mode_and_cleans_up_temp_on_error() {
        let dir = std::env::temp_dir().join(format!(
            "ichor_atomic_elf_test_{}_{}",
            std::process::id(),
            ELF_TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let out_bin = dir.join("prog");
        write_elf64_atomic(&out_bin, b"\x7fELFtest").expect("atomic write should succeed");

        let data = std::fs::read(&out_bin).expect("read output");
        assert_eq!(data, b"\x7fELFtest");
        let mode = std::fs::metadata(&out_bin)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755, "output binary must have mode 0o755");

        // Ensure no leftover .tmp files exist in parent directory.
        let leftover: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover.is_empty(), "unexpected temp files: {:?}", leftover);

        // Renaming onto an existing directory must fail and clean up the sibling temp file.
        let target_dir = dir.join("existing_dir");
        std::fs::create_dir_all(&target_dir).expect("create target dir");
        let err = write_elf64_atomic(&target_dir, b"\x7fELFfail")
            .expect_err("renaming onto directory must fail");
        assert_eq!(err.code, "E0413");

        let leftover_after_err: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftover_after_err.is_empty(),
            "temp file was not cleaned up on rename error: {:?}",
            leftover_after_err
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_local(id: LocalId, name: &str, ty: Type) -> LocalDecl {
        LocalDecl {
            id,
            name: name.to_string(),
            ty,
            alias: AliasMeta::default(),
        }
    }

    fn make_program(structs: Vec<StructInfo>, functions: Vec<MirFunction>) -> MirProgram {
        let layouts = compute_struct_layouts(&structs);
        MirProgram {
            structs,
            layouts,
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions,
        }
    }

    fn make_main(return_type: Type, locals: Vec<LocalDecl>, blocks: Vec<BasicBlock>) -> MirFunction {
        MirFunction {
            name: "main".into(),
            params: Vec::new(),
            return_type,
            multiversion: None,
            fast_math: false,
            locals,
            blocks,
        }
    }

    fn make_bb(id: BlockId, stmts: Vec<MirStmt>, terminator: Terminator) -> BasicBlock {
        BasicBlock {
            id,
            stmts,
            terminator,
            is_loop_header: false,
            loop_latch_target: None,
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    fn compile_and_run(mir: &MirProgram, overflow_checks: bool) -> std::process::Output {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ichor_x86_64_test_{}_{}",
            std::process::id(),
            id
        ));
        compile_elf64_with_options(mir, &path, overflow_checks)
            .expect("x86_64_backend compile_elf64_with_options should succeed");
        use crate::exec::ExecCommandExt;
        let output = std::process::Command::new(&path)
            .output_retry()
            .expect("failed to execute native ELF64 binary");
        let _ = std::fs::remove_file(&path);
        output
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn cast_i64_to_i32_truncates_and_i32_to_i64_sign_extends() {
        // let a: i64 = 4294967297; // 0x1_0000_0001
        // let b: i32 = a as i32;   // 1
        // println_i64(b as i64);   // prints 1
        // let c: i64 = 4294967295; // 0x0_FFFF_FFFF
        // let d: i32 = c as i32;   // -1
        // println_i64(d as i64);   // prints -1
        // let e: bool = (4294967296i64) as bool; // true (non-zero high 32 bits)
        // println_bool(e);         // prints true
        // let f: i32 = e as i32;   // 1
        // println_i64(f as i64);   // prints 1
        let mir = make_program(
            vec![],
            vec![make_main(
                Type::Unit,
                vec![
                    make_local(0, "a", Type::I64),
                    make_local(1, "b", Type::I32),
                    make_local(2, "b64", Type::I64),
                    make_local(3, "c", Type::I64),
                    make_local(4, "d", Type::I32),
                    make_local(5, "d64", Type::I64),
                    make_local(6, "hi", Type::I64),
                    make_local(7, "e", Type::Bool),
                    make_local(8, "f", Type::I32),
                    make_local(9, "f64", Type::I64),
                ],
                vec![make_bb(
                    0,
                    vec![
                        MirStmt::Assign(
                            Place::Local(0),
                            Rvalue::Use(Operand::ConstInt(4_294_967_297, Type::I64)),
                        ),
                        MirStmt::Assign(
                            Place::Local(1),
                            Rvalue::Cast(Operand::Copy(Place::Local(0)), Type::I32),
                        ),
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Cast(Operand::Copy(Place::Local(1)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(2))],
                        },
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::Use(Operand::ConstInt(4_294_967_295, Type::I64)),
                        ),
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Cast(Operand::Copy(Place::Local(3)), Type::I32),
                        ),
                        MirStmt::Assign(
                            Place::Local(5),
                            Rvalue::Cast(Operand::Copy(Place::Local(4)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(5))],
                        },
                        MirStmt::Assign(
                            Place::Local(6),
                            Rvalue::Use(Operand::ConstInt(4_294_967_296, Type::I64)),
                        ),
                        MirStmt::Assign(
                            Place::Local(7),
                            Rvalue::Cast(Operand::Copy(Place::Local(6)), Type::Bool),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_bool".into(),
                            args: vec![Operand::Copy(Place::Local(7))],
                        },
                        MirStmt::Assign(
                            Place::Local(8),
                            Rvalue::Cast(Operand::Copy(Place::Local(7)), Type::I32),
                        ),
                        MirStmt::Assign(
                            Place::Local(9),
                            Rvalue::Cast(Operand::Copy(Place::Local(8)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(9))],
                        },
                    ],
                    Terminator::Return(None),
                )],
            )],
        );

        let out = compile_and_run(&mir, false);
        assert!(out.status.success(), "status={:?}", out.status);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "1\n-1\ntrue\n1\n");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn i32_overflow_checks_trap_on_add_sub_mul_neg() {
        // Helper to test an i32 binary op traps with overflow_checks=true and wraps with false
        let build_bin = |op: BinaryOp, a: i32, b: i32| {
            make_program(
                vec![],
                vec![make_main(
                    Type::Unit,
                    vec![
                        make_local(0, "a", Type::I32),
                        make_local(1, "b", Type::I32),
                        make_local(2, "r", Type::I32),
                        make_local(3, "r64", Type::I64),
                    ],
                    vec![make_bb(
                        0,
                        vec![
                            MirStmt::Assign(
                                Place::Local(0),
                                Rvalue::Use(Operand::ConstInt(a as i64, Type::I32)),
                            ),
                            MirStmt::Assign(
                                Place::Local(1),
                                Rvalue::Use(Operand::ConstInt(b as i64, Type::I32)),
                            ),
                            MirStmt::Assign(
                                Place::Local(2),
                                Rvalue::Binary(
                                    op,
                                    Operand::Copy(Place::Local(0)),
                                    Operand::Copy(Place::Local(1)),
                                ),
                            ),
                            MirStmt::Assign(
                                Place::Local(3),
                                Rvalue::Cast(Operand::Copy(Place::Local(2)), Type::I64),
                            ),
                            MirStmt::Call {
                                dest: None,
                                callee: "println_i64".into(),
                                args: vec![Operand::Copy(Place::Local(3))],
                            },
                        ],
                        Terminator::Return(None),
                    )],
                )],
            )
        };

        // i32::MAX + 1
        let add_mir = build_bin(BinaryOp::Add, i32::MAX, 1);
        let trap_out = compile_and_run(&add_mir, true);
        assert!(!trap_out.status.success(), "i32::MAX + 1 must trap");
        let wrap_out = compile_and_run(&add_mir, false);
        assert!(wrap_out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&wrap_out.stdout),
            format!("{}\n", i32::MIN)
        );

        // i32::MIN - 1
        let sub_mir = build_bin(BinaryOp::Sub, i32::MIN, 1);
        assert!(!compile_and_run(&sub_mir, true).status.success());

        // 100_000 * 100_000 overflows i32
        let mul_mir = build_bin(BinaryOp::Mul, 100_000, 100_000);
        assert!(!compile_and_run(&mul_mir, true).status.success());

        // -i32::MIN overflows i32
        let neg_mir = make_program(
            vec![],
            vec![make_main(
                Type::Unit,
                vec![
                    make_local(0, "a", Type::I32),
                    make_local(1, "r", Type::I32),
                ],
                vec![make_bb(
                    0,
                    vec![
                        MirStmt::Assign(
                            Place::Local(0),
                            Rvalue::Use(Operand::ConstInt(i32::MIN as i64, Type::I32)),
                        ),
                        MirStmt::Assign(
                            Place::Local(1),
                            Rvalue::Unary(UnaryOp::Neg, Operand::Copy(Place::Local(0))),
                        ),
                    ],
                    Terminator::Return(None),
                )],
            )],
        );
        assert!(!compile_and_run(&neg_mir, true).status.success());
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn i32_shifts_div_and_comparisons_use_32bit_width() {
        // Test:
        // 1 << 32 (masked to 0) == 1
        // 1 << sh (sh=33, masked to 1) == 2
        // (-8i32) >> 1 == -4
        // (-7i32) / 2 == -3, (-7i32) % 2 == -1
        // (-1i32) < 0i32 == true
        let mir = make_program(
            vec![],
            vec![make_main(
                Type::Unit,
                vec![
                    make_local(0, "one", Type::I32),
                    make_local(1, "sh32", Type::I32),
                    make_local(2, "sh33_amt", Type::I32),
                    make_local(3, "sh33", Type::I32),
                    make_local(4, "neg8", Type::I32),
                    make_local(5, "sar_res", Type::I32),
                    make_local(6, "neg7", Type::I32),
                    make_local(7, "div_res", Type::I32),
                    make_local(8, "rem_res", Type::I32),
                    make_local(9, "neg1", Type::I32),
                    make_local(10, "cmp_res", Type::Bool),
                    make_local(11, "tmp64", Type::I64),
                ],
                vec![make_bb(
                    0,
                    vec![
                        MirStmt::Assign(
                            Place::Local(0),
                            Rvalue::Use(Operand::ConstInt(1, Type::I32)),
                        ),
                        MirStmt::Assign(
                            Place::Local(1),
                            Rvalue::Binary(
                                BinaryOp::Shl,
                                Operand::Copy(Place::Local(0)),
                                Operand::ConstInt(32, Type::I32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(1)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Use(Operand::ConstInt(33, Type::I32)),
                        ),
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::Binary(
                                BinaryOp::Shl,
                                Operand::Copy(Place::Local(0)),
                                Operand::Copy(Place::Local(2)),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(3)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Use(Operand::ConstInt(-8, Type::I32)),
                        ),
                        MirStmt::Assign(
                            Place::Local(5),
                            Rvalue::Binary(
                                BinaryOp::Shr,
                                Operand::Copy(Place::Local(4)),
                                Operand::ConstInt(1, Type::I32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(5)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        MirStmt::Assign(
                            Place::Local(6),
                            Rvalue::Use(Operand::ConstInt(-7, Type::I32)),
                        ),
                        MirStmt::Assign(
                            Place::Local(7),
                            Rvalue::Binary(
                                BinaryOp::Div,
                                Operand::Copy(Place::Local(6)),
                                Operand::ConstInt(2, Type::I32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(7)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        MirStmt::Assign(
                            Place::Local(8),
                            Rvalue::Binary(
                                BinaryOp::Rem,
                                Operand::Copy(Place::Local(6)),
                                Operand::ConstInt(2, Type::I32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(8)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        MirStmt::Assign(
                            Place::Local(9),
                            Rvalue::Use(Operand::ConstInt(-1, Type::I32)),
                        ),
                        MirStmt::Assign(
                            Place::Local(10),
                            Rvalue::Binary(
                                BinaryOp::Lt,
                                Operand::Copy(Place::Local(9)),
                                Operand::ConstInt(0, Type::I32),
                            ),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_bool".into(),
                            args: vec![Operand::Copy(Place::Local(10))],
                        },
                    ],
                    Terminator::Return(None),
                )],
            )],
        );

        let out = compile_and_run(&mir, false);
        assert!(out.status.success(), "status={:?}", out.status);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "1\n2\n-4\n-3\n-1\ntrue\n"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn repr_c_and_repr_packed_struct_layouts_and_box_copy() {
        let packed_struct = StructInfo {
            name: "Packed".into(),
            fields: vec![
                ("a".into(), Type::Bool),
                ("b".into(), Type::I32),
                ("c".into(), Type::Bool),
            ],
            field_spans: HashMap::new(),
            span: Span::dummy(),
            attrs: ichor_ir_types::StructAttrs {
                repr: ichor_ir_types::ReprKind::Packed,
                align: None,
                layout_soa: false,
                derives: Vec::new(),
            },
        };
        let c_struct = StructInfo {
            name: "CStruct".into(),
            fields: vec![
                ("flag".into(), Type::Bool),
                ("num".into(), Type::I32),
                ("wide".into(), Type::I64),
            ],
            field_spans: HashMap::new(),
            span: Span::dummy(),
            attrs: ichor_ir_types::StructAttrs {
                repr: ichor_ir_types::ReprKind::C,
                align: None,
                layout_soa: false,
                derives: Vec::new(),
            },
        };

        let mir = make_program(
            vec![packed_struct, c_struct],
            vec![make_main(
                Type::Unit,
                vec![
                    make_local(0, "p", Type::Struct("Packed".into())),
                    make_local(1, "p2", Type::Struct("Packed".into())),
                    make_local(2, "pb", Type::Box(Box::new(Type::Struct("Packed".into())))),
                    make_local(3, "cs", Type::Struct("CStruct".into())),
                    make_local(4, "tmp_b", Type::Bool),
                    make_local(5, "tmp_i", Type::I32),
                    make_local(6, "tmp_64", Type::I64),
                ],
                vec![make_bb(
                    0,
                    vec![
                        // Initialize Packed { a: true, b: 0x12345678, c: true }
                        MirStmt::Assign(
                            Place::Local(0),
                            Rvalue::StructInit {
                                name: "Packed".into(),
                                fields: vec![
                                    ("a".into(), Operand::ConstBool(true)),
                                    ("b".into(), Operand::ConstInt(0x1234_5678, Type::I32)),
                                    ("c".into(), Operand::ConstBool(true)),
                                ],
                            },
                        ),
                        // Overwrite field `a` with false and `b` with -42; `c` MUST remain true!
                        MirStmt::Assign(
                            Place::Field {
                                base: Box::new(Place::Local(0)),
                                struct_name: "Packed".into(),
                                field: "a".into(),
                                through_ptr: false,
                            },
                            Rvalue::Use(Operand::ConstBool(false)),
                        ),
                        MirStmt::Assign(
                            Place::Field {
                                base: Box::new(Place::Local(0)),
                                struct_name: "Packed".into(),
                                field: "b".into(),
                                through_ptr: false,
                            },
                            Rvalue::Use(Operand::ConstInt(-42, Type::I32)),
                        ),
                        // Stack-to-stack copy of 6-byte packed struct (non-8B multiple!)
                        MirStmt::Assign(
                            Place::Local(1),
                            Rvalue::Use(Operand::Copy(Place::Local(0))),
                        ),
                        // Box::new of 6-byte packed struct
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::BoxNew {
                                value: Operand::Copy(Place::Local(1)),
                                inner_ty: Type::Struct("Packed".into()),
                            },
                        ),
                        // Read pb.a, pb.b, pb.c
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Use(Operand::Copy(Place::Field {
                                base: Box::new(Place::Local(2)),
                                struct_name: "Packed".into(),
                                field: "a".into(),
                                through_ptr: true,
                            })),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_bool".into(),
                            args: vec![Operand::Copy(Place::Local(4))],
                        },
                        MirStmt::Assign(
                            Place::Local(5),
                            Rvalue::Use(Operand::Copy(Place::Field {
                                base: Box::new(Place::Local(2)),
                                struct_name: "Packed".into(),
                                field: "b".into(),
                                through_ptr: true,
                            })),
                        ),
                        MirStmt::Assign(
                            Place::Local(6),
                            Rvalue::Cast(Operand::Copy(Place::Local(5)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(6))],
                        },
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Use(Operand::Copy(Place::Field {
                                base: Box::new(Place::Local(2)),
                                struct_name: "Packed".into(),
                                field: "c".into(),
                                through_ptr: true,
                            })),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_bool".into(),
                            args: vec![Operand::Copy(Place::Local(4))],
                        },
                        // Initialize CStruct { flag: true, num: 77, wide: 999999999999 }
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::StructInit {
                                name: "CStruct".into(),
                                fields: vec![
                                    ("flag".into(), Operand::ConstBool(true)),
                                    ("num".into(), Operand::ConstInt(77, Type::I32)),
                                    ("wide".into(), Operand::ConstInt(999_999_999_999, Type::I64)),
                                ],
                            },
                        ),
                        MirStmt::Assign(
                            Place::Local(5),
                            Rvalue::Use(Operand::Copy(Place::Field {
                                base: Box::new(Place::Local(3)),
                                struct_name: "CStruct".into(),
                                field: "num".into(),
                                through_ptr: false,
                            })),
                        ),
                        MirStmt::Assign(
                            Place::Local(6),
                            Rvalue::Cast(Operand::Copy(Place::Local(5)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(6))],
                        },
                        MirStmt::Assign(
                            Place::Local(6),
                            Rvalue::Use(Operand::Copy(Place::Field {
                                base: Box::new(Place::Local(3)),
                                struct_name: "CStruct".into(),
                                field: "wide".into(),
                                through_ptr: false,
                            })),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(6))],
                        },
                        MirStmt::Drop {
                            place: Place::Local(2),
                            ty: Type::Box(Box::new(Type::Struct("Packed".into()))),
                            shallow: false,
                        },
                    ],
                    Terminator::Return(None),
                )],
            )],
        );

        assert_eq!(mir.layouts["Packed"].size, 6);
        assert_eq!(mir.layouts["Packed"].fields[1].offset, 1);
        assert_eq!(mir.layouts["Packed"].fields[2].offset, 5);
        assert_eq!(mir.layouts["CStruct"].size, 16);
        assert_eq!(mir.layouts["CStruct"].fields[1].offset, 4);
        assert_eq!(mir.layouts["CStruct"].fields[2].offset, 8);

        let out = compile_and_run(&mir, false);
        assert!(out.status.success(), "status={:?}", out.status);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "false\n-42\ntrue\n77\n999999999999\n"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn i32_and_bool_arrays_init_repeat_and_indexing() {
        let mir = make_program(
            vec![],
            vec![make_main(
                Type::Unit,
                vec![
                    make_local(
                        0,
                        "arr_i32",
                        Type::Array {
                            elem: Box::new(Type::I32),
                            len: 4,
                        },
                    ),
                    make_local(
                        1,
                        "arr_bool",
                        Type::Array {
                            elem: Box::new(Type::Bool),
                            len: 4,
                        },
                    ),
                    make_local(2, "idx", Type::I64),
                    make_local(3, "v32", Type::I32),
                    make_local(4, "v64", Type::I64),
                    make_local(5, "vb", Type::Bool),
                ],
                vec![make_bb(
                    0,
                    vec![
                        // arr_i32 = [10, 20, 30, 40]
                        MirStmt::Assign(
                            Place::Local(0),
                            Rvalue::ArrayInit {
                                elems: vec![
                                    Operand::ConstInt(10, Type::I32),
                                    Operand::ConstInt(20, Type::I32),
                                    Operand::ConstInt(30, Type::I32),
                                    Operand::ConstInt(40, Type::I32),
                                ],
                                elem_ty: Type::I32,
                            },
                        ),
                        // arr_i32[1] = -99 (must not clobber arr_i32[2])
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Use(Operand::ConstInt(1, Type::I64)),
                        ),
                        MirStmt::Assign(
                            Place::Index {
                                base: Box::new(Place::Local(0)),
                                index: Box::new(Operand::Copy(Place::Local(2))),
                                through_ptr: false,
                                array_len: Some(4),
                            },
                            Rvalue::Use(Operand::ConstInt(-99, Type::I32)),
                        ),
                        // Print arr_i32[1] and arr_i32[2]
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::Use(Operand::Copy(Place::Index {
                                base: Box::new(Place::Local(0)),
                                index: Box::new(Operand::Copy(Place::Local(2))),
                                through_ptr: false,
                                array_len: Some(4),
                            })),
                        ),
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Cast(Operand::Copy(Place::Local(3)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(4))],
                        },
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::Use(Operand::Copy(Place::Index {
                                base: Box::new(Place::Local(0)),
                                index: Box::new(Operand::ConstInt(2, Type::I64)),
                                through_ptr: false,
                                array_len: Some(4),
                            })),
                        ),
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Cast(Operand::Copy(Place::Local(3)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(4))],
                        },
                        // arr_bool = [true; 4], then arr_bool[1] = false, check arr_bool[1] and arr_bool[2]
                        MirStmt::Assign(
                            Place::Local(1),
                            Rvalue::ArrayRepeat {
                                value: Operand::ConstBool(true),
                                len: 4,
                                elem_ty: Type::Bool,
                            },
                        ),
                        MirStmt::Assign(
                            Place::Index {
                                base: Box::new(Place::Local(1)),
                                index: Box::new(Operand::Copy(Place::Local(2))),
                                through_ptr: false,
                                array_len: Some(4),
                            },
                            Rvalue::Use(Operand::ConstBool(false)),
                        ),
                        MirStmt::Assign(
                            Place::Local(5),
                            Rvalue::Use(Operand::Copy(Place::Index {
                                base: Box::new(Place::Local(1)),
                                index: Box::new(Operand::Copy(Place::Local(2))),
                                through_ptr: false,
                                array_len: Some(4),
                            })),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_bool".into(),
                            args: vec![Operand::Copy(Place::Local(5))],
                        },
                        MirStmt::Assign(
                            Place::Local(5),
                            Rvalue::Use(Operand::Copy(Place::Index {
                                base: Box::new(Place::Local(1)),
                                index: Box::new(Operand::ConstInt(2, Type::I64)),
                                through_ptr: false,
                                array_len: Some(4),
                            })),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_bool".into(),
                            args: vec![Operand::Copy(Place::Local(5))],
                        },
                    ],
                    Terminator::Return(None),
                )],
            )],
        );

        let out = compile_and_run(&mir, false);
        assert!(out.status.success(), "status={:?}", out.status);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "-99\n30\nfalse\ntrue\n"
        );
    }

    #[test]
    fn supports_program_rejects_unsupported_constructs() {
        let base_fn = make_main(
            Type::Unit,
            vec![make_local(0, "x", Type::I64)],
            vec![make_bb(0, vec![], Terminator::Return(None))],
        );

        // 1. Non-empty statics
        let mut with_static = make_program(vec![], vec![base_fn.clone()]);
        with_static.statics.push(MirStatic {
            name: "G".into(),
            mutable: false,
            ty: Type::I64,
            init_int: 42,
            init_float: 0.0,
            init_bool: false,
        });
        assert!(!supports_program(&with_static));

        // 2. Non-empty extern_fns
        let mut with_extern = make_program(vec![], vec![base_fn.clone()]);
        with_extern.extern_fns.push(MirExternFn {
            abi: "C".into(),
            name: "puts".into(),
            params: vec![Type::I64],
            return_type: Type::I32,
        });
        assert!(!supports_program(&with_extern));

        // 3. Struct with unsupported field type (f64)
        let bad_struct = StructInfo {
            name: "WithFloat".into(),
            fields: vec![("x".into(), Type::F64)],
            field_spans: HashMap::new(),
            span: Span::dummy(),
            attrs: ichor_ir_types::StructAttrs::default(),
        };
        let with_bad_struct = make_program(
            vec![bad_struct],
            vec![make_main(
                Type::Unit,
                vec![make_local(0, "s", Type::Struct("WithFloat".into()))],
                vec![make_bb(0, vec![], Terminator::Return(None))],
            )],
        );
        assert!(!supports_program(&with_bad_struct));

        // 4. ConstStr operand
        let with_const_str = make_program(
            vec![],
            vec![make_main(
                Type::Unit,
                vec![make_local(0, "x", Type::I64)],
                vec![make_bb(
                    0,
                    vec![MirStmt::Assign(
                        Place::Local(0),
                        Rvalue::Use(Operand::ConstStr("hello".into())),
                    )],
                    Terminator::Return(None),
                )],
            )],
        );
        assert!(!supports_program(&with_const_str));

        // 5. Place::Static
        let with_static_place = make_program(
            vec![],
            vec![make_main(
                Type::Unit,
                vec![make_local(0, "x", Type::I64)],
                vec![make_bb(
                    0,
                    vec![MirStmt::Assign(
                        Place::Local(0),
                        Rvalue::Use(Operand::Copy(Place::Static("G".into()))),
                    )],
                    Terminator::Return(None),
                )],
            )],
        );
        assert!(!supports_program(&with_static_place));

        // 6. Non-local ArrayInit destination
        let with_nonlocal_array_init = make_program(
            vec![],
            vec![make_main(
                Type::Unit,
                vec![make_local(
                    0,
                    "p",
                    Type::Ref {
                        mutable: true,
                        inner: Box::new(Type::Array {
                            elem: Box::new(Type::I32),
                            len: 2,
                        }),
                    },
                )],
                vec![make_bb(
                    0,
                    vec![MirStmt::Assign(
                        Place::Deref(0),
                        Rvalue::ArrayInit {
                            elems: vec![
                                Operand::ConstInt(1, Type::I32),
                                Operand::ConstInt(2, Type::I32),
                            ],
                            elem_ty: Type::I32,
                        },
                    )],
                    Terminator::Return(None),
                )],
            )],
        );
        assert!(!supports_program(&with_nonlocal_array_init));
    }

    #[test]
    fn validate_target_accepts_only_x86_64_linux() {
        assert!(is_supported_target_arch_os("x86_64", "linux"));
        assert!(validate_target_for_arch_os("x86_64", "linux").is_ok());

        for (arch, os) in [
            ("aarch64", "linux"),
            ("aarch64", "android"),
            ("x86_64", "macos"),
            ("x86_64", "windows"),
            ("x86_64", "android"),
            ("riscv64", "linux"),
        ] {
            assert!(!is_supported_target_arch_os(arch, os));
            let diag = validate_target_for_arch_os(arch, os)
                .expect_err("non-x86_64/non-linux target must be rejected");
            assert_eq!(diag.code, "E0400", "expected E0400 for {}-{}", arch, os);
            assert!(
                diag.message.contains("x86_64") && diag.message.contains("Linux"),
                "message should state x86_64 Linux requirement: {}",
                diag.message
            );
            assert!(
                diag.message.contains(&format!("{}-{}", arch, os)),
                "message should include current target {}-{}: {}",
                arch,
                os,
                diag.message
            );
            for alt in ["--backend=auto", "--backend=cranelift", "--backend=llvm", "--backend=c"] {
                assert!(
                    diag.message.contains(alt),
                    "message should suggest {}: {}",
                    alt,
                    diag.message
                );
            }
        }
    }

    #[test]
    fn validate_program_for_target_reports_e0400_before_e0410_on_unsupported_targets() {
        let pure_i64_mir = make_program(
            vec![],
            vec![make_main(
                Type::I64,
                vec![make_local(0, "_ret", Type::I64)],
                vec![make_bb(
                    0,
                    vec![MirStmt::Assign(
                        Place::Local(0),
                        Rvalue::Use(Operand::ConstInt(55, Type::I64)),
                    )],
                    Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                )],
            )],
        );
        let f64_mir = make_program(
            vec![],
            vec![make_main(
                Type::Unit,
                vec![make_local(0, "x", Type::F64)],
                vec![make_bb(
                    0,
                    vec![MirStmt::Assign(
                        Place::Local(0),
                        Rvalue::Use(Operand::ConstFloat(1.5, Type::F64)),
                    )],
                    Terminator::Return(None),
                )],
            )],
        );

        // Supported target: pure i64 succeeds, f64 emits genuine E0410
        assert!(validate_program_for_target(&pure_i64_mir, "x86_64", "linux").is_ok());
        let f64_diag = validate_program_for_target(&f64_mir, "x86_64", "linux")
            .expect_err("f64 must fail with E0410 on x86_64 linux");
        assert_eq!(f64_diag.code, "E0410");

        // Unsupported targets (including aarch64 Linux/Android): both pure i64 and f64 fail early with E0400, never E0410
        for (arch, os) in [
            ("aarch64", "linux"),
            ("aarch64", "android"),
            ("x86_64", "macos"),
            ("x86_64", "windows"),
        ] {
            let diag_i64 = validate_program_for_target(&pure_i64_mir, arch, os)
                .expect_err("pure i64 must fail with E0400 on unsupported target");
            assert_eq!(diag_i64.code, "E0400");
            assert_ne!(diag_i64.code, "E0410");

            let diag_f64 = validate_program_for_target(&f64_mir, arch, os)
                .expect_err("f64 must still fail with E0400 before MIR eligibility on unsupported target");
            assert_eq!(diag_f64.code, "E0400");
        }
    }

    fn is_callee_saved_loc(loc: Loc) -> bool {
        matches!(
            loc,
            Loc::Reg(Reg::Rbx | Reg::R12 | Reg::R13 | Reg::R14 | Reg::R15)
        )
    }

    fn is_caller_saved_loc(loc: Loc) -> bool {
        matches!(
            loc,
            Loc::Reg(
                Reg::R10 | Reg::R9 | Reg::R8 | Reg::Rcx | Reg::Rdx | Reg::Rsi | Reg::Rdi
            )
        )
    }

    #[test]
    fn single_block_call_crossing_assigns_callee_vs_caller_saved_regs() {
        let empty_structs = HashMap::new();
        let empty_layouts = HashMap::new();
        let ctx = BackendCtx {
            structs: &empty_structs,
            layouts: &empty_layouts,
        };

        let func = MirFunction {
            name: "test_fn".into(),
            params: vec![3],
            return_type: Type::I64,
            locals: vec![
                make_local(0, "crossing", Type::I64),
                make_local(1, "before_call", Type::I64),
                make_local(2, "call_dest", Type::I64),
                make_local(3, "param_local", Type::I64),
                make_local(4, "out", Type::I64),
            ],
            blocks: vec![make_bb(
                0,
                vec![
                    // stmt 0: crossing = param_local + 1 (param_local only used before call, but is param)
                    MirStmt::Assign(
                        Place::Local(0),
                        Rvalue::Binary(
                            BinaryOp::Add,
                            Operand::Copy(Place::Local(3)),
                            Operand::ConstInt(1, Type::I64),
                        ),
                    ),
                    // stmt 1: before_call = 10
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::Use(Operand::ConstInt(10, Type::I64)),
                    ),
                    // stmt 2: call_dest = helper(before_call)
                    MirStmt::Call {
                        dest: Some(2),
                        callee: "helper".into(),
                        args: vec![Operand::Copy(Place::Local(1))],
                    },
                    // stmt 3: out = crossing + call_dest (crossing spans stmt 0..=3 across call at 2)
                    MirStmt::Assign(
                        Place::Local(4),
                        Rvalue::Binary(
                            BinaryOp::Add,
                            Operand::Copy(Place::Local(0)),
                            Operand::Copy(Place::Local(2)),
                        ),
                    ),
                ],
                Terminator::Return(Some(Operand::Copy(Place::Local(4)))),
            )],
            multiversion: None,
            fast_math: false,
        };

        let layout = analyze_and_allocate(&func, &ctx);
        assert!(
            is_callee_saved_loc(layout.locs[0]),
            "local live across call must be callee-saved, got {:?}",
            layout.locs[0]
        );
        assert!(
            is_caller_saved_loc(layout.locs[1]),
            "local consumed at call without crossing must be caller-saved, got {:?}",
            layout.locs[1]
        );
        assert!(
            is_caller_saved_loc(layout.locs[2]),
            "local defined by call without crossing another call must be caller-saved, got {:?}",
            layout.locs[2]
        );
        assert!(
            is_callee_saved_loc(layout.locs[3]),
            "function parameter must remain conservatively live across calls, got {:?}",
            layout.locs[3]
        );
        assert!(
            is_caller_saved_loc(layout.locs[4]),
            "local defined and returned after last call must be caller-saved, got {:?}",
            layout.locs[4]
        );
    }

    #[test]
    fn box_new_value_local_is_marked_live_across_alloc() {
        let empty_structs = HashMap::new();
        let empty_layouts = HashMap::new();
        let ctx = BackendCtx {
            structs: &empty_structs,
            layouts: &empty_layouts,
        };

        let func = make_main(
            Type::Unit,
            vec![
                make_local(0, "val", Type::I64),
                make_local(1, "boxed", Type::Box(Box::new(Type::I64))),
                make_local(2, "loaded", Type::I64),
            ],
            vec![make_bb(
                0,
                vec![
                    // stmt 0: val = 42
                    MirStmt::Assign(
                        Place::Local(0),
                        Rvalue::Use(Operand::ConstInt(42, Type::I64)),
                    ),
                    // stmt 1: boxed = BoxNew(val) -- `__ichor_alloc` runs BEFORE reading `val`
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::BoxNew {
                            value: Operand::Copy(Place::Local(0)),
                            inner_ty: Type::I64,
                        },
                    ),
                    // stmt 2: loaded = *boxed
                    MirStmt::Assign(
                        Place::Local(2),
                        Rvalue::Use(Operand::Copy(Place::Deref(1))),
                    ),
                    // stmt 3: println_i64(loaded)
                    MirStmt::Call {
                        dest: None,
                        callee: "println_i64".into(),
                        args: vec![Operand::Copy(Place::Local(2))],
                    },
                    // stmt 4: drop(boxed)
                    MirStmt::Drop {
                        place: Place::Local(1),
                        ty: Type::Box(Box::new(Type::I64)),
                        shallow: false,
                    },
                ],
                Terminator::Return(None),
            )],
        );

        let layout = analyze_and_allocate(&func, &ctx);
        assert!(
            is_callee_saved_loc(layout.locs[0]),
            "BoxNew value operand must survive across __ichor_alloc, got {:?}",
            layout.locs[0]
        );
        assert!(
            is_callee_saved_loc(layout.locs[1]),
            "boxed local live across println_i64 call must be callee-saved, got {:?}",
            layout.locs[1]
        );
        assert!(
            is_caller_saved_loc(layout.locs[2]),
            "loaded local used only as println_i64 arg must be caller-saved, got {:?}",
            layout.locs[2]
        );

        #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
        {
            let mir = make_program(vec![], vec![func]);
            let out = compile_and_run(&mir, false);
            assert!(out.status.success(), "status={:?}", out.status);
            assert_eq!(String::from_utf8_lossy(&out.stdout), "42\n");
        }
    }

    #[test]
    fn call_indirect_marks_crossing_locals_callee_saved() {
        let empty_structs = HashMap::new();
        let empty_layouts = HashMap::new();
        let ctx = BackendCtx {
            structs: &empty_structs,
            layouts: &empty_layouts,
        };

        let main_fn = make_main(
            Type::Unit,
            vec![
                make_local(
                    0,
                    "fn_ptr",
                    Type::FnPtr {
                        params: vec![Type::I64],
                        ret: Box::new(Type::I64),
                        effects: Vec::new(),
                        is_extern: false,
                        is_unsafe: false,
                    },
                ),
                make_local(1, "live_across", Type::I64),
                make_local(2, "arg", Type::I64),
                make_local(3, "res", Type::I64),
                make_local(4, "sum", Type::I64),
            ],
            vec![make_bb(
                0,
                vec![
                    // stmt 0: fn_ptr = &add_one
                    MirStmt::Assign(
                        Place::Local(0),
                        Rvalue::Use(Operand::FnAddr("add_one".into())),
                    ),
                    // stmt 1: live_across = 100
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::Use(Operand::ConstInt(100, Type::I64)),
                    ),
                    // stmt 2: arg = 23
                    MirStmt::Assign(
                        Place::Local(2),
                        Rvalue::Use(Operand::ConstInt(23, Type::I64)),
                    ),
                    // stmt 3: res = fn_ptr(arg)
                    MirStmt::CallIndirect {
                        dest: Some(3),
                        callee: Operand::Copy(Place::Local(0)),
                        args: vec![Operand::Copy(Place::Local(2))],
                    },
                    // stmt 4: sum = live_across + res
                    MirStmt::Assign(
                        Place::Local(4),
                        Rvalue::Binary(
                            BinaryOp::Add,
                            Operand::Copy(Place::Local(1)),
                            Operand::Copy(Place::Local(3)),
                        ),
                    ),
                    // stmt 5: println_i64(sum)
                    MirStmt::Call {
                        dest: None,
                        callee: "println_i64".into(),
                        args: vec![Operand::Copy(Place::Local(4))],
                    },
                ],
                Terminator::Return(None),
            )],
        );

        let layout = analyze_and_allocate(&main_fn, &ctx);
        assert!(
            is_caller_saved_loc(layout.locs[0]),
            "fn_ptr consumed at CallIndirect without crossing must be caller-saved, got {:?}",
            layout.locs[0]
        );
        assert!(
            is_callee_saved_loc(layout.locs[1]),
            "local live across CallIndirect must be callee-saved, got {:?}",
            layout.locs[1]
        );
        assert!(
            is_caller_saved_loc(layout.locs[2]),
            "arg consumed at CallIndirect must be caller-saved, got {:?}",
            layout.locs[2]
        );
        assert!(
            is_caller_saved_loc(layout.locs[3]),
            "dest of CallIndirect used before next call must be caller-saved, got {:?}",
            layout.locs[3]
        );
    }

    #[test]
    fn large_non_leaf_function_liveness_scales_linearly() {
        let empty_structs = HashMap::new();
        let empty_layouts = HashMap::new();
        let ctx = BackendCtx {
            structs: &empty_structs,
            layouts: &empty_layouts,
        };

        let n_calls = 2_000usize;
        // Local 0 is a long-lived accumulator crossing all 2,000 calls.
        // Locals 1..=n_calls are short-lived single-call destinations.
        let mut locals = Vec::with_capacity(n_calls + 1);
        locals.push(make_local(0, "acc", Type::I64));
        for i in 1..=n_calls {
            locals.push(make_local(i, &format!("t{}", i), Type::I64));
        }

        let mut stmts = Vec::with_capacity(n_calls * 2 + 1);
        stmts.push(MirStmt::Assign(
            Place::Local(0),
            Rvalue::Use(Operand::ConstInt(0, Type::I64)),
        ));
        for i in 1..=n_calls {
            stmts.push(MirStmt::Call {
                dest: Some(i),
                callee: "helper".into(),
                args: vec![Operand::ConstInt(i as i64, Type::I64)],
            });
            stmts.push(MirStmt::Assign(
                Place::Local(0),
                Rvalue::Binary(
                    BinaryOp::Add,
                    Operand::Copy(Place::Local(0)),
                    Operand::Copy(Place::Local(i)),
                ),
            ));
        }

        let func = make_main(
            Type::I64,
            locals,
            vec![make_bb(
                0,
                stmts,
                Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
            )],
        );

        let start = std::time::Instant::now();
        let layout = analyze_and_allocate(&func, &ctx);
        let elapsed = start.elapsed();

        assert_eq!(layout.locs.len(), n_calls + 1);
        assert!(
            is_callee_saved_loc(layout.locs[0]),
            "accumulator crossing all calls must be callee-saved, got {:?}",
            layout.locs[0]
        );
        // Short-lived call temps do not cross any call, so the top-weighted ones get caller-saved regs.
        assert!(
            is_caller_saved_loc(layout.locs[1]),
            "short-lived call dest must be caller-saved, got {:?}",
            layout.locs[1]
        );
        // Single-pass O(N_stmts + N_locals log N_calls) should finish in a few milliseconds even in debug builds.
        assert!(
            elapsed.as_millis() < 500,
            "analyze_and_allocate took {:?} for {} calls (expected linear time)",
            elapsed,
            n_calls
        );
    }

    #[test]
    fn u32_width_signedness_and_emitter_encodings() {
        let structs = vec![StructInfo {
            name: "U32Box".into(),
            fields: vec![("hi".into(), Type::U32), ("si".into(), Type::I32)],
            field_spans: HashMap::new(),
            span: Span::dummy(),
            attrs: ichor_ir_types::StructAttrs {
                repr: ichor_ir_types::ReprKind::C,
                align: None,
                layout_soa: false,
                derives: Vec::new(),
            },
        }];
        let layouts = compute_struct_layouts(&structs);
        let func = make_main(
            Type::Unit,
            vec![
                make_local(0, "s", Type::Struct("U32Box".into())),
                make_local(
                    1,
                    "arr",
                    Type::Array {
                        elem: Box::new(Type::U32),
                        len: 2,
                    },
                ),
                make_local(
                    2,
                    "ptr",
                    Type::Ref {
                        mutable: false,
                        inner: Box::new(Type::U32),
                    },
                ),
                make_local(3, "wide_u", Type::U64),
                make_local(4, "wide_s", Type::I64),
            ],
            vec![make_bb(0, vec![], Terminator::Return(None))],
        );

        let field_u32 = Operand::Copy(Place::Field {
            base: Box::new(Place::Local(0)),
            struct_name: "U32Box".into(),
            field: "hi".into(),
            through_ptr: false,
        });
        let field_i32 = Operand::Copy(Place::Field {
            base: Box::new(Place::Local(0)),
            struct_name: "U32Box".into(),
            field: "si".into(),
            through_ptr: false,
        });
        let index_u32 = Operand::Copy(Place::Index {
            base: Box::new(Place::Local(1)),
            index: Box::new(Operand::ConstInt(0, Type::I64)),
            through_ptr: false,
            array_len: Some(2),
        });
        let deref_u32 = Operand::Copy(Place::Deref(2));
        let local_u64 = Operand::Copy(Place::Local(3));
        let local_i64 = Operand::Copy(Place::Local(4));

        assert!(is_32bit_operand(&field_u32, &func, &layouts));
        assert!(is_32bit_operand(&field_i32, &func, &layouts));
        assert!(is_32bit_operand(&index_u32, &func, &layouts));
        assert!(is_32bit_operand(&deref_u32, &func, &layouts));
        assert!(!is_32bit_operand(&local_u64, &func, &layouts));
        assert!(!is_32bit_operand(&local_i64, &func, &layouts));

        assert!(is_unsigned_operand(&field_u32, &func, &layouts));
        assert!(!is_unsigned_operand(&field_i32, &func, &layouts));
        assert!(is_unsigned_operand(&index_u32, &func, &layouts));
        assert!(is_unsigned_operand(&deref_u32, &func, &layouts));
        assert!(is_unsigned_operand(&local_u64, &func, &layouts));
        assert!(!is_unsigned_operand(&local_i64, &func, &layouts));

        // Verify 32-bit unsigned mul/div encodings omit REX.W (0x48)
        let mut asm = X64Emitter::new();
        asm.emit_mul_r32(Reg::Rcx); // F7 E1
        asm.emit_mul_r32(Reg::R11); // 41 F7 E3
        asm.emit_div_r32(Reg::Rcx); // F7 F1
        asm.emit_div_r32(Reg::R11); // 41 F7 F3
        assert_eq!(
            asm.code,
            vec![0xF7, 0xE1, 0x41, 0xF7, 0xE3, 0xF7, 0xF1, 0x41, 0xF7, 0xF3]
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn u32_bitnot_wrapping_div_rem_and_overflow_traps() {
        let build_bin = |op: BinaryOp, a: u32, b: u32| {
            make_program(
                vec![],
                vec![make_main(
                    Type::Unit,
                    vec![
                        make_local(0, "a", Type::U32),
                        make_local(1, "b", Type::U32),
                        make_local(2, "r", Type::U32),
                        make_local(3, "r64", Type::I64),
                    ],
                    vec![make_bb(
                        0,
                        vec![
                            MirStmt::Assign(
                                Place::Local(0),
                                Rvalue::Use(Operand::ConstInt(a as i64, Type::U32)),
                            ),
                            MirStmt::Assign(
                                Place::Local(1),
                                Rvalue::Use(Operand::ConstInt(b as i64, Type::U32)),
                            ),
                            MirStmt::Assign(
                                Place::Local(2),
                                Rvalue::Binary(
                                    op,
                                    Operand::Copy(Place::Local(0)),
                                    Operand::Copy(Place::Local(1)),
                                ),
                            ),
                            MirStmt::Assign(
                                Place::Local(3),
                                Rvalue::Cast(Operand::Copy(Place::Local(2)), Type::I64),
                            ),
                            MirStmt::Call {
                                dest: None,
                                callee: "println_i64".into(),
                                args: vec![Operand::Copy(Place::Local(3))],
                            },
                        ],
                        Terminator::Return(None),
                    )],
                )],
            )
        };

        // Checked u32::MAX + 1 traps; wrapped produces 0
        let add_mir = build_bin(BinaryOp::Add, u32::MAX, 1);
        assert!(
            !compile_and_run(&add_mir, true).status.success(),
            "u32::MAX + 1 must trap"
        );
        let add_wrap = compile_and_run(&add_mir, false);
        assert!(add_wrap.status.success());
        assert_eq!(String::from_utf8_lossy(&add_wrap.stdout), "0\n");

        // Checked 0u32 - 1 traps; wrapped produces u32::MAX
        let sub_mir = build_bin(BinaryOp::Sub, 0, 1);
        assert!(
            !compile_and_run(&sub_mir, true).status.success(),
            "0u32 - 1 must trap"
        );
        let sub_wrap = compile_and_run(&sub_mir, false);
        assert!(sub_wrap.status.success());
        assert_eq!(
            String::from_utf8_lossy(&sub_wrap.stdout),
            format!("{}\n", u32::MAX)
        );

        // Checked 70_000u32 * 70_000u32 traps; wrapped produces 70_000u32.wrapping_mul(70_000)
        let mul_mir = build_bin(BinaryOp::Mul, 70_000, 70_000);
        assert!(
            !compile_and_run(&mul_mir, true).status.success(),
            "70_000u32 * 70_000u32 must trap"
        );
        let mul_wrap = compile_and_run(&mul_mir, false);
        assert!(mul_wrap.status.success());
        assert_eq!(
            String::from_utf8_lossy(&mul_wrap.stdout),
            format!("{}\n", 70_000u32.wrapping_mul(70_000))
        );

        // Comprehensive wrapped + BitNot + immediate Add/Sub + Div/Rem (both general and power-of-two)
        let mir = make_program(
            vec![],
            vec![make_main(
                Type::Unit,
                vec![
                    make_local(0, "zero", Type::U32),
                    make_local(1, "not_zero", Type::U32),
                    make_local(2, "eq_max", Type::Bool),
                    make_local(3, "wrap_add_imm", Type::U32),
                    make_local(4, "wrap_sub_imm", Type::U32),
                    make_local(5, "div3", Type::U32),
                    make_local(6, "rem3", Type::U32),
                    make_local(7, "div2", Type::U32),
                    make_local(8, "rem4", Type::U32),
                    make_local(9, "div1", Type::U32),
                    make_local(10, "three", Type::U32),
                    make_local(11, "tmp64", Type::I64),
                ],
                vec![make_bb(
                    0,
                    vec![
                        MirStmt::Assign(
                            Place::Local(0),
                            Rvalue::Use(Operand::ConstInt(0, Type::U32)),
                        ),
                        // ~0u32 == 4294967295
                        MirStmt::Assign(
                            Place::Local(1),
                            Rvalue::Unary(UnaryOp::BitNot, Operand::Copy(Place::Local(0))),
                        ),
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Binary(
                                BinaryOp::Eq,
                                Operand::Copy(Place::Local(1)),
                                Operand::ConstInt(u32::MAX as i64, Type::U32),
                            ),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_bool".into(),
                            args: vec![Operand::Copy(Place::Local(2))],
                        },
                        // Immediate add/sub must not use 64-bit lea fast path
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(1)),
                                Operand::ConstInt(1, Type::U32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(3)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Binary(
                                BinaryOp::Sub,
                                Operand::Copy(Place::Local(0)),
                                Operand::ConstInt(1, Type::U32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(4)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        // General u32 div/rem above i32::MAX: 4294967294 / 3, 4294967294 % 3
                        MirStmt::Assign(
                            Place::Local(10),
                            Rvalue::Use(Operand::ConstInt(3, Type::U32)),
                        ),
                        MirStmt::Assign(
                            Place::Local(5),
                            Rvalue::Binary(
                                BinaryOp::Div,
                                Operand::ConstInt((u32::MAX - 1) as i64, Type::U32),
                                Operand::Copy(Place::Local(10)),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(5)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        MirStmt::Assign(
                            Place::Local(6),
                            Rvalue::Binary(
                                BinaryOp::Rem,
                                Operand::ConstInt((u32::MAX - 1) as i64, Type::U32),
                                Operand::Copy(Place::Local(10)),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(6)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        // Power-of-two u32 div/rem strength reduction
                        MirStmt::Assign(
                            Place::Local(7),
                            Rvalue::Binary(
                                BinaryOp::Div,
                                Operand::Copy(Place::Local(1)),
                                Operand::ConstInt(2, Type::U32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(7)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        MirStmt::Assign(
                            Place::Local(8),
                            Rvalue::Binary(
                                BinaryOp::Rem,
                                Operand::Copy(Place::Local(1)),
                                Operand::ConstInt(4, Type::U32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(8)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                        MirStmt::Assign(
                            Place::Local(9),
                            Rvalue::Binary(
                                BinaryOp::Div,
                                Operand::Copy(Place::Local(1)),
                                Operand::ConstInt(1, Type::U32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(11),
                            Rvalue::Cast(Operand::Copy(Place::Local(9)), Type::I64),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::Copy(Place::Local(11))],
                        },
                    ],
                    Terminator::Return(None),
                )],
            )],
        );

        let out = compile_and_run(&mir, false);
        assert!(out.status.success(), "status={:?}", out.status);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!(
                "true\n0\n{}\n{}\n{}\n{}\n3\n{}\n",
                u32::MAX,
                (u32::MAX - 1) / 3,
                (u32::MAX - 1) % 3,
                u32::MAX / 2,
                u32::MAX
            )
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn u32_projected_places_use_unsigned_comparisons() {
        // Test unsigned comparisons on Place::Field, Place::Index, and Place::Deref
        // with values above i32::MAX (which would compare negative if treated as signed).
        let mir = make_program(
            vec![StructInfo {
                name: "PairU32".into(),
                fields: vec![("a".into(), Type::U32), ("b".into(), Type::U32)],
                field_spans: HashMap::new(),
                span: Span::dummy(),
                attrs: ichor_ir_types::StructAttrs {
                    repr: ichor_ir_types::ReprKind::C,
                    align: None,
                    layout_soa: false,
                    derives: Vec::new(),
                },
            }],
            vec![make_main(
                Type::Unit,
                vec![
                    make_local(0, "p", Type::Struct("PairU32".into())),
                    make_local(
                        1,
                        "arr",
                        Type::Array {
                            elem: Box::new(Type::U32),
                            len: 2,
                        },
                    ),
                    make_local(2, "hi", Type::U32),
                    make_local(
                        3,
                        "hi_ref",
                        Type::Ref {
                            mutable: false,
                            inner: Box::new(Type::U32),
                        },
                    ),
                    make_local(4, "c1", Type::Bool),
                    make_local(5, "c2", Type::Bool),
                    make_local(6, "c3", Type::Bool),
                    make_local(7, "branch_cond", Type::Bool),
                ],
                vec![
                    make_bb(
                        0,
                        vec![
                            MirStmt::Assign(
                                Place::Local(0),
                                Rvalue::StructInit {
                                    name: "PairU32".into(),
                                    fields: vec![
                                        (
                                            "a".into(),
                                            Operand::ConstInt(u32::MAX as i64, Type::U32),
                                        ),
                                        ("b".into(), Operand::ConstInt(1, Type::U32)),
                                    ],
                                },
                            ),
                            MirStmt::Assign(
                                Place::Local(1),
                                Rvalue::ArrayInit {
                                    elems: vec![
                                        Operand::ConstInt(5, Type::U32),
                                        Operand::ConstInt(0x8000_0000u32 as i64, Type::U32),
                                    ],
                                    elem_ty: Type::U32,
                                },
                            ),
                            MirStmt::Assign(
                                Place::Local(2),
                                Rvalue::Use(Operand::ConstInt(u32::MAX as i64, Type::U32)),
                            ),
                            MirStmt::Assign(
                                Place::Local(3),
                                Rvalue::Ref {
                                    place: Place::Local(2),
                                    mutable: false,
                                },
                            ),
                            // Materialized comparison on Place::Field: p.a > 1u32 => true
                            MirStmt::Assign(
                                Place::Local(4),
                                Rvalue::Binary(
                                    BinaryOp::Gt,
                                    Operand::Copy(Place::Field {
                                        base: Box::new(Place::Local(0)),
                                        struct_name: "PairU32".into(),
                                        field: "a".into(),
                                        through_ptr: false,
                                    }),
                                    Operand::ConstInt(1, Type::U32),
                                ),
                            ),
                            MirStmt::Call {
                                dest: None,
                                callee: "println_bool".into(),
                                args: vec![Operand::Copy(Place::Local(4))],
                            },
                            // Materialized comparison on Place::Index: arr[1] > 10u32 => true
                            MirStmt::Assign(
                                Place::Local(5),
                                Rvalue::Binary(
                                    BinaryOp::Gt,
                                    Operand::Copy(Place::Index {
                                        base: Box::new(Place::Local(1)),
                                        index: Box::new(Operand::ConstInt(1, Type::I64)),
                                        through_ptr: false,
                                        array_len: Some(2),
                                    }),
                                    Operand::ConstInt(10, Type::U32),
                                ),
                            ),
                            MirStmt::Call {
                                dest: None,
                                callee: "println_bool".into(),
                                args: vec![Operand::Copy(Place::Local(5))],
                            },
                            // Materialized comparison on Place::Deref: *hi_ref > 1u32 => true
                            MirStmt::Assign(
                                Place::Local(6),
                                Rvalue::Binary(
                                    BinaryOp::Gt,
                                    Operand::Copy(Place::Deref(3)),
                                    Operand::ConstInt(1, Type::U32),
                                ),
                            ),
                            MirStmt::Call {
                                dest: None,
                                callee: "println_bool".into(),
                                args: vec![Operand::Copy(Place::Local(6))],
                            },
                            // Fused comparison + branch on Place::Field: p.a > 1u32
                            MirStmt::Assign(
                                Place::Local(7),
                                Rvalue::Binary(
                                    BinaryOp::Gt,
                                    Operand::Copy(Place::Field {
                                        base: Box::new(Place::Local(0)),
                                        struct_name: "PairU32".into(),
                                        field: "a".into(),
                                        through_ptr: false,
                                    }),
                                    Operand::ConstInt(1, Type::U32),
                                ),
                            ),
                        ],
                        Terminator::Branch {
                            cond: Operand::Copy(Place::Local(7)),
                            then_bb: 1,
                            else_bb: 2,
                        },
                    ),
                    make_bb(
                        1,
                        vec![MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::ConstInt(1, Type::I64)],
                        }],
                        Terminator::Return(None),
                    ),
                    make_bb(
                        2,
                        vec![MirStmt::Call {
                            dest: None,
                            callee: "println_i64".into(),
                            args: vec![Operand::ConstInt(0, Type::I64)],
                        }],
                        Terminator::Return(None),
                    ),
                ],
            )],
        );

        let out = compile_and_run(&mir, false);
        assert!(out.status.success(), "status={:?}", out.status);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "true\ntrue\ntrue\n1\n"
        );
    }
}
