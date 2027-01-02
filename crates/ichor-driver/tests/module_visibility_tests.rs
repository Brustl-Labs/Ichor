mod common;

use std::fs;

use common::fresh_dir;
use ichor_driver::check_file;

fn assert_fails_e0265(label: &str, sub_src: &str, main_src: &str) {
    let dir = fresh_dir(label);
    fs::write(dir.join("sub.ichor"), sub_src).expect("write sub.ichor");
    let main_path = dir.join("main.ichor");
    fs::write(&main_path, main_src).expect("write main.ichor");

    let diags = check_file(&main_path)
        .expect_err(&format!("[{label}] expected check_file to fail with E0265"));
    assert!(
        diags.iter().any(|d| d.code == "E0265"),
        "[{label}] expected E0265, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

fn assert_passes(label: &str, sub_src: &str, main_src: &str) {
    let dir = fresh_dir(label);
    fs::write(dir.join("sub.ichor"), sub_src).expect("write sub.ichor");
    let main_path = dir.join("main.ichor");
    fs::write(&main_path, main_src).expect("write main.ichor");

    if let Err(diags) = check_file(&main_path) {
        panic!(
            "[{label}] expected check_file to pass, got diagnostics: {:?}",
            diags
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn private_const_and_static_rejected_via_ident_path_and_const_init() {
    let sub = r#"
const SECRET_CONST: i64 = 42;
static SECRET_STATIC: i64 = 99;

pub fn public_read() -> i64 {
    SECRET_CONST + SECRET_STATIC
}
"#;

    assert_fails_e0265(
        "vis_const_ident",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    SECRET_CONST
}
"#,
    );

    assert_fails_e0265(
        "vis_const_path_expr",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    sub::SECRET_CONST
}
"#,
    );

    assert_fails_e0265(
        "vis_const_in_const_init",
        sub,
        r#"
mod sub;
const LEAKED: i64 = SECRET_CONST;
fn main() -> i64 {
    LEAKED
}
"#,
    );

    assert_fails_e0265(
        "vis_static_ident",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    SECRET_STATIC
}
"#,
    );

    assert_fails_e0265(
        "vis_static_path_expr",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    sub::SECRET_STATIC
}
"#,
    );
}

#[test]
fn private_fn_rejected_via_qualified_call_and_fn_value() {
    let sub = r#"
fn hidden_fn() -> i64 {
    7
}

pub fn public_fn() -> i64 {
    hidden_fn()
}
"#;

    assert_fails_e0265(
        "vis_fn_unqualified_call",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    hidden_fn()
}
"#,
    );

    assert_fails_e0265(
        "vis_fn_qualified_call",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    sub::hidden_fn()
}
"#,
    );

    assert_fails_e0265(
        "vis_fn_value_ident",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let f = hidden_fn;
    f()
}
"#,
    );

    assert_fails_e0265(
        "vis_fn_value_path_expr",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let f = sub::hidden_fn;
    f()
}
"#,
    );
}

#[test]
fn private_fn_rejected_inside_all_stmt_and_expr_forms() {
    let sub = r#"
fn hidden_val() -> i64 {
    11
}

pub fn ok_val() -> i64 {
    hidden_val()
}
"#;

    // StmtKind::Loop + StmtKind::Break
    assert_fails_e0265(
        "vis_stmt_loop",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let mut x = 0;
    loop {
        x = hidden_val();
        break;
    }
    x
}
"#,
    );

    // ExprKind::LoopExpr + StmtKind::BreakVal
    assert_fails_e0265(
        "vis_expr_loop_break_val",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let x = loop {
        break hidden_val();
    };
    x
}
"#,
    );

    // StmtKind::For (in iter and body)
    assert_fails_e0265(
        "vis_stmt_for_iter",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let mut sum = 0;
    for i in 0..hidden_val() {
        sum = sum + i;
    }
    sum
}
"#,
    );

    assert_fails_e0265(
        "vis_stmt_for_body",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let mut sum = 0;
    for _i in 0..3 {
        sum = sum + hidden_val();
    }
    sum
}
"#,
    );

    // StmtKind::LetPat + ExprKind::Tuple + ExprKind::TupleIndex
    assert_fails_e0265(
        "vis_stmt_let_pat_tuple",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let (a, _b) = (hidden_val(), 1);
    a
}
"#,
    );

    assert_fails_e0265(
        "vis_expr_tuple_index",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    (hidden_val(), 2).0
}
"#,
    );

    // ExprKind::TryCatch
    assert_fails_e0265(
        "vis_expr_try_catch_try_block",
        sub,
        r#"
mod sub;
fn fallible() -> i64 fails i64 {
    1
}
fn main() -> i64 {
    try {
        let _x = fallible()?;
        hidden_val()
    } catch (_e) {
        0
    }
}
"#,
    );

    assert_fails_e0265(
        "vis_expr_try_catch_catch_block",
        sub,
        r#"
mod sub;
fn fallible() -> i64 fails i64 {
    1
}
fn main() -> i64 {
    try {
        fallible()?
    } catch (_e) {
        hidden_val()
    }
}
"#,
    );

    // ExprKind::StringInterp
    assert_fails_e0265(
        "vis_expr_string_interp",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let _s = "val={hidden_val()}";
    0
}
"#,
    );

    // ExprKind::Provide body accessing private function
    assert_fails_e0265(
        "vis_expr_provide_body",
        r#"
pub effect PubEff {
    fn tag() -> i64;
}
pub struct PubHandler {}
impl PubEff for PubHandler {
    fn tag() -> i64 { 1 }
}
fn hidden_val() -> i64 {
    11
}
"#,
        r#"
mod sub;
fn main() -> i64 {
    let h = PubHandler {};
    provide PubEff = h {
        hidden_val() + PubEff::tag()
    }
}
"#,
    );
}

#[test]
fn private_effect_rejected_in_needs_provide_path_call_and_impl() {
    let sub = r#"
effect SecretEff {
    fn ping() -> i64;
}

pub struct DummyHandler {}

impl SecretEff for DummyHandler {
    fn ping() -> i64 {
        1
    }
}

pub fn run_internal() -> i64 {
    let h = DummyHandler {};
    provide SecretEff = h {
        SecretEff::ping()
    }
}
"#;

    // `needs SecretEff`
    assert_fails_e0265(
        "vis_effect_needs",
        sub,
        r#"
mod sub;
fn use_eff() -> i64 needs SecretEff {
    SecretEff::ping()
}
fn main() -> i64 {
    0
}
"#,
    );

    // `needs sub::SecretEff`
    assert_fails_e0265(
        "vis_effect_needs_qualified",
        sub,
        r#"
mod sub;
fn use_eff() -> i64 needs sub::SecretEff {
    0
}
fn main() -> i64 {
    0
}
"#,
    );

    // `provide SecretEff = ...`
    assert_fails_e0265(
        "vis_effect_provide",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let h = DummyHandler {};
    provide SecretEff = h {
        0
    }
}
"#,
    );

    // `provide sub::SecretEff = ...`
    assert_fails_e0265(
        "vis_effect_provide_qualified",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let h = DummyHandler {};
    provide sub::SecretEff = h {
        0
    }
}
"#,
    );

    // `impl SecretEff for ExternalHandler`
    assert_fails_e0265(
        "vis_effect_impl",
        sub,
        r#"
mod sub;
struct ExternalHandler {}
impl SecretEff for ExternalHandler {
    fn ping() -> i64 {
        2
    }
}
fn main() -> i64 {
    0
}
"#,
    );
}

#[test]
fn private_trait_and_type_alias_rejected_in_bounds_casts_closures_and_paths() {
    let sub = r#"
trait SecretTrait {
    fn score(&self) -> i64;
}

type SecretAlias = i64;

pub struct PublicBox {
    pub v: SecretAlias,
}

impl SecretTrait for PublicBox {
    fn score(&self) -> i64 {
        self.v
    }
}

pub fn make_box(x: i64) -> PublicBox {
    PublicBox { v: x }
}
"#;

    // Private trait in `impl`
    assert_fails_e0265(
        "vis_trait_impl",
        sub,
        r#"
mod sub;
struct Local {}
impl SecretTrait for Local {
    fn score(&self) -> i64 { 0 }
}
fn main() -> i64 { 0 }
"#,
    );

    // Private trait as supertrait
    assert_fails_e0265(
        "vis_trait_supertrait",
        sub,
        r#"
mod sub;
trait SubTrait: SecretTrait {}
fn main() -> i64 { 0 }
"#,
    );

    // Private trait in generic bound and where bound
    assert_fails_e0265(
        "vis_trait_generic_bound",
        sub,
        r#"
mod sub;
fn use_bound<T: SecretTrait>(x: &T) -> i64 {
    x.score()
}
fn main() -> i64 { 0 }
"#,
    );

    assert_fails_e0265(
        "vis_trait_where_bound",
        sub,
        r#"
mod sub;
fn use_where<T>(x: &T) -> i64 where T: SecretTrait {
    x.score()
}
fn main() -> i64 { 0 }
"#,
    );

    // Private type alias via Named, Path, Cast, Closure param, Struct field, TypeAlias target
    assert_fails_e0265(
        "vis_type_alias_named",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let x: SecretAlias = 1;
    x
}
"#,
    );

    assert_fails_e0265(
        "vis_type_alias_path",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let x: sub::SecretAlias = 1;
    x
}
"#,
    );

    assert_fails_e0265(
        "vis_type_alias_cast",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    1 as SecretAlias
}
"#,
    );

    assert_fails_e0265(
        "vis_type_alias_closure_param",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let f = |x: SecretAlias| x + 1;
    f(1)
}
"#,
    );

    assert_fails_e0265(
        "vis_type_alias_in_struct_field",
        sub,
        r#"
mod sub;
struct Holder {
    x: SecretAlias,
}
fn main() -> i64 {
    let h = Holder { x: 1 };
    h.x
}
"#,
    );

    assert_fails_e0265(
        "vis_type_alias_in_type_alias",
        sub,
        r#"
mod sub;
type ReExport = SecretAlias;
fn main() -> i64 {
    let x: ReExport = 1;
    x
}
"#,
    );
}

#[test]
fn private_struct_and_enum_rejected_in_patterns_paths_and_items() {
    let sub = r#"
struct SecretStruct {
    x: i64,
}

enum SecretEnum {
    Empty,
    Val(i64),
    Named { v: i64 },
}

pub fn make_ok() -> i64 {
    let s = SecretStruct { x: 1 };
    let e = SecretEnum::Val(s.x);
    match e {
        SecretEnum::Empty => 0,
        SecretEnum::Val(v) => v,
        SecretEnum::Named { v } => v,
    }
}
"#;

    // Private enum unit variant via PathExpr
    assert_fails_e0265(
        "vis_enum_unit_path_expr",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let _e = SecretEnum::Empty;
    0
}
"#,
    );

    // Private enum tuple variant via PathCall
    assert_fails_e0265(
        "vis_enum_tuple_path_call",
        sub,
        r#"
mod sub;
fn main() -> i64 {
    let _e = SecretEnum::Val(1);
    0
}
"#,
    );

    // Private struct in TypeExprKind::Path
    assert_fails_e0265(
        "vis_struct_type_path",
        sub,
        r#"
mod sub;
struct Wrap {
    inner: sub::SecretStruct,
}
fn main() -> i64 { 0 }
"#,
    );

    // Private enum in match arm patterns
    assert_fails_e0265(
        "vis_enum_match_patterns",
        sub,
        r#"
mod sub;
fn inspect(e: SecretEnum) -> i64 {
    match e {
        SecretEnum::Empty => 0,
        SecretEnum::Val(v) => v,
        SecretEnum::Named { v } => v,
    }
}
fn main() -> i64 { 0 }
"#,
    );

    // Private struct in Enum variant payload
    assert_fails_e0265(
        "vis_struct_in_enum_variant",
        sub,
        r#"
mod sub;
enum Outer {
    Wrap(SecretStruct),
}
fn main() -> i64 { 0 }
"#,
    );
}

#[test]
fn same_module_access_and_local_shadowing_compile_without_false_e0265() {
    let sub = r#"
const secret_val: i64 = 10;
static secret_stat: i64 = 20;

fn secret_helper() -> i64 {
    secret_val + secret_stat
}

struct SecretInner {
    n: i64,
}

enum SecretChoice {
    A,
    B(i64),
}

effect SecretEff {
    fn get() -> i64;
}

trait SecretTrait {
    fn eval(&self) -> i64;
}

type SecretNum = i64;

impl SecretTrait for SecretInner {
    fn eval(&self) -> i64 {
        self.n
    }
}

impl SecretEff for SecretInner {
    fn get() -> i64 {
        42
    }
}

pub fn public_api() -> i64 {
    let s = SecretInner { n: secret_helper() };
    let n: SecretNum = s.eval();
    let c = SecretChoice::B(n);
    let out = match c {
        SecretChoice::A => 0,
        SecretChoice::B(v) => v,
    };
    let h = SecretInner { n: 1 };
    let eff_v = provide SecretEff = h {
        SecretEff::get()
    };
    out + eff_v
}
"#;

    // External module shadows private names with params, let, let-pat, for, match, try-catch, closure, and local type assoc fn.
    assert_passes(
        "vis_shadowing_and_valid_pub_access",
        sub,
        r#"
mod sub;

struct LocalType {}

impl LocalType {
    fn secret_helper() -> i64 {
        123
    }
}

fn fallible() -> i64 fails i64 {
    5
}

fn with_param(secret_val: i64, secret_stat: i64) -> i64 {
    let secret_helper = secret_val + secret_stat;
    let (a, b) = (secret_helper, 1);
    let mut acc = a + b;
    for secret_val in 0..3 {
        acc = acc + secret_val;
    }
    let m = match acc {
        secret_stat => secret_stat + 1,
    };
    let cl = |secret_val: i64| secret_val * 2;
    let t = try {
        fallible()?
    } catch (secret_helper) {
        secret_helper
    };
    let shadow_call = {
        let secret_helper = |x: i64| x + 10;
        secret_helper(5)
    };
    m + cl(3) + t + shadow_call + LocalType::secret_helper()
}

fn main() -> i64 {
    let a = sub::public_api();
    let b = with_param(1, 2);
    a + b
}
"#,
    );
}
