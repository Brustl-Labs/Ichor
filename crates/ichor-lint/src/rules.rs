use std::collections::{HashMap, HashSet};

use ichor_ast::*;
use ichor_span::{Diagnostic, DiagnosticFix, FixApplicability, Severity, Span};

use crate::config::{LintConfig, LintGroup};

/// Metadata describing a built-in lint rule (inspired by `blood/compiler/lint/types.blood`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LintRuleMeta {
    pub code: &'static str,
    pub name: &'static str,
    pub group: LintGroup,
    pub default_severity: Severity,
    pub summary: &'static str,
    pub opt_in: bool,
}

/// Complete table of built-in Ichor lint rules (all codes registered in `ichor_span::DIAGNOSTIC_REGISTRY`).
pub const BUILTIN_LINT_RULES: &[LintRuleMeta] = &[
    // Idiom
    LintRuleMeta { code: "W0701", name: "redundant_return", group: LintGroup::Idiom, default_severity: Severity::Warning, summary: "Unnecessary explicit `return` on the final statement of a function", opt_in: false },
    LintRuleMeta { code: "W0702", name: "redundant_parens", group: LintGroup::Idiom, default_severity: Severity::Warning, summary: "Unnecessary parentheses around control-flow condition", opt_in: false },
    LintRuleMeta { code: "W0703", name: "empty_block", group: LintGroup::Idiom, default_severity: Severity::Warning, summary: "Empty control-flow block", opt_in: false },
    LintRuleMeta { code: "W0704", name: "bool_comparison", group: LintGroup::Idiom, default_severity: Severity::Warning, summary: "Redundant comparison with a boolean literal", opt_in: false },
    LintRuleMeta { code: "W0705", name: "self_assignment", group: LintGroup::Idiom, default_severity: Severity::Warning, summary: "Variable is assigned to itself", opt_in: false },
    LintRuleMeta { code: "W0706", name: "double_negation", group: LintGroup::Idiom, default_severity: Severity::Warning, summary: "Redundant double boolean negation (`!!x`)", opt_in: false },
    // Naming & Lexicon
    LintRuleMeta { code: "W0710", name: "non_snake_case_fn", group: LintGroup::Naming, default_severity: Severity::Warning, summary: "Function or method name should use `snake_case`", opt_in: false },
    LintRuleMeta { code: "W0711", name: "non_snake_case_var", group: LintGroup::Naming, default_severity: Severity::Warning, summary: "Variable or parameter name should use `snake_case`", opt_in: false },
    LintRuleMeta { code: "W0712", name: "non_pascal_case_type", group: LintGroup::Naming, default_severity: Severity::Warning, summary: "Type, trait, enum, variant, or effect name should use `PascalCase`", opt_in: false },
    LintRuleMeta { code: "W0713", name: "non_screaming_snake_const", group: LintGroup::Naming, default_severity: Severity::Warning, summary: "Constant or static name should use `SCREAMING_SNAKE_CASE`", opt_in: false },
    LintRuleMeta { code: "W0714", name: "ownership_verb_mismatch", group: LintGroup::Naming, default_severity: Severity::Warning, summary: "Borrowing verb performs a hidden `.clone()`; use an explicit cloning verb", opt_in: true },
    // Performance
    LintRuleMeta { code: "W0720", name: "clone_in_loop", group: LintGroup::Performance, default_severity: Severity::Warning, summary: "Calling `.clone()` inside a loop may cause repeated heap allocations", opt_in: false },
    LintRuleMeta { code: "W0721", name: "redundant_clone", group: LintGroup::Performance, default_severity: Severity::Warning, summary: "Redundant `.clone()` on a `Copy` literal value", opt_in: false },
    LintRuleMeta { code: "W0722", name: "needless_collect", group: LintGroup::Performance, default_severity: Severity::Warning, summary: "Collecting into a temporary container before calling `.len()`, `.is_empty()`, or `.iter()`", opt_in: false },
    // Dead code
    LintRuleMeta { code: "W0730", name: "unused_variable", group: LintGroup::DeadCode, default_severity: Severity::Warning, summary: "Local variable is never read", opt_in: false },
    LintRuleMeta { code: "W0731", name: "unused_mut", group: LintGroup::DeadCode, default_severity: Severity::Warning, summary: "Variable is declared `mut` but never mutated", opt_in: false },
    LintRuleMeta { code: "W0732", name: "unreachable_code", group: LintGroup::DeadCode, default_severity: Severity::Warning, summary: "Unreachable statement following `return`, `break`, or `continue`", opt_in: false },
    LintRuleMeta { code: "W0733", name: "unused_function", group: LintGroup::DeadCode, default_severity: Severity::Warning, summary: "Private function is never called", opt_in: false },
    LintRuleMeta { code: "W0734", name: "unused_import", group: LintGroup::DeadCode, default_severity: Severity::Warning, summary: "Imported module or symbol is never referenced", opt_in: false },
];

pub fn lookup_rule(code: &str) -> Option<&'static LintRuleMeta> {
    BUILTIN_LINT_RULES.iter().find(|r| r.code == code)
}

struct RuleEmitter<'a> {
    file: &'a str,
    source: &'a str,
    config: &'a LintConfig,
    out: Vec<Diagnostic>,
}

impl<'a> RuleEmitter<'a> {
    fn new(file: &'a str, source: &'a str, config: &'a LintConfig) -> Self {
        Self {
            file,
            source,
            config,
            out: Vec::new(),
        }
    }

    fn emit(&mut self, code: &'static str, message: String, span: Span, fix: Option<DiagnosticFix>) {
        let Some(meta) = lookup_rule(code) else {
            return;
        };
        let Some(sev) = self.config.effective_severity(
            meta.code,
            meta.name,
            meta.group,
            meta.default_severity,
            meta.opt_in,
        ) else {
            return;
        };
        let mut diag = Diagnostic::new(code, sev, message, span).with_file(self.file.to_string());
        if let Some(f) = fix {
            diag = diag.with_fix(f.with_file(self.file.to_string()));
        }
        self.out.push(diag);
    }

    fn slice(&self, span: Span) -> &'a str {
        let s = span.start.min(self.source.len());
        let e = span.end.min(self.source.len()).max(s);
        if self.source.is_char_boundary(s) && self.source.is_char_boundary(e) {
            &self.source[s..e]
        } else {
            ""
        }
    }
}

/// Runs all per-definition lint rules on a single top-level AST `Item`.
pub fn lint_item(file: &str, source: &str, item: &Item, config: &LintConfig) -> Vec<Diagnostic> {
    let mut ctx = RuleEmitter::new(file, source, config);
    match item {
        Item::Function(f) => lint_fn(&mut ctx, f),
        Item::Struct(s) => lint_struct(&mut ctx, s),
        Item::Enum(e) => lint_enum(&mut ctx, e),
        Item::Trait(t) => lint_trait(&mut ctx, t),
        Item::Impl(imp) => {
            for m in &imp.methods {
                lint_fn(&mut ctx, m);
            }
            for c in &imp.consts {
                lint_const(&mut ctx, c);
            }
        }
        Item::Effect(eff) => {
            if !is_pascal_case(&eff.name) {
                ctx.emit(
                    "W0712",
                    format!("effect `{}` should use `PascalCase` naming", eff.name),
                    find_ident_span(source, eff.span, &eff.name),
                    None,
                );
            }
            for op in &eff.operations {
                if !is_snake_case(&op.name) {
                    ctx.emit(
                        "W0710",
                        format!("effect operation `{}` should use `snake_case` naming", op.name),
                        find_ident_span(source, op.span, &op.name),
                        None,
                    );
                }
            }
        }
        Item::TypeAlias(ta) => {
            if !is_pascal_case(&ta.name) {
                ctx.emit(
                    "W0712",
                    format!("type alias `{}` should use `PascalCase` naming", ta.name),
                    find_ident_span(source, ta.span, &ta.name),
                    None,
                );
            }
        }
        Item::Const(c) => lint_const(&mut ctx, c),
        Item::Static(st) => {
            if !is_screaming_snake_case(&st.name) {
                ctx.emit(
                    "W0713",
                    format!("static `{}` should use `SCREAMING_SNAKE_CASE` naming", st.name),
                    find_ident_span(source, st.span, &st.name),
                    None,
                );
            }
            lint_expr(&mut ctx, &st.init, false);
        }
        Item::Mod(m) => {
            if !is_snake_case(&m.name) {
                ctx.emit(
                    "W0710",
                    format!("module `{}` should use `snake_case` naming", m.name),
                    find_ident_span(source, m.span, &m.name),
                    None,
                );
            }
            if let Some(items) = &m.items {
                for sub in items {
                    let sub_diags = lint_item(file, source, sub, config);
                    ctx.out.extend(sub_diags);
                }
            }
        }
        Item::ExternFn(_) | Item::TraitImpl(_) | Item::Import(_) => {}
    }
    ctx.out
}

/// Runs module-level cross-definition lint rules (`W0733` unused_function, `W0734` unused_import).
pub fn lint_module_level(
    file: &str,
    source: &str,
    program: &Program,
    config: &LintConfig,
) -> Vec<Diagnostic> {
    let mut ctx = RuleEmitter::new(file, source, config);

    // Collect all referenced identifiers, callees, and paths across the program.
    let mut referenced_names: HashSet<String> = HashSet::new();
    for item in &program.items {
        collect_item_refs(item, &mut referenced_names);
    }

    // W0733: unused private functions (skip `main`, `pub*`, `#[test]`, `#[cfg(test)]`, `_`-prefixed).
    for item in &program.items {
        if let Item::Function(f) = item {
            if f.visibility == Visibility::Private
                && f.name != "main"
                && !f.name.starts_with('_')
                && !f.is_test()
                && !f.is_test_only()
                && !referenced_names.contains(&f.name)
            {
                let name_span = find_ident_span(source, f.span, &f.name);
                ctx.emit(
                    "W0733",
                    format!("private function `{}` is never called", f.name),
                    name_span,
                    None,
                );
            }
        }
    }

    // W0734: unused imports (only when an explicit alias or leaf symbol isn't referenced in source).
    for item in &program.items {
        if let Item::Import(imp) = item {
            if imp.is_test_only() {
                continue;
            }
            match &imp.kind {
                ImportKind::Alias(alias) => {
                    if !alias.starts_with('_') && !referenced_names.contains(alias) {
                        ctx.emit(
                            "W0734",
                            format!("imported alias `{}` is never used", alias),
                            imp.span,
                            None,
                        );
                    }
                }
                ImportKind::Simple => {
                    if let Some(leaf) = imp.path.last() {
                        // In Ichor, `import mod_a;` can bring functions into scope directly;
                        // only flag if `import foo::Bar;` (PascalCase symbol) is never referenced.
                        if leaf
                            .chars()
                            .next()
                            .map(|c| c.is_ascii_uppercase())
                            .unwrap_or(false)
                            && !referenced_names.contains(leaf)
                        {
                            ctx.emit(
                                "W0734",
                                format!("imported symbol `{}` is never used", leaf),
                                imp.span,
                                None,
                            );
                        }
                    }
                }
                ImportKind::Glob | ImportKind::Group(_) => {}
            }
        }
    }

    ctx.out
}

fn lint_const(ctx: &mut RuleEmitter<'_>, c: &ConstDef) {
    if !is_screaming_snake_case(&c.name) {
        ctx.emit(
            "W0713",
            format!("constant `{}` should use `SCREAMING_SNAKE_CASE` naming", c.name),
            find_ident_span(ctx.source, c.span, &c.name),
            None,
        );
    }
    lint_expr(ctx, &c.init, false);
}

fn lint_struct(ctx: &mut RuleEmitter<'_>, s: &StructDef) {
    if !is_pascal_case(&s.name) {
        ctx.emit(
            "W0712",
            format!("struct `{}` should use `PascalCase` naming", s.name),
            find_ident_span(ctx.source, s.span, &s.name),
            None,
        );
    }
    for field in &s.fields {
        if !is_snake_case(&field.name) {
            ctx.emit(
                "W0711",
                format!("field `{}` should use `snake_case` naming", field.name),
                find_ident_span(ctx.source, field.span, &field.name),
                None,
            );
        }
    }
}

fn lint_enum(ctx: &mut RuleEmitter<'_>, e: &EnumDef) {
    if !is_pascal_case(&e.name) {
        ctx.emit(
            "W0712",
            format!("enum `{}` should use `PascalCase` naming", e.name),
            find_ident_span(ctx.source, e.span, &e.name),
            None,
        );
    }
    for v in &e.variants {
        if !is_pascal_case(&v.name) {
            ctx.emit(
                "W0712",
                format!("enum variant `{}` should use `PascalCase` naming", v.name),
                find_ident_span(ctx.source, v.span, &v.name),
                None,
            );
        }
    }
}

fn lint_trait(ctx: &mut RuleEmitter<'_>, t: &TraitDef) {
    if !is_pascal_case(&t.name) {
        ctx.emit(
            "W0712",
            format!("trait `{}` should use `PascalCase` naming", t.name),
            find_ident_span(ctx.source, t.span, &t.name),
            None,
        );
    }
    for m in &t.methods {
        if !is_snake_case(&m.sig.name) {
            ctx.emit(
                "W0710",
                format!("trait method `{}` should use `snake_case` naming", m.sig.name),
                find_ident_span(ctx.source, m.sig.span, &m.sig.name),
                None,
            );
        }
        if let Some(body) = &m.default_body {
            lint_block(ctx, body, false);
        }
    }
}

fn lint_fn(ctx: &mut RuleEmitter<'_>, f: &FnDef) {
    // W0710: snake_case function name
    if !is_snake_case(&f.name) {
        ctx.emit(
            "W0710",
            format!("function `{}` should use `snake_case` naming", f.name),
            find_ident_span(ctx.source, f.span, &f.name),
            None,
        );
    }

    // W0711: snake_case parameters
    for p in &f.params {
        if p.name != "self" && !p.name.starts_with('_') && !is_snake_case(&p.name) {
            ctx.emit(
                "W0711",
                format!("parameter `{}` should use `snake_case` naming", p.name),
                find_ident_span(ctx.source, p.span, &p.name),
                None,
            );
        }
    }

    // W0714 (opt-in lexicon rule): borrowing verb performing `.clone()` inside body
    if is_borrowing_verb(&f.name) {
        if let Some(clone_span) = find_clone_call_in_block(&f.body) {
            ctx.emit(
                "W0714",
                format!(
                    "borrowing function `{}` performs a hidden `.clone()`; rename to an explicit cloning verb (e.g. `{}_cloned`)",
                    f.name, f.name
                ),
                clone_span,
                None,
            );
        }
    }

    // W0701: redundant trailing `return expr;` as final statement of a function
    if f.body.tail_expr.is_none() {
        if let Some(last) = f.body.stmts.last() {
            if let StmtKind::Return(Some(_)) = &last.kind {
                ctx.emit(
                    "W0701",
                    "unnecessary explicit `return` on final statement of function".to_string(),
                    last.span,
                    None,
                );
            }
        }
    }

    // Analyze local variable usage & mutability across the function body
    lint_local_bindings(ctx, &f.body);

    // Walk statements and expressions for idiom & performance checks
    lint_block(ctx, &f.body, false);
}

fn lint_block(ctx: &mut RuleEmitter<'_>, block: &Block, in_loop: bool) {
    let mut terminated = false;
    for stmt in &block.stmts {
        if terminated {
            // W0732: unreachable code after return/break/continue
            ctx.emit(
                "W0732",
                "unreachable statement after `return`, `break`, or `continue`".to_string(),
                stmt.span,
                None,
            );
            break;
        }
        lint_stmt(ctx, stmt, in_loop);
        if matches!(
            stmt.kind,
            StmtKind::Return(_) | StmtKind::Break | StmtKind::BreakVal(_) | StmtKind::Continue
        ) {
            terminated = true;
        }
    }
    if let Some(tail) = &block.tail_expr {
        if terminated {
            ctx.emit(
                "W0732",
                "unreachable tail expression after `return`, `break`, or `continue`".to_string(),
                tail.span,
                None,
            );
        } else {
            lint_expr(ctx, tail, in_loop);
        }
    }
}

fn lint_stmt(ctx: &mut RuleEmitter<'_>, stmt: &Stmt, in_loop: bool) {
    match &stmt.kind {
        StmtKind::Let { name, init, .. } => {
            if !name.starts_with('_') && !is_snake_case(name) {
                ctx.emit(
                    "W0711",
                    format!("variable `{}` should use `snake_case` naming", name),
                    find_ident_span(ctx.source, stmt.span, name),
                    None,
                );
            }
            lint_expr(ctx, init, in_loop);
        }
        StmtKind::LetPat { init, .. } => {
            lint_expr(ctx, init, in_loop);
        }
        StmtKind::Assign { target, value } => {
            // W0705: self-assignment (`x = x`)
            if let (ExprKind::Ident(lhs), ExprKind::Ident(rhs)) = (&target.kind, &value.kind) {
                if lhs == rhs {
                    ctx.emit(
                        "W0705",
                        format!("self-assignment of `{}` to itself has no effect", lhs),
                        stmt.span,
                        None,
                    );
                }
            }
            lint_expr(ctx, target, in_loop);
            lint_expr(ctx, value, in_loop);
        }
        StmtKind::Expr(e) => lint_expr(ctx, e, in_loop),
        StmtKind::If {
            cond,
            then_block,
            else_block,
        } => {
            check_redundant_cond_parens(ctx, stmt.span, cond);
            lint_expr(ctx, cond, in_loop);
            check_empty_block(ctx, then_block, "`if`");
            lint_block(ctx, then_block, in_loop);
            if let Some(eb) = else_block {
                check_empty_block(ctx, eb, "`else`");
                lint_block(ctx, eb, in_loop);
            }
        }
        StmtKind::While { cond, body } => {
            check_redundant_cond_parens(ctx, stmt.span, cond);
            lint_expr(ctx, cond, in_loop);
            check_empty_block(ctx, body, "`while`");
            lint_block(ctx, body, true);
        }
        StmtKind::For { iter, body, .. } => {
            lint_expr(ctx, iter, in_loop);
            check_empty_block(ctx, body, "`for`");
            lint_block(ctx, body, true);
        }
        StmtKind::Loop { body } => {
            check_empty_block(ctx, body, "`loop`");
            lint_block(ctx, body, true);
        }
        StmtKind::Scope { body } => lint_block(ctx, body, in_loop),
        StmtKind::Return(Some(e)) | StmtKind::BreakVal(Some(e)) => lint_expr(ctx, e, in_loop),
        StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::BreakVal(None)
        | StmtKind::Continue
        | StmtKind::Error => {}
    }
}

fn check_empty_block(ctx: &mut RuleEmitter<'_>, block: &Block, label: &str) {
    if block.stmts.is_empty() && block.tail_expr.is_none() {
        let text = ctx.slice(block.span);
        // Exempt blocks that contain an explanatory comment
        if !text.contains("//") && !text.contains("/*") {
            ctx.emit(
                "W0703",
                format!("empty {} block", label),
                block.span,
                None,
            );
        }
    }
}

fn check_redundant_cond_parens(ctx: &mut RuleEmitter<'_>, stmt_span: Span, cond: &Expr) {
    let src = ctx.source;
    let slice = ctx.slice(cond.span).trim();
    if slice.starts_with('(') && slice.ends_with(')') && has_matching_outer_parens(slice) {
        let inner = slice[1..slice.len() - 1].trim();
        let fix = DiagnosticFix::new(
            "remove unnecessary parentheses around condition",
            cond.span,
            inner.to_string(),
            FixApplicability::MachineApplicable,
        );
        ctx.emit(
            "W0702",
            "unnecessary parentheses around control-flow condition".to_string(),
            cond.span,
            Some(fix),
        );
        return;
    }

    // Fallback when parser excludes outer `(...)` from `cond.span`.
    let mut left = cond.span.start;
    while left > stmt_span.start && src.as_bytes()[left - 1].is_ascii_whitespace() {
        left -= 1;
    }
    let mut right = cond.span.end;
    while right < stmt_span.end && src.as_bytes()[right].is_ascii_whitespace() {
        right += 1;
    }
    if left > stmt_span.start
        && right < stmt_span.end
        && src.as_bytes()[left - 1] == b'('
        && src.as_bytes()[right] == b')'
    {
        let outer_span = Span::new(left - 1, right + 1);
        let inner = ctx.slice(cond.span).trim();
        let fix = DiagnosticFix::new(
            "remove unnecessary parentheses around condition",
            outer_span,
            inner.to_string(),
            FixApplicability::MachineApplicable,
        );
        ctx.emit(
            "W0702",
            "unnecessary parentheses around control-flow condition".to_string(),
            outer_span,
            Some(fix),
        );
    }
}

fn has_matching_outer_parens(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'(' || bytes[bytes.len() - 1] != b')' {
        return false;
    }
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth = depth.saturating_sub(1);
            if depth == 0 && i < bytes.len() - 1 {
                return false;
            }
        }
    }
    depth == 0
}

fn lint_expr(ctx: &mut RuleEmitter<'_>, expr: &Expr, in_loop: bool) {
    match &expr.kind {
        ExprKind::Binary { op, lhs, rhs } => {
            // W0704: redundant boolean comparison (`x == true`, `x == false`, `x != true`, `x != false`)
            if matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
                let replacement = match (&lhs.kind, &rhs.kind) {
                    (_, ExprKind::BoolLit(b)) => {
                        let lhs_src = ctx.slice(lhs.span);
                        let keep_positive = (*op == BinaryOp::Eq && *b) || (*op == BinaryOp::Ne && !*b);
                        Some(if keep_positive {
                            lhs_src.to_string()
                        } else {
                            format!("!{}", lhs_src)
                        })
                    }
                    (ExprKind::BoolLit(b), _) => {
                        let rhs_src = ctx.slice(rhs.span);
                        let keep_positive = (*op == BinaryOp::Eq && *b) || (*op == BinaryOp::Ne && !*b);
                        Some(if keep_positive {
                            rhs_src.to_string()
                        } else {
                            format!("!{}", rhs_src)
                        })
                    }
                    _ => None,
                };
                if let Some(repl) = replacement {
                    let fix = DiagnosticFix::new(
                        format!("simplify boolean comparison to `{}`", repl),
                        expr.span,
                        repl,
                        FixApplicability::MachineApplicable,
                    );
                    ctx.emit(
                        "W0704",
                        "redundant comparison with boolean literal".to_string(),
                        expr.span,
                        Some(fix),
                    );
                }
            }
            lint_expr(ctx, lhs, in_loop);
            lint_expr(ctx, rhs, in_loop);
        }
        ExprKind::Unary { op, expr: inner } => {
            // W0706: double boolean negation `!!x`
            if *op == UnaryOp::Not {
                if let ExprKind::Unary {
                    op: UnaryOp::Not,
                    expr: innermost,
                } = &inner.kind
                {
                    let repl = ctx.slice(innermost.span).to_string();
                    let fix = DiagnosticFix::new(
                        format!("simplify double negation to `{}`", repl),
                        expr.span,
                        repl,
                        FixApplicability::MachineApplicable,
                    );
                    ctx.emit(
                        "W0706",
                        "redundant double boolean negation (`!!`)".to_string(),
                        expr.span,
                        Some(fix),
                    );
                }
            }
            lint_expr(ctx, inner, in_loop);
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            if method == "clone" && args.is_empty() {
                // W0721: redundant `.clone()` on Copy literal
                if matches!(
                    receiver.kind,
                    ExprKind::IntLit(_)
                        | ExprKind::FloatLit(_)
                        | ExprKind::BoolLit(_)
                        | ExprKind::CharLit(_)
                ) {
                    let repl = ctx.slice(receiver.span).to_string();
                    let fix = DiagnosticFix::new(
                        "remove redundant `.clone()` on `Copy` literal",
                        expr.span,
                        repl,
                        FixApplicability::MachineApplicable,
                    );
                    ctx.emit(
                        "W0721",
                        "redundant `.clone()` on a `Copy` literal value".to_string(),
                        expr.span,
                        Some(fix),
                    );
                } else if in_loop {
                    // W0720: `.clone()` inside loop
                    ctx.emit(
                        "W0720",
                        "calling `.clone()` inside a loop may cause repeated allocations; consider borrowing or hoisting".to_string(),
                        expr.span,
                        None,
                    );
                }
            }

            // W0722: `.collect().len()`, `.collect().is_empty()`, `.collect().iter()`
            if matches!(method.as_str(), "len" | "is_empty" | "iter") && args.is_empty() {
                if let ExprKind::MethodCall {
                    method: inner_m,
                    args: inner_args,
                    ..
                } = &receiver.kind
                {
                    if inner_m == "collect" && inner_args.is_empty() {
                        ctx.emit(
                            "W0722",
                            format!(
                                "needless `.collect()` before `.{}()`; operate directly on the iterator",
                                method
                            ),
                            expr.span,
                            None,
                        );
                    }
                }
            }

            lint_expr(ctx, receiver, in_loop);
            for a in args {
                lint_expr(ctx, a, in_loop);
            }
        }
        ExprKind::Call { args, .. }
        | ExprKind::PathCall { args, .. }
        | ExprKind::SimdAssociatedCall { args, .. } => {
            for a in args {
                lint_expr(ctx, a, in_loop);
            }
        }
        ExprKind::Borrow { expr: e, .. }
        | ExprKind::Move(e)
        | ExprKind::MutArg(e)
        | ExprKind::Deref(e)
        | ExprKind::FieldAccess { base: e, .. }
        | ExprKind::TupleIndex { base: e, .. }
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::TryOp(e)
        | ExprKind::Await(e) => lint_expr(ctx, e, in_loop),
        ExprKind::CallExpr { callee, args } => {
            lint_expr(ctx, callee, in_loop);
            for a in args {
                lint_expr(ctx, a, in_loop);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                lint_expr(ctx, v, in_loop);
            }
        }
        ExprKind::EnumVariant { fields, .. } => match fields {
            EnumVariantInit::Unit => {}
            EnumVariantInit::Tuple(es) => {
                for e in es {
                    lint_expr(ctx, e, in_loop);
                }
            }
            EnumVariantInit::Struct(fs) => {
                for (_, v) in fs {
                    lint_expr(ctx, v, in_loop);
                }
            }
        },
        ExprKind::Tuple(elems) | ExprKind::ArrayLit(elems) => {
            for e in elems {
                lint_expr(ctx, e, in_loop);
            }
        }
        ExprKind::ArrayRepeat { value, .. } => lint_expr(ctx, value, in_loop),
        ExprKind::Index { base, index } => {
            lint_expr(ctx, base, in_loop);
            lint_expr(ctx, index, in_loop);
        }
        ExprKind::Range { start, end, .. } => {
            lint_expr(ctx, start, in_loop);
            lint_expr(ctx, end, in_loop);
        }
        ExprKind::Closure { body, .. } => lint_expr(ctx, body, in_loop),
        ExprKind::Match { scrutinee, arms } => {
            lint_expr(ctx, scrutinee, in_loop);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    lint_expr(ctx, g, in_loop);
                }
                lint_expr(ctx, &arm.body, in_loop);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            lint_expr(ctx, cond, in_loop);
            lint_block(ctx, then_block, in_loop);
            if let Some(eb) = else_branch {
                lint_expr(ctx, eb, in_loop);
            }
        }
        ExprKind::LoopExpr(b) => lint_block(ctx, b, true),
        ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) => lint_block(ctx, b, in_loop),
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            lint_block(ctx, try_block, in_loop);
            lint_block(ctx, catch_block, in_loop);
        }
        ExprKind::Provide { bindings, body } => {
            for (_, e) in bindings {
                lint_expr(ctx, e, in_loop);
            }
            lint_block(ctx, body, in_loop);
        }
        ExprKind::StringInterp { exprs, .. } => {
            for e in exprs {
                lint_expr(ctx, e, in_loop);
            }
        }
        ExprKind::IntLit(_)
        | ExprKind::FloatLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::CharLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::UnitLit
        | ExprKind::Ident(_)
        | ExprKind::PathExpr(_)
        | ExprKind::Error => {}
    }
}

/// Local binding info for `W0730` (unused_variable) and `W0731` (unused_mut).
struct LocalBinding {
    name: String,
    mutable: bool,
    stmt_span: Span,
    name_span: Span,
    read: bool,
    mutated: bool,
}

fn lint_local_bindings(ctx: &mut RuleEmitter<'_>, body: &Block) {
    let mut bindings: Vec<LocalBinding> = Vec::new();
    let mut active_scope: HashMap<String, usize> = HashMap::new();

    collect_block_usage(ctx.source, body, &mut bindings, &mut active_scope);

    for b in bindings {
        if b.name.starts_with('_') {
            continue;
        }
        if !b.read && !b.mutated {
            let fix = DiagnosticFix::new(
                format!("prefix unused variable with `_` (`_{}`)", b.name),
                b.name_span,
                format!("_{}", b.name),
                FixApplicability::MachineApplicable,
            );
            ctx.emit(
                "W0730",
                format!("unused variable `{}`", b.name),
                b.name_span,
                Some(fix),
            );
        } else if b.mutable && !b.mutated {
            let stmt_text = ctx.slice(b.stmt_span);
            let fix = stmt_text.find("mut ").map(|rel| {
                let start = b.stmt_span.start + rel;
                DiagnosticFix::new(
                    "remove unnecessary `mut` qualifier",
                    Span::new(start, start + 4),
                    "",
                    FixApplicability::MachineApplicable,
                )
            });
            ctx.emit(
                "W0731",
                format!("variable `{}` does not need to be mutable", b.name),
                b.name_span,
                fix,
            );
        }
    }
}

fn collect_block_usage(
    source: &str,
    block: &Block,
    bindings: &mut Vec<LocalBinding>,
    scope: &mut HashMap<String, usize>,
) {
    let saved = scope.clone();
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let {
                name,
                mutable,
                init,
                ..
            } => {
                // Evaluate RHS in existing scope before binding `name`
                collect_expr_usage(source, init, bindings, scope, false);
                let idx = bindings.len();
                let name_span = find_ident_span(source, stmt.span, name);
                bindings.push(LocalBinding {
                    name: name.clone(),
                    mutable: *mutable,
                    stmt_span: stmt.span,
                    name_span,
                    read: false,
                    mutated: false,
                });
                scope.insert(name.clone(), idx);
            }
            StmtKind::LetPat { init, .. } => {
                collect_expr_usage(source, init, bindings, scope, false);
            }
            StmtKind::Assign { target, value } => {
                mark_mutated_root(target, bindings, scope);
                collect_expr_usage(source, target, bindings, scope, true);
                collect_expr_usage(source, value, bindings, scope, false);
            }
            StmtKind::Expr(e) => collect_expr_usage(source, e, bindings, scope, false),
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                collect_expr_usage(source, cond, bindings, scope, false);
                collect_block_usage(source, then_block, bindings, scope);
                if let Some(eb) = else_block {
                    collect_block_usage(source, eb, bindings, scope);
                }
            }
            StmtKind::While { cond, body } => {
                collect_expr_usage(source, cond, bindings, scope, false);
                collect_block_usage(source, body, bindings, scope);
            }
            StmtKind::For { iter, body, .. } => {
                collect_expr_usage(source, iter, bindings, scope, false);
                collect_block_usage(source, body, bindings, scope);
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => {
                collect_block_usage(source, body, bindings, scope);
            }
            StmtKind::Return(Some(e)) | StmtKind::BreakVal(Some(e)) => {
                collect_expr_usage(source, e, bindings, scope, false);
            }
            StmtKind::Return(None)
            | StmtKind::Break
            | StmtKind::BreakVal(None)
            | StmtKind::Continue
            | StmtKind::Error => {}
        }
    }
    if let Some(tail) = &block.tail_expr {
        collect_expr_usage(source, tail, bindings, scope, false);
    }
    *scope = saved;
}

fn mark_mutated_root(
    target: &Expr,
    bindings: &mut [LocalBinding],
    scope: &HashMap<String, usize>,
) {
    match &target.kind {
        ExprKind::Ident(name) => {
            if let Some(&idx) = scope.get(name) {
                bindings[idx].mutated = true;
            }
        }
        ExprKind::FieldAccess { base, .. }
        | ExprKind::TupleIndex { base, .. }
        | ExprKind::Index { base, .. } => mark_mutated_root(base, bindings, scope),
        ExprKind::Deref(inner) => mark_mutated_root(inner, bindings, scope),
        _ => {}
    }
}

fn collect_expr_usage(
    source: &str,
    expr: &Expr,
    bindings: &mut Vec<LocalBinding>,
    scope: &mut HashMap<String, usize>,
    is_assign_target: bool,
) {
    match &expr.kind {
        ExprKind::Ident(name) => {
            if let Some(&idx) = scope.get(name) {
                if !is_assign_target {
                    bindings[idx].read = true;
                }
            }
        }
        ExprKind::Borrow { mutable, expr: e } => {
            if *mutable {
                mark_mutated_root(e, bindings, scope);
            }
            collect_expr_usage(source, e, bindings, scope, false);
        }
        ExprKind::MutArg(e) => {
            mark_mutated_root(e, bindings, scope);
            collect_expr_usage(source, e, bindings, scope, false);
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            // Mutating method calls (push, pop, insert, remove, clear, set_*, etc.) mutate receiver.
            if is_mutating_method(method) {
                mark_mutated_root(receiver, bindings, scope);
            }
            collect_expr_usage(source, receiver, bindings, scope, false);
            for a in args {
                collect_expr_usage(source, a, bindings, scope, false);
            }
        }
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Move(e)
        | ExprKind::Deref(e)
        | ExprKind::FieldAccess { base: e, .. }
        | ExprKind::TupleIndex { base: e, .. }
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::TryOp(e)
        | ExprKind::Await(e) => collect_expr_usage(source, e, bindings, scope, is_assign_target),
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_expr_usage(source, lhs, bindings, scope, false);
            collect_expr_usage(source, rhs, bindings, scope, false);
        }
        ExprKind::Call { args, .. }
        | ExprKind::PathCall { args, .. }
        | ExprKind::SimdAssociatedCall { args, .. } => {
            for a in args {
                collect_expr_usage(source, a, bindings, scope, false);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            collect_expr_usage(source, callee, bindings, scope, false);
            for a in args {
                collect_expr_usage(source, a, bindings, scope, false);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                collect_expr_usage(source, v, bindings, scope, false);
            }
        }
        ExprKind::EnumVariant { fields, .. } => match fields {
            EnumVariantInit::Unit => {}
            EnumVariantInit::Tuple(es) => {
                for e in es {
                    collect_expr_usage(source, e, bindings, scope, false);
                }
            }
            EnumVariantInit::Struct(fs) => {
                for (_, v) in fs {
                    collect_expr_usage(source, v, bindings, scope, false);
                }
            }
        },
        ExprKind::Tuple(es) | ExprKind::ArrayLit(es) | ExprKind::StringInterp { exprs: es, .. } => {
            for e in es {
                collect_expr_usage(source, e, bindings, scope, false);
            }
        }
        ExprKind::ArrayRepeat { value, .. } => {
            collect_expr_usage(source, value, bindings, scope, false);
        }
        ExprKind::Index { base, index } => {
            collect_expr_usage(source, base, bindings, scope, is_assign_target);
            collect_expr_usage(source, index, bindings, scope, false);
        }
        ExprKind::Range { start, end, .. } => {
            collect_expr_usage(source, start, bindings, scope, false);
            collect_expr_usage(source, end, bindings, scope, false);
        }
        ExprKind::Closure { body, .. } => {
            collect_expr_usage(source, body, bindings, scope, false);
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_expr_usage(source, scrutinee, bindings, scope, false);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_expr_usage(source, g, bindings, scope, false);
                }
                collect_expr_usage(source, &arm.body, bindings, scope, false);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            collect_expr_usage(source, cond, bindings, scope, false);
            collect_block_usage(source, then_block, bindings, scope);
            if let Some(eb) = else_branch {
                collect_expr_usage(source, eb, bindings, scope, false);
            }
        }
        ExprKind::LoopExpr(b) | ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) => {
            collect_block_usage(source, b, bindings, scope);
        }
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_block_usage(source, try_block, bindings, scope);
            collect_block_usage(source, catch_block, bindings, scope);
        }
        ExprKind::Provide { bindings: pb, body } => {
            for (_, e) in pb {
                collect_expr_usage(source, e, bindings, scope, false);
            }
            collect_block_usage(source, body, bindings, scope);
        }
        ExprKind::IntLit(_)
        | ExprKind::FloatLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::CharLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::UnitLit
        | ExprKind::PathExpr(_)
        | ExprKind::Error => {}
    }
}

fn is_mutating_method(name: &str) -> bool {
    matches!(
        name,
        "push"
            | "pop"
            | "insert"
            | "remove"
            | "swap"
            | "clear"
            | "truncate"
            | "retain"
            | "sort"
            | "reverse"
            | "extend"
            | "append"
            | "drain"
            | "reserve"
    ) || name.starts_with("set_")
        || name.ends_with("_mut")
}

fn is_borrowing_verb(name: &str) -> bool {
    if name.ends_with("_cloned") || name == "clone" {
        return false;
    }
    matches!(
        name,
        "get" | "first" | "last" | "peek" | "find" | "filter" | "iter"
    ) || name.starts_with("as_")
}

fn find_clone_call_in_block(block: &Block) -> Option<Span> {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let { init, .. }
            | StmtKind::LetPat { init, .. }
            | StmtKind::Expr(init)
            | StmtKind::Return(Some(init))
            | StmtKind::BreakVal(Some(init)) => {
                if let Some(s) = find_clone_call_in_expr(init) {
                    return Some(s);
                }
            }
            StmtKind::Assign { target, value } => {
                if let Some(s) = find_clone_call_in_expr(target).or_else(|| find_clone_call_in_expr(value)) {
                    return Some(s);
                }
            }
            StmtKind::If { cond, then_block, else_block } => {
                if let Some(s) = find_clone_call_in_expr(cond)
                    .or_else(|| find_clone_call_in_block(then_block))
                    .or_else(|| else_block.as_ref().and_then(find_clone_call_in_block))
                {
                    return Some(s);
                }
            }
            StmtKind::While { cond, body } => {
                if let Some(s) = find_clone_call_in_expr(cond).or_else(|| find_clone_call_in_block(body)) {
                    return Some(s);
                }
            }
            StmtKind::For { iter, body, .. } => {
                if let Some(s) = find_clone_call_in_expr(iter).or_else(|| find_clone_call_in_block(body)) {
                    return Some(s);
                }
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => {
                if let Some(s) = find_clone_call_in_block(body) {
                    return Some(s);
                }
            }
            _ => {}
        }
    }
    block.tail_expr.as_deref().and_then(find_clone_call_in_expr)
}

fn find_clone_call_in_expr(expr: &Expr) -> Option<Span> {
    match &expr.kind {
        ExprKind::MethodCall { method, receiver, args } => {
            if method == "clone" && args.is_empty() {
                return Some(expr.span);
            }
            find_clone_call_in_expr(receiver)
                .or_else(|| args.iter().find_map(find_clone_call_in_expr))
        }
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Borrow { expr: e, .. }
        | ExprKind::Move(e)
        | ExprKind::MutArg(e)
        | ExprKind::Deref(e)
        | ExprKind::FieldAccess { base: e, .. }
        | ExprKind::TupleIndex { base: e, .. }
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::TryOp(e)
        | ExprKind::Await(e)
        | ExprKind::ArrayRepeat { value: e, .. }
        | ExprKind::Closure { body: e, .. } => find_clone_call_in_expr(e),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Index { base: lhs, index: rhs }
        | ExprKind::Range { start: lhs, end: rhs, .. } => {
            find_clone_call_in_expr(lhs).or_else(|| find_clone_call_in_expr(rhs))
        }
        ExprKind::Call { args, .. }
        | ExprKind::PathCall { args, .. }
        | ExprKind::SimdAssociatedCall { args, .. }
        | ExprKind::Tuple(args)
        | ExprKind::ArrayLit(args)
        | ExprKind::StringInterp { exprs: args, .. } => args.iter().find_map(find_clone_call_in_expr),
        ExprKind::StructLit { fields, .. } => fields.iter().find_map(|(_, v)| find_clone_call_in_expr(v)),
        ExprKind::BlockExpr(b) | ExprKind::LoopExpr(b) | ExprKind::UnsafeBlock(b) => {
            find_clone_call_in_block(b)
        }
        ExprKind::IfExpr { cond, then_block, else_branch } => {
            find_clone_call_in_expr(cond)
                .or_else(|| find_clone_call_in_block(then_block))
                .or_else(|| else_branch.as_deref().and_then(find_clone_call_in_expr))
        }
        ExprKind::Match { scrutinee, arms } => {
            find_clone_call_in_expr(scrutinee).or_else(|| {
                arms.iter().find_map(|a| {
                    a.guard
                        .as_ref()
                        .and_then(find_clone_call_in_expr)
                        .or_else(|| find_clone_call_in_expr(&a.body))
                })
            })
        }
        _ => None,
    }
}

fn collect_item_refs(item: &Item, out: &mut HashSet<String>) {
    match item {
        Item::Function(f) => {
            for p in &f.params {
                collect_type_refs(&p.ty, out);
            }
            if let Some(rt) = &f.return_type {
                collect_type_refs(rt, out);
            }
            collect_block_refs(&f.body, out);
        }
        Item::Struct(s) => {
            for f in &s.fields {
                collect_type_refs(&f.ty, out);
            }
        }
        Item::Enum(e) => {
            for v in &e.variants {
                match &v.kind {
                    VariantKind::Unit => {}
                    VariantKind::Tuple(ts) => {
                        for t in ts {
                            collect_type_refs(t, out);
                        }
                    }
                    VariantKind::Struct(fs) => {
                        for f in fs {
                            collect_type_refs(&f.ty, out);
                        }
                    }
                }
            }
        }
        Item::Impl(imp) => {
            collect_type_refs(&imp.target_type, out);
            for m in &imp.methods {
                collect_block_refs(&m.body, out);
            }
        }
        Item::Const(c) => {
            collect_type_refs(&c.ty, out);
            collect_expr_refs(&c.init, out);
        }
        Item::Static(s) => {
            collect_type_refs(&s.ty, out);
            collect_expr_refs(&s.init, out);
        }
        Item::Mod(m) => {
            if let Some(items) = &m.items {
                for sub in items {
                    collect_item_refs(sub, out);
                }
            }
        }
        _ => {}
    }
}

fn collect_type_refs(ty: &TypeExpr, out: &mut HashSet<String>) {
    match &ty.kind {
        TypeExprKind::Named(n) => {
            out.insert(n.clone());
        }
        TypeExprKind::Path(segs) => {
            for s in segs {
                out.insert(s.clone());
            }
        }
        TypeExprKind::Generic { name, args } => {
            out.insert(name.clone());
            for a in args {
                if let TypeArg::Type(t) = a {
                    collect_type_refs(t, out);
                }
            }
        }
        TypeExprKind::Tuple(ts) => {
            for t in ts {
                collect_type_refs(t, out);
            }
        }
        TypeExprKind::Slice(t)
        | TypeExprKind::Ref { inner: t, .. }
        | TypeExprKind::RawPtr { inner: t, .. }
        | TypeExprKind::Box(t)
        | TypeExprKind::Array { elem: t, .. }
        | TypeExprKind::Simd { elem: t, .. } => collect_type_refs(t, out),
        TypeExprKind::FnPtr { params, ret, .. } => {
            for p in params {
                collect_type_refs(p, out);
            }
            if let Some(r) = ret {
                collect_type_refs(r, out);
            }
        }
        TypeExprKind::Unit | TypeExprKind::Error => {}
    }
}

fn collect_block_refs(block: &Block, out: &mut HashSet<String>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let { ty, init, .. } | StmtKind::LetPat { ty, init, .. } => {
                if let Some(t) = ty {
                    collect_type_refs(t, out);
                }
                collect_expr_refs(init, out);
            }
            StmtKind::Assign { target, value } => {
                collect_expr_refs(target, out);
                collect_expr_refs(value, out);
            }
            StmtKind::Expr(e) | StmtKind::Return(Some(e)) | StmtKind::BreakVal(Some(e)) => {
                collect_expr_refs(e, out);
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                collect_expr_refs(cond, out);
                collect_block_refs(then_block, out);
                if let Some(eb) = else_block {
                    collect_block_refs(eb, out);
                }
            }
            StmtKind::While { cond, body } => {
                collect_expr_refs(cond, out);
                collect_block_refs(body, out);
            }
            StmtKind::For { iter, body, .. } => {
                collect_expr_refs(iter, out);
                collect_block_refs(body, out);
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => collect_block_refs(body, out),
            _ => {}
        }
    }
    if let Some(tail) = &block.tail_expr {
        collect_expr_refs(tail, out);
    }
}

fn collect_expr_refs(expr: &Expr, out: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Ident(n) => {
            out.insert(n.clone());
        }
        ExprKind::PathExpr(segs) => {
            for s in segs {
                out.insert(s.clone());
            }
        }
        ExprKind::Call {
            callee,
            type_args,
            args,
        } => {
            out.insert(callee.clone());
            for ty in type_args {
                collect_type_refs(ty, out);
            }
            for a in args {
                collect_expr_refs(a, out);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            collect_expr_refs(callee, out);
            for a in args {
                collect_expr_refs(a, out);
            }
        }
        ExprKind::PathCall { path, args, .. } => {
            for s in path {
                out.insert(s.clone());
            }
            for a in args {
                collect_expr_refs(a, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            collect_expr_refs(receiver, out);
            for a in args {
                collect_expr_refs(a, out);
            }
        }
        ExprKind::StructLit {
            name,
            type_args,
            fields,
        } => {
            out.insert(name.clone());
            for ty in type_args {
                collect_type_refs(ty, out);
            }
            for (_, v) in fields {
                collect_expr_refs(v, out);
            }
        }
        ExprKind::EnumVariant {
            enum_name,
            variant,
            fields,
        } => {
            if let Some(en) = enum_name {
                out.insert(en.clone());
            }
            out.insert(variant.clone());
            match fields {
                EnumVariantInit::Unit => {}
                EnumVariantInit::Tuple(es) => {
                    for e in es {
                        collect_expr_refs(e, out);
                    }
                }
                EnumVariantInit::Struct(fs) => {
                    for (_, v) in fs {
                        collect_expr_refs(v, out);
                    }
                }
            }
        }
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Borrow { expr: e, .. }
        | ExprKind::Move(e)
        | ExprKind::MutArg(e)
        | ExprKind::Deref(e)
        | ExprKind::FieldAccess { base: e, .. }
        | ExprKind::TupleIndex { base: e, .. }
        | ExprKind::TryOp(e)
        | ExprKind::Await(e)
        | ExprKind::ArrayRepeat { value: e, .. }
        | ExprKind::Closure { body: e, .. } => collect_expr_refs(e, out),
        ExprKind::Cast { expr: e, ty } => {
            collect_expr_refs(e, out);
            collect_type_refs(ty, out);
        }
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Index { base: lhs, index: rhs }
        | ExprKind::Range { start: lhs, end: rhs, .. } => {
            collect_expr_refs(lhs, out);
            collect_expr_refs(rhs, out);
        }
        ExprKind::Tuple(es)
        | ExprKind::ArrayLit(es)
        | ExprKind::StringInterp { exprs: es, .. }
        | ExprKind::SimdAssociatedCall { args: es, .. } => {
            for e in es {
                collect_expr_refs(e, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_expr_refs(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_expr_refs(g, out);
                }
                collect_expr_refs(&arm.body, out);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            collect_expr_refs(cond, out);
            collect_block_refs(then_block, out);
            if let Some(eb) = else_branch {
                collect_expr_refs(eb, out);
            }
        }
        ExprKind::LoopExpr(b) | ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) => {
            collect_block_refs(b, out);
        }
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_block_refs(try_block, out);
            collect_block_refs(catch_block, out);
        }
        ExprKind::Provide { bindings, body } => {
            for (p, e) in bindings {
                for s in p {
                    out.insert(s.clone());
                }
                collect_expr_refs(e, out);
            }
            collect_block_refs(body, out);
        }
        _ => {}
    }
}

/// Finds the exact span of identifier `ident` within `container_span`.
fn find_ident_span(source: &str, container_span: Span, ident: &str) -> Span {
    let start = container_span.start.min(source.len());
    let end = container_span.end.min(source.len()).max(start);
    if !source.is_char_boundary(start) || !source.is_char_boundary(end) {
        return container_span;
    }
    let slice = &source[start..end];
    let mut search_from = 0usize;
    while let Some(pos) = slice[search_from..].find(ident) {
        let abs = search_from + pos;
        let before_ok = abs == 0 || !is_ident_char(slice.as_bytes()[abs - 1]);
        let after_idx = abs + ident.len();
        let after_ok = after_idx >= slice.len() || !is_ident_char(slice.as_bytes()[after_idx]);
        if before_ok && after_ok {
            return Span::new(start + abs, start + after_idx);
        }
        search_from = abs + 1;
    }
    container_span
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub fn is_snake_case(name: &str) -> bool {
    let trimmed = name.trim_start_matches('_');
    if trimmed.is_empty() {
        return true;
    }
    trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub fn is_pascal_case(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_uppercase() {
        return false;
    }
    !name.contains('_')
}

pub fn is_screaming_snake_case(name: &str) -> bool {
    let trimmed = name.trim_start_matches('_');
    if trimmed.is_empty() {
        return true;
    }
    trimmed
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}
