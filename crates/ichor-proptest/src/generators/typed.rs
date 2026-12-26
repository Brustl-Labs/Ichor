//! Generators for well-typed `.ichor` programs and ownership/borrow-checker scenarios.
//!
//! Covers:
//! - Well-typed integer/boolean arithmetic programs that must pass `ichor-typeck` & `ichor-borrowck`.
//! - Valid ownership & NLL borrow programs (`Box<T>`, `&T`, `&mut T`, structs).
//! - Deliberately invalid ownership/borrow programs with expected diagnostic error codes:
//!   - `E0301`: use-after-move (`Box<T>` or `Struct`)
//!   - `E0302`/`E0303`/`E0304`: immutable mutation
//!   - `E0305`/`E0306`: aliasing mutable borrows
//!   - `E0309`: returning a dangling reference to a local variable

use crate::prng::TestRng;
use crate::strategy::{CandidateTree, Strategy};

/// A generated well-typed `.ichor` program source string.
#[derive(Debug, Clone)]
pub struct WellTypedProgram {
    pub source: String,
    pub num_locals: usize,
}

fn shrink_well_typed(p: &WellTypedProgram) -> Vec<WellTypedProgram> {
    if p.num_locals <= 1 {
        return Vec::new();
    }
    vec![WellTypedProgram {
        source: "fn main() -> i64 {\n    let v0: i64 = 0;\n    return v0;\n}\n".into(),
        num_locals: 1,
    }]
}

/// Generates well-typed `.ichor` programs with bounded arithmetic, conditionals,
/// references, and `Box<i64>` allocations that must pass both typeck and borrowck.
#[derive(Debug, Clone, Copy)]
pub struct WellTypedProgramStrategy;

impl Strategy for WellTypedProgramStrategy {
    type Value = WellTypedProgram;
    type Tree = CandidateTree<WellTypedProgram>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let num_locals = rng.gen_inclusive_usize(1, 6);
        let mut src = String::new();
        src.push_str("struct Pair {\n    a: i64,\n    b: i64,\n}\n\n");
        src.push_str("fn add_ref(x: &i64, y: i64) -> i64 {\n    return *x + y;\n}\n\n");
        src.push_str("fn main() -> i64 {\n");

        for i in 0..num_locals {
            let init_val = rng.gen_inclusive_i64(0, 1000);
            let expr = if i == 0 || rng.next_ratio(1, 3) {
                init_val.to_string()
            } else {
                let prev = rng.gen_inclusive_usize(0, i - 1);
                let op = *rng.choose(&["+", "-", "*"]);
                let rhs = rng.gen_inclusive_i64(1, 50);
                format!("(v{} {} {})", prev, op, rhs)
            };
            if rng.next_bool() {
                src.push_str(&format!("    let mut v{}: i64 = {};\n", i, expr));
                // Perform a valid NLL mutable borrow & update
                if rng.next_ratio(1, 2) {
                    let delta = rng.gen_inclusive_i64(1, 20);
                    src.push_str(&format!(
                        "    let r{} = &mut v{};\n    *r{} = *r{} + {};\n",
                        i, i, i, i, delta
                    ));
                }
            } else {
                src.push_str(&format!("    let v{}: i64 = {};\n", i, expr));
            }
        }

        // Optionally test a valid Box<i64> move and struct construction
        if rng.next_bool() {
            let bval = rng.gen_inclusive_i64(0, 500);
            src.push_str(&format!(
                "    let bx: Box<i64> = box_new({});\n    let bx_val: i64 = *bx;\n",
                bval
            ));
            src.push_str(&format!(
                "    let p = Pair {{ a: v0, b: bx_val }};\n    let total: i64 = add_ref(&p.a, p.b);\n    return total;\n"
            ));
        } else {
            let last = num_locals - 1;
            src.push_str(&format!(
                "    let total: i64 = add_ref(&v0, v{});\n    return total;\n",
                last
            ));
        }
        src.push_str("}\n");

        CandidateTree::new(
            WellTypedProgram {
                source: src,
                num_locals,
            },
            shrink_well_typed,
        )
    }
}

/// Categories of ownership/borrow-checker violations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorrowViolationKind {
    UseAfterMoveBox,
    UseAfterMoveStruct,
    AssignToImmutable,
    AliasingMutBorrows,
    DanglingLocalRefReturn,
}

impl BorrowViolationKind {
    pub fn expected_codes(&self) -> &'static [&'static str] {
        match self {
            BorrowViolationKind::UseAfterMoveBox | BorrowViolationKind::UseAfterMoveStruct => {
                &["E0301"]
            }
            BorrowViolationKind::AssignToImmutable => &["E0302", "E0303", "E0304"],
            BorrowViolationKind::AliasingMutBorrows => &["E0305", "E0306"],
            BorrowViolationKind::DanglingLocalRefReturn => &["E0309"],
        }
    }
}

#[derive(Debug, Clone)]
pub struct BorrowViolationCase {
    pub kind: BorrowViolationKind,
    pub source: String,
    pub padding_stmts: usize,
}

fn shrink_violation(c: &BorrowViolationCase) -> Vec<BorrowViolationCase> {
    if c.padding_stmts == 0 {
        return Vec::new();
    }
    vec![build_violation_case(c.kind, 0, 1)]
}

fn build_violation_case(
    kind: BorrowViolationKind,
    padding_stmts: usize,
    seed_val: i64,
) -> BorrowViolationCase {
    let mut pad = String::new();
    for i in 0..padding_stmts {
        pad.push_str(&format!("    let _pad_{}: i64 = {};\n", i, seed_val + i as i64));
    }

    let source = match kind {
        BorrowViolationKind::UseAfterMoveBox => format!(
            "fn consume(b: Box<i64>) -> i64 {{\n    return *b;\n}}\n\n\
             fn main() -> i64 {{\n\
             {pad}\
             \x20   let b: Box<i64> = box_new({v});\n\
             \x20   let x: i64 = consume(b);\n\
             \x20   return x + *b;\n\
             }}\n",
            pad = pad,
            v = seed_val
        ),
        BorrowViolationKind::UseAfterMoveStruct => format!(
            "struct Wrapper {{ val: i64 }}\n\n\
             fn take(w: Wrapper) -> i64 {{\n    return w.val;\n}}\n\n\
             fn main() -> i64 {{\n\
             {pad}\
             \x20   let w = Wrapper {{ val: {v} }};\n\
             \x20   let a: i64 = take(w);\n\
             \x20   return a + w.val;\n\
             }}\n",
            pad = pad,
            v = seed_val
        ),
        BorrowViolationKind::AssignToImmutable => format!(
            "fn main() -> i64 {{\n\
             {pad}\
             \x20   let x: i64 = {v};\n\
             \x20   x = {v2};\n\
             \x20   return x;\n\
             }}\n",
            pad = pad,
            v = seed_val,
            v2 = seed_val + 1
        ),
        BorrowViolationKind::AliasingMutBorrows => format!(
            "fn swap_add(a: &mut i64, b: &mut i64) -> i64 {{\n\
             \x20   *a = *a + *b;\n\
             \x20   return *a;\n\
             }}\n\n\
             fn main() -> i64 {{\n\
             {pad}\
             \x20   let mut x: i64 = {v};\n\
             \x20   let r1 = &mut x;\n\
             \x20   let r2 = &mut x;\n\
             \x20   return swap_add(r1, r2);\n\
             }}\n",
            pad = pad,
            v = seed_val
        ),
        BorrowViolationKind::DanglingLocalRefReturn => format!(
            "fn dangle() -> &i64 {{\n\
             {pad}\
             \x20   let local: i64 = {v};\n\
             \x20   return &local;\n\
             }}\n\n\
             fn main() -> i64 {{\n\
             \x20   let r = dangle();\n\
             \x20   return *r;\n\
             }}\n",
            pad = pad,
            v = seed_val
        ),
    };

    BorrowViolationCase {
        kind,
        source,
        padding_stmts,
    }
}

/// Strategy generating programs that violate Ichor's ownership/borrow rules
/// with randomized surrounding context that shrinks cleanly.
#[derive(Debug, Clone, Copy)]
pub struct BorrowViolationStrategy;

impl Strategy for BorrowViolationStrategy {
    type Value = BorrowViolationCase;
    type Tree = CandidateTree<BorrowViolationCase>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let kind = *rng.choose(&[
            BorrowViolationKind::UseAfterMoveBox,
            BorrowViolationKind::UseAfterMoveStruct,
            BorrowViolationKind::AssignToImmutable,
            BorrowViolationKind::AliasingMutBorrows,
            BorrowViolationKind::DanglingLocalRefReturn,
        ]);
        let padding_stmts = rng.gen_inclusive_usize(0, 4);
        let seed_val = rng.gen_inclusive_i64(0, 10_000);
        CandidateTree::new(
            build_violation_case(kind, padding_stmts, seed_val),
            shrink_violation,
        )
    }
}
