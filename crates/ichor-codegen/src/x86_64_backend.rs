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

/// Returns true if the direct x86_64 ELF64 backend can natively compile this MIR program.
pub fn supports_program(mir: &MirProgram) -> bool {
    if !cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        return false;
    }
    for func in &mir.functions {
        if !supports_type(&func.return_type) {
            return false;
        }
        for l in &func.locals {
            if !supports_type(&l.ty) {
                return false;
            }
        }
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    MirStmt::Drop(_) => return false,
                    MirStmt::Call { callee, .. } => {
                        if matches!(
                            callee.as_str(),
                            "print_f64"
                                | "println_f64"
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
                        ) {
                            return false;
                        }
                    }
                    MirStmt::Assign(_, rval) => {
                        if matches!(rval, Rvalue::BoxNew { .. }) {
                            return false;
                        }
                    }
                }
            }
        }
    }
    true
}

fn supports_type(ty: &Type) -> bool {
    match ty {
        Type::I64 | Type::I32 | Type::U64 | Type::Bool | Type::Unit => true,
        Type::Ref { inner, .. } => supports_type(inner),
        Type::Array { elem, .. } => matches!(
            elem.as_ref(),
            Type::I64 | Type::I32 | Type::U64 | Type::Bool
        ),
        Type::Struct(_) => true,
        Type::F64 | Type::Box(_) => false,
    }
}

/// Directly compiles Ichor MIR to a standalone static Linux x86_64 ELF64 executable
/// in memory with zero external assembler, linker, or disk I/O.
pub fn emit_elf64_bytes(mir: &MirProgram) -> Result<Vec<u8>, Diagnostic> {
    if !supports_program(mir) {
        return Err(Diagnostic::error(
            "E0410",
            "program uses features (e.g. f64 or Box<T>) not yet supported by the direct x86_64 backend; use `--backend=c`",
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

    let mut asm = X64Emitter::new();

    // 1. Emit _start entry stub
    let main_call_fixup = asm.emit_call_placeholder();
    if main_fn.return_type == Type::Unit {
        // xor rdi, rdi
        asm.emit(&[0x48, 0x31, 0xFF]);
    } else {
        // mov rdi, rax
        asm.emit(&[0x48, 0x89, 0xC7]);
    }
    // mov rax, 60 (sys_exit); syscall
    asm.emit_mov_rax_imm64(60);
    asm.emit(&[0x0F, 0x05]);

    // 2. Emit built-in print runtime routines
    let rt_print_i64 = asm.pos();
    emit_rt_print_i64(&mut asm, false);
    let rt_println_i64 = asm.pos();
    emit_rt_print_i64(&mut asm, true);
    let rt_print_bool = asm.pos();
    emit_rt_print_bool(&mut asm, false);
    let rt_println_bool = asm.pos();
    emit_rt_print_bool(&mut asm, true);

    // 3. Emit all user functions and record their offsets
    let mut fn_offsets: HashMap<String, usize> = HashMap::new();
    fn_offsets.insert("print_i64".into(), rt_print_i64);
    fn_offsets.insert("println_i64".into(), rt_println_i64);
    fn_offsets.insert("print_bool".into(), rt_print_bool);
    fn_offsets.insert("println_bool".into(), rt_println_bool);

    let mut call_fixups: Vec<(usize, String)> = Vec::new();
    call_fixups.push((main_call_fixup, "main".into()));

    for func in &mir.functions {
        let off = asm.pos();
        fn_offsets.insert(func.name.clone(), off);
        emit_function(&mut asm, func, &struct_map, &mut call_fixups)?;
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

    // 5. Wrap machine code in a minimal static ELF64 executable
    Ok(build_elf64(&asm.code))
}

/// Directly compiles Ichor MIR to a standalone static Linux x86_64 ELF64 executable
/// with zero external assembler or linker invocations.
pub fn compile_elf64(mir: &MirProgram, output_path: &Path) -> Result<(), Diagnostic> {
    let elf_bytes = emit_elf64_bytes(mir)?;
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

fn emit_function(
    asm: &mut X64Emitter,
    func: &MirFunction,
    structs: &HashMap<String, StructInfo>,
    call_fixups: &mut Vec<(usize, String)>,
) -> Result<(), Diagnostic> {
    // Assign stack offsets for every local (distance below rbp)
    let mut local_offsets: Vec<i32> = Vec::with_capacity(func.locals.len());
    let mut local_sizes: Vec<usize> = Vec::with_capacity(func.locals.len());
    let mut total_stack: usize = 0;
    for decl in &func.locals {
        let sz = type_size_bytes(&decl.ty, structs);
        total_stack += sz;
        local_offsets.push(-(total_stack as i32));
        local_sizes.push(sz);
    }
    // 16-byte align stack frame
    let frame_size = ((total_stack + 15) & !15) as u32;

    // Prologue: push rbp; mov rbp, rsp; sub rsp, frame_size
    asm.emit(&[0x55, 0x48, 0x89, 0xE5]);
    if frame_size > 0 {
        asm.emit(&[0x48, 0x81, 0xEC]);
        asm.emit_u32(frame_size);
    }

    // Spill incoming arguments from SysV registers (rdi, rsi, rdx, rcx, r8, r9) or stack
    for (idx, &pid) in func.params.iter().enumerate() {
        let off = local_offsets[pid];
        match idx {
            0 => asm.emit_store_rbp_disp32_reg(off, Reg::Rdi),
            1 => asm.emit_store_rbp_disp32_reg(off, Reg::Rsi),
            2 => asm.emit_store_rbp_disp32_reg(off, Reg::Rdx),
            3 => asm.emit_store_rbp_disp32_reg(off, Reg::Rcx),
            4 => asm.emit_store_rbp_disp32_reg(off, Reg::R8),
            5 => asm.emit_store_rbp_disp32_reg(off, Reg::R9),
            n => {
                // Load from [rbp + 16 + (n-6)*8] into rax, then store
                let arg_off = 16 + ((n - 6) as i32) * 8;
                asm.emit_load_rbp_disp32_rax(arg_off);
                asm.emit_store_rbp_disp32_reg(off, Reg::Rax);
            }
        }
    }

    let mut bb_offsets: Vec<usize> = vec![0; func.blocks.len()];
    let mut jmp_fixups: Vec<(usize, BlockId)> = Vec::new();

    for bb in &func.blocks {
        bb_offsets[bb.id] = asm.pos();
        for stmt in &bb.stmts {
            emit_stmt(
                asm,
                stmt,
                func,
                &local_offsets,
                &local_sizes,
                structs,
                call_fixups,
            )?;
        }
        match &bb.terminator {
            Terminator::Goto(target) => {
                let fp = asm.emit_jmp_placeholder();
                jmp_fixups.push((fp, *target));
            }
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => {
                emit_load_operand_rax(asm, cond, &local_offsets, structs);
                // test rax, rax
                asm.emit(&[0x48, 0x85, 0xC0]);
                // jne then_bb
                let then_fp = asm.emit_jne_placeholder();
                jmp_fixups.push((then_fp, *then_bb));
                // jmp else_bb
                let else_fp = asm.emit_jmp_placeholder();
                jmp_fixups.push((else_fp, *else_bb));
            }
            Terminator::Return(opt) => {
                if let Some(op) = opt {
                    emit_load_operand_rax(asm, op, &local_offsets, structs);
                } else {
                    // xor rax, rax
                    asm.emit(&[0x48, 0x31, 0xC0]);
                }
                // Epilogue: mov rsp, rbp; pop rbp; ret
                asm.emit(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]);
            }
            Terminator::Unreachable => {
                // Epilogue fallback
                asm.emit(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]);
            }
        }
    }

    for (fp, target_bb) in jmp_fixups {
        asm.patch_rel32(fp, bb_offsets[target_bb]);
    }

    Ok(())
}

fn emit_stmt(
    asm: &mut X64Emitter,
    stmt: &MirStmt,
    func: &MirFunction,
    local_offsets: &[i32],
    local_sizes: &[usize],
    structs: &HashMap<String, StructInfo>,
    call_fixups: &mut Vec<(usize, String)>,
) -> Result<(), Diagnostic> {
    match stmt {
        MirStmt::Drop(_) => {}
        MirStmt::Call { dest, callee, args } => {
            // Evaluate all arguments and push onto stack, then pop into SysV arg registers
            let extra_stack = args.len().saturating_sub(6);
            // Push extra stack args in reverse order first
            for arg in args.iter().skip(6).rev() {
                emit_load_operand_rax(asm, arg, local_offsets, structs);
                asm.emit(&[0x50]); // push rax
            }
            // Evaluate first 6 args and push them temporarily
            let reg_count = args.len().min(6);
            for arg in args.iter().take(reg_count) {
                emit_load_operand_rax(asm, arg, local_offsets, structs);
                asm.emit(&[0x50]); // push rax
            }
            // Pop into registers in reverse order
            for i in (0..reg_count).rev() {
                match i {
                    0 => asm.emit(&[0x5F]),       // pop rdi
                    1 => asm.emit(&[0x5E]),       // pop rsi
                    2 => asm.emit(&[0x5A]),       // pop rdx
                    3 => asm.emit(&[0x59]),       // pop rcx
                    4 => asm.emit(&[0x41, 0x58]), // pop r8
                    5 => asm.emit(&[0x41, 0x59]), // pop r9
                    _ => unreachable!(),
                }
            }
            let fp = asm.emit_call_placeholder();
            call_fixups.push((fp, callee.clone()));
            if extra_stack > 0 {
                // add rsp, extra_stack * 8
                asm.emit(&[0x48, 0x81, 0xC4]);
                asm.emit_u32((extra_stack * 8) as u32);
            }
            if let Some(d) = dest {
                asm.emit_store_rbp_disp32_reg(local_offsets[*d], Reg::Rax);
            }
        }
        MirStmt::Assign(place, rval) => match rval {
            Rvalue::ArrayRepeat { value, len, .. } => {
                // Place must be a local array
                if let Place::Local(lid) = place {
                    emit_load_operand_rax(asm, value, local_offsets, structs);
                    // lea rdi, [rbp + off]
                    asm.emit_lea_rbp_disp32(local_offsets[*lid], Reg::Rdi);
                    // mov rcx, len
                    asm.emit_mov_rcx_imm64(*len as u64);
                    // cld; rep stosq
                    asm.emit(&[0xFC, 0xF3, 0x48, 0xAB]);
                }
            }
            Rvalue::ArrayInit { elems, .. } => {
                if let Place::Local(lid) = place {
                    let base_off = local_offsets[*lid];
                    for (i, e) in elems.iter().enumerate() {
                        emit_load_operand_rax(asm, e, local_offsets, structs);
                        asm.emit_store_rbp_disp32_reg(base_off + (i as i32) * 8, Reg::Rax);
                    }
                }
            }
            Rvalue::StructInit { name, fields } => {
                if let Place::Local(lid) = place {
                    let base_off = local_offsets[*lid];
                    for (fname, fop) in fields {
                        let foff = field_byte_offset(name, fname, structs) as i32;
                        emit_load_operand_rax(asm, fop, local_offsets, structs);
                        asm.emit_store_rbp_disp32_reg(base_off + foff, Reg::Rax);
                    }
                }
            }
            Rvalue::Use(Operand::Copy(Place::Local(src)))
            | Rvalue::Use(Operand::Move(src))
                if matches!(place, Place::Local(_)) && local_sizes[*src] > 8 =>
            {
                if let Place::Local(dst) = place {
                    let qwords = (local_sizes[*src] / 8) as u64;
                    asm.emit_lea_rbp_disp32(local_offsets[*dst], Reg::Rdi);
                    asm.emit_lea_rbp_disp32(local_offsets[*src], Reg::Rsi);
                    asm.emit_mov_rcx_imm64(qwords);
                    asm.emit(&[0xFC, 0xF3, 0x48, 0xA5]); // cld; rep movsq
                }
            }
            _ => {
                emit_rvalue_rax(asm, rval, local_offsets, structs);
                emit_store_place_rax(asm, place, local_offsets, structs);
            }
        },
    }
    let _ = func;
    Ok(())
}

fn emit_rvalue_rax(
    asm: &mut X64Emitter,
    rval: &Rvalue,
    local_offsets: &[i32],
    structs: &HashMap<String, StructInfo>,
) {
    match rval {
        Rvalue::Use(op) | Rvalue::Cast(op, _) => {
            emit_load_operand_rax(asm, op, local_offsets, structs);
        }
        Rvalue::Unary(op, inner) => {
            emit_load_operand_rax(asm, inner, local_offsets, structs);
            match op {
                UnaryOp::Neg => asm.emit(&[0x48, 0xF7, 0xD8]), // neg rax
                UnaryOp::Not => asm.emit(&[0x48, 0x83, 0xF0, 0x01]), // xor rax, 1
            }
        }
        Rvalue::Binary(op, lhs, rhs) => {
            emit_load_operand_rax(asm, lhs, local_offsets, structs);
            asm.emit(&[0x50]); // push rax
            emit_load_operand_rax(asm, rhs, local_offsets, structs);
            asm.emit(&[0x48, 0x89, 0xC1]); // mov rcx, rax (rhs in rcx)
            asm.emit(&[0x58]); // pop rax (lhs in rax)
            match op {
                BinaryOp::Add => asm.emit(&[0x48, 0x01, 0xC8]), // add rax, rcx
                BinaryOp::Sub => asm.emit(&[0x48, 0x29, 0xC8]), // sub rax, rcx
                BinaryOp::Mul => asm.emit(&[0x48, 0x0F, 0xAF, 0xC1]), // imul rax, rcx
                BinaryOp::Div => {
                    asm.emit(&[0x48, 0x99]); // cqo
                    asm.emit(&[0x48, 0xF7, 0xF9]); // idiv rcx
                }
                BinaryOp::Rem => {
                    asm.emit(&[0x48, 0x99]); // cqo
                    asm.emit(&[0x48, 0xF7, 0xF9]); // idiv rcx
                    asm.emit(&[0x48, 0x89, 0xD0]); // mov rax, rdx
                }
                BinaryOp::BitAnd | BinaryOp::And => asm.emit(&[0x48, 0x21, 0xC8]), // and rax, rcx
                BinaryOp::BitOr | BinaryOp::Or => asm.emit(&[0x48, 0x09, 0xC8]),   // or rax, rcx
                BinaryOp::BitXor => asm.emit(&[0x48, 0x31, 0xC8]),                 // xor rax, rcx
                BinaryOp::Shl => asm.emit(&[0x48, 0xD3, 0xE0]),                    // shl rax, cl
                BinaryOp::Shr => asm.emit(&[0x48, 0xD3, 0xF8]),                    // sar rax, cl
                BinaryOp::Eq => emit_cmp_setcc(asm, 0x94),                         // sete al
                BinaryOp::Ne => emit_cmp_setcc(asm, 0x95),                         // setne al
                BinaryOp::Lt => emit_cmp_setcc(asm, 0x9C),                         // setl al
                BinaryOp::Le => emit_cmp_setcc(asm, 0x9E),                         // setle al
                BinaryOp::Gt => emit_cmp_setcc(asm, 0x9F),                         // setg al
                BinaryOp::Ge => emit_cmp_setcc(asm, 0x9D),                         // setge al
            }
        }
        Rvalue::Ref { place, .. } => {
            emit_place_addr_rax(asm, place, local_offsets, structs);
        }
        _ => {
            asm.emit(&[0x48, 0x31, 0xC0]);
        }
    }
}

fn emit_cmp_setcc(asm: &mut X64Emitter, setcc_opcode: u8) {
    // cmp rax, rcx
    asm.emit(&[0x48, 0x39, 0xC8]);
    // setcc al
    asm.emit(&[0x0F, setcc_opcode, 0xC0]);
    // movzx rax, al
    asm.emit(&[0x48, 0x0F, 0xB6, 0xC0]);
}

fn emit_place_addr_rax(
    asm: &mut X64Emitter,
    place: &Place,
    local_offsets: &[i32],
    structs: &HashMap<String, StructInfo>,
) {
    match place {
        Place::Local(lid) => {
            asm.emit_lea_rbp_disp32(local_offsets[*lid], Reg::Rax);
        }
        Place::Deref(lid) => {
            asm.emit_load_rbp_disp32_rax(local_offsets[*lid]);
        }
        Place::Field {
            base,
            struct_name,
            field,
            through_ptr,
        } => {
            emit_place_addr_rax(asm, base, local_offsets, structs);
            if *through_ptr {
                // mov rax, [rax]
                asm.emit(&[0x48, 0x8B, 0x00]);
            }
            let foff = field_byte_offset(struct_name, field, structs) as u32;
            if foff > 0 {
                // add rax, imm32
                asm.emit(&[0x48, 0x05]);
                asm.emit_u32(foff);
            }
        }
        Place::Index {
            base,
            index,
            through_ptr,
            ..
        } => {
            emit_place_addr_rax(asm, base, local_offsets, structs);
            if *through_ptr {
                asm.emit(&[0x48, 0x8B, 0x00]); // mov rax, [rax]
            }
            asm.emit(&[0x50]); // push base_addr
            emit_load_operand_rax(asm, index, local_offsets, structs);
            // shl rax, 3 (index * 8)
            asm.emit(&[0x48, 0xC1, 0xE0, 0x03]);
            asm.emit(&[0x59]); // pop rcx (base_addr)
            asm.emit(&[0x48, 0x01, 0xC8]); // add rax, rcx
        }
    }
}

fn emit_load_operand_rax(
    asm: &mut X64Emitter,
    op: &Operand,
    local_offsets: &[i32],
    structs: &HashMap<String, StructInfo>,
) {
    match op {
        Operand::ConstInt(v, _) => asm.emit_mov_rax_imm64(*v as u64),
        Operand::ConstBool(b) => asm.emit_mov_rax_imm64(if *b { 1 } else { 0 }),
        Operand::Unit | Operand::ConstFloat(_) => asm.emit(&[0x48, 0x31, 0xC0]),
        Operand::Move(lid) | Operand::Copy(Place::Local(lid)) => {
            asm.emit_load_rbp_disp32_rax(local_offsets[*lid]);
        }
        Operand::Copy(place) => {
            emit_place_addr_rax(asm, place, local_offsets, structs);
            // mov rax, [rax]
            asm.emit(&[0x48, 0x8B, 0x00]);
        }
    }
}

fn emit_store_place_rax(
    asm: &mut X64Emitter,
    place: &Place,
    local_offsets: &[i32],
    structs: &HashMap<String, StructInfo>,
) {
    match place {
        Place::Local(lid) => {
            asm.emit_store_rbp_disp32_reg(local_offsets[*lid], Reg::Rax);
        }
        _ => {
            asm.emit(&[0x50]); // push value (rax)
            emit_place_addr_rax(asm, place, local_offsets, structs);
            asm.emit(&[0x59]); // pop rcx (value)
            // mov [rax], rcx
            asm.emit(&[0x48, 0x89, 0x08]);
        }
    }
}

/// Emits an inline x86_64 routine that prints signed i64 in `rdi` to stdout via Linux sys_write.
fn emit_rt_print_i64(asm: &mut X64Emitter, newline: bool) {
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
    let jge_fp = asm.emit_jge_placeholder();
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
    let jne_loop = asm.emit_jne_placeholder();
    asm.patch_rel32(jne_loop, loop_pos);

    // if r9 != 0: write '-'
    asm.emit(&[0x4D, 0x85, 0xC9]); // test r9, r9
    let je_done = asm.emit_je_placeholder();
    asm.emit(&[0xC6, 0x06, 0x2D]); // mov byte ptr [rsi], '-'
    asm.emit(&[0x48, 0xFF, 0xCE]); // dec rsi
    asm.emit(&[0x49, 0xFF, 0xC0]); // inc r8
    let done_pos = asm.pos();
    asm.patch_rel32(je_done, done_pos);

    // inc rsi (point to first byte)
    asm.emit(&[0x48, 0xFF, 0xC6]);
    // sys_write(1, rsi, r8)
    asm.emit(&[0x48, 0xC7, 0xC0, 0x01, 0x00, 0x00, 0x00]); // mov rax, 1
    asm.emit(&[0x48, 0xC7, 0xC7, 0x01, 0x00, 0x00, 0x00]); // mov rdi, 1
    asm.emit(&[0x4C, 0x89, 0xC2]); // mov rdx, r8
    asm.emit(&[0x0F, 0x05]); // syscall

    // epilogue
    asm.emit(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]);
}

fn emit_rt_print_bool(asm: &mut X64Emitter, newline: bool) {
    // push rbp; mov rbp, rsp; sub rsp, 16
    asm.emit(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xEC, 0x10]);
    // test rdi, rdi; je .is_false
    asm.emit(&[0x48, 0x85, 0xFF]);
    let je_false = asm.emit_je_placeholder();

    // "true" or "true\n"
    let true_bytes: &[u8] = if newline { b"true\n" } else { b"true" };
    for (i, &b) in true_bytes.iter().enumerate() {
        asm.emit(&[0xC6, 0x45, (-(16 - i as i8)) as u8, b]);
    }
    asm.emit_mov_rdx_imm64(true_bytes.len() as u64);
    let jmp_write = asm.emit_jmp_placeholder();

    let false_pos = asm.pos();
    asm.patch_rel32(je_false, false_pos);
    let false_bytes: &[u8] = if newline { b"false\n" } else { b"false" };
    for (i, &b) in false_bytes.iter().enumerate() {
        asm.emit(&[0xC6, 0x45, (-(16 - i as i8)) as u8, b]);
    }
    asm.emit_mov_rdx_imm64(false_bytes.len() as u64);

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

#[derive(Clone, Copy)]
enum Reg {
    Rax,
    Rcx,
    Rdx,
    Rsi,
    Rdi,
    R8,
    R9,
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

    fn emit_mov_rax_imm64(&mut self, v: u64) {
        self.emit(&[0x48, 0xB8]);
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_mov_rcx_imm64(&mut self, v: u64) {
        self.emit(&[0x48, 0xB9]);
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_mov_rdx_imm64(&mut self, v: u64) {
        self.emit(&[0x48, 0xBA]);
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_load_rbp_disp32_rax(&mut self, disp: i32) {
        // mov rax, [rbp + disp32]
        self.emit(&[0x48, 0x8B, 0x85]);
        self.emit_i32(disp);
    }

    fn emit_store_rbp_disp32_reg(&mut self, disp: i32, reg: Reg) {
        let (rex, modrm) = match reg {
            Reg::Rax => (0x48, 0x85),
            Reg::Rcx => (0x48, 0x8D),
            Reg::Rdx => (0x48, 0x95),
            Reg::Rsi => (0x48, 0xB5),
            Reg::Rdi => (0x48, 0xBD),
            Reg::R8 => (0x4C, 0x85),
            Reg::R9 => (0x4C, 0x8D),
        };
        self.emit(&[rex, 0x89, modrm]);
        self.emit_i32(disp);
    }

    fn emit_lea_rbp_disp32(&mut self, disp: i32, reg: Reg) {
        let (rex, modrm) = match reg {
            Reg::Rax => (0x48, 0x85),
            Reg::Rsi => (0x48, 0xB5),
            Reg::Rdi => (0x48, 0xBD),
            _ => (0x48, 0x85),
        };
        self.emit(&[rex, 0x8D, modrm]);
        self.emit_i32(disp);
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

    fn emit_je_placeholder(&mut self) -> usize {
        self.emit(&[0x0F, 0x84]);
        let fp = self.pos();
        self.emit_i32(0);
        fp
    }

    fn emit_jne_placeholder(&mut self) -> usize {
        self.emit(&[0x0F, 0x85]);
        let fp = self.pos();
        self.emit_i32(0);
        fp
    }

    fn emit_jge_placeholder(&mut self) -> usize {
        self.emit(&[0x0F, 0x8D]);
        let fp = self.pos();
        self.emit_i32(0);
        fp
    }

    fn patch_rel32(&mut self, fixup_pos: usize, target_pos: usize) {
        let next_ip = (fixup_pos + 4) as i64;
        let rel = (target_pos as i64 - next_ip) as i32;
        self.code[fixup_pos..fixup_pos + 4].copy_from_slice(&rel.to_le_bytes());
    }
}

fn build_elf64(code: &[u8]) -> Vec<u8> {
    let total_size = (CODE_OFFSET + code.len()) as u64;
    let entry_vaddr = ELF_BASE_VADDR + CODE_OFFSET as u64;
    let mut buf = Vec::with_capacity(total_size as usize);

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
    buf.extend_from_slice(&total_size.to_le_bytes()); // p_filesz
    buf.extend_from_slice(&total_size.to_le_bytes()); // p_memsz
    buf.extend_from_slice(&0x1000u64.to_le_bytes()); // p_align

    debug_assert_eq!(buf.len(), CODE_OFFSET);
    buf.extend_from_slice(code);
    buf
}
