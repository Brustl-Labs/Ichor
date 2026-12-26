use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use ichor_ast::{BinaryOp, UnaryOp};
use ichor_mir::*;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{StructInfo, Type};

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
            if fixup_pos.checked_add(4).map_or(true, |end| end > code.len()) {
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

/// Returns true if the direct x86_64 ELF64 backend can natively compile this MIR program.
pub fn supports_program(mir: &MirProgram) -> bool {
    if !cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        return false;
    }
    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();
    for func in &mir.functions {
        if func.multiversion.is_some() {
            return false;
        }
        if !supports_type(&func.return_type) {
            return false;
        }
        if type_size_bytes(&func.return_type, &struct_map) > 8 {
            return false;
        }
        for &pid in &func.params {
            if type_size_bytes(&func.locals[pid].ty, &struct_map) > 8 {
                return false;
            }
        }
        for l in &func.locals {
            if !supports_type(&l.ty) {
                return false;
            }
        }
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    MirStmt::SimdStore { .. } | MirStmt::CallIndirect { .. } => return false,
                    MirStmt::Assign(_, Rvalue::SimdOp { .. }) => return false,
                    MirStmt::Call { callee, .. } => {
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
                    }
                    _ => {}
                }
            }
        }
    }
    true
}

fn supports_type(ty: &Type) -> bool {
    match ty {
        Type::I64 | Type::I32 | Type::U64 | Type::U32 | Type::Bool | Type::Unit => true,
        Type::Ref { inner, .. } => supports_type(inner),
        Type::Box(inner) => supports_type(inner),
        Type::Array { elem, .. } => matches!(
            elem.as_ref(),
            Type::I64 | Type::I32 | Type::U64 | Type::U32 | Type::Bool
        ),
        Type::Struct(_) | Type::Enum(_) => true,
        Type::I8
        | Type::U8
        | Type::I16
        | Type::U16
        | Type::F32
        | Type::F64
        | Type::Str
        | Type::FnPtr { .. }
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
    if !supports_program(mir) {
        return Err(Diagnostic::error(
            "E0410",
            "program uses features (e.g. f64 or >8B by-value structs) not yet supported by the direct x86_64 backend; use `--backend=c`",
            Span::dummy(),
        ));
    }
    let Some(main_fn) = mir.functions.iter().find(|f| f.name == "main") else {
        return Err(Diagnostic::error(
            "E0411",
            "no `main` function found",
            Span::dummy(),
        ));
    };

    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();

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

    for func in &mir.functions {
        // Align function entry to 16 bytes for better I-cache / branch prediction
        while asm.pos() % 16 != 0 {
            asm.emit(&[0x90]); // nop
        }
        let off = asm.pos();
        fn_offsets.insert(func.name.clone(), off);
        emit_function(&mut asm, func, &struct_map, &mut call_fixups, overflow_checks)?;
    }

    // 4. Patch all function call fixups
    for (fixup_pos, callee) in call_fixups {
        let Some(&target_off) = fn_offsets.get(&callee) else {
            return Err(Diagnostic::error(
                "E0412",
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

pub fn compile_elf64_with_options(
    mir: &MirProgram,
    output_path: &Path,
    overflow_checks: bool,
) -> Result<(), Diagnostic> {
    let elf_bytes = emit_elf64_bytes_with_options(mir, overflow_checks)?;
    std::fs::write(output_path, &elf_bytes).map_err(|e| {
        Diagnostic::error(
            "E0413",
            format!("failed to write ELF64 binary: {}", e),
            Span::dummy(),
        )
    })?;
    let mut perms = std::fs::metadata(output_path)
        .map_err(|e| Diagnostic::error("E0413", e.to_string(), Span::dummy()))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(output_path, perms)
        .map_err(|e| Diagnostic::error("E0413", e.to_string(), Span::dummy()))?;

    Ok(())
}

/// Compiles a single module's MIR into a relocatable x86_64 `NativeModuleArtifact`
/// with 16-byte-aligned function entries and unresolved `rel32` call fixups.
pub fn compile_module_artifact(
    mir: &MirProgram,
    overflow_checks: bool,
) -> Result<NativeModuleArtifact, Diagnostic> {
    if !supports_program(mir) {
        return Err(Diagnostic::error(
            "E0410",
            "program uses features (e.g. f64 or >8B by-value structs) not yet supported by the direct x86_64 backend; use `--backend=c`",
            Span::dummy(),
        ));
    }

    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();

    let uses_heap = program_uses_heap(mir);
    let mut asm = X64Emitter::new();
    let mut exports: Vec<(String, usize)> = Vec::with_capacity(mir.functions.len());
    let mut call_fixups: Vec<(usize, String)> = Vec::new();
    let mut main_returns_unit: Option<bool> = None;

    for func in &mir.functions {
        while asm.pos() % 16 != 0 {
            asm.emit(&[0x90]); // nop
        }
        let off = asm.pos();
        exports.push((func.name.clone(), off));
        if func.name == "main" {
            main_returns_unit = Some(func.return_type == Type::Unit);
        }
        emit_function(&mut asm, func, &struct_map, &mut call_fixups, overflow_checks)?;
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
            "E0411",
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
        while asm.pos() % 16 != 0 {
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
                "E0412",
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
    let tid = format!("{:?}", std::thread::current().id())
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();
    let file_name = output_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("a.out");
    let tmp_path = output_path.with_file_name(format!(".{}.{}.{}.tmp", file_name, pid, tid));

    std::fs::write(&tmp_path, &elf_bytes).map_err(|e| {
        Diagnostic::error(
            "E0413",
            format!("failed to write ELF64 binary: {}", e),
            Span::dummy(),
        )
    })?;
    let mut perms = std::fs::metadata(&tmp_path)
        .map_err(|e| Diagnostic::error("E0413", e.to_string(), Span::dummy()))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&tmp_path, perms)
        .map_err(|e| Diagnostic::error("E0413", e.to_string(), Span::dummy()))?;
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

fn type_size_bytes(ty: &Type, structs: &HashMap<String, StructInfo>) -> usize {
    match ty {
        Type::Array { elem, len } => type_size_bytes(elem, structs) * (*len).max(1),
        Type::Struct(name) => structs
            .get(name)
            .map(|s| {
                s.fields
                    .iter()
                    .map(|(_, fty)| type_size_bytes(fty, structs))
                    .sum::<usize>()
                    .max(8)
            })
            .unwrap_or(8),
        _ => 8,
    }
}

fn field_byte_offset(
    struct_name: &str,
    field: &str,
    structs: &HashMap<String, StructInfo>,
) -> usize {
    let mut off = 0;
    if let Some(info) = structs.get(struct_name) {
        for (fname, fty) in &info.fields {
            if fname == field {
                return off;
            }
            off += type_size_bytes(fty, structs);
        }
    }
    off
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
    local_sizes: Vec<usize>,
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

fn analyze_and_allocate(func: &MirFunction, structs: &HashMap<String, StructInfo>) -> FnLayout {
    let n_locals = func.locals.len();
    let mut addr_taken = vec![false; n_locals];
    let mut is_leaf = true;
    let mut max_call_args: usize = 0;
    let mut uses_div = false;
    let mut uses_rcx_special = false; // variable shift or rep movsq/stosq
    let mut local_reads = vec![0usize; n_locals];

    let local_sizes: Vec<usize> = func
        .locals
        .iter()
        .map(|d| type_size_bytes(&d.ty, structs))
        .collect();

    // Estimate block weights (blocks inside loops get 16x weight)
    let mut block_weight = vec![1u64; func.blocks.len()];
    for bb in &func.blocks {
        let mut mark_loop = |target: BlockId| {
            if target <= bb.id {
                for id in target..=bb.id {
                    block_weight[id] = block_weight[id].saturating_mul(16).min(1 << 20);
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

    let mut weights = vec![0u64; n_locals];
    // Track per-local block usage to determine if a local is live across any call
    let mut local_blocks: Vec<Option<Option<BlockId>>> = vec![None; n_locals]; // None=unused, Some(Some(bb))=single bb, Some(None)=multi bb
    let mut mark_bb = |lid: LocalId, bbid: BlockId| {
        local_blocks[lid] = match local_blocks[lid] {
            None => Some(Some(bbid)),
            Some(Some(prev)) if prev == bbid => Some(Some(bbid)),
            _ => Some(None),
        };
    };

    fn bump_place(
        place: &Place,
        w: u64,
        bbid: BlockId,
        weights: &mut [u64],
        reads: &mut [usize],
        local_blocks: &mut [Option<Option<BlockId>>],
        is_write: bool,
    ) {
        let mut mark = |lid: LocalId| {
            local_blocks[lid] = match local_blocks[lid] {
                None => Some(Some(bbid)),
                Some(Some(prev)) if prev == bbid => Some(Some(bbid)),
                _ => Some(None),
            };
        };
        match place {
            Place::Local(lid) => {
                weights[*lid] = weights[*lid].saturating_add(w);
                mark(*lid);
                if !is_write {
                    reads[*lid] += 1;
                }
            }
            Place::Static(_) => {}
            Place::Deref(lid) => {
                weights[*lid] = weights[*lid].saturating_add(w);
                mark(*lid);
                reads[*lid] += 1;
            }
            Place::Field { base, .. } => {
                bump_place(base, w, bbid, weights, reads, local_blocks, is_write)
            }
            Place::Index { base, index, .. } => {
                bump_place(base, w, bbid, weights, reads, local_blocks, is_write);
                bump_operand(index, w, bbid, weights, reads, local_blocks);
            }
        }
    }

    fn bump_operand(
        op: &Operand,
        w: u64,
        bbid: BlockId,
        weights: &mut [u64],
        reads: &mut [usize],
        local_blocks: &mut [Option<Option<BlockId>>],
    ) {
        match op {
            Operand::Copy(p) => bump_place(p, w, bbid, weights, reads, local_blocks, false),
            Operand::Move(lid) => {
                weights[*lid] = weights[*lid].saturating_add(w);
                local_blocks[*lid] = match local_blocks[*lid] {
                    None => Some(Some(bbid)),
                    Some(Some(prev)) if prev == bbid => Some(Some(bbid)),
                    _ => Some(None),
                };
                reads[*lid] += 1;
            }
            _ => {}
        }
    }

    for &pid in &func.params {
        mark_bb(pid, 0);
    }

    for bb in &func.blocks {
        let w = block_weight[bb.id];
        for stmt in &bb.stmts {
            match stmt {
                MirStmt::Drop { place, ty, .. } => {
                    is_leaf = false;
                    max_call_args = max_call_args.max(1);
                    if !matches!(place, Place::Local(_))
                        || matches!(ty, Type::Struct(_) | Type::Array { .. })
                    {
                        if let Some(root_lid) = direct_addr_taken_local(place) {
                            addr_taken[root_lid] = true;
                        }
                    }
                    bump_place(
                        place,
                        w,
                        bb.id,
                        &mut weights,
                        &mut local_reads,
                        &mut local_blocks,
                        false,
                    );
                }
                MirStmt::Call { dest, args, .. } => {
                    is_leaf = false;
                    max_call_args = max_call_args.max(args.len().min(6));
                    for a in args {
                        bump_operand(a, w, bb.id, &mut weights, &mut local_reads, &mut local_blocks);
                    }
                    if let Some(d) = dest {
                        weights[*d] = weights[*d].saturating_add(w);
                        local_blocks[*d] = match local_blocks[*d] {
                            None => Some(Some(bb.id)),
                            Some(Some(prev)) if prev == bb.id => Some(Some(bb.id)),
                            _ => Some(None),
                        };
                    }
                }
                MirStmt::CallIndirect {
                    dest, callee, args, ..
                } => {
                    is_leaf = false;
                    max_call_args = max_call_args.max(args.len().min(6));
                    bump_operand(callee, w, bb.id, &mut weights, &mut local_reads, &mut local_blocks);
                    for a in args {
                        bump_operand(a, w, bb.id, &mut weights, &mut local_reads, &mut local_blocks);
                    }
                    if let Some(d) = dest {
                        weights[*d] = weights[*d].saturating_add(w);
                        local_blocks[*d] = match local_blocks[*d] {
                            None => Some(Some(bb.id)),
                            Some(Some(prev)) if prev == bb.id => Some(Some(bb.id)),
                            _ => Some(None),
                        };
                    }
                }
                MirStmt::Assign(place, rval) => {
                    bump_place(
                        place,
                        w,
                        bb.id,
                        &mut weights,
                        &mut local_reads,
                        &mut local_blocks,
                        true,
                    );
                    match rval {
                        Rvalue::Use(op) | Rvalue::Unary(_, op) | Rvalue::Cast(op, _) => {
                            if let Operand::Copy(Place::Local(src)) | Operand::Move(src) = op {
                                if local_sizes[*src] > 8 {
                                    uses_rcx_special = true;
                                }
                            }
                            bump_operand(
                                op,
                                w,
                                bb.id,
                                &mut weights,
                                &mut local_reads,
                                &mut local_blocks,
                            );
                        }
                        Rvalue::BoxNew { value, .. } => {
                            is_leaf = false;
                            max_call_args = max_call_args.max(1);
                            bump_operand(
                                value,
                                w,
                                bb.id,
                                &mut weights,
                                &mut local_reads,
                                &mut local_blocks,
                            );
                        }
                        Rvalue::ArrayRepeat { value, .. } => {
                            uses_rcx_special = true;
                            bump_operand(
                                value,
                                w,
                                bb.id,
                                &mut weights,
                                &mut local_reads,
                                &mut local_blocks,
                            );
                        }
                        Rvalue::Binary(op, l, r) => {
                            if matches!(op, BinaryOp::Div | BinaryOp::Rem)
                                || (matches!(op, BinaryOp::Mul) && is_unsigned_operand(l, func))
                            {
                                uses_div = true;
                            }
                            if matches!(op, BinaryOp::Shl | BinaryOp::Shr)
                                && !matches!(r, Operand::ConstInt(_, _))
                            {
                                uses_rcx_special = true;
                            }
                            bump_operand(
                                l,
                                w,
                                bb.id,
                                &mut weights,
                                &mut local_reads,
                                &mut local_blocks,
                            );
                            bump_operand(
                                r,
                                w,
                                bb.id,
                                &mut weights,
                                &mut local_reads,
                                &mut local_blocks,
                            );
                        }
                        Rvalue::Ref { place: rp, .. } => {
                            if let Some(root) = direct_addr_taken_local(rp) {
                                addr_taken[root] = true;
                            }
                            bump_place(
                                rp,
                                w,
                                bb.id,
                                &mut weights,
                                &mut local_reads,
                                &mut local_blocks,
                                false,
                            );
                        }
                        Rvalue::StructInit { fields, .. } => {
                            for (_, fop) in fields {
                                bump_operand(
                                    fop,
                                    w,
                                    bb.id,
                                    &mut weights,
                                    &mut local_reads,
                                    &mut local_blocks,
                                );
                            }
                        }
                        Rvalue::ArrayInit { elems, .. } => {
                            for e in elems {
                                bump_operand(
                                    e,
                                    w,
                                    bb.id,
                                    &mut weights,
                                    &mut local_reads,
                                    &mut local_blocks,
                                );
                            }
                        }
                        Rvalue::SimdOp { .. } => {}
                    }
                }
                MirStmt::BoundsCheck { index, .. } => {
                    bump_operand(
                        index,
                        w,
                        bb.id,
                        &mut weights,
                        &mut local_reads,
                        &mut local_blocks,
                    );
                }
                MirStmt::SimdStore { .. } => {}
            }
        }
        match &bb.terminator {
            Terminator::Branch { cond, .. } => {
                bump_operand(
                    cond,
                    w,
                    bb.id,
                    &mut weights,
                    &mut local_reads,
                    &mut local_blocks,
                );
            }
            Terminator::Return(Some(op)) => {
                bump_operand(
                    op,
                    w,
                    bb.id,
                    &mut weights,
                    &mut local_reads,
                    &mut local_blocks,
                );
            }
            _ => {}
        }
    }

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
            if func.params.contains(&lid) {
                continue;
            }
            if let Some(Some(bbid)) = local_blocks[lid] {
                let bb = &func.blocks[bbid];
                let mut first_pos: Option<usize> = None;
                let mut last_pos: Option<usize> = None;
                let mut call_positions: Vec<usize> = Vec::new();
                let mut read_after_alloc = false;
                for (idx, stmt) in bb.stmts.iter().enumerate() {
                    let touches = stmt_mentions_local(stmt, lid);
                    if touches {
                        if first_pos.is_none() {
                            first_pos = Some(idx);
                        }
                        last_pos = Some(idx);
                    }
                    if let MirStmt::Assign(_, Rvalue::BoxNew { value, .. }) = stmt {
                        if operand_mentions_local(value, lid) {
                            // `BoxNew` calls `__ichor_alloc` BEFORE reading `value`,
                            // so `value` must survive across the allocation call.
                            read_after_alloc = true;
                        }
                    }
                    if matches!(
                        stmt,
                        MirStmt::Call { .. }
                            | MirStmt::Drop { .. }
                            | MirStmt::Assign(_, Rvalue::BoxNew { .. })
                    ) {
                        call_positions.push(idx);
                    }
                }
                let term_touches = match &bb.terminator {
                    Terminator::Branch { cond, .. } => operand_mentions_local(cond, lid),
                    Terminator::Return(Some(op)) => operand_mentions_local(op, lid),
                    _ => false,
                };
                if term_touches {
                    last_pos = Some(bb.stmts.len());
                }
                if let (Some(f), Some(l)) = (first_pos, last_pos) {
                    // A call at `c == f` defines `lid` (dest of Call), and a call at `c == l`
                    // consumes `lid` as an argument; neither requires `lid` to survive ACROSS `c`
                    // (except `BoxNew`, which evaluates `value` AFTER calling `__ichor_alloc`).
                    let crosses = read_after_alloc || call_positions.iter().any(|&c| c > f && c < l);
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
        caller_saved_pool.extend_from_slice(&[Reg::R8, Reg::R9, Reg::R10, Reg::Rdi, Reg::Rsi]);
        if !uses_div {
            caller_saved_pool.push(Reg::Rdx);
        }
        if !uses_rcx_special {
            caller_saved_pool.push(Reg::Rcx);
        }
    } else {
        // In non-leaf functions, R10 is NEVER a SysV arg reg, and any SysV arg reg
        // with index >= max_call_args is never clobbered during call arg marshaling!
        caller_saved_pool.push(Reg::R10);
        for (i, &r) in SYSV_ARG_REGS.iter().enumerate().rev() {
            if i >= max_call_args {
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
        !matches!(func.locals[lid].ty, Type::Array { .. } | Type::Struct(_))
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
        } else if !fused_cmp_local[lid] && (weights[lid] > 0 || func.params.contains(&lid)) {
            let sz = local_sizes[lid];
            total_stack += sz;
            final_locs.push(Loc::Stack(-(total_stack as i32)));
        } else {
            final_locs.push(Loc::Stack(0));
        }
    }

    let has_stack_params = func.params.len() > 6;
    let use_frame_ptr = total_stack > 0 || has_stack_params;

    let frame_size: u32 = if use_frame_ptr {
        let mut fs = (total_stack + 15) & !15;
        if !is_leaf && ((fs / 8 + callee_saved_used.len()) % 2 != 0) {
            fs += 8;
        }
        fs as u32
    } else if !is_leaf && (callee_saved_used.len() % 2 == 0) {
        8
    } else {
        0
    };

    FnLayout {
        locs: final_locs,
        local_sizes,
        callee_saved_used,
        use_frame_ptr,
        frame_size,
        local_reads,
    }
}

fn place_mentions_local(place: &Place, lid: LocalId) -> bool {
    match place {
        Place::Local(l) | Place::Deref(l) => *l == lid,
        Place::Static(_) => false,
        Place::Field { base, .. } => place_mentions_local(base, lid),
        Place::Index { base, index, .. } => {
            place_mentions_local(base, lid) || operand_mentions_local(index, lid)
        }
    }
}

fn operand_mentions_local(op: &Operand, lid: LocalId) -> bool {
    match op {
        Operand::Copy(p) => place_mentions_local(p, lid),
        Operand::Move(l) => *l == lid,
        _ => false,
    }
}

fn stmt_mentions_local(stmt: &MirStmt, lid: LocalId) -> bool {
    match stmt {
        MirStmt::Drop { place, .. } => place_mentions_local(place, lid),
        MirStmt::Call { dest, args, .. } => {
            *dest == Some(lid) || args.iter().any(|a| operand_mentions_local(a, lid))
        }
        MirStmt::CallIndirect { dest, callee, args } => {
            *dest == Some(lid)
                || operand_mentions_local(callee, lid)
                || args.iter().any(|a| operand_mentions_local(a, lid))
        }
        MirStmt::Assign(place, rval) => {
            if place_mentions_local(place, lid) {
                return true;
            }
            match rval {
                Rvalue::Use(op)
                | Rvalue::Unary(_, op)
                | Rvalue::Cast(op, _)
                | Rvalue::BoxNew { value: op, .. }
                | Rvalue::ArrayRepeat { value: op, .. } => operand_mentions_local(op, lid),
                Rvalue::Binary(_, l, r) => {
                    operand_mentions_local(l, lid) || operand_mentions_local(r, lid)
                }
                Rvalue::Ref { place: rp, .. } => place_mentions_local(rp, lid),
                Rvalue::StructInit { fields, .. } => {
                    fields.iter().any(|(_, op)| operand_mentions_local(op, lid))
                }
                Rvalue::ArrayInit { elems, .. } => {
                    elems.iter().any(|e| operand_mentions_local(e, lid))
                }
                Rvalue::SimdOp { .. } => false,
            }
        }
        MirStmt::BoundsCheck { index, .. } => operand_mentions_local(index, lid),
        MirStmt::SimdStore { .. } => false,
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
    let is_unsigned = is_unsigned_operand(lhs, func);
    if let Some(imm) = rhs_imm {
        asm.emit_alu_ri(7, lhs_reg, imm as i64);
    } else if let Some(rr) = rhs_reg {
        asm.emit_alu_rr(0x39, lhs_reg, rr);
    }
    let jcc = cmp_op_to_jcc(cmp_op, is_unsigned);
    let j_prologue = asm.emit_jcc_placeholder(jcc ^ 1);

    // Fast early return: 0 pushes, 0 pops!
    match ret_op {
        None => asm.emit_xor_r32_r32(Reg::Rax, Reg::Rax),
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
    structs: &HashMap<String, StructInfo>,
    call_fixups: &mut Vec<(usize, String)>,
    overflow_checks: bool,
) -> Result<(), Diagnostic> {
    let layout = analyze_and_allocate(func, structs);
    let shrink_target = try_emit_shrink_wrapped_entry(asm, func, &layout);
    emit_prologue(asm, &layout);

    // Move incoming SysV register arguments into their allocated locations.
    // First store stack-bound register params (so we don't clobber them), then parallel-move reg params.
    let mut reg_moves: Vec<(Reg, Reg)> = Vec::new();
    for (idx, &pid) in func.params.iter().enumerate() {
        if idx < 6 {
            let src_reg = SYSV_ARG_REGS[idx];
            match layout.locs[pid] {
                Loc::Stack(off) => {
                    asm.emit_mov_mem_r(Reg::Rbp, off, src_reg);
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
        match layout.locs[pid] {
            Loc::Reg(dst_reg) => asm.emit_mov_r_mem(dst_reg, Reg::Rbp, arg_off),
            Loc::Stack(off) => {
                asm.emit_mov_r_mem(Reg::Rax, Reg::Rbp, arg_off);
                asm.emit_mov_mem_r(Reg::Rbp, off, Reg::Rax);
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
                            let is_unsigned = is_unsigned_operand(lhs, func);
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
                structs,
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
                    emit_cmp_operands(asm, lhs, rhs, &layout, structs);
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
                    let reg = eval_operand_to_reg_or_scratch(asm, cond, Reg::Rax, &layout, structs);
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
                    emit_load_operand_into(asm, op, Reg::Rax, &layout, structs);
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

fn operand_type(op: &Operand, func: &MirFunction) -> Option<Type> {
    match op {
        Operand::ConstInt(_, ty) | Operand::ConstFloat(_, ty) => Some(ty.clone()),
        Operand::ConstBool(_) => Some(Type::Bool),
        Operand::Unit => Some(Type::Unit),
        Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => {
            func.locals.get(*lid).map(|l| l.ty.clone())
        }
        _ => None,
    }
}

fn is_unsigned_operand(op: &Operand, func: &MirFunction) -> bool {
    operand_type(op, func).is_some_and(|ty| ty.is_unsigned())
}

fn emit_cmp_operands(
    asm: &mut X64Emitter,
    lhs: &Operand,
    rhs: &Operand,
    layout: &FnLayout,
    structs: &HashMap<String, StructInfo>,
) {
    let lhs_reg = eval_operand_to_reg_or_scratch(asm, lhs, Reg::Rax, layout, structs);
    if let Some(imm) = operand_imm32(rhs) {
        asm.emit_alu_ri(7, lhs_reg, imm as i64); // cmp lhs_reg, imm
    } else {
        let rhs_reg = eval_operand_to_reg_or_scratch(asm, rhs, Reg::R11, layout, structs);
        asm.emit_alu_rr(0x39, lhs_reg, rhs_reg); // cmp lhs_reg, rhs_reg
    }
}

fn operand_imm32(op: &Operand) -> Option<i32> {
    match op {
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
    layout: &FnLayout,
    structs: &HashMap<String, StructInfo>,
) -> Reg {
    match op {
        Operand::Move(lid) | Operand::Copy(Place::Local(lid)) => {
            if let Loc::Reg(r) = layout.locs[*lid] {
                return r;
            }
        }
        _ => {}
    }
    emit_load_operand_into(asm, op, scratch, layout, structs);
    scratch
}

fn emit_stmt(
    asm: &mut X64Emitter,
    stmt: &MirStmt,
    func: &MirFunction,
    layout: &FnLayout,
    structs: &HashMap<String, StructInfo>,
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
                    emit_drop_local(asm, *lid, ty, layout, structs, call_fixups);
                }
            }
            _ => {
                emit_place_addr_into(asm, place, Reg::Rax, layout, structs);
                if *shallow {
                    asm.emit_mov_r_mem(Reg::Rdi, Reg::Rax, 0);
                    let fp = asm.emit_call_placeholder();
                    call_fixups.push((fp, "__ichor_free".into()));
                } else {
                    emit_drop_ptr_value(asm, Reg::Rax, ty, structs, call_fixups);
                }
            }
        },
        MirStmt::BoundsCheck { index, len } => {
            let idx_reg = eval_operand_to_reg_or_scratch(asm, index, Reg::Rax, layout, structs);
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
                let r = eval_operand_to_reg_or_scratch(asm, arg, Reg::Rax, layout, structs);
                asm.emit_push(r);
            }

            // Marshal first 6 args directly into SysV arg regs without push/pop!
            // Since non-leaf functions only allocate callee-saved regs (rbx, r12-r15),
            // NONE of the allocated locals live in rdi/rsi/rdx/rcx/r8/r9!
            // That means we can load each arg directly into its target SysV register!
            let reg_count = args.len().min(6);
            for (i, arg) in args.iter().take(reg_count).enumerate() {
                let target = SYSV_ARG_REGS[i];
                emit_load_operand_into(asm, arg, target, layout, structs);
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
                    Loc::Stack(off) => asm.emit_mov_mem_r(Reg::Rbp, off, Reg::Rax),
                }
            }
        }
        MirStmt::Assign(place, rval) => match rval {
            Rvalue::BoxNew { value, inner_ty } => {
                let sz = type_size_bytes(inner_ty, structs);
                // Allocate `sz` bytes via __ichor_alloc
                asm.emit_mov_r_imm64(Reg::Rdi, sz as u64);
                let fp = asm.emit_call_placeholder();
                call_fixups.push((fp, "__ichor_alloc".into()));
                // rax = newly allocated pointer
                if sz <= 8 {
                    let val_r = eval_operand_to_reg_or_scratch(asm, value, Reg::R11, layout, structs);
                    asm.emit_mov_mem_r(Reg::Rax, 0, val_r);
                } else if let Operand::Copy(Place::Local(src)) | Operand::Move(src) = value {
                    if let Loc::Stack(src_off) = layout.locs[*src] {
                        let qwords = (sz / 8) as u64;
                        asm.emit_mov_rr(Reg::Rdi, Reg::Rax);
                        asm.emit_lea_r_mem(Reg::Rsi, Reg::Rbp, src_off);
                        asm.emit_mov_r_imm64(Reg::Rcx, qwords);
                        asm.emit(&[0xFC, 0xF3, 0x48, 0xA5]); // cld; rep movsq
                        // Note: rax still holds the original pointer!
                    }
                }
                emit_store_place_reg(asm, place, Reg::Rax, layout, structs);
            }
            Rvalue::ArrayRepeat { value, len, .. } => {
                if let Place::Local(lid) = place {
                    if let Loc::Stack(off) = layout.locs[*lid] {
                        emit_load_operand_into(asm, value, Reg::Rax, layout, structs);
                        asm.emit_lea_r_mem(Reg::Rdi, Reg::Rbp, off);
                        asm.emit_mov_r_imm64(Reg::Rcx, *len as u64);
                        asm.emit(&[0xFC, 0xF3, 0x48, 0xAB]); // cld; rep stosq
                    }
                }
            }
            Rvalue::ArrayInit { elems, .. } => {
                if let Place::Local(lid) = place {
                    if let Loc::Stack(base_off) = layout.locs[*lid] {
                        for (i, e) in elems.iter().enumerate() {
                            if let Some(imm) = operand_imm32(e) {
                                asm.emit_mov_mem_imm32(Reg::Rbp, base_off + (i as i32) * 8, imm);
                            } else {
                                let r = eval_operand_to_reg_or_scratch(asm, e, Reg::Rax, layout, structs);
                                asm.emit_mov_mem_r(Reg::Rbp, base_off + (i as i32) * 8, r);
                            }
                        }
                    }
                }
            }
            Rvalue::StructInit { name, fields } => {
                if let Place::Local(lid) = place {
                    if let Loc::Stack(base_off) = layout.locs[*lid] {
                        for (fname, fop) in fields {
                            let foff = field_byte_offset(name, fname, structs) as i32;
                            if let Some(imm) = operand_imm32(fop) {
                                asm.emit_mov_mem_imm32(Reg::Rbp, base_off + foff, imm);
                            } else {
                                let r = eval_operand_to_reg_or_scratch(asm, fop, Reg::Rax, layout, structs);
                                asm.emit_mov_mem_r(Reg::Rbp, base_off + foff, r);
                            }
                        }
                    } else if let Loc::Reg(dst_reg) = layout.locs[*lid] {
                        if let Some((_, fop)) = fields.first() {
                            emit_load_operand_into(asm, fop, dst_reg, layout, structs);
                        }
                    }
                }
            }
            Rvalue::Use(Operand::Copy(Place::Local(src)))
            | Rvalue::Use(Operand::Move(src))
                if matches!(place, Place::Local(_)) && layout.local_sizes[*src] > 8 =>
            {
                if let Place::Local(dst) = place {
                    if let (Loc::Stack(dst_off), Loc::Stack(src_off)) =
                        (layout.locs[*dst], layout.locs[*src])
                    {
                        let qwords = (layout.local_sizes[*src] / 8) as u64;
                        asm.emit_lea_r_mem(Reg::Rdi, Reg::Rbp, dst_off);
                        asm.emit_lea_r_mem(Reg::Rsi, Reg::Rbp, src_off);
                        asm.emit_mov_r_imm64(Reg::Rcx, qwords);
                        asm.emit(&[0xFC, 0xF3, 0x48, 0xA5]); // cld; rep movsq
                    }
                }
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
                            structs,
                            trap_fixups,
                            overflow_checks,
                        );
                        return Ok(());
                    }
                }
                // Fast path: storing an immediate directly to an indexed array or stack slot
                if let Rvalue::Use(op) = rval {
                    if let Some(imm) = operand_imm32(op) {
                        if try_emit_store_place_imm32(asm, place, imm, layout, structs) {
                            return Ok(());
                        }
                    }
                    if let Operand::Copy(Place::Local(src_lid)) | Operand::Move(src_lid) = op {
                        if let Loc::Reg(src_reg) = layout.locs[*src_lid] {
                            emit_store_place_reg(asm, place, src_reg, layout, structs);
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
                    structs,
                    trap_fixups,
                    overflow_checks,
                );
                emit_store_place_reg(asm, place, Reg::Rax, layout, structs);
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
    structs: &HashMap<String, StructInfo>,
    call_fixups: &mut Vec<(usize, String)>,
) {
    match ty {
        Type::Box(inner) => {
            if !inner.needs_drop(structs) {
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
                emit_drop_ptr_value(asm, Reg::Rax, inner, structs, call_fixups);
                asm.emit_alu_ri(0, Reg::Rsp, 8);
                asm.emit_pop(Reg::Rdi);
                let fp = asm.emit_call_placeholder();
                call_fixups.push((fp, "__ichor_free".into()));
            }
        }
        Type::Struct(name) => {
            if let Loc::Stack(base_off) = layout.locs[lid] {
                if let Some(info) = structs.get(name) {
                    for (fname, fty) in &info.fields {
                        if fty.needs_drop(structs) {
                            let foff = field_byte_offset(name, fname, structs) as i32;
                            asm.emit_lea_r_mem(Reg::Rax, Reg::Rbp, base_off + foff);
                            emit_drop_ptr_value(asm, Reg::Rax, fty, structs, call_fixups);
                        }
                    }
                }
            }
        }
        Type::Array { elem, len } => {
            if elem.needs_drop(structs) {
                if let Loc::Stack(base_off) = layout.locs[lid] {
                    let elem_sz = type_size_bytes(elem, structs) as i32;
                    for i in 0..*len {
                        let eoff = (i as i32) * elem_sz;
                        asm.emit_lea_r_mem(Reg::Rax, Reg::Rbp, base_off + eoff);
                        emit_drop_ptr_value(asm, Reg::Rax, elem, structs, call_fixups);
                    }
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
    structs: &HashMap<String, StructInfo>,
    call_fixups: &mut Vec<(usize, String)>,
) {
    match ty {
        Type::Box(inner) => {
            // [addr_reg] holds the heap pointer
            asm.emit_mov_r_mem(Reg::Rdi, addr_reg, 0);
            if inner.needs_drop(structs) {
                asm.emit_push(Reg::Rdi);
                asm.emit_alu_ri(5, Reg::Rsp, 8);
                emit_drop_ptr_value(asm, Reg::Rdi, inner, structs, call_fixups);
                asm.emit_alu_ri(0, Reg::Rsp, 8);
                asm.emit_pop(Reg::Rdi);
            }
            let fp = asm.emit_call_placeholder();
            call_fixups.push((fp, "__ichor_free".into()));
        }
        Type::Struct(name) => {
            if let Some(info) = structs.get(name) {
                for (fname, fty) in &info.fields {
                    if fty.needs_drop(structs) {
                        let foff = field_byte_offset(name, fname, structs) as i32;
                        asm.emit_push(addr_reg);
                        asm.emit_alu_ri(5, Reg::Rsp, 8);
                        if foff > 0 {
                            asm.emit_lea_r_mem(Reg::Rax, addr_reg, foff);
                        } else {
                            asm.emit_mov_rr(Reg::Rax, addr_reg);
                        }
                        emit_drop_ptr_value(asm, Reg::Rax, fty, structs, call_fixups);
                        asm.emit_alu_ri(0, Reg::Rsp, 8);
                        asm.emit_pop(addr_reg);
                    }
                }
            }
        }
        Type::Array { elem, len } => {
            if elem.needs_drop(structs) {
                let elem_sz = type_size_bytes(elem, structs) as i32;
                for i in 0..*len {
                    let eoff = (i as i32) * elem_sz;
                    asm.emit_push(addr_reg);
                    asm.emit_alu_ri(5, Reg::Rsp, 8);
                    if eoff > 0 {
                        asm.emit_lea_r_mem(Reg::Rax, addr_reg, eoff);
                    } else {
                        asm.emit_mov_rr(Reg::Rax, addr_reg);
                    }
                    emit_drop_ptr_value(asm, Reg::Rax, elem, structs, call_fixups);
                    asm.emit_alu_ri(0, Reg::Rsp, 8);
                    asm.emit_pop(addr_reg);
                }
            }
        }
        _ => {}
    }
}

/// Evaluates `rval` directly into `dst` (which may be a local's register or `Reg::Rax`).
fn emit_rvalue_into(
    asm: &mut X64Emitter,
    rval: &Rvalue,
    dst: Reg,
    func: &MirFunction,
    layout: &FnLayout,
    structs: &HashMap<String, StructInfo>,
    trap_fixups: &mut Vec<usize>,
    overflow_checks: bool,
) {
    match rval {
        Rvalue::Use(op) => {
            emit_load_operand_into(asm, op, dst, layout, structs);
        }
        Rvalue::Cast(op, target_ty) => {
            emit_load_operand_into(asm, op, dst, layout, structs);
            match target_ty {
                Type::I32 => asm.emit_movsxd_rr(dst, dst),
                Type::U32 => asm.emit_mov_r32_r32(dst, dst),
                _ => {}
            }
        }
        Rvalue::Unary(op, inner) => {
            emit_load_operand_into(asm, inner, dst, layout, structs);
            match op {
                UnaryOp::Neg => {
                    asm.emit_neg_r(dst);
                    if overflow_checks {
                        let jcc = if is_unsigned_operand(inner, func) {
                            0x82 // jc (CF=1 iff operand != 0)
                        } else {
                            0x80 // jo (OF=1 iff operand == i64::MIN)
                        };
                        trap_fixups.push(asm.emit_jcc_placeholder(jcc));
                    }
                }
                UnaryOp::Not => asm.emit_alu_ri(6, dst, 1), // xor dst, 1
                UnaryOp::BitNot => asm.emit_alu_ri(6, dst, -1), // xor dst, -1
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
                structs,
                trap_fixups,
                overflow_checks,
            );
        }
        Rvalue::Ref { place, .. } => {
            emit_place_addr_into(asm, place, dst, layout, structs);
        }
        _ => {
            asm.emit_xor_r32_r32(dst, dst);
        }
    }
}

fn operand_is_reg(op: &Operand, reg: Reg, layout: &FnLayout) -> bool {
    matches!(op, Operand::Copy(Place::Local(l)) | Operand::Move(l) if layout.locs[*l] == Loc::Reg(reg))
}

fn emit_binary_into(
    asm: &mut X64Emitter,
    op: BinaryOp,
    lhs: &Operand,
    rhs: &Operand,
    dst: Reg,
    func: &MirFunction,
    layout: &FnLayout,
    structs: &HashMap<String, StructInfo>,
    trap_fixups: &mut Vec<usize>,
    overflow_checks: bool,
) {
    let is_unsigned = is_unsigned_operand(lhs, func);

    // Special case: unsigned Mul with overflow checks uses one-operand `mul r64` (rdx:rax = rax * r64, sets CF/OF if rdx != 0)
    if overflow_checks && is_unsigned && matches!(op, BinaryOp::Mul) {
        emit_load_operand_into(asm, rhs, Reg::R11, layout, structs);
        emit_load_operand_into(asm, lhs, Reg::Rax, layout, structs);
        asm.emit_mul_r(Reg::R11);
        trap_fixups.push(asm.emit_jcc_placeholder(0x82)); // jc trap_ud2
        asm.emit_mov_rr(dst, Reg::Rax);
        return;
    }

    // Special case: imul dst, lhs, imm32 (3-operand non-destructive multiply!)
    if matches!(op, BinaryOp::Mul) {
        if let Some(imm) = operand_imm32(rhs) {
            if !overflow_checks && imm > 1 && (imm as u32).is_power_of_two() {
                emit_load_operand_into(asm, lhs, dst, layout, structs);
                asm.emit_shift_ri(4, dst, imm.trailing_zeros() as u8);
                return;
            }
            let lhs_r = eval_operand_to_reg_or_scratch(asm, lhs, Reg::Rax, layout, structs);
            asm.emit_imul_rri(dst, lhs_r, imm as i64);
            if overflow_checks {
                trap_fixups.push(asm.emit_jcc_placeholder(0x80)); // jo trap_ud2
            }
            return;
        }
        if let Some(imm) = operand_imm32(lhs) {
            if !overflow_checks && imm > 1 && (imm as u32).is_power_of_two() {
                emit_load_operand_into(asm, rhs, dst, layout, structs);
                asm.emit_shift_ri(4, dst, imm.trailing_zeros() as u8);
                return;
            }
            let rhs_r = eval_operand_to_reg_or_scratch(asm, rhs, Reg::Rax, layout, structs);
            asm.emit_imul_rri(dst, rhs_r, imm as i64);
            if overflow_checks {
                trap_fixups.push(asm.emit_jcc_placeholder(0x80)); // jo trap_ud2
            }
            return;
        }
    }

    // Special case: comparisons (materialized boolean)
    if is_comparison_op(op) {
        emit_cmp_operands(asm, lhs, rhs, layout, structs);
        let setcc = cmp_op_to_jcc(op, is_unsigned) + 0x10;
        asm.emit_setcc_movzx(setcc, dst);
        return;
    }

    // Special case: Div / Rem (uses rax:rdx)
    if matches!(op, BinaryOp::Div | BinaryOp::Rem) {
        // Strength reduction for unsigned power-of-two div/rem
        if is_unsigned {
            if let Operand::ConstInt(v, _) = rhs {
                let u = *v as u64;
                if u > 0 && u.is_power_of_two() {
                    emit_load_operand_into(asm, lhs, dst, layout, structs);
                    if matches!(op, BinaryOp::Div) {
                        asm.emit_shift_ri(5, dst, u.trailing_zeros() as u8); // shr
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
        emit_load_operand_into(asm, rhs, Reg::R11, layout, structs);
        emit_load_operand_into(asm, lhs, Reg::Rax, layout, structs);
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
        let is_32bit = matches!(operand_type(lhs, func), Some(Type::I32 | Type::U32));
        let ext = match (op, is_unsigned) {
            (BinaryOp::Shl, _) => 4,       // shl
            (BinaryOp::Shr, true) => 5,    // shr
            (BinaryOp::Shr, false) => 7,   // sar
            _ => unreachable!(),
        };
        if let Operand::ConstInt(sh, _) = rhs {
            emit_load_operand_into(asm, lhs, dst, layout, structs);
            if is_32bit {
                let sh32 = (*sh as u8) & 31;
                if sh32 != 0 {
                    asm.emit_shift_ri32(ext, dst, sh32);
                }
                if is_unsigned {
                    if sh32 == 0 {
                        asm.emit_mov_r32_r32(dst, dst);
                    }
                } else {
                    asm.emit_movsxd_rr(dst, dst);
                }
            } else {
                asm.emit_shift_ri(ext, dst, (*sh as u8) & 63);
            }
            return;
        }
        // Variable shift: load rhs into Rcx first if dst might alias rhs
        let tmp_dst = if dst == Reg::Rcx { Reg::Rax } else { dst };
        if operand_is_reg(rhs, tmp_dst, layout) {
            emit_load_operand_into(asm, rhs, Reg::Rcx, layout, structs);
            emit_load_operand_into(asm, lhs, tmp_dst, layout, structs);
        } else {
            emit_load_operand_into(asm, lhs, tmp_dst, layout, structs);
            emit_load_operand_into(asm, rhs, Reg::Rcx, layout, structs);
        }
        if is_32bit {
            asm.emit_shift_rcl32(ext, tmp_dst);
            if is_unsigned {
                // Ensure upper 32 bits are cleared even when (cl & 31) == 0.
                asm.emit_mov_r32_r32(tmp_dst, tmp_dst);
            } else {
                asm.emit_movsxd_rr(tmp_dst, tmp_dst);
            }
        } else {
            asm.emit_shift_rcl(ext, tmp_dst);
        }
        asm.emit_mov_rr(dst, tmp_dst);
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
            // Fast 1-instruction `lea dst, [lhs + imm]` when lhs != dst and op is Add/Sub!
            // Disabled when overflow_checks is enabled because `lea` does not update OF/CF.
            if !overflow_checks && matches!(op, BinaryOp::Add | BinaryOp::Sub) {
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
            emit_load_operand_into(asm, lhs, dst, layout, structs);
            asm.emit_alu_ri(ext, dst, imm as i64);
            check_add_sub_ovf(asm, trap_fixups);
            return;
        }
        // Commutative: imm on lhs
        if matches!(
            op,
            BinaryOp::Add | BinaryOp::BitAnd | BinaryOp::And | BinaryOp::BitOr | BinaryOp::Or | BinaryOp::BitXor
        ) {
            if let Some(imm) = operand_imm32(lhs) {
                emit_load_operand_into(asm, rhs, dst, layout, structs);
                asm.emit_alu_ri(ext, dst, imm as i64);
                check_add_sub_ovf(asm, trap_fixups);
                return;
            }
        }

        // General register-register ALU:
        // Be careful if `rhs` lives in `dst` (and `lhs` does not)!
        if operand_is_reg(rhs, dst, layout) && !operand_is_reg(lhs, dst, layout) {
            if matches!(
                op,
                BinaryOp::Add | BinaryOp::BitAnd | BinaryOp::And | BinaryOp::BitOr | BinaryOp::Or | BinaryOp::BitXor
            ) {
                // Commutative! Just apply lhs onto dst!
                let lhs_r = eval_operand_to_reg_or_scratch(asm, lhs, Reg::R11, layout, structs);
                asm.emit_alu_rr(rr_op, dst, lhs_r);
                check_add_sub_ovf(asm, trap_fixups);
                return;
            } else {
                // Non-commutative (Sub): compute in Rax then move to dst
                emit_load_operand_into(asm, lhs, Reg::Rax, layout, structs);
                asm.emit_alu_rr(rr_op, Reg::Rax, dst);
                check_add_sub_ovf(asm, trap_fixups);
                asm.emit_mov_rr(dst, Reg::Rax);
                return;
            }
        }

        // Otherwise load lhs into dst, then op with rhs (in its reg or R11)
        emit_load_operand_into(asm, lhs, dst, layout, structs);
        let rhs_r = eval_operand_to_reg_or_scratch(asm, rhs, Reg::R11, layout, structs);
        asm.emit_alu_rr(rr_op, dst, rhs_r);
        check_add_sub_ovf(asm, trap_fixups);
        return;
    }

    // Mul register-register (signed, or unsigned without overflow_checks)
    if matches!(op, BinaryOp::Mul) {
        if operand_is_reg(rhs, dst, layout) && !operand_is_reg(lhs, dst, layout) {
            let lhs_r = eval_operand_to_reg_or_scratch(asm, lhs, Reg::R11, layout, structs);
            asm.emit_imul_rr(dst, lhs_r);
        } else {
            emit_load_operand_into(asm, lhs, dst, layout, structs);
            let rhs_r = eval_operand_to_reg_or_scratch(asm, rhs, Reg::R11, layout, structs);
            asm.emit_imul_rr(dst, rhs_r);
        }
        if overflow_checks {
            trap_fixups.push(asm.emit_jcc_placeholder(0x80)); // jo trap_ud2
        }
    }
}

/// Attempts to recognize direct indexed/local memory addressing for 1-instruction load/store.
enum DirectAddr {
    BaseDisp(Reg, i32),
    BaseIdx8Disp(Reg, Reg, i32),
}

fn try_resolve_direct_addr(
    asm: &mut X64Emitter,
    place: &Place,
    idx_scratch: Reg,
    layout: &FnLayout,
    structs: &HashMap<String, StructInfo>,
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
            let foff = field_byte_offset(struct_name, field, structs) as i32;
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
            // Fast path 1: local stack array `arr[i]`
            if !*through_ptr {
                if let Place::Local(lid) = base.as_ref() {
                    if let Loc::Stack(base_off) = layout.locs[*lid] {
                        if let Operand::ConstInt(k, _) = index.as_ref() {
                            if let Some(byte_off) = k.checked_mul(8) {
                                if let Some(total) = (base_off as i64).checked_add(byte_off) {
                                    if total >= i32::MIN as i64 && total <= i32::MAX as i64 {
                                        return Some(DirectAddr::BaseDisp(Reg::Rbp, total as i32));
                                    }
                                }
                            }
                        }
                        let idx_r =
                            eval_operand_to_reg_or_scratch(asm, index, idx_scratch, layout, structs);
                        return Some(DirectAddr::BaseIdx8Disp(Reg::Rbp, idx_r, base_off));
                    }
                }
            } else {
                // Fast path 2: pointer/ref to array `arr_ref[i]` where `arr_ref` is in a register!
                if let Place::Local(lid) = base.as_ref() {
                    if let Loc::Reg(ptr_r) = layout.locs[*lid] {
                        if let Operand::ConstInt(k, _) = index.as_ref() {
                            if let Some(byte_off) = k.checked_mul(8) {
                                if byte_off >= i32::MIN as i64 && byte_off <= i32::MAX as i64 {
                                    return Some(DirectAddr::BaseDisp(ptr_r, byte_off as i32));
                                }
                            }
                        }
                        let idx_r =
                            eval_operand_to_reg_or_scratch(asm, index, idx_scratch, layout, structs);
                        return Some(DirectAddr::BaseIdx8Disp(ptr_r, idx_r, 0));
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
    layout: &FnLayout,
    structs: &HashMap<String, StructInfo>,
) -> bool {
    if let Some(addr) = try_resolve_direct_addr(asm, place, Reg::R11, layout, structs) {
        match addr {
            DirectAddr::BaseDisp(base, disp) => asm.emit_mov_mem_imm32(base, disp, imm),
            DirectAddr::BaseIdx8Disp(base, idx, disp) => {
                asm.emit_mov_sib8_imm32(base, idx, disp, imm)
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
    layout: &FnLayout,
    structs: &HashMap<String, StructInfo>,
) {
    if let Some(addr) = try_resolve_direct_addr(asm, place, Reg::R11, layout, structs) {
        match addr {
            DirectAddr::BaseDisp(base, 0) => asm.emit_mov_rr(dst, base),
            DirectAddr::BaseDisp(base, disp) => asm.emit_lea_r_mem(dst, base, disp),
            DirectAddr::BaseIdx8Disp(base, idx, disp) => asm.emit_lea_r_sib8(dst, base, idx, disp),
        }
        return;
    }

    match place {
        Place::Local(lid) => match layout.locs[*lid] {
            Loc::Stack(off) => asm.emit_lea_r_mem(dst, Reg::Rbp, off),
            Loc::Reg(_) => unreachable!("address-taken local must be on stack"),
        },
        Place::Static(_) => {
            unreachable!("statics are lowered by C backend")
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
            emit_place_addr_into(asm, base, dst, layout, structs);
            if *through_ptr {
                asm.emit_mov_r_mem(dst, dst, 0);
            }
            let foff = field_byte_offset(struct_name, field, structs) as i32;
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
            emit_place_addr_into(asm, base, dst, layout, structs);
            if *through_ptr {
                asm.emit_mov_r_mem(dst, dst, 0);
            }
            // Avoid clobbering dst when evaluating index
            if dst == Reg::R11 {
                asm.emit_push(dst);
                let idx_r = eval_operand_to_reg_or_scratch(asm, index, Reg::Rax, layout, structs);
                asm.emit_pop(Reg::R11);
                asm.emit_lea_r_sib8(dst, Reg::R11, idx_r, 0);
            } else {
                let idx_r = eval_operand_to_reg_or_scratch(asm, index, Reg::R11, layout, structs);
                asm.emit_lea_r_sib8(dst, dst, idx_r, 0);
            }
        }
    }
}

fn emit_load_operand_into(
    asm: &mut X64Emitter,
    op: &Operand,
    dst: Reg,
    layout: &FnLayout,
    structs: &HashMap<String, StructInfo>,
) {
    match op {
        Operand::ConstInt(v, _) => asm.emit_mov_r_imm64(dst, *v as u64),
        Operand::ConstBool(b) => asm.emit_mov_r_imm64(dst, if *b { 1 } else { 0 }),
        Operand::Unit
        | Operand::ConstFloat(_, _)
        | Operand::ConstStr(_)
        | Operand::ConstCStr(_)
        | Operand::FnAddr(_) => asm.emit_xor_r32_r32(dst, dst),
        Operand::Move(lid) | Operand::Copy(Place::Local(lid)) => match layout.locs[*lid] {
            Loc::Reg(r) => asm.emit_mov_rr(dst, r),
            Loc::Stack(off) => asm.emit_mov_r_mem(dst, Reg::Rbp, off),
        },
        Operand::Copy(place) => {
            if let Some(addr) = try_resolve_direct_addr(asm, place, Reg::R11, layout, structs) {
                match addr {
                    DirectAddr::BaseDisp(base, disp) => asm.emit_mov_r_mem(dst, base, disp),
                    DirectAddr::BaseIdx8Disp(base, idx, disp) => {
                        asm.emit_mov_r_sib8(dst, base, idx, disp)
                    }
                }
            } else {
                emit_place_addr_into(asm, place, dst, layout, structs);
                asm.emit_mov_r_mem(dst, dst, 0);
            }
        }
    }
}

fn emit_store_place_reg(
    asm: &mut X64Emitter,
    place: &Place,
    val_reg: Reg,
    layout: &FnLayout,
    structs: &HashMap<String, StructInfo>,
) {
    if let Place::Local(lid) = place {
        match layout.locs[*lid] {
            Loc::Reg(r) => asm.emit_mov_rr(r, val_reg),
            Loc::Stack(off) => asm.emit_mov_mem_r(Reg::Rbp, off, val_reg),
        }
        return;
    }

    let idx_scratch = if val_reg == Reg::R11 {
        Reg::Rax
    } else {
        Reg::R11
    };
    if let Some(addr) = try_resolve_direct_addr(asm, place, idx_scratch, layout, structs) {
        match addr {
            DirectAddr::BaseDisp(base, disp) => asm.emit_mov_mem_r(base, disp, val_reg),
            DirectAddr::BaseIdx8Disp(base, idx, disp) => {
                asm.emit_mov_sib8_r(base, idx, disp, val_reg)
            }
        }
        return;
    }

    // General fallback: push val_reg, compute address into Rax, pop into R11, store [Rax], R11
    asm.emit_push(val_reg);
    emit_place_addr_into(asm, place, Reg::Rax, layout, structs);
    asm.emit_pop(Reg::R11);
    asm.emit_mov_mem_r(Reg::Rax, 0, Reg::R11);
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

    fn emit_imul_rr(&mut self, dst: Reg, src: Reg) {
        self.emit(&[
            rex(true, dst.hi(), 0, src.hi()),
            0x0F,
            0xAF,
            0xC0 | (dst.lo() << 3) | src.lo(),
        ]);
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
            self.emit(&[rex(false, 0, 0, dst.hi())]);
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
            self.emit(&[rex(false, 0, 0, dst.hi())]);
        }
        self.emit(&[0xD3, 0xC0 | (ext << 3) | dst.lo()]);
    }

    fn emit_movsxd_rr(&mut self, dst: Reg, src: Reg) {
        self.emit(&[
            rex(true, dst.hi(), 0, src.hi()),
            0x63,
            0xC0 | (dst.lo() << 3) | src.lo(),
        ]);
    }

    fn emit_mov_r32_r32(&mut self, dst: Reg, src: Reg) {
        if dst.hi() != 0 || src.hi() != 0 {
            self.emit(&[rex(false, src.hi(), 0, dst.hi())]);
        }
        self.emit(&[0x89, 0xC0 | (src.lo() << 3) | dst.lo()]);
    }

    fn emit_neg_r(&mut self, dst: Reg) {
        self.emit(&[rex(true, 0, 0, dst.hi()), 0xF7, 0xD8 | dst.lo()]);
    }

    fn emit_idiv_r(&mut self, divisor: Reg) {
        self.emit(&[rex(true, 0, 0, divisor.hi()), 0xF7, 0xF8 | divisor.lo()]);
    }

    fn emit_div_r(&mut self, divisor: Reg) {
        self.emit(&[rex(true, 0, 0, divisor.hi()), 0xF7, 0xF0 | divisor.lo()]);
    }

    fn emit_mul_r(&mut self, factor: Reg) {
        self.emit(&[rex(true, 0, 0, factor.hi()), 0xF7, 0xE0 | factor.lo()]);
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

    fn emit_modrm_sib8(&mut self, reg_lo: u8, base: Reg, idx: Reg, disp: i32) {
        debug_assert_ne!(idx, Reg::Rsp);
        let b_lo = base.lo();
        let sib = (3 << 6) | (idx.lo() << 3) | b_lo;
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

    fn emit_mov_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.emit(&[rex(true, src.hi(), 0, base.hi()), 0x89]);
        self.emit_modrm_disp(src.lo(), base, disp);
    }

    fn emit_mov_mem_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        self.emit(&[rex(true, 0, 0, base.hi()), 0xC7]);
        self.emit_modrm_disp(0, base, disp);
        self.emit_i32(imm);
    }

    fn emit_cmp_r_mem(&mut self, reg: Reg, base: Reg, disp: i32) {
        self.emit(&[rex(true, reg.hi(), 0, base.hi()), 0x3B]);
        self.emit_modrm_disp(reg.lo(), base, disp);
    }

    fn emit_lea_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.emit(&[rex(true, dst.hi(), 0, base.hi()), 0x8D]);
        self.emit_modrm_disp(dst.lo(), base, disp);
    }

    fn emit_mov_r_sib8(&mut self, dst: Reg, base: Reg, idx: Reg, disp: i32) {
        self.emit(&[rex(true, dst.hi(), idx.hi(), base.hi()), 0x8B]);
        self.emit_modrm_sib8(dst.lo(), base, idx, disp);
    }

    fn emit_mov_sib8_r(&mut self, base: Reg, idx: Reg, disp: i32, src: Reg) {
        self.emit(&[rex(true, src.hi(), idx.hi(), base.hi()), 0x89]);
        self.emit_modrm_sib8(src.lo(), base, idx, disp);
    }

    fn emit_mov_sib8_imm32(&mut self, base: Reg, idx: Reg, disp: i32, imm: i32) {
        self.emit(&[rex(true, 0, idx.hi(), base.hi()), 0xC7]);
        self.emit_modrm_sib8(0, base, idx, disp);
        self.emit_i32(imm);
    }

    fn emit_lea_r_sib8(&mut self, dst: Reg, base: Reg, idx: Reg, disp: i32) {
        self.emit(&[rex(true, dst.hi(), idx.hi(), base.hi()), 0x8D]);
        self.emit_modrm_sib8(dst.lo(), base, idx, disp);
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
}
