use ichor_ast::*;
use ichor_lexer::{Token, TokenKind};
use ichor_span::{Diagnostic, DiagnosticFix, FixApplicability, Span};

type WherePredicates = Vec<(String, Vec<Vec<String>>)>;

/// Hard recursion depth limit to prevent stack overflow on deeply nested inputs.
const MAX_RECURSION_DEPTH: usize = 64;

pub fn parse(tokens: &[Token]) -> Result<Program, Vec<Diagnostic>> {
    parse_with_module_id(tokens, ModuleId::ROOT)
}

pub fn parse_with_module_id(
    tokens: &[Token],
    module_id: ModuleId,
) -> Result<Program, Vec<Diagnostic>> {
    let (prog, errors) = parse_lossy_with_module_id(tokens, module_id);
    if errors.is_empty() {
        Ok(prog)
    } else {
        Err(errors)
    }
}

/// Error-recovering parse that always returns the best-effort partial AST alongside diagnostics.
pub fn parse_lossy(tokens: &[Token]) -> (Program, Vec<Diagnostic>) {
    parse_lossy_with_module_id(tokens, ModuleId::ROOT)
}

/// Error-recovering parse with explicit `ModuleId`, assigning module-local `LocalExprId`s
/// starting from 0 independently of any other module.
pub fn parse_lossy_with_module_id(
    tokens: &[Token],
    module_id: ModuleId,
) -> (Program, Vec<Diagnostic>) {
    let mut parser = Parser {
        tokens,
        pos: 0,
        module_id,
        next_expr_id: 0,
        errors: Vec::new(),
        recover_stmts: true,
        grouping_depth: 0,
        recursion_depth: 0,
        recursion_limit_reported: false,
        pending_gt: false,
    };
    let prog = parser.parse_program();
    (prog, parser.errors)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    module_id: ModuleId,
    next_expr_id: u32,
    errors: Vec<Diagnostic>,
    recover_stmts: bool,
    grouping_depth: usize,
    recursion_depth: usize,
    recursion_limit_reported: bool,
    pending_gt: bool,
}

impl<'a> Parser<'a> {
    fn with_recursion_guard<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, ()>,
    ) -> Result<T, ()> {
        if self.recursion_depth >= MAX_RECURSION_DEPTH {
            let tok = self.peek().clone();
            if !self.recursion_limit_reported {
                self.recursion_limit_reported = true;
                self.errors.push(
                    Diagnostic::error(
                        "E0119",
                        format!(
                            "maximum parser recursion depth ({}) exceeded",
                            MAX_RECURSION_DEPTH
                        ),
                        tok.span,
                    )
                    .with_primary_label("nesting depth limit exceeded here"),
                );
            }
            return Err(());
        }
        self.recursion_depth += 1;
        let res = f(self);
        self.recursion_depth -= 1;
        res
    }
    fn alloc_id(&mut self) -> LocalExprId {
        let id = LocalExprId(self.next_expr_id);
        self.next_expr_id += 1;
        id
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn peek_at(&self, offset: usize) -> &Token {
        &self.tokens[(self.pos + offset).min(self.tokens.len() - 1)]
    }

    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn check(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(&self.peek().kind) == std::mem::discriminant(kind)
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn prev_span(&self) -> Span {
        if self.pos > 0 {
            self.tokens[(self.pos - 1).min(self.tokens.len() - 1)].span
        } else {
            Span::dummy()
        }
    }

    fn prev_end(&self) -> usize {
        self.prev_span().end
    }

    fn expect(&mut self, kind: &TokenKind, expected_desc: &str) -> Result<Token, ()> {
        if self.check(kind) {
            Ok(self.bump())
        } else {
            let tok = self.peek().clone();
            let mut diag = Diagnostic::error(
                "E0110",
                format!("expected {}, found `{:?}`", expected_desc, tok.kind),
                tok.span,
            )
            .with_primary_label(format!("expected {} here", expected_desc));
            if matches!(kind, TokenKind::Semi) {
                let insert_at = self.prev_end();
                diag = diag.with_fix(DiagnosticFix::new(
                    "insert missing `;`",
                    Span::new(insert_at, insert_at),
                    ";",
                    FixApplicability::MachineApplicable,
                ));
            }
            self.errors.push(diag);
            Err(())
        }
    }

    fn eat_stmt_end(&mut self) -> Result<Span, ()> {
        if self.check(&TokenKind::Semi) {
            let mut end = self.bump().span;
            while self.check(&TokenKind::Semi) {
                end = self.bump().span;
            }
            Ok(end)
        } else if self.check(&TokenKind::RBrace)
            || self.check(&TokenKind::Eof)
            || self.peek().newline_before
        {
            Ok(self.prev_span())
        } else {
            let tok = self.peek().clone();
            let insert_at = self.prev_end();
            self.errors.push(
                Diagnostic::error(
                    "E0110",
                    format!("expected `;` or newline, found `{:?}`", tok.kind),
                    tok.span,
                )
                .with_primary_label("expected `;` here")
                .with_fix(DiagnosticFix::new(
                    "insert missing `;`",
                    Span::new(insert_at, insert_at),
                    ";",
                    FixApplicability::MachineApplicable,
                )),
            );
            Err(())
        }
    }

    fn expect_ident(&mut self) -> Result<(String, Span), ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Ident(name) => {
                self.bump();
                Ok((name, tok.span))
            }
            // Contextual keyword compatibility: `let view: view i64 = ...`
            TokenKind::View => {
                self.bump();
                Ok(("view".to_string(), tok.span))
            }
            _ => {
                self.errors.push(Diagnostic::error(
                    "E0111",
                    format!("expected identifier, found `{:?}`", tok.kind),
                    tok.span,
                ));
                Err(())
            }
        }
    }

    fn expect_type_ident(&mut self) -> Result<(String, Span), ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Ident(name) => {
                self.bump();
                Ok((name, tok.span))
            }
            _ => {
                self.errors.push(Diagnostic::error(
                    "E0111",
                    format!("expected identifier, found `{:?}`", tok.kind),
                    tok.span,
                ));
                Err(())
            }
        }
    }

    fn parse_program(&mut self) -> Program {
        let items = self.parse_items_until(None);
        Program { items }
    }

    fn parse_items_until(&mut self, stop: Option<TokenKind>) -> Vec<Item> {
        let mut items = Vec::new();
        while !self.check(&TokenKind::Eof) {
            if let Some(ref s) = stop {
                if self.check(s) {
                    break;
                }
            }
            if self.eat(&TokenKind::Semi) {
                continue;
            }
            let prev_pos = self.pos;
            if let Ok(parsed) = self.parse_top_item() {
                items.extend(parsed);
            } else {
                self.sync_item_after(prev_pos, stop.as_ref());
            }
            if self.pos == prev_pos && !self.check(&TokenKind::Eof) {
                if stop.as_ref().is_some_and(|s| self.check(s)) {
                    break;
                }
                self.bump();
            }
        }
        items
    }

    fn parse_top_item(&mut self) -> Result<Vec<Item>, ()> {
        let (fn_attrs, struct_attrs, attr_start) = self.parse_any_attributes()?;
        let visibility = self.parse_visibility()?;

        match self.peek().kind {
            TokenKind::Mod => {
                let m = self.parse_mod(visibility)?;
                Ok(vec![Item::Mod(m)])
            }
            TokenKind::Import | TokenKind::Use => {
                let mut imp = self.parse_import()?;
                imp.attrs = fn_attrs;
                Ok(vec![Item::Import(imp)])
            }
            TokenKind::Struct => {
                let mut s = self.parse_struct_after_attrs(struct_attrs, attr_start)?;
                s.visibility = visibility;
                Ok(vec![Item::Struct(s)])
            }
            TokenKind::Enum => {
                let e = self.parse_enum(visibility, struct_attrs, attr_start)?;
                Ok(vec![Item::Enum(e)])
            }
            TokenKind::Trait => {
                let t = self.parse_trait(visibility)?;
                Ok(vec![Item::Trait(t)])
            }
            TokenKind::Effect => {
                let eff = self.parse_effect(visibility)?;
                Ok(vec![Item::Effect(eff)])
            }
            TokenKind::Type => {
                let ta = self.parse_type_alias(visibility)?;
                Ok(vec![Item::TypeAlias(ta)])
            }
            TokenKind::Const if !matches!(self.peek_at(1).kind, TokenKind::Fn) => {
                let c = self.parse_const(visibility)?;
                Ok(vec![Item::Const(c)])
            }
            TokenKind::Static => {
                let st = self.parse_static(visibility)?;
                Ok(vec![Item::Static(st)])
            }
            TokenKind::Extern => {
                let ext_fns = self.parse_extern()?;
                Ok(ext_fns.into_iter().map(Item::ExternFn).collect())
            }
            TokenKind::Unsafe if matches!(self.peek_at(1).kind, TokenKind::Impl) => {
                self.parse_impl_or_marker()
            }
            TokenKind::Impl => self.parse_impl_or_marker(),
            TokenKind::Fn | TokenKind::Unsafe | TokenKind::Async | TokenKind::Const => {
                let mut f = self.parse_fn(visibility)?;
                f.attrs = fn_attrs;
                Ok(vec![Item::Function(f)])
            }
            _ => {
                let tok = self.bump();
                self.errors.push(Diagnostic::error(
                    "E0112",
                    format!(
                        "expected top-level item (`fn`, `struct`, `enum`, `trait`, `impl`, `effect`, `type`, `mod`, `const`, `static`, `extern`, or `import`), found `{:?}`",
                        tok.kind
                    ),
                    tok.span,
                ));
                Err(())
            }
        }
    }

    fn sync_item_after(&mut self, prev_pos: usize, stop: Option<&TokenKind>) {
        if self.pos == prev_pos && !self.check(&TokenKind::Eof) {
            if stop.is_some_and(|s| self.check(s)) {
                return;
            }
            self.bump();
        }
        while !self.check(&TokenKind::Eof) {
            if stop.is_some_and(|s| self.check(s)) {
                break;
            }
            if matches!(
                self.peek().kind,
                TokenKind::Hash
                    | TokenKind::At
                    | TokenKind::Pub
                    | TokenKind::Fn
                    | TokenKind::Unsafe
                    | TokenKind::Async
                    | TokenKind::Extern
                    | TokenKind::Static
                    | TokenKind::Const
                    | TokenKind::Struct
                    | TokenKind::Enum
                    | TokenKind::Trait
                    | TokenKind::Impl
                    | TokenKind::Effect
                    | TokenKind::Type
                    | TokenKind::Mod
                    | TokenKind::Import
                    | TokenKind::Use
            ) {
                break;
            }
            self.bump();
        }
    }

    fn parse_visibility(&mut self) -> Result<Visibility, ()> {
        if !self.eat(&TokenKind::Pub) {
            return Ok(Visibility::Private);
        }
        if self.eat(&TokenKind::LParen) {
            let vis = if self.eat(&TokenKind::Pkg) {
                Visibility::PubPkg
            } else if self.eat(&TokenKind::Super) {
                Visibility::PubSuper
            } else {
                let tok = self.peek().clone();
                self.errors.push(Diagnostic::error(
                    "E0110",
                    format!(
                        "invalid visibility scope `{:?}` (expected `pkg` or `super`)",
                        tok.kind
                    ),
                    tok.span,
                ));
                return Err(());
            };
            self.expect(&TokenKind::RParen, "`)`")?;
            Ok(vis)
        } else {
            Ok(Visibility::Pub)
        }
    }

    fn parse_any_attributes(&mut self) -> Result<(Vec<Attribute>, StructAttrs, Option<Span>), ()> {
        let mut fn_attrs = Vec::new();
        let mut struct_attrs = StructAttrs::default();
        let mut first_span: Option<Span> = None;
        let mut explicit_repr = false;

        while self.check(&TokenKind::Hash) || self.check(&TokenKind::At) {
            if self.check(&TokenKind::Hash) {
                let start = self.bump().span;
                first_span.get_or_insert(start);
                self.expect(&TokenKind::LBracket, "`[`")?;
                let (name, _) = self.expect_ident()?;
                let mut args = Vec::new();
                if self.eat(&TokenKind::LParen) {
                    while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                        args.push(self.parse_attr_arg_string()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(&TokenKind::RParen, "`)`")?;
                } else if self.eat(&TokenKind::Eq) {
                    args.push(self.parse_attr_arg_string()?);
                }
                let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                fn_attrs.push(Attribute {
                    name,
                    args,
                    span: start.merge(end),
                });
            } else {
                let at_span = self.bump().span;
                first_span.get_or_insert(at_span);
                let (attr_name, name_span) = self.expect_type_ident()?;
                match attr_name.as_str() {
                    "repr" => {
                        self.expect(&TokenKind::LParen, "`(`")?;
                        let (arg, arg_span) = self.expect_ident()?;
                        let kind = match arg.as_str() {
                            "C" => ReprKind::C,
                            "packed" => ReprKind::Packed,
                            "ichor" | "Ichor" => ReprKind::Ichor,
                            _ => {
                                self.errors.push(Diagnostic::error(
                                    "E0115",
                                    format!(
                                        "unknown `@repr` argument `{}` (expected `C`, `packed`, or `ichor`)",
                                        arg
                                    ),
                                    arg_span,
                                ));
                                return Err(());
                            }
                        };
                        if explicit_repr && struct_attrs.repr != kind {
                            self.errors.push(Diagnostic::error(
                                "E0116",
                                "conflicting `@repr(...)` attributes on struct",
                                at_span.merge(arg_span),
                            ));
                            return Err(());
                        }
                        struct_attrs.repr = kind;
                        explicit_repr = true;
                        self.expect(&TokenKind::RParen, "`)`")?;
                    }
                    "align" => {
                        self.expect(&TokenKind::LParen, "`(`")?;
                        let tok = self.peek().clone();
                        match tok.kind {
                            TokenKind::IntLit(n) => {
                                self.bump();
                                if n <= 0 || (n as usize & (n as usize - 1)) != 0 {
                                    self.errors.push(Diagnostic::error(
                                        "E0242",
                                        format!(
                                            "`@align({})` requires a positive power-of-two alignment",
                                            n
                                        ),
                                        tok.span,
                                    ));
                                    return Err(());
                                }
                                let align_val = n as usize;
                                struct_attrs.align = Some(
                                    struct_attrs
                                        .align
                                        .map_or(align_val, |prev| prev.max(align_val)),
                                );
                            }
                            _ => {
                                self.errors.push(Diagnostic::error(
                                    "E0117",
                                    format!(
                                        "expected positive power-of-two integer literal in `@align(...)`, found `{:?}`",
                                        tok.kind
                                    ),
                                    tok.span,
                                ));
                                return Err(());
                            }
                        }
                        self.expect(&TokenKind::RParen, "`)`")?;
                    }
                    "layout" => {
                        self.expect(&TokenKind::LParen, "`(`")?;
                        let (arg, arg_span) = self.expect_ident()?;
                        match arg.as_str() {
                            "SoA" => struct_attrs.layout_soa = true,
                            "AoS" => struct_attrs.layout_soa = false,
                            _ => {
                                self.errors.push(Diagnostic::error(
                                    "E0118",
                                    format!(
                                        "unknown `@layout` argument `{}` (expected `SoA` or `AoS`)",
                                        arg
                                    ),
                                    arg_span,
                                ));
                                return Err(());
                            }
                        }
                        self.expect(&TokenKind::RParen, "`)`")?;
                    }
                    "derive" => {
                        self.expect(&TokenKind::LParen, "`(`")?;
                        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                            let (trait_name, _) = self.expect_ident()?;
                            struct_attrs.derives.push(trait_name);
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                        }
                        self.expect(&TokenKind::RParen, "`)`")?;
                    }
                    "inline" | "fast_math" | "multiversion" | "test" | "ignore" | "should_panic" => {
                        let mut args = Vec::new();
                        let mut end = name_span;
                        if self.eat(&TokenKind::LParen) {
                            while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                                args.push(self.parse_attr_arg_string()?);
                                if !self.eat(&TokenKind::Comma) {
                                    break;
                                }
                            }
                            end = self.expect(&TokenKind::RParen, "`)`")?.span;
                        }
                        fn_attrs.push(Attribute {
                            name: attr_name,
                            args,
                            span: at_span.merge(end),
                        });
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0115",
                            format!(
                                "unknown attribute `@{}` (expected `@derive`, `@repr`, `@align`, or `@layout`)",
                                attr_name
                            ),
                            at_span.merge(name_span),
                        ));
                        return Err(());
                    }
                }
            }
        }

        Ok((fn_attrs, struct_attrs, first_span))
    }

    fn parse_attr_arg_string(&mut self) -> Result<String, ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Ident(s) => {
                self.bump();
                if self.eat(&TokenKind::Eq) {
                    let v = self.parse_attr_arg_string()?;
                    Ok(format!("{}={}", s, v))
                } else {
                    Ok(s)
                }
            }
            TokenKind::IntLit(n) => {
                self.bump();
                Ok(n.to_string())
            }
            TokenKind::StringLit(s) => {
                self.bump();
                Ok(s)
            }
            TokenKind::True => {
                self.bump();
                Ok("true".to_string())
            }
            TokenKind::False => {
                self.bump();
                Ok("false".to_string())
            }
            _ => {
                self.errors.push(Diagnostic::error(
                    "E0111",
                    format!("expected attribute argument, found `{:?}`", tok.kind),
                    tok.span,
                ));
                Err(())
            }
        }
    }

    fn parse_mod(&mut self, visibility: Visibility) -> Result<ModDef, ()> {
        let start = self.expect(&TokenKind::Mod, "`mod`")?.span;
        let (name, name_span) = self.expect_ident()?;
        if self.eat(&TokenKind::LBrace) {
            let items = self.parse_items_until(Some(TokenKind::RBrace));
            let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
            Ok(ModDef {
                visibility,
                name,
                items: Some(items),
                span: start.merge(end),
            })
        } else {
            let end = self.eat_stmt_end()?;
            Ok(ModDef {
                visibility,
                name,
                items: None,
                span: start.merge(name_span).merge(end),
            })
        }
    }

    fn parse_import(&mut self) -> Result<ImportDecl, ()> {
        let start = if self.check(&TokenKind::Use) {
            self.bump().span
        } else {
            self.expect(&TokenKind::Import, "`import`")?.span
        };
        let mut decl = self.parse_import_tree()?;
        let end = self.eat_stmt_end()?;
        decl.span = start.merge(end);
        Ok(decl)
    }

    fn parse_import_tree(&mut self) -> Result<ImportDecl, ()> {
        let (first, first_span) = self.expect_ident()?;
        let mut path = vec![first];
        let mut last_span = first_span;

        while self.eat(&TokenKind::ColonColon) {
            if self.eat(&TokenKind::Star) {
                let end = self.prev_span();
                return Ok(ImportDecl {
                    attrs: Vec::new(),
                    path,
                    kind: ImportKind::Glob,
                    span: first_span.merge(end),
                });
            } else if self.eat(&TokenKind::LBrace) {
                let mut group = Vec::new();
                while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                    group.push(self.parse_import_tree()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
                return Ok(ImportDecl {
                    attrs: Vec::new(),
                    path,
                    kind: ImportKind::Group(group),
                    span: first_span.merge(end),
                });
            } else {
                let (seg, seg_span) = self.expect_ident()?;
                path.push(seg);
                last_span = seg_span;
            }
        }

        if self.eat(&TokenKind::As) {
            let (alias, alias_span) = self.expect_ident()?;
            Ok(ImportDecl {
                attrs: Vec::new(),
                path,
                kind: ImportKind::Alias(alias),
                span: first_span.merge(alias_span),
            })
        } else {
            Ok(ImportDecl {
                attrs: Vec::new(),
                path,
                kind: ImportKind::Simple,
                span: first_span.merge(last_span),
            })
        }
    }

    fn parse_const(&mut self, visibility: Visibility) -> Result<ConstDef, ()> {
        let start = self.expect(&TokenKind::Const, "`const`")?.span;
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::Colon, "`:`")?;
        let ty = self.parse_type()?;
        self.expect(&TokenKind::Eq, "`=`")?;
        let init = self.parse_expr(0)?;
        let end = self.eat_stmt_end()?;
        Ok(ConstDef {
            visibility,
            name,
            ty,
            init,
            span: start.merge(end),
        })
    }

    fn parse_static(&mut self, visibility: Visibility) -> Result<StaticDef, ()> {
        let start = self.expect(&TokenKind::Static, "`static`")?.span;
        let mutable = self.eat(&TokenKind::Mut);
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::Colon, "`:`")?;
        let ty = self.parse_type()?;
        self.expect(&TokenKind::Eq, "`=`")?;
        let init = self.parse_expr(0)?;
        let end = self.eat_stmt_end()?;
        Ok(StaticDef {
            visibility,
            name,
            mutable,
            ty,
            init,
            span: start.merge(end),
        })
    }

    fn parse_type_alias(&mut self, visibility: Visibility) -> Result<TypeAliasDef, ()> {
        let start = self.expect(&TokenKind::Type, "`type`")?.span;
        let (name, _) = self.expect_ident()?;
        let generics = self.parse_optional_generic_params()?;
        self.expect(&TokenKind::Eq, "`=`")?;
        let ty = self.parse_type()?;
        let end = self.eat_stmt_end()?;
        Ok(TypeAliasDef {
            visibility,
            name,
            generics,
            ty,
            span: start.merge(end),
        })
    }

    fn parse_optional_generic_params(&mut self) -> Result<Vec<GenericParam>, ()> {
        if !self.eat(&TokenKind::Lt) {
            return Ok(Vec::new());
        }
        let mut params = Vec::new();
        while !self.check(&TokenKind::Gt) && !self.check(&TokenKind::Eof) {
            if self.eat(&TokenKind::Const) {
                let start = self.prev_span();
                let (name, _) = self.expect_ident()?;
                self.expect(&TokenKind::Colon, "`:`")?;
                let ty = self.parse_type()?;
                let span = start.merge(ty.span);
                params.push(GenericParam::Const { name, ty, span });
            } else {
                let (name, start) = self.expect_ident()?;
                let mut bounds = Vec::new();
                let mut end = start;
                if self.eat(&TokenKind::Colon) {
                    loop {
                        let (path, pspan) = self.parse_path_segments()?;
                        bounds.push(path);
                        end = pspan;
                        if !self.eat(&TokenKind::Plus) {
                            break;
                        }
                    }
                }
                params.push(GenericParam::Type {
                    name,
                    bounds,
                    span: start.merge(end),
                });
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::Gt, "`>`")?;
        Ok(params)
    }

    fn parse_optional_where_clause(&mut self) -> Result<WherePredicates, ()> {
        if !self.eat(&TokenKind::Where) {
            return Ok(Vec::new());
        }
        let mut preds = Vec::new();
        loop {
            let (ty_name, _) = self.expect_ident()?;
            self.expect(&TokenKind::Colon, "`:`")?;
            let mut bounds = Vec::new();
            loop {
                let (path, _) = self.parse_path_segments()?;
                bounds.push(path);
                if !self.eat(&TokenKind::Plus) {
                    break;
                }
            }
            preds.push((ty_name, bounds));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
            if self.check(&TokenKind::LBrace) || self.check(&TokenKind::Semi) {
                break;
            }
        }
        Ok(preds)
    }

    fn parse_path_segments(&mut self) -> Result<(Vec<String>, Span), ()> {
        let (first, start) = self.expect_ident()?;
        let mut segs = vec![first];
        let mut end = start;
        while self.eat(&TokenKind::ColonColon) {
            let (seg, sp) = self.expect_ident()?;
            segs.push(seg);
            end = sp;
        }
        // Skip optional generic args on trait/effect paths
        if self.check(&TokenKind::Lt) {
            let _ = self.parse_type_arg_list()?;
            end = self.prev_span();
        }
        Ok((segs, start.merge(end)))
    }

    fn parse_struct_after_attrs(
        &mut self,
        attrs: StructAttrs,
        attr_start: Option<Span>,
    ) -> Result<StructDef, ()> {
        let kw_start = self.expect(&TokenKind::Struct, "`struct`")?.span;
        let start = attr_start.unwrap_or(kw_start);
        let (name, name_span) = self.expect_ident()?;
        let generics = self.parse_optional_generic_params()?;
        let _where = self.parse_optional_where_clause()?;

        if self.eat(&TokenKind::LBrace) {
            let fields = self.parse_field_defs()?;
            let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
            Ok(StructDef {
                visibility: Visibility::Private,
                name,
                generics,
                attrs,
                kind: StructKind::Named,
                fields,
                span: start.merge(end),
            })
        } else if self.eat(&TokenKind::LParen) {
            let mut tuple_tys = Vec::new();
            let mut fields = Vec::new();
            let mut idx = 0usize;
            while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                let vis = self.parse_visibility()?;
                let ty = self.parse_type()?;
                let sp = ty.span;
                tuple_tys.push(ty.clone());
                fields.push(FieldDef {
                    visibility: vis,
                    name: idx.to_string(),
                    ty,
                    span: sp,
                });
                idx += 1;
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let rp = self.expect(&TokenKind::RParen, "`)`")?.span;
            let _ = self.eat_stmt_end()?;
            Ok(StructDef {
                visibility: Visibility::Private,
                name,
                generics,
                attrs,
                kind: StructKind::Tuple(tuple_tys),
                fields,
                span: start.merge(rp),
            })
        } else {
            let end = self.eat_stmt_end()?;
            Ok(StructDef {
                visibility: Visibility::Private,
                name,
                generics,
                attrs,
                kind: StructKind::Unit,
                fields: Vec::new(),
                span: start.merge(name_span).merge(end),
            })
        }
    }

    fn parse_field_defs(&mut self) -> Result<Vec<FieldDef>, ()> {
        let mut fields = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            if self.eat(&TokenKind::Semi) {
                continue;
            }
            let vis = self.parse_visibility()?;
            let (fname, fspan) = self.expect_ident()?;
            self.expect(&TokenKind::Colon, "`:`")?;
            let ty = self.parse_type()?;
            let span = fspan.merge(ty.span);
            fields.push(FieldDef {
                visibility: vis,
                name: fname,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) && !self.eat(&TokenKind::Semi)
                && !self.check(&TokenKind::RBrace) && !self.peek().newline_before {
                    break;
                }
        }
        Ok(fields)
    }

    fn parse_enum(
        &mut self,
        visibility: Visibility,
        attrs: StructAttrs,
        attr_start: Option<Span>,
    ) -> Result<EnumDef, ()> {
        let kw_start = self.expect(&TokenKind::Enum, "`enum`")?.span;
        let start = attr_start.unwrap_or(kw_start);
        let (name, _) = self.expect_ident()?;
        let generics = self.parse_optional_generic_params()?;
        let _where = self.parse_optional_where_clause()?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut variants = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            if self.eat(&TokenKind::Semi) {
                continue;
            }
            let (vname, vspan) = self.expect_ident()?;
            let (kind, end) = if self.eat(&TokenKind::LParen) {
                let mut tys = Vec::new();
                while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                    tys.push(self.parse_type()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let rp = self.expect(&TokenKind::RParen, "`)`")?.span;
                (VariantKind::Tuple(tys), rp)
            } else if self.eat(&TokenKind::LBrace) {
                let fields = self.parse_field_defs()?;
                let rb = self.expect(&TokenKind::RBrace, "`}`")?.span;
                (VariantKind::Struct(fields), rb)
            } else {
                (VariantKind::Unit, vspan)
            };
            variants.push(VariantDef {
                name: vname,
                kind,
                span: vspan.merge(end),
            });
            if !self.eat(&TokenKind::Comma) && !self.eat(&TokenKind::Semi)
                && !self.check(&TokenKind::RBrace) && !self.peek().newline_before {
                    break;
                }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        Ok(EnumDef {
            visibility,
            name,
            generics,
            attrs,
            variants,
            span: start.merge(end),
        })
    }

    fn parse_trait(&mut self, visibility: Visibility) -> Result<TraitDef, ()> {
        let start = self.expect(&TokenKind::Trait, "`trait`")?.span;
        let (name, _) = self.expect_ident()?;
        let generics = self.parse_optional_generic_params()?;
        let mut supertraits = Vec::new();
        if self.eat(&TokenKind::Colon) {
            loop {
                let (p, _) = self.parse_path_segments()?;
                supertraits.push(p);
                if !self.eat(&TokenKind::Plus) {
                    break;
                }
            }
        }
        let _where = self.parse_optional_where_clause()?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut assoc_types = Vec::new();
        let mut methods = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            if self.eat(&TokenKind::Semi) {
                continue;
            }
            let (attrs, _, _) = self.parse_any_attributes()?;
            if self.eat(&TokenKind::Type) {
                let (tname, _) = self.expect_ident()?;
                if self.eat(&TokenKind::Colon) {
                    loop {
                        let _ = self.parse_path_segments()?;
                        if !self.eat(&TokenKind::Plus) {
                            break;
                        }
                    }
                }
                let _ = self.eat_stmt_end()?;
                assoc_types.push(tname);
            } else {
                let mut sig = self.parse_fn_sig(Visibility::Private)?;
                sig.attrs = attrs;
                let (default_body, end) = if self.check(&TokenKind::LBrace) {
                    let b = self.parse_block()?;
                    let sp = b.span;
                    (Some(b), sp)
                } else {
                    let sp = self.eat_stmt_end()?;
                    (None, sp)
                };
                let span = sig.span.merge(end);
                methods.push(TraitMethod {
                    sig,
                    default_body,
                    span,
                });
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        Ok(TraitDef {
            visibility,
            name,
            generics,
            supertraits,
            assoc_types,
            methods,
            span: start.merge(end),
        })
    }

    fn parse_impl_or_marker(&mut self) -> Result<Vec<Item>, ()> {
        let start_span = self.peek().span;
        let is_unsafe = self.eat(&TokenKind::Unsafe);
        self.expect(&TokenKind::Impl, "`impl`")?;

        // Legacy negative marker trait impl: `[unsafe] impl !Send for Foo {}`
        if self.eat(&TokenKind::Bang) {
            let (trait_name, trait_span) = self.expect_ident()?;
            let trait_kind = match trait_name.as_str() {
                "Send" => MarkerTrait::Send,
                "Sync" => MarkerTrait::Sync,
                _ => {
                    self.errors.push(Diagnostic::error(
                        "E0112",
                        format!(
                            "unknown marker trait `{}` (expected `Send` or `Sync`)",
                            trait_name
                        ),
                        trait_span,
                    ));
                    return Err(());
                }
            };
            self.expect(&TokenKind::For, "`for`")?;
            let (target_type, _) = self.expect_ident()?;
            self.expect(&TokenKind::LBrace, "`{`")?;
            let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
            return Ok(vec![Item::TraitImpl(TraitImplDef {
                is_unsafe,
                is_negative: true,
                trait_kind,
                target_type,
                span: start_span.merge(end),
            })]);
        }

        let generics = self.parse_optional_generic_params()?;
        let first_ty = self.parse_type()?;
        let (trait_ref, target_type) = if self.eat(&TokenKind::For) {
            let target = self.parse_type()?;
            (Some(first_ty), target)
        } else {
            (None, first_ty)
        };
        let _where = self.parse_optional_where_clause()?;

        // Check for Send/Sync marker trait impl compatibility
        if generics.is_empty() {
            if let (
                Some(TypeExpr {
                    kind: TypeExprKind::Named(ref tname),
                    ..
                }),
                TypeExpr {
                    kind: TypeExprKind::Named(ref target_name),
                    ..
                },
            ) = (&trait_ref, &target_type)
            {
                if (tname == "Send" || tname == "Sync")
                    && self.check(&TokenKind::LBrace)
                    && matches!(self.peek_at(1).kind, TokenKind::RBrace)
                {
                    let trait_kind = if tname == "Send" {
                        MarkerTrait::Send
                    } else {
                        MarkerTrait::Sync
                    };
                    self.bump(); // `{`
                    let end = self.bump().span; // `}`
                    return Ok(vec![Item::TraitImpl(TraitImplDef {
                        is_unsafe,
                        is_negative: false,
                        trait_kind,
                        target_type: target_name.clone(),
                        span: start_span.merge(end),
                    })]);
                }
            }
        }

        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut assoc_types = Vec::new();
        let mut consts = Vec::new();
        let mut methods = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            if self.eat(&TokenKind::Semi) {
                continue;
            }
            let (attrs, _, _) = self.parse_any_attributes()?;
            let vis = self.parse_visibility()?;
            if self.check(&TokenKind::Type) {
                assoc_types.push(self.parse_type_alias(vis)?);
            } else if self.check(&TokenKind::Const) && !matches!(self.peek_at(1).kind, TokenKind::Fn)
            {
                consts.push(self.parse_const(vis)?);
            } else {
                let mut f = self.parse_fn(vis)?;
                f.attrs = attrs;
                methods.push(f);
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        Ok(vec![Item::Impl(ImplDef {
            is_unsafe,
            generics,
            trait_ref,
            target_type,
            assoc_types,
            consts,
            methods,
            span: start_span.merge(end),
        })])
    }

    fn parse_effect(&mut self, visibility: Visibility) -> Result<EffectDef, ()> {
        let start = self.expect(&TokenKind::Effect, "`effect`")?.span;
        let (name, _) = self.expect_ident()?;
        let generics = self.parse_optional_generic_params()?;
        let _where = self.parse_optional_where_clause()?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut operations = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            if self.eat(&TokenKind::Semi) {
                continue;
            }
            let sig = self.parse_fn_sig(Visibility::Private)?;
            let _ = self.eat_stmt_end()?;
            operations.push(sig);
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        Ok(EffectDef {
            visibility,
            name,
            generics,
            operations,
            span: start.merge(end),
        })
    }

    fn parse_fn_sig(&mut self, visibility: Visibility) -> Result<FnSigDef, ()> {
        let mut first_span: Option<Span> = None;
        let mut is_unsafe = false;
        let mut is_async = false;
        let mut is_const = false;
        loop {
            if !is_unsafe && self.check(&TokenKind::Unsafe) {
                let sp = self.bump().span;
                first_span.get_or_insert(sp);
                is_unsafe = true;
            } else if !is_async && self.check(&TokenKind::Async) {
                let sp = self.bump().span;
                first_span.get_or_insert(sp);
                is_async = true;
            } else if !is_const && self.check(&TokenKind::Const) {
                let sp = self.bump().span;
                first_span.get_or_insert(sp);
                is_const = true;
            } else {
                break;
            }
        }
        let fn_span = self.expect(&TokenKind::Fn, "`fn`")?.span;
        let start = first_span.unwrap_or(fn_span);
        let (name, _) = self.expect_ident()?;
        let generics = self.parse_optional_generic_params()?;
        self.expect(&TokenKind::LParen, "`(`")?;
        self.grouping_depth += 1;
        let mut params = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
            let p_start = self.peek().span;
            if self.eat(&TokenKind::Amp) {
                let ref_mut = self.eat(&TokenKind::Mut);
                let (pname, pspan) = self.expect_ident()?;
                let ty = TypeExpr {
                    kind: TypeExprKind::Ref {
                        mutable: ref_mut,
                        inner: Box::new(TypeExpr {
                            kind: TypeExprKind::Named("Self".to_string()),
                            span: pspan,
                        }),
                    },
                    span: p_start.merge(pspan),
                };
                let span = p_start.merge(pspan);
                params.push(Param {
                    name: pname,
                    mutable: false,
                    mode: if ref_mut {
                        ParamMode::Mut
                    } else {
                        ParamMode::Borrow
                    },
                    ty,
                    span,
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
                continue;
            }
            let (mode, mutable) = if self.eat(&TokenKind::Mut) {
                (ParamMode::Mut, true)
            } else if self.eat(&TokenKind::Move) {
                (ParamMode::Move, false)
            } else {
                (ParamMode::Borrow, false)
            };
            let (pname, pspan) = self.expect_ident()?;
            let ty = if self.eat(&TokenKind::Colon) {
                self.parse_type()?
            } else if pname == "self" {
                TypeExpr {
                    kind: TypeExprKind::Named("Self".to_string()),
                    span: pspan,
                }
            } else {
                self.expect(&TokenKind::Colon, "`:`")?;
                unreachable!()
            };
            let span = p_start.merge(ty.span);
            params.push(Param {
                name: pname,
                mutable,
                mode,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.grouping_depth = self.grouping_depth.saturating_sub(1);
        let rp_span = self.expect(&TokenKind::RParen, "`)`")?.span;
        let mut end = rp_span;

        let return_type = if self.eat(&TokenKind::Arrow) {
            let rt = self.parse_type()?;
            end = rt.span;
            Some(rt)
        } else {
            None
        };

        let mut fails = Vec::new();
        if self.eat(&TokenKind::Fails) {
            loop {
                let et = self.parse_type()?;
                end = et.span;
                fails.push(et);
                if !self.eat(&TokenKind::Pipe) {
                    break;
                }
            }
        }

        let mut needs = Vec::new();
        if self.eat(&TokenKind::Needs) {
            loop {
                let (eff, esp) = self.parse_path_segments()?;
                end = esp;
                needs.push(eff);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
        }

        let where_bounds = self.parse_optional_where_clause()?;
        if !where_bounds.is_empty() {
            end = self.prev_span();
        }

        Ok(FnSigDef {
            attrs: Vec::new(),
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
            span: start.merge(end),
        })
    }

    fn parse_fn(&mut self, visibility: Visibility) -> Result<FnDef, ()> {
        let sig = self.parse_fn_sig(visibility)?;
        let body = self.parse_block()?;
        let span = sig.span.merge(body.span);
        Ok(FnDef {
            attrs: sig.attrs,
            visibility: sig.visibility,
            is_unsafe: sig.is_unsafe,
            is_async: sig.is_async,
            is_const: sig.is_const,
            name: sig.name,
            generics: sig.generics,
            params: sig.params,
            return_type: sig.return_type,
            fails: sig.fails,
            needs: sig.needs,
            where_bounds: sig.where_bounds,
            body,
            span,
        })
    }

    fn parse_extern(&mut self) -> Result<Vec<ExternFnDecl>, ()> {
        let ext_start = self.expect(&TokenKind::Extern, "`extern`")?.span;
        let abi = match self.peek().kind.clone() {
            TokenKind::StringLit(s) => {
                self.bump();
                s
            }
            _ => "C".to_string(),
        };

        if self.eat(&TokenKind::LBrace) {
            let mut decls = Vec::new();
            while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                if self.eat(&TokenKind::Semi) {
                    continue;
                }
                let decl = self.parse_extern_fn_sig(&abi, None)?;
                decls.push(decl);
            }
            self.expect(&TokenKind::RBrace, "`}`")?;
            Ok(decls)
        } else {
            let decl = self.parse_extern_fn_sig(&abi, Some(ext_start))?;
            Ok(vec![decl])
        }
    }

    fn parse_extern_fn_sig(
        &mut self,
        abi: &str,
        outer_start: Option<Span>,
    ) -> Result<ExternFnDecl, ()> {
        let fn_start = self.expect(&TokenKind::Fn, "`fn`")?.span;
        let start = outer_start.unwrap_or(fn_start);
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LParen, "`(`")?;
        self.grouping_depth += 1;
        let mut params = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
            let p_start = self.peek().span;
            let (mode, mutable) = if self.eat(&TokenKind::Mut) {
                (ParamMode::Mut, true)
            } else if self.eat(&TokenKind::Move) {
                (ParamMode::Move, false)
            } else {
                (ParamMode::Borrow, false)
            };
            let (pname, _) = self.expect_ident()?;
            self.expect(&TokenKind::Colon, "`:`")?;
            let ty = self.parse_type()?;
            let span = p_start.merge(ty.span);
            params.push(Param {
                name: pname,
                mutable,
                mode,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.grouping_depth = self.grouping_depth.saturating_sub(1);
        self.expect(&TokenKind::RParen, "`)`")?;
        let return_type = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let end = self.eat_stmt_end()?;
        Ok(ExternFnDecl {
            abi: abi.to_string(),
            name,
            params,
            return_type,
            span: start.merge(end),
        })
    }

    fn parse_type(&mut self) -> Result<TypeExpr, ()> {
        self.with_recursion_guard(Self::parse_type_inner)
    }

    fn parse_type_inner(&mut self) -> Result<TypeExpr, ()> {
        // §5.2: `mut view T` allowed at top level of `type_expr`, but NOT directly inside `&`/`&mut`/`view`/`*const`/`*mut`
        if self.check(&TokenKind::Mut) && matches!(self.peek_at(1).kind, TokenKind::View) {
            let start = self.bump().span;
            self.bump(); // `view`
            let inner = self.parse_non_mut_view_type()?;
            let span = start.merge(inner.span);
            return Ok(TypeExpr {
                kind: TypeExprKind::Ref {
                    mutable: true,
                    inner: Box::new(inner),
                },
                span,
            });
        }
        self.parse_non_mut_view_type()
    }

    fn parse_non_mut_view_type(&mut self) -> Result<TypeExpr, ()> {
        self.with_recursion_guard(Self::parse_non_mut_view_type_inner)
    }

    fn parse_non_mut_view_type_inner(&mut self) -> Result<TypeExpr, ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::View => {
                self.bump();
                let inner = self.parse_non_mut_view_type()?;
                let span = tok.span.merge(inner.span);
                Ok(TypeExpr {
                    kind: TypeExprKind::Ref {
                        mutable: false,
                        inner: Box::new(inner),
                    },
                    span,
                })
            }
            TokenKind::Amp => {
                self.bump();
                let mutable = self.eat(&TokenKind::Mut);
                let inner = self.parse_non_mut_view_type()?;
                let span = tok.span.merge(inner.span);
                Ok(TypeExpr {
                    kind: TypeExprKind::Ref {
                        mutable,
                        inner: Box::new(inner),
                    },
                    span,
                })
            }
            TokenKind::Star => {
                self.bump();
                let mutable = if self.eat(&TokenKind::Mut) {
                    true
                } else if self.eat(&TokenKind::Const) {
                    false
                } else {
                    let next = self.peek().clone();
                    self.errors.push(Diagnostic::error(
                        "E0114",
                        format!(
                            "expected `const` or `mut` after `*` in raw pointer type, found `{:?}`",
                            next.kind
                        ),
                        next.span,
                    ));
                    return Err(());
                };
                let inner = self.parse_non_mut_view_type()?;
                let span = tok.span.merge(inner.span);
                Ok(TypeExpr {
                    kind: TypeExprKind::RawPtr {
                        mutable,
                        inner: Box::new(inner),
                    },
                    span,
                })
            }
            _ => self.parse_atom_type(),
        }
    }

    fn parse_atom_type(&mut self) -> Result<TypeExpr, ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::LParen => {
                self.bump();
                self.grouping_depth += 1;
                if self.check(&TokenKind::RParen) {
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.bump().span;
                    return Ok(TypeExpr {
                        kind: TypeExprKind::Unit,
                        span: tok.span.merge(end),
                    });
                }
                let first = self.parse_type()?;
                if self.eat(&TokenKind::Comma) {
                    let mut elems = vec![first];
                    while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                        elems.push(self.parse_type()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                    Ok(TypeExpr {
                        kind: TypeExprKind::Tuple(elems),
                        span: tok.span.merge(end),
                    })
                } else {
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                    Ok(TypeExpr {
                        kind: first.kind,
                        span: tok.span.merge(end),
                    })
                }
            }
            TokenKind::LBracket => {
                self.bump();
                self.grouping_depth += 1;
                let elem = self.parse_type()?;
                if self.eat(&TokenKind::Semi) {
                    let len_tok = self.bump();
                    let len = match len_tok.kind {
                        TokenKind::IntLit(n) if n >= 0 => n as usize,
                        _ => {
                            self.grouping_depth = self.grouping_depth.saturating_sub(1);
                            self.errors.push(Diagnostic::error(
                                "E0113",
                                "array length must be a non-negative integer literal",
                                len_tok.span,
                            ));
                            return Err(());
                        }
                    };
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                    Ok(TypeExpr {
                        kind: TypeExprKind::Array {
                            elem: Box::new(elem),
                            len,
                        },
                        span: tok.span.merge(end),
                    })
                } else {
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                    Ok(TypeExpr {
                        kind: TypeExprKind::Slice(Box::new(elem)),
                        span: tok.span.merge(end),
                    })
                }
            }
            TokenKind::Unsafe if self.peek_at(1).kind == TokenKind::Fn => {
                self.bump(); // `unsafe`
                self.bump(); // `fn`
                self.expect(&TokenKind::LParen, "`(`")?;
                self.grouping_depth += 1;
                let mut params = Vec::new();
                while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                    params.push(self.parse_type()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.grouping_depth = self.grouping_depth.saturating_sub(1);
                let mut end = self.expect(&TokenKind::RParen, "`)`")?.span;
                let ret = if self.eat(&TokenKind::Arrow) {
                    let r = self.parse_type()?;
                    end = r.span;
                    Some(Box::new(r))
                } else {
                    None
                };
                Ok(TypeExpr {
                    kind: TypeExprKind::FnPtr {
                        is_unsafe: true,
                        params,
                        ret,
                    },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Fn => {
                self.bump();
                self.expect(&TokenKind::LParen, "`(`")?;
                self.grouping_depth += 1;
                let mut params = Vec::new();
                while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                    params.push(self.parse_type()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.grouping_depth = self.grouping_depth.saturating_sub(1);
                let mut end = self.expect(&TokenKind::RParen, "`)`")?.span;
                let ret = if self.eat(&TokenKind::Arrow) {
                    let r = self.parse_type()?;
                    end = r.span;
                    Some(Box::new(r))
                } else {
                    None
                };
                Ok(TypeExpr {
                    kind: TypeExprKind::FnPtr {
                        is_unsafe: false,
                        params,
                        ret,
                    },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Ident(ref name) if name == "Box" && self.peek_at(1).kind == TokenKind::Lt => {
                self.bump();
                self.expect(&TokenKind::Lt, "`<`")?;
                let inner = self.parse_type()?;
                let end = self.expect_gt()?.span;
                Ok(TypeExpr {
                    kind: TypeExprKind::Box(Box::new(inner)),
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Ident(ref name)
                if name == "Simd" && self.peek_at(1).kind == TokenKind::Lt =>
            {
                self.bump();
                self.expect(&TokenKind::Lt, "`<`")?;
                let elem = self.parse_type()?;
                self.expect(&TokenKind::Comma, "`,`")?;
                let lane_tok = self.bump();
                let lanes = match lane_tok.kind {
                    TokenKind::IntLit(n) if n >= 0 => n as usize,
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0117",
                            "SIMD lane count must be a non-negative integer literal",
                            lane_tok.span,
                        ));
                        return Err(());
                    }
                };
                let end = self.expect_gt()?.span;
                Ok(TypeExpr {
                    kind: TypeExprKind::Simd {
                        elem: Box::new(elem),
                        lanes,
                    },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Ident(name) => {
                self.bump();
                let mut end = tok.span;
                if self.check(&TokenKind::ColonColon) {
                    let mut segs = vec![name];
                    while self.eat(&TokenKind::ColonColon) {
                        let (seg, sp) = self.expect_ident()?;
                        segs.push(seg);
                        end = sp;
                    }
                    if self.check(&TokenKind::Lt) {
                        let args = self.parse_type_arg_list()?;
                        end = self.prev_span();
                        return Ok(TypeExpr {
                            kind: TypeExprKind::Generic {
                                name: segs.join("::"),
                                args,
                            },
                            span: tok.span.merge(end),
                        });
                    }
                    Ok(TypeExpr {
                        kind: TypeExprKind::Path(segs),
                        span: tok.span.merge(end),
                    })
                } else if self.check(&TokenKind::Lt) {
                    let args = self.parse_type_arg_list()?;
                    end = self.prev_span();
                    Ok(TypeExpr {
                        kind: TypeExprKind::Generic { name, args },
                        span: tok.span.merge(end),
                    })
                } else {
                    Ok(TypeExpr {
                        kind: TypeExprKind::Named(name),
                        span: tok.span,
                    })
                }
            }
            _ => {
                self.errors.push(Diagnostic::error(
                    "E0114",
                    format!("expected type, found `{:?}`", tok.kind),
                    tok.span,
                ));
                Err(())
            }
        }
    }

    fn parse_type_arg_list(&mut self) -> Result<Vec<TypeArg>, ()> {
        self.expect(&TokenKind::Lt, "`<`")?;
        let mut args = Vec::new();
        while !self.pending_gt
            && !self.check(&TokenKind::Gt)
            && !self.check(&TokenKind::Shr)
            && !self.check(&TokenKind::Eof)
        {
            if let TokenKind::IntLit(n) = self.peek().kind {
                self.bump();
                args.push(TypeArg::ConstInt(n));
            } else {
                let ty = self.parse_type()?;
                args.push(TypeArg::Type(ty));
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_gt()?;
        Ok(args)
    }

    /// Consumes `>` or splits `>>` into two closing angle brackets for nested generics like `Vec<Option<Box<i64>>>`.
    fn expect_gt(&mut self) -> Result<Token, ()> {
        if self.pending_gt {
            self.pending_gt = false;
            return Ok(Token {
                kind: TokenKind::Gt,
                span: self.prev_span(),
                newline_before: false,
            });
        }
        if self.check(&TokenKind::Gt) {
            return Ok(self.bump());
        }
        if self.check(&TokenKind::Shr) {
            let tok = self.bump();
            self.pending_gt = true;
            return Ok(Token {
                kind: TokenKind::Gt,
                span: Span::new(tok.span.start, tok.span.start + 1),
                newline_before: tok.newline_before,
            });
        }
        let tok = self.peek().clone();
        self.errors.push(Diagnostic::error(
            "E0110",
            format!("expected `>`, found `{:?}`", tok.kind),
            tok.span,
        ));
        Err(())
    }

    fn sync_stmt(&mut self) {
        while !self.check(&TokenKind::Eof) {
            match self.peek().kind {
                TokenKind::Semi => {
                    self.bump();
                    break;
                }
                TokenKind::RBrace
                | TokenKind::Let
                | TokenKind::If
                | TokenKind::While
                | TokenKind::For
                | TokenKind::Loop
                | TokenKind::Match
                | TokenKind::Return
                | TokenKind::Break
                | TokenKind::Continue
                | TokenKind::Fn
                | TokenKind::Struct
                | TokenKind::Import
                | TokenKind::Use => break,
                _ => {
                    self.bump();
                }
            }
        }
    }

    fn parse_block(&mut self) -> Result<Block, ()> {
        self.with_recursion_guard(Self::parse_block_inner)
    }

    fn parse_block_inner(&mut self) -> Result<Block, ()> {
        let start = self.expect(&TokenKind::LBrace, "`{`")?.span;
        let mut stmts = Vec::new();
        let mut tail_expr = None;

        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            if self.eat(&TokenKind::Semi) {
                continue;
            }
            let prev_pos = self.pos;
            let stmt_res: Result<Option<Stmt>, ()> = match self.peek().kind {
                TokenKind::Let => self.parse_let_stmt().map(Some),
                TokenKind::If => self.parse_if_stmt().map(Some),
                TokenKind::While => self.parse_while_stmt().map(Some),
                TokenKind::For => self.parse_for_stmt().map(Some),
                TokenKind::Loop => (|| -> Result<Option<Stmt>, ()> {
                    let start = self.bump().span;
                    let body = self.parse_block()?;
                    let span = start.merge(body.span);
                    Ok(Some(Stmt {
                        kind: StmtKind::Loop { body },
                        span,
                    }))
                })(),
                TokenKind::Match => (|| -> Result<Option<Stmt>, ()> {
                    let expr = self.parse_match_expr()?;
                    if self.eat(&TokenKind::Semi) {
                        let span = expr.span;
                        Ok(Some(Stmt {
                            kind: StmtKind::Expr(expr),
                            span,
                        }))
                    } else if self.check(&TokenKind::RBrace) {
                        tail_expr = Some(Box::new(expr));
                        Ok(None)
                    } else {
                        let span = expr.span;
                        Ok(Some(Stmt {
                            kind: StmtKind::Expr(expr),
                            span,
                        }))
                    }
                })(),
                TokenKind::Provide => (|| -> Result<Option<Stmt>, ()> {
                    let expr = self.parse_provide_expr()?;
                    if self.eat(&TokenKind::Semi) {
                        let span = expr.span;
                        Ok(Some(Stmt {
                            kind: StmtKind::Expr(expr),
                            span,
                        }))
                    } else if self.check(&TokenKind::RBrace) {
                        tail_expr = Some(Box::new(expr));
                        Ok(None)
                    } else {
                        let span = expr.span;
                        Ok(Some(Stmt {
                            kind: StmtKind::Expr(expr),
                            span,
                        }))
                    }
                })(),
                TokenKind::Try => (|| -> Result<Option<Stmt>, ()> {
                    let expr = self.parse_try_expr()?;
                    if self.eat(&TokenKind::Semi) {
                        let span = expr.span;
                        Ok(Some(Stmt {
                            kind: StmtKind::Expr(expr),
                            span,
                        }))
                    } else if self.check(&TokenKind::RBrace) {
                        tail_expr = Some(Box::new(expr));
                        Ok(None)
                    } else {
                        let span = expr.span;
                        Ok(Some(Stmt {
                            kind: StmtKind::Expr(expr),
                            span,
                        }))
                    }
                })(),
                TokenKind::Ident(ref s)
                    if s == "scope" && matches!(self.peek_at(1).kind, TokenKind::LBrace) =>
                {
                    self.parse_scope_stmt().map(Some)
                }
                TokenKind::Return => self.parse_return_stmt().map(Some),
                TokenKind::Break => {
                    let s = self.bump().span;
                    let val = if !self.check(&TokenKind::Semi)
                        && !self.check(&TokenKind::RBrace)
                        && !self.check(&TokenKind::Eof)
                        && !self.peek().newline_before
                    {
                        Some(self.parse_expr(0)?)
                    } else {
                        None
                    };
                    let end = self.eat_stmt_end()?;
                    let kind = match val {
                        None => StmtKind::Break,
                        Some(v) => StmtKind::BreakVal(Some(v)),
                    };
                    Ok(Some(Stmt {
                        kind,
                        span: s.merge(end),
                    }))
                }
                TokenKind::Continue => {
                    let s = self.bump().span;
                    let end = self.eat_stmt_end()?;
                    Ok(Some(Stmt {
                        kind: StmtKind::Continue,
                        span: s.merge(end),
                    }))
                }
                TokenKind::Unsafe => (|| -> Result<Option<Stmt>, ()> {
                    let expr = self.parse_unsafe_block()?;
                    if self.eat(&TokenKind::Semi) {
                        let span = expr.span;
                        Ok(Some(Stmt {
                            kind: StmtKind::Expr(expr),
                            span,
                        }))
                    } else if self.check(&TokenKind::RBrace) {
                        tail_expr = Some(Box::new(expr));
                        Ok(None)
                    } else {
                        let span = expr.span;
                        Ok(Some(Stmt {
                            kind: StmtKind::Expr(expr),
                            span,
                        }))
                    }
                })(),
                _ => (|| -> Result<Option<Stmt>, ()> {
                    let expr = self.parse_expr(0)?;
                    let assign_op = if !self.peek().newline_before {
                        match self.peek().kind {
                            TokenKind::Eq => Some(None),
                            TokenKind::PlusEq => Some(Some(BinaryOp::Add)),
                            TokenKind::MinusEq => Some(Some(BinaryOp::Sub)),
                            TokenKind::StarEq => Some(Some(BinaryOp::Mul)),
                            TokenKind::SlashEq => Some(Some(BinaryOp::Div)),
                            TokenKind::PercentEq => Some(Some(BinaryOp::Rem)),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some(compound) = assign_op {
                        self.bump();
                        let rhs = self.parse_expr(0)?;
                        let end = self.eat_stmt_end()?;
                        let span = expr.span.merge(end);
                        let value = if let Some(op) = compound {
                            let val_span = expr.span.merge(rhs.span);
                            let id = self.alloc_id();
                            Expr {
                                module_id: self.module_id,
                                id,
                                kind: ExprKind::Binary {
                                    op,
                                    lhs: Box::new(self.clone_expr_fresh_ids(&expr)),
                                    rhs: Box::new(rhs),
                                },
                                span: val_span,
                            }
                        } else {
                            rhs
                        };
                        Ok(Some(Stmt {
                            kind: StmtKind::Assign {
                                target: expr,
                                value,
                            },
                            span,
                        }))
                    } else if self.eat(&TokenKind::Semi) {
                        let span = expr.span;
                        Ok(Some(Stmt {
                            kind: StmtKind::Expr(expr),
                            span,
                        }))
                    } else if self.check(&TokenKind::RBrace) {
                        tail_expr = Some(Box::new(expr));
                        Ok(None)
                    } else if self.peek().newline_before {
                        let span = expr.span;
                        Ok(Some(Stmt {
                            kind: StmtKind::Expr(expr),
                            span,
                        }))
                    } else {
                        let tok = self.peek().clone();
                        let insert_at = expr.span.end;
                        self.errors.push(
                            Diagnostic::error(
                                "E0115",
                                format!("expected `;` after expression, found `{:?}`", tok.kind),
                                tok.span,
                            )
                            .with_primary_label("expected `;` before this token")
                            .with_fix(DiagnosticFix::new(
                                "insert missing `;`",
                                Span::new(insert_at, insert_at),
                                ";",
                                FixApplicability::MachineApplicable,
                            )),
                        );
                        if matches!(
                            tok.kind,
                            TokenKind::Let
                                | TokenKind::If
                                | TokenKind::While
                                | TokenKind::For
                                | TokenKind::Loop
                                | TokenKind::Match
                                | TokenKind::Return
                                | TokenKind::Break
                                | TokenKind::Continue
                        ) {
                            let span = expr.span;
                            Ok(Some(Stmt {
                                kind: StmtKind::Expr(expr),
                                span,
                            }))
                        } else {
                            Err(())
                        }
                    }
                })(),
            };

            match stmt_res {
                Ok(Some(stmt)) => stmts.push(stmt),
                Ok(None) => break,
                Err(()) => {
                    if self.recover_stmts {
                        let err_start = self.tokens[prev_pos.min(self.tokens.len() - 1)].span;
                        if self.pos == prev_pos && !self.check(&TokenKind::Eof) {
                            self.bump();
                        }
                        self.sync_stmt();
                        let err_end =
                            self.tokens[(self.pos.saturating_sub(1)).min(self.tokens.len() - 1)]
                                .span;
                        stmts.push(Stmt {
                            kind: StmtKind::Error,
                            span: err_start.merge(err_end),
                        });
                    } else {
                        return Err(());
                    }
                }
            }
        }

        let end = if self.recover_stmts && !self.check(&TokenKind::RBrace) {
            let tok = self.peek().clone();
            self.errors.push(Diagnostic::error(
                "E0110",
                format!("expected `}}`, found `{:?}`", tok.kind),
                tok.span,
            ));
            tok.span
        } else {
            self.expect(&TokenKind::RBrace, "`}`")?.span
        };
        Ok(Block {
            stmts,
            tail_expr,
            span: start.merge(end),
        })
    }

    fn clone_expr_fresh_ids(&mut self, expr: &Expr) -> Expr {
        let id = self.alloc_id();
        let kind = match &expr.kind {
            ExprKind::IntLit(v) => ExprKind::IntLit(*v),
            ExprKind::FloatLit(v) => ExprKind::FloatLit(*v),
            ExprKind::BoolLit(v) => ExprKind::BoolLit(*v),
            ExprKind::CharLit(c) => ExprKind::CharLit(*c),
            ExprKind::StringLit(s) => ExprKind::StringLit(s.clone()),
            ExprKind::StringInterp { parts, exprs } => ExprKind::StringInterp {
                parts: parts.clone(),
                exprs: exprs.iter().map(|e| self.clone_expr_fresh_ids(e)).collect(),
            },
            ExprKind::UnitLit => ExprKind::UnitLit,
            ExprKind::Ident(s) => ExprKind::Ident(s.clone()),
            ExprKind::PathExpr(p) => ExprKind::PathExpr(p.clone()),
            ExprKind::Unary { op, expr } => ExprKind::Unary {
                op: *op,
                expr: Box::new(self.clone_expr_fresh_ids(expr)),
            },
            ExprKind::Binary { op, lhs, rhs } => ExprKind::Binary {
                op: *op,
                lhs: Box::new(self.clone_expr_fresh_ids(lhs)),
                rhs: Box::new(self.clone_expr_fresh_ids(rhs)),
            },
            ExprKind::Borrow { mutable, expr } => ExprKind::Borrow {
                mutable: *mutable,
                expr: Box::new(self.clone_expr_fresh_ids(expr)),
            },
            ExprKind::Move(e) => ExprKind::Move(Box::new(self.clone_expr_fresh_ids(e))),
            ExprKind::MutArg(e) => ExprKind::MutArg(Box::new(self.clone_expr_fresh_ids(e))),
            ExprKind::Deref(inner) => ExprKind::Deref(Box::new(self.clone_expr_fresh_ids(inner))),
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => ExprKind::Call {
                callee: callee.clone(),
                type_args: type_args.clone(),
                args: args.iter().map(|a| self.clone_expr_fresh_ids(a)).collect(),
            },
            ExprKind::CallExpr { callee, args } => ExprKind::CallExpr {
                callee: Box::new(self.clone_expr_fresh_ids(callee)),
                args: args.iter().map(|a| self.clone_expr_fresh_ids(a)).collect(),
            },
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => ExprKind::MethodCall {
                receiver: Box::new(self.clone_expr_fresh_ids(receiver)),
                method: method.clone(),
                args: args.iter().map(|a| self.clone_expr_fresh_ids(a)).collect(),
            },
            ExprKind::PathCall {
                path,
                type_args,
                args,
            } => ExprKind::PathCall {
                path: path.clone(),
                type_args: type_args.clone(),
                args: args.iter().map(|a| self.clone_expr_fresh_ids(a)).collect(),
            },
            ExprKind::SimdAssociatedCall { ty, method, args } => ExprKind::SimdAssociatedCall {
                ty: ty.clone(),
                method: method.clone(),
                args: args.iter().map(|a| self.clone_expr_fresh_ids(a)).collect(),
            },
            ExprKind::StructLit {
                name,
                type_args,
                fields,
            } => ExprKind::StructLit {
                name: name.clone(),
                type_args: type_args.clone(),
                fields: fields
                    .iter()
                    .map(|(k, v)| (k.clone(), self.clone_expr_fresh_ids(v)))
                    .collect(),
            },
            ExprKind::EnumVariant {
                enum_name,
                variant,
                fields,
            } => ExprKind::EnumVariant {
                enum_name: enum_name.clone(),
                variant: variant.clone(),
                fields: match fields {
                    EnumVariantInit::Unit => EnumVariantInit::Unit,
                    EnumVariantInit::Tuple(es) => EnumVariantInit::Tuple(
                        es.iter().map(|e| self.clone_expr_fresh_ids(e)).collect(),
                    ),
                    EnumVariantInit::Struct(fs) => EnumVariantInit::Struct(
                        fs.iter()
                            .map(|(k, v)| (k.clone(), self.clone_expr_fresh_ids(v)))
                            .collect(),
                    ),
                },
            },
            ExprKind::FieldAccess { base, field } => ExprKind::FieldAccess {
                base: Box::new(self.clone_expr_fresh_ids(base)),
                field: field.clone(),
            },
            ExprKind::Tuple(elems) => {
                ExprKind::Tuple(elems.iter().map(|e| self.clone_expr_fresh_ids(e)).collect())
            }
            ExprKind::TupleIndex { base, index } => ExprKind::TupleIndex {
                base: Box::new(self.clone_expr_fresh_ids(base)),
                index: *index,
            },
            ExprKind::ArrayLit(items) => {
                ExprKind::ArrayLit(items.iter().map(|e| self.clone_expr_fresh_ids(e)).collect())
            }
            ExprKind::ArrayRepeat { value, len } => ExprKind::ArrayRepeat {
                value: Box::new(self.clone_expr_fresh_ids(value)),
                len: *len,
            },
            ExprKind::Index { base, index } => ExprKind::Index {
                base: Box::new(self.clone_expr_fresh_ids(base)),
                index: Box::new(self.clone_expr_fresh_ids(index)),
            },
            ExprKind::Range {
                start,
                end,
                inclusive,
            } => ExprKind::Range {
                start: Box::new(self.clone_expr_fresh_ids(start)),
                end: Box::new(self.clone_expr_fresh_ids(end)),
                inclusive: *inclusive,
            },
            ExprKind::Cast { expr, ty } => ExprKind::Cast {
                expr: Box::new(self.clone_expr_fresh_ids(expr)),
                ty: ty.clone(),
            },
            ExprKind::Closure { params, body } => ExprKind::Closure {
                params: params.clone(),
                body: Box::new(self.clone_expr_fresh_ids(body)),
            },
            ExprKind::Match { scrutinee, arms } => ExprKind::Match {
                scrutinee: Box::new(self.clone_expr_fresh_ids(scrutinee)),
                arms: arms
                    .iter()
                    .map(|a| MatchArm {
                        pat: a.pat.clone(),
                        guard: a.guard.as_ref().map(|g| self.clone_expr_fresh_ids(g)),
                        body: self.clone_expr_fresh_ids(&a.body),
                        span: a.span,
                    })
                    .collect(),
            },
            ExprKind::IfExpr {
                cond,
                then_block,
                else_branch,
            } => ExprKind::IfExpr {
                cond: Box::new(self.clone_expr_fresh_ids(cond)),
                then_block: self.clone_block_fresh_ids(then_block),
                else_branch: else_branch
                    .as_ref()
                    .map(|e| Box::new(self.clone_expr_fresh_ids(e))),
            },
            ExprKind::LoopExpr(b) => ExprKind::LoopExpr(self.clone_block_fresh_ids(b)),
            ExprKind::BlockExpr(b) => ExprKind::BlockExpr(self.clone_block_fresh_ids(b)),
            ExprKind::TryCatch {
                try_block,
                catch_pat,
                catch_block,
            } => ExprKind::TryCatch {
                try_block: self.clone_block_fresh_ids(try_block),
                catch_pat: catch_pat.clone(),
                catch_block: self.clone_block_fresh_ids(catch_block),
            },
            ExprKind::Provide { bindings, body } => ExprKind::Provide {
                bindings: bindings
                    .iter()
                    .map(|(p, e)| (p.clone(), self.clone_expr_fresh_ids(e)))
                    .collect(),
                body: self.clone_block_fresh_ids(body),
            },
            ExprKind::TryOp(e) => ExprKind::TryOp(Box::new(self.clone_expr_fresh_ids(e))),
            ExprKind::UnsafeBlock(block) => {
                ExprKind::UnsafeBlock(self.clone_block_fresh_ids(block))
            }
            ExprKind::Await(inner) => ExprKind::Await(Box::new(self.clone_expr_fresh_ids(inner))),
            ExprKind::Error => ExprKind::Error,
        };
        Expr {
            module_id: self.module_id,
            id,
            kind,
            span: expr.span,
        }
    }

    fn clone_block_fresh_ids(&mut self, block: &Block) -> Block {
        let stmts = block
            .stmts
            .iter()
            .map(|s| {
                let kind = match &s.kind {
                    StmtKind::Let {
                        name,
                        mutable,
                        ty,
                        init,
                    } => StmtKind::Let {
                        name: name.clone(),
                        mutable: *mutable,
                        ty: ty.clone(),
                        init: self.clone_expr_fresh_ids(init),
                    },
                    StmtKind::LetPat { pat, ty, init } => StmtKind::LetPat {
                        pat: pat.clone(),
                        ty: ty.clone(),
                        init: self.clone_expr_fresh_ids(init),
                    },
                    StmtKind::Assign { target, value } => StmtKind::Assign {
                        target: self.clone_expr_fresh_ids(target),
                        value: self.clone_expr_fresh_ids(value),
                    },
                    StmtKind::Expr(e) => StmtKind::Expr(self.clone_expr_fresh_ids(e)),
                    StmtKind::If {
                        cond,
                        then_block,
                        else_block,
                    } => StmtKind::If {
                        cond: self.clone_expr_fresh_ids(cond),
                        then_block: self.clone_block_fresh_ids(then_block),
                        else_block: else_block.as_ref().map(|b| self.clone_block_fresh_ids(b)),
                    },
                    StmtKind::While { cond, body } => StmtKind::While {
                        cond: self.clone_expr_fresh_ids(cond),
                        body: self.clone_block_fresh_ids(body),
                    },
                    StmtKind::For { pat, iter, body } => StmtKind::For {
                        pat: pat.clone(),
                        iter: self.clone_expr_fresh_ids(iter),
                        body: self.clone_block_fresh_ids(body),
                    },
                    StmtKind::Loop { body } => StmtKind::Loop {
                        body: self.clone_block_fresh_ids(body),
                    },
                    StmtKind::Scope { body } => StmtKind::Scope {
                        body: self.clone_block_fresh_ids(body),
                    },
                    StmtKind::Return(opt) => {
                        StmtKind::Return(opt.as_ref().map(|e| self.clone_expr_fresh_ids(e)))
                    }
                    StmtKind::Break => StmtKind::Break,
                    StmtKind::BreakVal(opt) => {
                        StmtKind::BreakVal(opt.as_ref().map(|e| self.clone_expr_fresh_ids(e)))
                    }
                    StmtKind::Continue => StmtKind::Continue,
                    StmtKind::Error => StmtKind::Error,
                };
                Stmt { kind, span: s.span }
            })
            .collect();
        let tail_expr = block
            .tail_expr
            .as_ref()
            .map(|e| Box::new(self.clone_expr_fresh_ids(e)));
        Block {
            stmts,
            tail_expr,
            span: block.span,
        }
    }

    fn parse_unsafe_block(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::Unsafe, "`unsafe`")?.span;
        let block = self.parse_block()?;
        let span = start.merge(block.span);
        let id = self.alloc_id();
        Ok(Expr {
            module_id: self.module_id,
            id,
            kind: ExprKind::UnsafeBlock(block),
            span,
        })
    }

    fn parse_let_stmt(&mut self) -> Result<Stmt, ()> {
        let start = self.expect(&TokenKind::Let, "`let`")?.span;
        let pat = self.parse_pattern()?;
        let ty = if self.eat(&TokenKind::Colon) {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(&TokenKind::Eq, "`=`")?;
        let init = self.parse_expr(0)?;
        let end = self.eat_stmt_end()?;
        let kind = match pat.kind {
            PatternKind::Binding { name, mutable } => StmtKind::Let {
                name,
                mutable,
                ty,
                init,
            },
            _ => StmtKind::LetPat { pat, ty, init },
        };
        Ok(Stmt {
            kind,
            span: start.merge(end),
        })
    }

    fn parse_if_stmt(&mut self) -> Result<Stmt, ()> {
        let start = self.expect(&TokenKind::If, "`if`")?.span;
        let cond = self.parse_expr_opts(0, false)?;
        let then_block = self.parse_block()?;
        let mut end = then_block.span;
        let else_block = if self.eat(&TokenKind::Else) {
            if self.check(&TokenKind::If) {
                let nested = self.parse_if_stmt()?;
                let nspan = nested.span;
                end = nspan;
                Some(Block {
                    stmts: vec![nested],
                    tail_expr: None,
                    span: nspan,
                })
            } else {
                let eb = self.parse_block()?;
                end = eb.span;
                Some(eb)
            }
        } else {
            None
        };
        Ok(Stmt {
            kind: StmtKind::If {
                cond,
                then_block,
                else_block,
            },
            span: start.merge(end),
        })
    }

    fn parse_if_expr(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::If, "`if`")?.span;
        let cond = self.parse_expr_opts(0, false)?;
        let then_block = self.parse_block()?;
        let mut end = then_block.span;
        let else_branch = if self.eat(&TokenKind::Else) {
            if self.check(&TokenKind::If) {
                let nested = self.parse_if_expr()?;
                end = nested.span;
                Some(Box::new(nested))
            } else {
                let eb = self.parse_block()?;
                end = eb.span;
                let id = self.alloc_id();
                Some(Box::new(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::BlockExpr(eb),
                    span: end,
                }))
            }
        } else {
            None
        };
        let id = self.alloc_id();
        Ok(Expr {
            module_id: self.module_id,
            id,
            kind: ExprKind::IfExpr {
                cond: Box::new(cond),
                then_block,
                else_branch,
            },
            span: start.merge(end),
        })
    }

    fn parse_while_stmt(&mut self) -> Result<Stmt, ()> {
        let start = self.expect(&TokenKind::While, "`while`")?.span;
        let cond = self.parse_expr_opts(0, false)?;
        let body = self.parse_block()?;
        let span = start.merge(body.span);
        Ok(Stmt {
            kind: StmtKind::While { cond, body },
            span,
        })
    }

    fn parse_for_stmt(&mut self) -> Result<Stmt, ()> {
        let start = self.expect(&TokenKind::For, "`for`")?.span;
        let pat = self.parse_pattern()?;
        self.expect(&TokenKind::In, "`in`")?;
        let iter = self.parse_expr_opts(0, false)?;
        let body = self.parse_block()?;
        let span = start.merge(body.span);
        Ok(Stmt {
            kind: StmtKind::For { pat, iter, body },
            span,
        })
    }

    fn parse_scope_stmt(&mut self) -> Result<Stmt, ()> {
        let (_, start) = self.expect_ident()?;
        let body = self.parse_block()?;
        let span = start.merge(body.span);
        Ok(Stmt {
            kind: StmtKind::Scope { body },
            span,
        })
    }

    fn parse_return_stmt(&mut self) -> Result<Stmt, ()> {
        let start = self.expect(&TokenKind::Return, "`return`")?.span;
        let val = if self.check(&TokenKind::Semi)
            || self.check(&TokenKind::RBrace)
            || self.check(&TokenKind::Eof)
            || self.peek().newline_before
        {
            None
        } else {
            Some(self.parse_expr(0)?)
        };
        let end = self.eat_stmt_end()?;
        Ok(Stmt {
            kind: StmtKind::Return(val),
            span: start.merge(end),
        })
    }

    fn parse_match_expr(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::Match, "`match`")?.span;
        let scrutinee = self.parse_expr_opts(0, false)?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut arms = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            if self.eat(&TokenKind::Semi) {
                continue;
            }
            let pat = self.parse_pattern()?;
            let guard = if self.eat(&TokenKind::If) {
                Some(self.parse_expr(0)?)
            } else {
                None
            };
            self.expect(&TokenKind::FatArrow, "`=>`")?;
            let body = self.parse_expr(0)?;
            let arm_span = pat.span.merge(body.span);
            arms.push(MatchArm {
                pat,
                guard,
                body,
                span: arm_span,
            });
            if !self.eat(&TokenKind::Comma) && !self.eat(&TokenKind::Semi)
                && !self.check(&TokenKind::RBrace) && !self.peek().newline_before {
                    break;
                }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        let id = self.alloc_id();
        Ok(Expr {
            module_id: self.module_id,
            id,
            kind: ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            span: start.merge(end),
        })
    }

    fn parse_provide_expr(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::Provide, "`provide`")?.span;
        let mut bindings = Vec::new();
        loop {
            let (eff_path, _) = self.parse_path_segments()?;
            self.expect(&TokenKind::Eq, "`=`")?;
            let handler = self.parse_expr_opts(0, false)?;
            bindings.push((eff_path, handler));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let body = self.parse_block()?;
        let span = start.merge(body.span);
        let id = self.alloc_id();
        Ok(Expr {
            module_id: self.module_id,
            id,
            kind: ExprKind::Provide { bindings, body },
            span,
        })
    }

    fn parse_try_expr(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::Try, "`try`")?.span;
        let try_block = self.parse_block()?;
        self.expect(&TokenKind::Catch, "`catch`")?;
        self.expect(&TokenKind::LParen, "`(`")?;
        let catch_pat = self.parse_pattern()?;
        self.expect(&TokenKind::RParen, "`)`")?;
        let catch_block = self.parse_block()?;
        let span = start.merge(catch_block.span);
        let id = self.alloc_id();
        Ok(Expr {
            module_id: self.module_id,
            id,
            kind: ExprKind::TryCatch {
                try_block,
                catch_pat,
                catch_block,
            },
            span,
        })
    }

    fn parse_pattern(&mut self) -> Result<Pattern, ()> {
        self.with_recursion_guard(Self::parse_pattern_inner)
    }

    fn parse_pattern_inner(&mut self) -> Result<Pattern, ()> {
        let first = self.parse_atomic_pattern()?;
        if !self.check(&TokenKind::Pipe) {
            return Ok(first);
        }
        let start = first.span;
        let mut alts = vec![first];
        while self.eat(&TokenKind::Pipe) {
            alts.push(self.parse_atomic_pattern()?);
        }
        let end = alts.last().unwrap().span;
        Ok(Pattern {
            kind: PatternKind::Or(alts),
            span: start.merge(end),
        })
    }

    fn parse_atomic_pattern(&mut self) -> Result<Pattern, ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Mut => {
                self.bump();
                let (name, nspan) = self.expect_ident()?;
                Ok(Pattern {
                    kind: PatternKind::Binding {
                        name,
                        mutable: true,
                    },
                    span: tok.span.merge(nspan),
                })
            }
            TokenKind::IntLit(n) => {
                self.bump();
                if self.eat(&TokenKind::DotDot) {
                    let end_tok = self.bump();
                    if let TokenKind::IntLit(hi) = end_tok.kind {
                        Ok(Pattern {
                            kind: PatternKind::Range {
                                start: n,
                                end: hi,
                                inclusive: false,
                            },
                            span: tok.span.merge(end_tok.span),
                        })
                    } else {
                        self.errors.push(Diagnostic::error(
                            "E0117",
                            "expected integer literal for range pattern end",
                            end_tok.span,
                        ));
                        Err(())
                    }
                } else if self.eat(&TokenKind::DotDotEq) {
                    let end_tok = self.bump();
                    if let TokenKind::IntLit(hi) = end_tok.kind {
                        Ok(Pattern {
                            kind: PatternKind::Range {
                                start: n,
                                end: hi,
                                inclusive: true,
                            },
                            span: tok.span.merge(end_tok.span),
                        })
                    } else {
                        self.errors.push(Diagnostic::error(
                            "E0117",
                            "expected integer literal for inclusive range pattern end",
                            end_tok.span,
                        ));
                        Err(())
                    }
                } else {
                    Ok(Pattern {
                        kind: PatternKind::IntLit(n),
                        span: tok.span,
                    })
                }
            }
            TokenKind::Minus => {
                self.bump();
                let next = self.bump();
                if let TokenKind::IntLit(n) = next.kind {
                    Ok(Pattern {
                        kind: PatternKind::IntLit(-n),
                        span: tok.span.merge(next.span),
                    })
                } else {
                    self.errors.push(Diagnostic::error(
                        "E0117",
                        "expected integer literal after `-` in pattern",
                        next.span,
                    ));
                    Err(())
                }
            }
            TokenKind::FloatLit(f) => {
                self.bump();
                Ok(Pattern {
                    kind: PatternKind::FloatLit(f),
                    span: tok.span,
                })
            }
            TokenKind::CharLit(c) => {
                self.bump();
                Ok(Pattern {
                    kind: PatternKind::CharLit(c),
                    span: tok.span,
                })
            }
            TokenKind::StringLit(s) => {
                self.bump();
                Ok(Pattern {
                    kind: PatternKind::StringLit(s),
                    span: tok.span,
                })
            }
            TokenKind::True => {
                self.bump();
                Ok(Pattern {
                    kind: PatternKind::BoolLit(true),
                    span: tok.span,
                })
            }
            TokenKind::False => {
                self.bump();
                Ok(Pattern {
                    kind: PatternKind::BoolLit(false),
                    span: tok.span,
                })
            }
            TokenKind::LParen => {
                self.bump();
                let mut pats = Vec::new();
                while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                    pats.push(self.parse_pattern()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                Ok(Pattern {
                    kind: PatternKind::Tuple(pats),
                    span: tok.span.merge(end),
                })
            }
            TokenKind::LBracket => {
                self.bump();
                let mut pats = Vec::new();
                while !self.check(&TokenKind::RBracket) && !self.check(&TokenKind::Eof) {
                    pats.push(self.parse_pattern()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                Ok(Pattern {
                    kind: PatternKind::Slice(pats),
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Ident(ref s) if s == "_" => {
                self.bump();
                Ok(Pattern {
                    kind: PatternKind::Wildcard,
                    span: tok.span,
                })
            }
            TokenKind::Ident(_) | TokenKind::View => {
                let (first, first_span) = self.expect_ident()?;
                let mut path = vec![first];
                let mut end = first_span;
                while self.eat(&TokenKind::ColonColon) {
                    let (seg, sp) = self.expect_ident()?;
                    path.push(seg);
                    end = sp;
                }
                if self.eat(&TokenKind::LParen) {
                    let mut fields = Vec::new();
                    while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                        fields.push(self.parse_pattern()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let rp = self.expect(&TokenKind::RParen, "`)`")?.span;
                    Ok(Pattern {
                        kind: PatternKind::TupleVariant { path, fields },
                        span: first_span.merge(rp),
                    })
                } else if self.eat(&TokenKind::LBrace) {
                    let mut fields = Vec::new();
                    let mut has_rest = false;
                    while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                        if self.eat(&TokenKind::DotDot) {
                            has_rest = true;
                            let _ = self.eat(&TokenKind::Comma);
                            break;
                        }
                        let (fname, _) = self.expect_ident()?;
                        let subpat = if self.eat(&TokenKind::Colon) {
                            Some(self.parse_pattern()?)
                        } else {
                            None
                        };
                        fields.push((fname, subpat));
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let rb = self.expect(&TokenKind::RBrace, "`}`")?.span;
                    Ok(Pattern {
                        kind: PatternKind::StructVariant {
                            path,
                            fields,
                            has_rest,
                        },
                        span: first_span.merge(rb),
                    })
                } else if path.len() > 1 {
                    Ok(Pattern {
                        kind: PatternKind::Path(path),
                        span: first_span.merge(end),
                    })
                } else {
                    let name = path.into_iter().next().unwrap();
                    Ok(Pattern {
                        kind: PatternKind::Binding {
                            name,
                            mutable: false,
                        },
                        span: first_span,
                    })
                }
            }
            _ => {
                self.errors.push(Diagnostic::error(
                    "E0117",
                    format!("expected pattern, found `{:?}`", tok.kind),
                    tok.span,
                ));
                Err(())
            }
        }
    }

    fn parse_expr(&mut self, min_prec: u8) -> Result<Expr, ()> {
        self.parse_expr_opts(min_prec, true)
    }

    fn parse_expr_opts(&mut self, min_prec: u8, allow_struct_lit: bool) -> Result<Expr, ()> {
        self.with_recursion_guard(|p| p.parse_expr_opts_inner(min_prec, allow_struct_lit))
    }

    fn parse_expr_opts_inner(&mut self, min_prec: u8, allow_struct_lit: bool) -> Result<Expr, ()> {
        let mut lhs = self.parse_unary(allow_struct_lit)?;

        // Range operator (lowest binary precedence, non-associative) handled below when min_prec == 0
        loop {
            // Stop binary continuation if a newline precedes a token that can start a new statement
            if self.grouping_depth == 0
                && self.peek().newline_before
                && !matches!(
                    self.peek().kind,
                    TokenKind::AmpAmp
                        | TokenKind::PipePipe
                        | TokenKind::Pipe
                        | TokenKind::Plus
                        | TokenKind::Slash
                        | TokenKind::Percent
                        | TokenKind::EqEq
                        | TokenKind::BangEq
                        | TokenKind::Lt
                        | TokenKind::Le
                        | TokenKind::Gt
                        | TokenKind::Ge
                        | TokenKind::Shl
                        | TokenKind::Shr
                        | TokenKind::Caret
                        | TokenKind::As
                )
            {
                break;
            }
            if self.check(&TokenKind::As) {
                let prec = 11;
                if prec < min_prec {
                    break;
                }
                self.bump();
                let ty = self.parse_type()?;
                let span = lhs.span.merge(ty.span);
                let id = self.alloc_id();
                lhs = Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Cast {
                        expr: Box::new(lhs),
                        ty,
                    },
                    span,
                };
                continue;
            }

            if (self.check(&TokenKind::DotDot) || self.check(&TokenKind::DotDotEq)) && min_prec == 0
            {
                let inclusive = self.check(&TokenKind::DotDotEq);
                self.bump();
                let rhs = self.parse_expr_opts(1, allow_struct_lit)?;
                let span = lhs.span.merge(rhs.span);
                let id = self.alloc_id();
                lhs = Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Range {
                        start: Box::new(lhs),
                        end: Box::new(rhs),
                        inclusive,
                    },
                    span,
                };
                break;
            }

            let Some((op, prec)) = binary_op_prec(&self.peek().kind) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            self.bump();
            let rhs = self.parse_expr_opts(prec + 1, allow_struct_lit)?;
            let span = lhs.span.merge(rhs.span);
            let id = self.alloc_id();
            lhs = Expr {
                module_id: self.module_id,
                id,
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self, allow_struct_lit: bool) -> Result<Expr, ()> {
        self.with_recursion_guard(|p| p.parse_unary_inner(allow_struct_lit))
    }

    fn parse_unary_inner(&mut self, allow_struct_lit: bool) -> Result<Expr, ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Minus => {
                self.bump();
                let inner = self.parse_unary(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(inner),
                    },
                    span,
                })
            }
            TokenKind::Bang => {
                self.bump();
                let inner = self.parse_unary(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(inner),
                    },
                    span,
                })
            }
            TokenKind::Tilde => {
                self.bump();
                let inner = self.parse_unary(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Unary {
                        op: UnaryOp::BitNot,
                        expr: Box::new(inner),
                    },
                    span,
                })
            }
            TokenKind::Star => {
                self.bump();
                let inner = self.parse_unary(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Deref(Box::new(inner)),
                    span,
                })
            }
            TokenKind::Amp => {
                self.bump();
                let mutable = self.eat(&TokenKind::Mut);
                let inner = self.parse_unary(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Borrow {
                        mutable,
                        expr: Box::new(inner),
                    },
                    span,
                })
            }
            TokenKind::Move => {
                self.bump();
                let inner = self.parse_unary(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Move(Box::new(inner)),
                    span,
                })
            }
            TokenKind::Mut => {
                self.bump();
                let inner = self.parse_unary(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::MutArg(Box::new(inner)),
                    span,
                })
            }
            TokenKind::Await => {
                self.bump();
                let inner = self.parse_unary(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Await(Box::new(inner)),
                    span,
                })
            }
            _ => self.parse_postfix(allow_struct_lit),
        }
    }

    fn parse_postfix(&mut self, allow_struct_lit: bool) -> Result<Expr, ()> {
        let mut expr = self.parse_primary(allow_struct_lit)?;
        loop {
            if self.check(&TokenKind::Dot) {
                self.bump();
                let next = self.peek().clone();
                if self.eat(&TokenKind::Await) {
                    let span = expr.span.merge(next.span);
                    let id = self.alloc_id();
                    expr = Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::Await(Box::new(expr)),
                        span,
                    };
                } else if let TokenKind::IntLit(idx) = next.kind {
                    self.bump();
                    let span = expr.span.merge(next.span);
                    let id = self.alloc_id();
                    expr = Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::TupleIndex {
                            base: Box::new(expr),
                            index: idx as usize,
                        },
                        span,
                    };
                } else {
                    let (field, fspan) = self.expect_ident()?;
                    if !self.peek().newline_before && self.check(&TokenKind::LParen) {
                        let (args, end) = self.parse_call_args()?;
                        let span = expr.span.merge(end);
                        let id = self.alloc_id();
                        expr = Expr {
                            module_id: self.module_id,
                            id,
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(expr),
                                method: field,
                                args,
                            },
                            span,
                        };
                    } else if self.check(&TokenKind::ClosureOpen) {
                        let closure = self.parse_trailing_closure()?;
                        let span = expr.span.merge(closure.span);
                        let id = self.alloc_id();
                        expr = Expr {
                            module_id: self.module_id,
                            id,
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(expr),
                                method: field,
                                args: vec![closure],
                            },
                            span,
                        };
                    } else {
                        let span = expr.span.merge(fspan);
                        let id = self.alloc_id();
                        expr = Expr {
                            module_id: self.module_id,
                            id,
                            kind: ExprKind::FieldAccess {
                                base: Box::new(expr),
                                field,
                            },
                            span,
                        };
                    }
                }
            } else if !self.peek().newline_before && self.check(&TokenKind::LBracket) {
                self.bump();
                self.grouping_depth += 1;
                let index = self.parse_expr(0)?;
                self.grouping_depth = self.grouping_depth.saturating_sub(1);
                let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                let span = expr.span.merge(end);
                let id = self.alloc_id();
                expr = Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Index {
                        base: Box::new(expr),
                        index: Box::new(index),
                    },
                    span,
                };
            } else if !self.peek().newline_before && self.eat(&TokenKind::Question) {
                let end = self.prev_span();
                let span = expr.span.merge(end);
                let id = self.alloc_id();
                expr = Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::TryOp(Box::new(expr)),
                    span,
                };
            } else if !self.peek().newline_before && self.check(&TokenKind::LParen) {
                let (args, rp) = self.parse_call_args()?;
                let span = expr.span.merge(rp);
                let id = self.alloc_id();
                expr = Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::CallExpr {
                        callee: Box::new(expr),
                        args,
                    },
                    span,
                };
            } else if self.check(&TokenKind::ClosureOpen) {
                let closure = self.parse_trailing_closure()?;
                let span = expr.span.merge(closure.span);
                let id = self.alloc_id();
                expr = match expr.kind {
                    ExprKind::Call {
                        callee,
                        type_args,
                        mut args,
                    } => {
                        args.push(closure);
                        Expr {
                            module_id: self.module_id,
                            id,
                            kind: ExprKind::Call {
                                callee,
                                type_args,
                                args,
                            },
                            span,
                        }
                    }
                    ExprKind::MethodCall {
                        receiver,
                        method,
                        mut args,
                    } => {
                        args.push(closure);
                        Expr {
                            module_id: self.module_id,
                            id,
                            kind: ExprKind::MethodCall {
                                receiver,
                                method,
                                args,
                            },
                            span,
                        }
                    }
                    ExprKind::Ident(callee) => Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::Call {
                            callee,
                            type_args: Vec::new(),
                            args: vec![closure],
                        },
                        span,
                    },
                    _ => Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::MethodCall {
                            receiver: Box::new(expr),
                            method: "__call".to_string(),
                            args: vec![closure],
                        },
                        span,
                    },
                };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_call_args(&mut self) -> Result<(Vec<Expr>, Span), ()> {
        self.expect(&TokenKind::LParen, "`(`")?;
        self.grouping_depth += 1;
        let mut args = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
            args.push(self.parse_expr(0)?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.grouping_depth = self.grouping_depth.saturating_sub(1);
        let end = self.expect(&TokenKind::RParen, "`)`")?.span;
        Ok((args, end))
    }

    fn parse_trailing_closure(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::ClosureOpen, "`{ |...| ... }`")?.span;
        let params = self.parse_closure_params()?;
        // Body inside `{ |x| ... }` can be statements or a single expression up to `}`
        let mut stmts = Vec::new();
        let mut tail_expr = None;
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            if self.eat(&TokenKind::Semi) {
                continue;
            }
            let e = self.parse_expr(0)?;
            if self.eat(&TokenKind::Semi) {
                let sp = e.span;
                stmts.push(Stmt {
                    kind: StmtKind::Expr(e),
                    span: sp,
                });
            } else if self.check(&TokenKind::RBrace) {
                tail_expr = Some(Box::new(e));
                break;
            } else if self.peek().newline_before {
                let sp = e.span;
                stmts.push(Stmt {
                    kind: StmtKind::Expr(e),
                    span: sp,
                });
            } else {
                // Unexpected token before `}` (e.g. unclosed header closure)
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        let body = if stmts.is_empty() {
            if let Some(te) = tail_expr {
                *te
            } else {
                let id = self.alloc_id();
                Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::UnitLit,
                    span: start.merge(end),
                }
            }
        } else {
            let id = self.alloc_id();
            Expr {
                module_id: self.module_id,
                id,
                kind: ExprKind::BlockExpr(Block {
                    stmts,
                    tail_expr,
                    span: start.merge(end),
                }),
                span: start.merge(end),
            }
        };
        let id = self.alloc_id();
        Ok(Expr {
            module_id: self.module_id,
            id,
            kind: ExprKind::Closure {
                params,
                body: Box::new(body),
            },
            span: start.merge(end),
        })
    }

    fn parse_closure_params(&mut self) -> Result<Vec<(String, Option<TypeExpr>)>, ()> {
        if self.eat(&TokenKind::PipePipe) {
            return Ok(Vec::new());
        }
        self.expect(&TokenKind::Pipe, "`|`")?;
        let mut params = Vec::new();
        while !self.check(&TokenKind::Pipe) && !self.check(&TokenKind::Eof) {
            let (name, _) = self.expect_ident()?;
            let ty = if self.eat(&TokenKind::Colon) {
                Some(self.parse_type()?)
            } else {
                None
            };
            params.push((name, ty));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::Pipe, "`|`")?;
        Ok(params)
    }

    fn parse_primary(&mut self, allow_struct_lit: bool) -> Result<Expr, ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::IntLit(v) => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::IntLit(v),
                    span: tok.span,
                })
            }
            TokenKind::FloatLit(v) => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::FloatLit(v),
                    span: tok.span,
                })
            }
            TokenKind::CharLit(c) => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::CharLit(c),
                    span: tok.span,
                })
            }
            TokenKind::StringLit(s) => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::StringLit(s),
                    span: tok.span,
                })
            }
            TokenKind::InterpStart(first_part) => {
                self.bump();
                let mut parts = vec![first_part];
                let mut exprs = Vec::new();
                loop {
                    exprs.push(self.parse_expr(0)?);
                    match self.peek().kind.clone() {
                        TokenKind::InterpMid(mid) => {
                            self.bump();
                            parts.push(mid);
                        }
                        TokenKind::InterpEnd(last) => {
                            let end = self.bump().span;
                            parts.push(last);
                            let id = self.alloc_id();
                            return Ok(Expr {
                                module_id: self.module_id,
                                id,
                                kind: ExprKind::StringInterp { parts, exprs },
                                span: tok.span.merge(end),
                            });
                        }
                        _ => {
                            let bad = self.peek().clone();
                            self.errors.push(Diagnostic::error(
                                "E0110",
                                format!(
                                    "expected end of interpolated string, found `{:?}`",
                                    bad.kind
                                ),
                                bad.span,
                            ));
                            return Err(());
                        }
                    }
                }
            }
            TokenKind::True => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::BoolLit(true),
                    span: tok.span,
                })
            }
            TokenKind::False => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::BoolLit(false),
                    span: tok.span,
                })
            }
            TokenKind::Unsafe => self.parse_unsafe_block(),
            TokenKind::If => self.parse_if_expr(),
            TokenKind::Match => self.parse_match_expr(),
            TokenKind::Loop => {
                let start = self.bump().span;
                let body = self.parse_block()?;
                let span = start.merge(body.span);
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::LoopExpr(body),
                    span,
                })
            }
            TokenKind::Provide => self.parse_provide_expr(),
            TokenKind::Try => self.parse_try_expr(),
            TokenKind::LBrace => {
                let block = self.parse_block()?;
                let span = block.span;
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::BlockExpr(block),
                    span,
                })
            }
            TokenKind::ClosureOpen => self.parse_trailing_closure(),
            TokenKind::Pipe | TokenKind::PipePipe => {
                let params = self.parse_closure_params()?;
                if self.eat(&TokenKind::Arrow) {
                    let _ = self.parse_type()?;
                }
                let body = self.parse_expr(0)?;
                let span = tok.span.merge(body.span);
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::Closure {
                        params,
                        body: Box::new(body),
                    },
                    span,
                })
            }
            TokenKind::LParen => {
                self.bump();
                self.grouping_depth += 1;
                if self.check(&TokenKind::RParen) {
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.bump().span;
                    let id = self.alloc_id();
                    return Ok(Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::UnitLit,
                        span: tok.span.merge(end),
                    });
                }
                let first = self.parse_expr(0)?;
                if self.eat(&TokenKind::Comma) {
                    let mut elems = vec![first];
                    while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                        elems.push(self.parse_expr(0)?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                    let id = self.alloc_id();
                    Ok(Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::Tuple(elems),
                        span: tok.span.merge(end),
                    })
                } else {
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                    Ok(Expr {
                        module_id: self.module_id,
                        id: first.id,
                        kind: first.kind,
                        span: tok.span.merge(end),
                    })
                }
            }
            TokenKind::LBracket => {
                self.bump();
                self.grouping_depth += 1;
                if self.check(&TokenKind::RBracket) {
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.bump().span;
                    let id = self.alloc_id();
                    return Ok(Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::ArrayLit(Vec::new()),
                        span: tok.span.merge(end),
                    });
                }
                let first = self.parse_expr(0)?;
                if self.eat(&TokenKind::Semi) {
                    let len_tok = self.bump();
                    let len = match len_tok.kind {
                        TokenKind::IntLit(n) if n >= 0 => n as usize,
                        _ => {
                            self.grouping_depth = self.grouping_depth.saturating_sub(1);
                            self.errors.push(Diagnostic::error(
                                "E0116",
                                "array repeat count must be a non-negative integer literal",
                                len_tok.span,
                            ));
                            return Err(());
                        }
                    };
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                    let id = self.alloc_id();
                    Ok(Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::ArrayRepeat {
                            value: Box::new(first),
                            len,
                        },
                        span: tok.span.merge(end),
                    })
                } else {
                    let mut elems = vec![first];
                    while self.eat(&TokenKind::Comma) {
                        if self.check(&TokenKind::RBracket) {
                            break;
                        }
                        elems.push(self.parse_expr(0)?);
                    }
                    self.grouping_depth = self.grouping_depth.saturating_sub(1);
                    let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                    let id = self.alloc_id();
                    Ok(Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::ArrayLit(elems),
                        span: tok.span.merge(end),
                    })
                }
            }
            TokenKind::Ident(ref name) if name == "Simd" && self.peek_at(1).kind == TokenKind::Lt => {
                let simd_ty = self.parse_type()?;
                self.expect(&TokenKind::ColonColon, "`::`")?;
                let (method, _) = self.expect_ident()?;
                let (args, end) = self.parse_call_args()?;
                let id = self.alloc_id();
                Ok(Expr {
                    module_id: self.module_id,
                    id,
                    kind: ExprKind::SimdAssociatedCall {
                        ty: simd_ty,
                        method,
                        args,
                    },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Ident(_) | TokenKind::View => {
                let (name, name_span) = self.expect_ident()?;
                if self.check(&TokenKind::ColonColon) {
                    let mut path = vec![name];
                    let mut end = name_span;
                    let mut turbo_types: Vec<TypeExpr> = Vec::new();
                    while self.eat(&TokenKind::ColonColon) {
                        if self.eat(&TokenKind::Lt) {
                            while !self.check(&TokenKind::Gt) && !self.check(&TokenKind::Eof) {
                                turbo_types.push(self.parse_type()?);
                                if !self.eat(&TokenKind::Comma) {
                                    break;
                                }
                            }
                            end = self.expect(&TokenKind::Gt, "`>`")?.span;
                            break;
                        }
                        let (seg, sp) = self.expect_ident()?;
                        path.push(seg);
                        end = sp;
                    }
                    if !self.peek().newline_before && self.check(&TokenKind::LParen) {
                        let (args, rp) = self.parse_call_args()?;
                        let id = self.alloc_id();
                        if path.len() == 1 {
                            return Ok(Expr {
                                module_id: self.module_id,
                                id,
                                kind: ExprKind::Call {
                                    callee: path.into_iter().next().unwrap(),
                                    type_args: turbo_types,
                                    args,
                                },
                                span: name_span.merge(rp),
                            });
                        }
                        return Ok(Expr {
                            module_id: self.module_id,
                            id,
                            kind: ExprKind::PathCall {
                                path,
                                type_args: turbo_types.into_iter().map(TypeArg::Type).collect(),
                                args,
                            },
                            span: name_span.merge(rp),
                        });
                    } else if allow_struct_lit
                        && self.check(&TokenKind::LBrace)
                        && self.looks_like_struct_lit()
                    {
                        let (fields, rb) = self.parse_struct_lit_fields()?;
                        let id = self.alloc_id();
                        return Ok(Expr {
                            module_id: self.module_id,
                            id,
                            kind: ExprKind::StructLit {
                                name: path.join("::"),
                                type_args: turbo_types,
                                fields,
                            },
                            span: name_span.merge(rb),
                        });
                    } else {
                        let id = self.alloc_id();
                        return Ok(Expr {
                            module_id: self.module_id,
                            id,
                            kind: ExprKind::PathExpr(path),
                            span: name_span.merge(end),
                        });
                    }
                }
                if !self.peek().newline_before && self.check(&TokenKind::LParen) {
                    let (args, end) = self.parse_call_args()?;
                    let id = self.alloc_id();
                    Ok(Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::Call {
                            callee: name,
                            type_args: Vec::new(),
                            args,
                        },
                        span: name_span.merge(end),
                    })
                } else if allow_struct_lit
                    && self.check(&TokenKind::LBrace)
                    && self.looks_like_struct_lit()
                {
                    let (fields, end) = self.parse_struct_lit_fields()?;
                    let id = self.alloc_id();
                    Ok(Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::StructLit {
                            name,
                            type_args: Vec::new(),
                            fields,
                        },
                        span: name_span.merge(end),
                    })
                } else {
                    let id = self.alloc_id();
                    Ok(Expr {
                        module_id: self.module_id,
                        id,
                        kind: ExprKind::Ident(name),
                        span: name_span,
                    })
                }
            }
            _ => {
                self.errors.push(Diagnostic::error(
                    "E0117",
                    format!("expected expression, found `{:?}`", tok.kind),
                    tok.span,
                ));
                Err(())
            }
        }
    }

    fn parse_struct_lit_fields(&mut self) -> Result<(Vec<(String, Expr)>, Span), ()> {
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut fields = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let (fname, _) = self.expect_ident()?;
            self.expect(&TokenKind::Colon, "`:`")?;
            let val = self.parse_expr(0)?;
            fields.push((fname, val));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        Ok((fields, end))
    }

    fn looks_like_struct_lit(&self) -> bool {
        matches!(self.peek_at(1).kind, TokenKind::RBrace)
            || (matches!(self.peek_at(1).kind, TokenKind::Ident(_) | TokenKind::View)
                && matches!(self.peek_at(2).kind, TokenKind::Colon))
    }
}

fn binary_op_prec(kind: &TokenKind) -> Option<(BinaryOp, u8)> {
    Some(match kind {
        TokenKind::PipePipe => (BinaryOp::Or, 1),
        TokenKind::AmpAmp => (BinaryOp::And, 2),
        TokenKind::EqEq => (BinaryOp::Eq, 3),
        TokenKind::BangEq => (BinaryOp::Ne, 3),
        TokenKind::Lt => (BinaryOp::Lt, 4),
        TokenKind::Le => (BinaryOp::Le, 4),
        TokenKind::Gt => (BinaryOp::Gt, 4),
        TokenKind::Ge => (BinaryOp::Ge, 4),
        TokenKind::Pipe => (BinaryOp::BitOr, 5),
        TokenKind::Caret => (BinaryOp::BitXor, 6),
        TokenKind::Amp => (BinaryOp::BitAnd, 7),
        TokenKind::Shl => (BinaryOp::Shl, 8),
        TokenKind::Shr => (BinaryOp::Shr, 8),
        TokenKind::Plus => (BinaryOp::Add, 9),
        TokenKind::Minus => (BinaryOp::Sub, 9),
        TokenKind::Star => (BinaryOp::Mul, 10),
        TokenKind::Slash => (BinaryOp::Div, 10),
        TokenKind::Percent => (BinaryOp::Rem, 10),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ichor_lexer::lex;

    #[test]
    fn parses_struct_and_function() {
        let src = r#"
            struct Point { x: i64, y: i64 }
            fn sum(p: &Point) -> i64 {
                return p.x + p.y * 2;
            }
        "#;
        let tokens = lex(src).unwrap();
        let prog = parse(&tokens).unwrap();
        assert_eq!(prog.items.len(), 2);
    }

    #[test]
    fn parses_array_repeat_and_compound_assign() {
        let src = r#"
            fn main() {
                let mut a: [i64; 10] = [0; 10];
                let mut i = 0;
                while i < 10 {
                    a[i] = i;
                    i += 1;
                }
            }
        "#;
        let tokens = lex(src).unwrap();
        let prog = parse(&tokens).unwrap();
        assert_eq!(prog.items.len(), 1);
    }

    #[test]
    fn parses_view_and_mut_view_types_without_breaking_view_ident() {
        let src = r#"
            struct Buffer { len: i64 }
            fn inspect(b: view Buffer, out: mut view i64) -> view i64 {
                let view: view i64 = &b.len;
                *out = *view;
                return view;
            }
        "#;
        let tokens = lex(src).unwrap();
        let prog = parse(&tokens).unwrap();
        assert_eq!(prog.items.len(), 2);
        match &prog.items[1] {
            Item::Function(f) => {
                assert!(matches!(
                    f.params[0].ty.kind,
                    TypeExprKind::Ref { mutable: false, .. }
                ));
                assert!(matches!(
                    f.params[1].ty.kind,
                    TypeExprKind::Ref { mutable: true, .. }
                ));
                assert!(matches!(
                    f.return_type.as_ref().unwrap().kind,
                    TypeExprKind::Ref { mutable: false, .. }
                ));
            }
            _ => panic!("expected function item"),
        }
    }

    #[test]
    fn parses_all_spec_pass_and_rejects_all_spec_fail_fixtures() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let pass_dir = root.join("tests/conformance/spec/pass");
        let fail_dir = root.join("tests/conformance/spec/fail");

        let mut pass_count = 0usize;
        for entry in std::fs::read_dir(&pass_dir).unwrap() {
            let dir = entry.unwrap().path();
            if !dir.is_dir() {
                continue;
            }
            for f in std::fs::read_dir(&dir).unwrap() {
                let p = f.unwrap().path();
                if p.extension().and_then(|e| e.to_str()) != Some("ichor") {
                    continue;
                }
                let src = std::fs::read_to_string(&p).unwrap();
                let toks = lex(&src).unwrap_or_else(|e| panic!("lex failed for {}: {:?}", p.display(), e));
                let _prog = parse(&toks).unwrap_or_else(|e| panic!("parse failed for {}: {:?}", p.display(), e));
                pass_count += 1;
            }
        }
        assert!(pass_count >= 10, "expected >=10 positive spec fixtures, got {}", pass_count);

        let mut fail_count = 0usize;
        for entry in std::fs::read_dir(&fail_dir).unwrap() {
            let dir = entry.unwrap().path();
            if !dir.is_dir() {
                continue;
            }
            for f in std::fs::read_dir(&dir).unwrap() {
                let p = f.unwrap().path();
                if p.extension().and_then(|e| e.to_str()) != Some("ichor") {
                    continue;
                }
                let src = std::fs::read_to_string(&p).unwrap();
                let diags = match lex(&src) {
                    Err(d) => d,
                    Ok(toks) => match parse(&toks) {
                        Err(d) => d,
                        Ok(_) => panic!("expected lex/parse failure for {}", p.display()),
                    },
                };
                assert!(!diags.is_empty(), "empty diagnostics for {}", p.display());
                assert!(
                    diags.iter().all(|d| d.code.starts_with("E01")),
                    "expected E01xx diagnostics for {}, got {:?}",
                    p.display(),
                    diags
                );
                fail_count += 1;
            }
        }
        assert!(fail_count >= 10, "expected >=10 negative spec fixtures, got {}", fail_count);
    }

    #[test]
    fn parses_escaped_multibyte_utf8_string_literal() {
        // Regression for Issue #75: ensure lexer + parser handle escaped multibyte UTF-8 without panicking.
        let src = "fn main() { let s = \"\\é\"; let t = \"\\🦀\"; }";
        let tokens = lex(src).expect("should lex cleanly");
        let prog = parse(&tokens).expect("should parse cleanly");
        assert_eq!(prog.items.len(), 1);

        // Bare escaped multibyte UTF-8 string literal (exact minimized fuzz_parser regression)
        let bare_tokens = lex("\"\\é\"").expect("should lex bare string cleanly");
        let _ = parse(&bare_tokens);
    }

    #[test]
    fn rejects_deeply_nested_expressions_blocks_types_and_patterns_without_stack_overflow() {
        let depth = 4000usize;

        // 1. 4,000 nested parentheses in an expression
        let nested_parens = format!(
            "fn main() {{ let x = {}1{}; }}",
            "(".repeat(depth),
            ")".repeat(depth)
        );
        let toks = lex(&nested_parens).expect("lex nested parens");
        let diags = parse(&toks).expect_err("expected recursion depth error for nested parens");
        assert!(
            diags.iter().any(|d| d.code == "E0119"),
            "expected E0119 for nested parens, got {:?}",
            diags
        );

        // 2. Deeply nested blocks
        let nested_blocks = format!(
            "fn main() {{ {}let x = 1;{} }}",
            "{ ".repeat(depth),
            " }".repeat(depth)
        );
        let toks = lex(&nested_blocks).expect("lex nested blocks");
        let diags = parse(&toks).expect_err("expected recursion depth error for nested blocks");
        assert!(
            diags.iter().any(|d| d.code == "E0119"),
            "expected E0119 for nested blocks, got {:?}",
            diags
        );

        // 3. Deeply nested type references
        let nested_types = format!("fn f(x: {}i64) {{}}", "& ".repeat(depth));
        let toks = lex(&nested_types).expect("lex nested types");
        let diags = parse(&toks).expect_err("expected recursion depth error for nested types");
        assert!(
            diags.iter().any(|d| d.code == "E0119"),
            "expected E0119 for nested types, got {:?}",
            diags
        );

        // 4. Deeply nested tuple patterns
        let nested_pats = format!(
            "fn main() {{ match 0 {{ {}x{} => {{}} }} }}",
            "(".repeat(depth),
            ",)".repeat(depth)
        );
        let toks = lex(&nested_pats).expect("lex nested patterns");
        let diags = parse(&toks).expect_err("expected recursion depth error for nested patterns");
        assert!(
            diags.iter().any(|d| d.code == "E0119"),
            "expected E0119 for nested patterns, got {:?}",
            diags
        );
    }
}
