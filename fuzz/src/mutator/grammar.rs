//! Structure-aware `.ichor` grammar generator producing syntactically valid
//! `.ichor` source code, token streams (`Vec<Token>`), and ASTs (`ichor_ast::Program`).

use std::fmt::Write as _;

use ichor_ast::Program;
use ichor_lexer::Token;

use super::ByteCursor;

/// Controls which compiler passes the generated `.ichor` program targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratorMode {
    /// Rich type expressions, structs, casts, arrays, and expressions for `ichor-typeck`.
    TypeCheck,
    /// Ownership, `Box<T>`, `&T`, `&mut T`, conditional moves, and aliasing patterns for `ichor-borrowck`.
    BorrowStress,
    /// Well-typed, borrow-safe programs that reach `ichor-mir` and `ichor-codegen` (C11 & x86_64).
    CodegenValid,
}

const PRIMITIVE_TYPES: &[&str] = &["i64", "i32", "u64", "f64", "bool"];
const NATIVE_TYPES: &[&str] = &["i64", "i32", "u64", "bool"];
const INT_BINOPS: &[&str] = &["+", "-", "*", "/", "%", "&", "|", "^", "<<", ">>"];
const CMP_BINOPS: &[&str] = &["==", "!=", "<", "<=", ">", ">="];
const SMALL_INTS: &[i64] = &[0, 1, 2, 3, 7, 15, 42, -1, 100];

/// Synthesizes a syntactically valid `.ichor` source file from arbitrary fuzz bytes.
pub fn generate_source(raw: &[u8], mode: GeneratorMode) -> String {
    let mut cur = ByteCursor::new(raw);
    let mut out = String::with_capacity(1024);

    match mode {
        GeneratorMode::TypeCheck => emit_typeck_program(&mut cur, &mut out),
        GeneratorMode::BorrowStress => emit_borrowck_program(&mut cur, &mut out),
        GeneratorMode::CodegenValid => emit_codegen_program(&mut cur, &mut out),
    }

    out
}

/// Synthesizes a syntactically valid token stream for `.ichor` from arbitrary bytes.
pub fn generate_tokens(raw: &[u8], mode: GeneratorMode) -> Vec<Token> {
    let src = generate_source(raw, mode);
    ichor_lexer::lex(&src).unwrap_or_default()
}

/// Synthesizes a syntactically valid `ichor_ast::Program` from arbitrary bytes.
pub fn generate_ast(raw: &[u8], mode: GeneratorMode) -> Option<Program> {
    let tokens = generate_tokens(raw, mode);
    ichor_parser::parse(&tokens).ok()
}

fn gen_type(cur: &mut ByteCursor<'_>, allow_box: bool, depth: usize, has_struct: bool) -> String {
    if depth >= 2 {
        return (*cur.choose(PRIMITIVE_TYPES)).to_string();
    }
    match cur.next_range(if allow_box { 6 } else { 4 }) {
        0 | 1 => (*cur.choose(PRIMITIVE_TYPES)).to_string(),
        2 => {
            let elem = *cur.choose(NATIVE_TYPES);
            let len = 1 + cur.next_range(8);
            format!("[{}; {}]", elem, len)
        }
        3 => {
            if has_struct {
                "S0".to_string()
            } else {
                "i64".to_string()
            }
        }
        4 => {
            let inner = gen_type(cur, false, depth + 1, has_struct);
            format!("Box<{}>", inner)
        }
        _ => {
            let mut_kw = if cur.next_bool() { "mut " } else { "" };
            let inner = gen_type(cur, false, depth + 1, has_struct);
            format!("&{}{}", mut_kw, inner)
        }
    }
}

fn gen_expr(cur: &mut ByteCursor<'_>, vars: &[&str], depth: usize) -> String {
    if depth >= 3 {
        return match cur.next_range(4) {
            0 => format!("{}", *cur.choose(SMALL_INTS)),
            1 => if cur.next_bool() { "true" } else { "false" }.to_string(),
            2 => format!("{}.5", cur.next_range(20)),
            _ => {
                if !vars.is_empty() {
                    (*cur.choose(vars)).to_string()
                } else {
                    "1".to_string()
                }
            }
        };
    }

    match cur.next_range(10) {
        0 => format!("{}", *cur.choose(SMALL_INTS)),
        1 => format!("{}.25", cur.next_range(10)),
        2 => if cur.next_bool() { "true" } else { "false" }.to_string(),
        3 if !vars.is_empty() => (*cur.choose(vars)).to_string(),
        4 => {
            let lhs = gen_expr(cur, vars, depth + 1);
            let rhs = gen_expr(cur, vars, depth + 1);
            let op = *cur.choose(INT_BINOPS);
            format!("({} {} {})", lhs, op, rhs)
        }
        5 => {
            let lhs = gen_expr(cur, vars, depth + 1);
            let rhs = gen_expr(cur, vars, depth + 1);
            let op = *cur.choose(CMP_BINOPS);
            format!("({} {} {})", lhs, op, rhs)
        }
        6 => {
            let inner = gen_expr(cur, vars, depth + 1);
            let op = if cur.next_bool() { "-" } else { "!" };
            format!("({}{})", op, inner)
        }
        7 => {
            let inner = gen_expr(cur, vars, depth + 1);
            let ty = *cur.choose(PRIMITIVE_TYPES);
            format!("({} as {})", inner, ty)
        }
        8 => {
            let inner = gen_expr(cur, vars, depth + 1);
            format!("box_new({})", inner)
        }
        _ => {
            let v = *cur.choose(SMALL_INTS);
            let len = 1 + cur.next_range(6);
            format!("[{}; {}]", v, len)
        }
    }
}

fn emit_typeck_program(cur: &mut ByteCursor<'_>, out: &mut String) {
    let num_structs = cur.next_range(3);
    for s in 0..num_structs {
        let _ = writeln!(out, "struct S{} {{", s);
        let num_fields = 1 + cur.next_range(3);
        for f in 0..num_fields {
            let ty = gen_type(cur, true, 0, s > 0);
            let _ = writeln!(out, "    f{}: {},", f, ty);
        }
        out.push_str("}\n\n");
    }

    let num_helpers = cur.next_range(3);
    for h in 0..num_helpers {
        let num_params = cur.next_range(3);
        let _ = write!(out, "fn helper_{}(", h);
        let mut pnames = Vec::new();
        for p in 0..num_params {
            if p > 0 {
                out.push_str(", ");
            }
            let pname = match p {
                0 => "p0",
                1 => "p1",
                _ => "p2",
            };
            pnames.push(pname);
            let mut_kw = if cur.next_bool() { "mut " } else { "" };
            let ty = gen_type(cur, true, 0, num_structs > 0);
            let _ = write!(out, "{}{}: {}", mut_kw, pname, ty);
        }
        let ret_ty = *cur.choose(PRIMITIVE_TYPES);
        let _ = writeln!(out, ") -> {} {{", ret_ty);
        let num_stmts = 1 + cur.next_range(4);
        for st in 0..num_stmts {
            let mut_kw = if cur.next_bool() { "mut " } else { "" };
            let expr = gen_expr(cur, &pnames, 0);
            if cur.next_bool() {
                let ty = gen_type(cur, true, 1, num_structs > 0);
                let _ = writeln!(out, "    let {}v{}: {} = {};", mut_kw, st, ty, expr);
            } else {
                let _ = writeln!(out, "    let {}v{} = {};", mut_kw, st, expr);
            }
        }
        let ret_expr = gen_expr(cur, &pnames, 1);
        let _ = writeln!(out, "    return {};", ret_expr);
        out.push_str("}\n\n");
    }

    out.push_str("fn main() {\n");
    let main_stmts = 1 + cur.next_range(5);
    let local_names = ["x0", "x1", "x2", "x3", "x4"];
    for st in 0..main_stmts {
        let mut_kw = if cur.next_bool() { "mut " } else { "" };
        let expr = gen_expr(cur, &local_names[..st], 0);
        let _ = writeln!(out, "    let {}x{} = {};", mut_kw, st, expr);
    }
    if num_structs > 0 && cur.next_bool() {
        out.push_str("    let _s = S0 { f0: 1 };\n");
    }
    if cur.next_bool() {
        out.push_str("    if x0 == 0 {\n        println_i64(1);\n    } else {\n        println_i64(2);\n    }\n");
    }
    out.push_str("}\n");
}

fn emit_borrowck_program(cur: &mut ByteCursor<'_>, out: &mut String) {
    out.push_str("struct Wallet {\n    id: i64,\n    funds: Box<i64>,\n}\n\n");
    out.push_str("fn take_box(b: Box<i64>) -> i64 {\n    return *b;\n}\n\n");
    out.push_str("fn take_mut_pair(a: &mut i64, b: &mut i64) {\n    *a = *a + *b;\n}\n\n");
    out.push_str("fn read_ref(r: &i64) -> i64 {\n    return *r;\n}\n\n");

    // Optional dangling-reference candidate function
    if cur.next_bool() {
        out.push_str("fn maybe_dangle(p: &i64) -> &i64 {\n");
        if cur.next_bool() {
            out.push_str("    let local_x = 10;\n    let r = &local_x;\n    return r;\n");
        } else {
            out.push_str("    return p;\n");
        }
        out.push_str("}\n\n");
    }

    out.push_str("fn main() {\n");
    let mut_a = if cur.next_bool() { "mut " } else { "" };
    let mut_b = if cur.next_bool() { "mut " } else { "" };
    let _ = writeln!(out, "    let {}a: i64 = {};", mut_a, *cur.choose(SMALL_INTS));
    let _ = writeln!(out, "    let {}b: Box<i64> = box_new({});", mut_b, *cur.choose(SMALL_INTS));
    let _ = writeln!(
        out,
        "    let {}w = Wallet {{ id: 1, funds: box_new(50) }};",
        if cur.next_bool() { "mut " } else { "" }
    );

    let num_ops = 2 + cur.next_range(6);
    for step in 0..num_ops {
        match cur.next_range(10) {
            0 => {
                // Shared borrow + read
                let _ = writeln!(out, "    let r{} = &a;", step);
                let _ = writeln!(out, "    println_i64(read_ref(r{}));", step);
            }
            1 => {
                // Mutable borrow + write
                let _ = writeln!(out, "    let mr{} = &mut a;", step);
                let _ = writeln!(out, "    *mr{} = *mr{} + 1;", step, step);
            }
            2 => {
                // Aliasing mutable borrow stress
                out.push_str("    take_mut_pair(&mut a, &mut a);\n");
            }
            3 => {
                // Move box into function
                let _ = writeln!(out, "    let moved_{} = take_box(b);", step);
                let _ = writeln!(out, "    println_i64(moved_{});", step);
            }
            4 => {
                // Conditional move
                out.push_str("    if a > 0 {\n        let _c = take_box(b);\n    }\n");
            }
            5 => {
                // Borrow then mutate while borrowed
                let _ = writeln!(out, "    let hold_{} = &a;", step);
                out.push_str("    a = a + 2;\n");
                let _ = writeln!(out, "    println_i64(*hold_{});", step);
            }
            6 => {
                // Mutate through immutable reference
                let _ = writeln!(out, "    let im_{} = &a;", step);
                let _ = writeln!(out, "    *im_{} = 99;", step);
            }
            7 => {
                // Field borrow / mutation on struct containing Box
                out.push_str("    let fref = &mut w.funds;\n");
                out.push_str("    **fref = **fref + 5;\n");
            }
            8 => {
                // Double mutable borrow
                let _ = writeln!(out, "    let m1_{} = &mut a;", step);
                let _ = writeln!(out, "    let m2_{} = &mut a;", step);
                let _ = writeln!(out, "    println_i64(*m1_{} + *m2_{});", step, step);
            }
            _ => {
                // Re-initialize box or read deref
                out.push_str("    let tmp_box = box_new(12);\n");
                out.push_str("    println_i64(*tmp_box);\n");
            }
        }
    }
    out.push_str("}\n");
}

fn emit_codegen_program(cur: &mut ByteCursor<'_>, out: &mut String) {
    // Choose whether to emit a program compatible with the direct x86_64 ELF64 backend
    // (pure integer/bool/struct/array) or a C11-only program (Box<T> + f64).
    let use_box_or_float = cur.next_bool();

    out.push_str("struct Pair {\n    x: i64,\n    y: i64,\n}\n\n");

    if use_box_or_float {
        out.push_str("struct Holder {\n    tag: i64,\n    val: Box<i64>,\n}\n\n");
    }

    // Helper function with deterministic arithmetic and control flow
    let helper_op = *cur.choose(&["+", "-", "*"]);
    let _ = writeln!(
        out,
        "fn compute(a: i64, b: i64) -> i64 {{\n    let mut acc: i64 = a {} b;\n    if acc < 0 {{\n        acc = -acc;\n    }}\n    return acc;\n}}\n",
        helper_op
    );

    out.push_str("fn bump(p: &mut Pair, delta: i64) {\n    p.x = p.x + delta;\n    p.y = p.y - delta;\n}\n\n");

    out.push_str("fn main() -> i64 {\n");
    let init_a = *cur.choose(SMALL_INTS);
    let init_b = *cur.choose(SMALL_INTS);
    let _ = writeln!(out, "    let mut a: i64 = {};", init_a);
    let _ = writeln!(out, "    let mut b: i64 = {};", init_b);
    out.push_str("    let mut pair = Pair { x: a, y: b };\n");
    out.push_str("    bump(&mut pair, 3);\n");

    let arr_len = 2 + cur.next_range(6);
    let _ = writeln!(out, "    let mut arr: [i64; {}] = [1; {}];", arr_len, arr_len);

    let num_stmts = 1 + cur.next_range(5);
    for _ in 0..num_stmts {
        match cur.next_range(6) {
            0 => {
                let op = *cur.choose(&["+", "-", "*", "&", "|", "^"]);
                let _ = writeln!(out, "    a = compute(a, b) {} 1;", op);
            }
            1 => {
                let idx = cur.next_range(arr_len);
                let _ = writeln!(out, "    arr[{}] = a + pair.x;", idx);
            }
            2 => {
                let bound = 1 + cur.next_range(4);
                let _ = writeln!(
                    out,
                    "    let mut i: i64 = 0;\n    while i < {} {{\n        a += i;\n        i += 1;\n    }}",
                    bound
                );
            }
            3 => {
                let cmp = *cur.choose(CMP_BINOPS);
                let _ = writeln!(
                    out,
                    "    if a {} b {{\n        b += 2;\n    }} else {{\n        b -= 1;\n    }}",
                    cmp
                );
            }
            4 => {
                let shift = cur.next_range(4);
                let _ = writeln!(out, "    a = (a << {}) ^ (b >> {});", shift, shift);
            }
            _ => {
                out.push_str("    println_i64(a + pair.y);\n");
            }
        }
    }

    if use_box_or_float {
        let _ = writeln!(
            out,
            "    let h = Holder {{ tag: a, val: box_new(b + 7) }};\n    let f: f64 = (a as f64) + 1.5;\n    println_f64(f);\n    return h.tag + *h.val;"
        );
    } else {
        out.push_str("    return (a + pair.x + arr[0]) & 127;\n");
    }
    out.push_str("}\n");
}
