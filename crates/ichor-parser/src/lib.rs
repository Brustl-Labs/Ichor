use ichor_ast::*;
use ichor_lexer::{Token, TokenKind};
use ichor_span::{Diagnostic, DiagnosticFix, FixApplicability, Span};

pub fn parse(tokens: &[Token]) -> Result<Program, Vec<Diagnostic>> {
    parse_with_id_offset(tokens, 0).map(|(prog, _)| prog)
}

pub fn parse_with_id_offset(
    tokens: &[Token],
    start_expr_id: usize,
) -> Result<(Program, usize), Vec<Diagnostic>> {
    let (prog, next_id, errors) = parse_lossy_with_id_offset(tokens, start_expr_id);
    if errors.is_empty() {
        Ok((prog, next_id))
    } else {
        Err(errors)
    }
}

/// Error-recovering parse that always returns the best-effort partial AST alongside diagnostics.
pub fn parse_lossy(tokens: &[Token]) -> (Program, Vec<Diagnostic>) {
    let (prog, _, errors) = parse_lossy_with_id_offset(tokens, 0);
    (prog, errors)
}

/// Error-recovering parse with explicit expression-ID offset, returning `(Program, next_expr_id, diagnostics)`.
pub fn parse_lossy_with_id_offset(
    tokens: &[Token],
    start_expr_id: usize,
) -> (Program, usize, Vec<Diagnostic>) {
    let mut parser = Parser {
        tokens,
        pos: 0,
        next_expr_id: start_expr_id,
        errors: Vec::new(),
        recover_stmts: true,
    };
    let prog = parser.parse_program();
    (prog, parser.next_expr_id, parser.errors)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    next_expr_id: usize,
    errors: Vec<Diagnostic>,
    recover_stmts: bool,
}

impl<'a> Parser<'a> {
    fn alloc_id(&mut self) -> usize {
        let id = self.next_expr_id;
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

    fn prev_end(&self) -> usize {
        if self.pos > 0 {
            self.tokens[(self.pos - 1).min(self.tokens.len() - 1)].span.end
        } else {
            0
        }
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

    fn expect_ident(&mut self) -> Result<(String, Span), ()> {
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
        let mut items = Vec::new();
        while !self.check(&TokenKind::Eof) {
            let prev_pos = self.pos;
            if let Ok(mut parsed) = self.parse_top_item() {
                items.append(&mut parsed);
            } else {
                self.sync_item_after(prev_pos);
            }
            // Progress invariant: every iteration must advance or hit Eof
            if self.pos == prev_pos && !self.check(&TokenKind::Eof) {
                self.bump();
            }
        }
        Program { items }
    }

    fn parse_top_item(&mut self) -> Result<Vec<Item>, ()> {
        let mut fn_attrs = Vec::new();
        let mut struct_attrs = StructAttrs::default();
        let mut struct_attr_start: Option<Span> = None;

        // Parse leading #[...] and @... attributes
        while self.check(&TokenKind::Hash) || self.check(&TokenKind::At) {
            if self.check(&TokenKind::Hash) {
                let mut more = self.parse_attributes()?;
                fn_attrs.append(&mut more);
            } else {
                // Peek at @name to distinguish struct layout attrs from function attrs like @test
                let is_struct_attr = matches!(
                    &self.peek_at(1).kind,
                    TokenKind::Ident(s) if matches!(s.as_str(), "repr" | "align" | "layout")
                );
                if is_struct_attr {
                    let (sa, start) = self.parse_struct_attrs()?;
                    struct_attrs = sa;
                    if struct_attr_start.is_none() {
                        struct_attr_start = start;
                    }
                } else {
                    let at_span = self.bump().span;
                    let (name, name_span) = self.expect_ident()?;
                    let mut args = Vec::new();
                    let mut end = name_span;
                    if self.eat(&TokenKind::LParen) {
                        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                            let (arg, _) = self.expect_ident()?;
                            args.push(arg);
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                        }
                        end = self.expect(&TokenKind::RParen, "`)`")?.span;
                    }
                    fn_attrs.push(Attribute {
                        name,
                        args,
                        span: at_span.merge(end),
                    });
                }
            }
        }

        let visibility = if self.eat(&TokenKind::Pub) {
            // Optional pub(pkg) / pub(super)
            if self.eat(&TokenKind::LParen) {
                while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                    self.bump();
                }
                let _ = self.eat(&TokenKind::RParen);
            }
            Visibility::Public
        } else {
            Visibility::Private
        };

        match self.peek().kind {
            TokenKind::Unsafe if self.peek_at(1).kind == TokenKind::Impl => {
                let ti = self.parse_trait_impl()?;
                Ok(vec![Item::TraitImpl(ti)])
            }
            TokenKind::Impl => {
                if self.looks_like_marker_trait_impl() {
                    let ti = self.parse_trait_impl()?;
                    Ok(vec![Item::TraitImpl(ti)])
                } else {
                    let imp = self.parse_impl_def()?;
                    Ok(vec![Item::Impl(imp)])
                }
            }
            TokenKind::Fn | TokenKind::Unsafe | TokenKind::Async => {
                let mut f = self.parse_fn(visibility)?;
                f.attrs = fn_attrs;
                Ok(vec![Item::Function(f)])
            }
            TokenKind::Extern => {
                let ext_fns = self.parse_extern()?;
                Ok(ext_fns.into_iter().map(Item::ExternFn).collect())
            }
            TokenKind::Static => {
                let st = self.parse_static(visibility)?;
                Ok(vec![Item::Static(st)])
            }
            TokenKind::Struct => {
                let s = self.parse_struct(visibility, struct_attrs, struct_attr_start)?;
                Ok(vec![Item::Struct(s)])
            }
            TokenKind::Enum => {
                let e = self.parse_enum(visibility)?;
                Ok(vec![Item::Enum(e)])
            }
            TokenKind::Trait => {
                let t = self.parse_trait(visibility)?;
                Ok(vec![Item::Trait(t)])
            }
            TokenKind::Mod => {
                let m = self.parse_mod(visibility)?;
                Ok(vec![Item::Mod(m)])
            }
            TokenKind::Import | TokenKind::Use => {
                let mut imp = self.parse_import()?;
                imp.attrs = fn_attrs;
                Ok(vec![Item::Import(imp)])
            }
            _ => {
                let tok = self.bump();
                self.errors.push(Diagnostic::error(
                    "E0112",
                    format!(
                        "expected top-level item (`fn`, `struct`, `enum`, `trait`, `impl`, `mod`, `import`/`use`, `extern`, or `static`), found `{:?}`",
                        tok.kind
                    ),
                    tok.span,
                ));
                Err(())
            }
        }
    }

    fn looks_like_marker_trait_impl(&self) -> bool {
        // `impl [!] (Send|Sync) for Ident {}`
        let mut idx = 1;
        if self.peek_at(idx).kind == TokenKind::Bang {
            idx += 1;
        }
        matches!(&self.peek_at(idx).kind, TokenKind::Ident(s) if s == "Send" || s == "Sync")
            && self.peek_at(idx + 1).kind == TokenKind::For
    }

    fn sync_item_after(&mut self, prev_pos: usize) {
        if self.pos == prev_pos && !self.check(&TokenKind::Eof) {
            self.bump();
        }
        while !matches!(
            self.peek().kind,
            TokenKind::Hash
                | TokenKind::At
                | TokenKind::Pub
                | TokenKind::Fn
                | TokenKind::Unsafe
                | TokenKind::Async
                | TokenKind::Extern
                | TokenKind::Static
                | TokenKind::Struct
                | TokenKind::Enum
                | TokenKind::Trait
                | TokenKind::Impl
                | TokenKind::Mod
                | TokenKind::Import
                | TokenKind::Use
                | TokenKind::Eof
        ) {
            self.bump();
        }
    }

    fn parse_generic_params(&mut self) -> Result<Vec<GenericParam>, ()> {
        let mut params = Vec::new();
        if !self.eat(&TokenKind::Lt) {
            return Ok(params);
        }
        while !self.check(&TokenKind::Gt) && !self.check(&TokenKind::Eof) {
            let (name, _) = self.expect_ident()?;
            let mut bounds = Vec::new();
            if self.eat(&TokenKind::Colon) {
                loop {
                    let (b, _) = self.expect_ident()?;
                    bounds.push(b);
                    if !self.eat(&TokenKind::Plus) {
                        break;
                    }
                }
            }
            params.push(GenericParam { name, bounds });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::Gt, "`>`")?;
        Ok(params)
    }

    fn parse_simple_type_params(&mut self) -> Result<Vec<String>, ()> {
        Ok(self
            .parse_generic_params()?
            .into_iter()
            .map(|g| g.name)
            .collect())
    }

    fn parse_mod(&mut self, visibility: Visibility) -> Result<ModDecl, ()> {
        let start = self.expect(&TokenKind::Mod, "`mod`")?.span;
        let (name, _) = self.expect_ident()?;
        if self.eat(&TokenKind::Semi) {
            let end = self.tokens[(self.pos.saturating_sub(1)).min(self.tokens.len() - 1)].span;
            Ok(ModDecl {
                visibility,
                name,
                items: None,
                span: start.merge(end),
            })
        } else {
            self.expect(&TokenKind::LBrace, "`{` or `;`")?;
            let mut items = Vec::new();
            while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                let prev = self.pos;
                if let Ok(mut parsed) = self.parse_top_item() {
                    items.append(&mut parsed);
                } else {
                    self.sync_item_after(prev);
                }
                if self.pos == prev && !self.check(&TokenKind::Eof) {
                    self.bump();
                }
            }
            let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
            Ok(ModDecl {
                visibility,
                name,
                items: Some(items),
                span: start.merge(end),
            })
        }
    }

    fn parse_enum(&mut self, visibility: Visibility) -> Result<EnumDef, ()> {
        let start = self.expect(&TokenKind::Enum, "`enum`")?.span;
        let (name, _) = self.expect_ident()?;
        let type_params = self.parse_simple_type_params()?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut variants = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let (vname, vspan) = self.expect_ident()?;
            let (fields, end_span) = if self.eat(&TokenKind::LParen) {
                let mut types = Vec::new();
                while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                    types.push(self.parse_type()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                (EnumVariantFields::Tuple(types), end)
            } else if self.eat(&TokenKind::LBrace) {
                let mut sfields = Vec::new();
                while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                    let fvis = if self.eat(&TokenKind::Pub) {
                        Visibility::Public
                    } else {
                        Visibility::Private
                    };
                    let (fname, fspan) = self.expect_ident()?;
                    self.expect(&TokenKind::Colon, "`:`")?;
                    let ty = self.parse_type()?;
                    let span = fspan.merge(ty.span);
                    sfields.push(FieldDef {
                        visibility: fvis,
                        name: fname,
                        ty,
                        span,
                    });
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
                (EnumVariantFields::Struct(sfields), end)
            } else {
                (EnumVariantFields::Unit, vspan)
            };
            variants.push(EnumVariantDef {
                name: vname,
                fields,
                span: vspan.merge(end_span),
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        Ok(EnumDef {
            visibility,
            name,
            type_params,
            variants,
            span: start.merge(end),
        })
    }

    fn parse_trait(&mut self, visibility: Visibility) -> Result<TraitDef, ()> {
        let start = self.expect(&TokenKind::Trait, "`trait`")?.span;
        let (name, _) = self.expect_ident()?;
        let type_params = self.parse_simple_type_params()?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut methods = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let m_start = self.expect(&TokenKind::Fn, "`fn`")?.span;
            let (mname, _) = self.expect_ident()?;
            let params = self.parse_fn_params(true)?;
            let return_type = if self.eat(&TokenKind::Arrow) {
                Some(self.parse_type()?)
            } else {
                None
            };
            let (default_body, end_span) = if self.check(&TokenKind::LBrace) {
                let blk = self.parse_block()?;
                let end = blk.span;
                (Some(blk), end)
            } else {
                let end = self.expect(&TokenKind::Semi, "`;` or `{`")?.span;
                (None, end)
            };
            methods.push(TraitMethodDef {
                name: mname,
                params,
                return_type,
                default_body,
                span: m_start.merge(end_span),
            });
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        Ok(TraitDef {
            visibility,
            name,
            type_params,
            methods,
            span: start.merge(end),
        })
    }

    fn parse_impl_def(&mut self) -> Result<ImplDef, ()> {
        let start = self.expect(&TokenKind::Impl, "`impl`")?.span;
        let type_params = self.parse_simple_type_params()?;
        let first_ty = self.parse_type()?;
        let (trait_name, target_type) = if self.eat(&TokenKind::For) {
            let tname = match first_ty.kind {
                TypeExprKind::Named(n) => n,
                TypeExprKind::Generic { name, .. } => name,
                _ => {
                    self.errors.push(Diagnostic::error(
                        "E0112",
                        "expected trait name before `for` in `impl`",
                        first_ty.span,
                    ));
                    return Err(());
                }
            };
            let target = self.parse_type()?;
            (Some(tname), target)
        } else {
            (None, first_ty)
        };
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut methods = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let mut m_attrs = Vec::new();
            while self.check(&TokenKind::Hash) {
                let mut more = self.parse_attributes()?;
                m_attrs.append(&mut more);
            }
            let mvis = if self.eat(&TokenKind::Pub) {
                Visibility::Public
            } else {
                Visibility::Private
            };
            let mut m = self.parse_fn_inner(mvis, true)?;
            m.attrs = m_attrs;
            methods.push(m);
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        Ok(ImplDef {
            type_params,
            trait_name,
            target_type,
            methods,
            span: start.merge(end),
        })
    }

    fn parse_trait_impl(&mut self) -> Result<TraitImplDef, ()> {
        let start_span = self.peek().span;
        let is_unsafe = self.eat(&TokenKind::Unsafe);
        self.expect(&TokenKind::Impl, "`impl`")?;
        let is_negative = self.eat(&TokenKind::Bang);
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
        Ok(TraitImplDef {
            is_unsafe,
            is_negative,
            trait_kind,
            target_type,
            span: start_span.merge(end),
        })
    }

    fn parse_attributes(&mut self) -> Result<Vec<Attribute>, ()> {
        let mut attrs = Vec::new();
        while self.check(&TokenKind::Hash) {
            let start = self.bump().span;
            self.expect(&TokenKind::LBracket, "`[`")?;
            let (name, _) = self.expect_ident()?;
            let mut args = Vec::new();
            if self.eat(&TokenKind::LParen) {
                while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                    let tok = self.peek().clone();
                    match tok.kind {
                        TokenKind::Ident(arg) => {
                            self.bump();
                            if self.eat(&TokenKind::Eq) {
                                let val_tok = self.peek().clone();
                                match val_tok.kind {
                                    TokenKind::StringLit(s) => {
                                        self.bump();
                                        args.push(format!("{}={}", arg, s));
                                    }
                                    TokenKind::Ident(v) => {
                                        self.bump();
                                        args.push(format!("{}={}", arg, v));
                                    }
                                    _ => {
                                        self.errors.push(Diagnostic::error(
                                            "E0110",
                                            format!("expected attribute value after `=`, found `{:?}`", val_tok.kind),
                                            val_tok.span,
                                        ));
                                        return Err(());
                                    }
                                }
                            } else {
                                args.push(arg);
                            }
                        }
                        TokenKind::StringLit(s) => {
                            self.bump();
                            args.push(s);
                        }
                        _ => {
                            self.errors.push(Diagnostic::error(
                                "E0111",
                                format!("expected identifier or string in attribute argument, found `{:?}`", tok.kind),
                                tok.span,
                            ));
                            return Err(());
                        }
                    }
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen, "`)`")?;
            } else if self.eat(&TokenKind::Eq) {
                let val_tok = self.peek().clone();
                match val_tok.kind {
                    TokenKind::StringLit(s) => {
                        self.bump();
                        args.push(s);
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0110",
                            format!("expected string literal after `=`, found `{:?}`", val_tok.kind),
                            val_tok.span,
                        ));
                        return Err(());
                    }
                }
            }
            let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
            attrs.push(Attribute {
                name,
                args,
                span: start.merge(end),
            });
        }
        Ok(attrs)
    }

    fn parse_import(&mut self) -> Result<ImportDecl, ()> {
        let start = if self.check(&TokenKind::Use) {
            self.bump().span
        } else {
            self.expect(&TokenKind::Import, "`import` or `use`")?.span
        };
        let mut path = Vec::new();
        let mut symbols = Vec::new();
        let (first, _) = self.expect_ident()?;
        path.push(first);
        while self.eat(&TokenKind::ColonColon) {
            if self.eat(&TokenKind::LBrace) {
                while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                    let (sym, _) = self.expect_ident()?;
                    symbols.push(sym);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RBrace, "`}`")?;
                break;
            } else if self.eat(&TokenKind::Star) {
                symbols.push("*".to_string());
                break;
            } else {
                let (seg, _) = self.expect_ident()?;
                path.push(seg);
            }
        }
        let end = self.expect(&TokenKind::Semi, "`;`")?.span;
        Ok(ImportDecl {
            attrs: Vec::new(),
            path,
            symbols,
            span: start.merge(end),
        })
    }

    fn parse_struct_attrs(&mut self) -> Result<(StructAttrs, Option<Span>), ()> {
        let mut attrs = StructAttrs::default();
        let mut first_span: Option<Span> = None;
        let mut explicit_repr = false;

        while self.check(&TokenKind::At) {
            let at_span = self.bump().span;
            if first_span.is_none() {
                first_span = Some(at_span);
            }
            let (attr_name, name_span) = self.expect_ident()?;
            self.expect(&TokenKind::LParen, "`(`")?;
            match attr_name.as_str() {
                "repr" => {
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
                    if explicit_repr && attrs.repr != kind {
                        self.errors.push(Diagnostic::error(
                            "E0116",
                            "conflicting `@repr(...)` attributes on struct",
                            at_span.merge(arg_span),
                        ));
                        return Err(());
                    }
                    attrs.repr = kind;
                    explicit_repr = true;
                }
                "align" => {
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
                            attrs.align = Some(attrs.align.map_or(align_val, |prev| prev.max(align_val)));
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
                }
                "layout" => {
                    let (arg, arg_span) = self.expect_ident()?;
                    match arg.as_str() {
                        "SoA" => {
                            attrs.layout_soa = true;
                        }
                        "AoS" => {
                            attrs.layout_soa = false;
                        }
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
                }
                _ => {
                    self.errors.push(Diagnostic::error(
                        "E0115",
                        format!(
                            "unknown struct attribute `@{}` (expected `@repr`, `@align`, or `@layout`)",
                            attr_name
                        ),
                        at_span.merge(name_span),
                    ));
                    return Err(());
                }
            }
            self.expect(&TokenKind::RParen, "`)`")?;
        }

        Ok((attrs, first_span))
    }

    fn parse_struct(
        &mut self,
        visibility: Visibility,
        attrs: StructAttrs,
        attr_start: Option<Span>,
    ) -> Result<StructDef, ()> {
        let kw_start = self.expect(&TokenKind::Struct, "`struct`")?.span;
        let start = attr_start.unwrap_or(kw_start);
        let (name, _) = self.expect_ident()?;
        let type_params = self.parse_simple_type_params()?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut fields = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let fvis = if self.eat(&TokenKind::Pub) {
                Visibility::Public
            } else {
                Visibility::Private
            };
            let (fname, fspan) = self.expect_ident()?;
            self.expect(&TokenKind::Colon, "`:`")?;
            let ty = self.parse_type()?;
            let span = fspan.merge(ty.span);
            fields.push(FieldDef {
                visibility: fvis,
                name: fname,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        Ok(StructDef {
            visibility,
            name,
            type_params,
            attrs,
            fields,
            span: start.merge(end),
        })
    }

    fn parse_fn_params(&mut self, allow_self: bool) -> Result<Vec<Param>, ()> {
        self.expect(&TokenKind::LParen, "`(`")?;
        let mut params = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
            let p_start = self.peek().span;
            // Support `&self`, `&mut self`, `self`, `mut self` in method signatures
            if allow_self && params.is_empty() {
                if self.check(&TokenKind::Amp) {
                    let is_ref_self = match (&self.peek_at(1).kind, &self.peek_at(2).kind) {
                        (TokenKind::Ident(s), _) if s == "self" => Some(false),
                        (TokenKind::Mut, TokenKind::Ident(s)) if s == "self" => Some(true),
                        _ => None,
                    };
                    if let Some(is_mut_ref) = is_ref_self {
                        let amp_sp = self.bump().span;
                        if is_mut_ref {
                            self.bump();
                        }
                        let self_sp = self.bump().span;
                        let span = amp_sp.merge(self_sp);
                        params.push(Param {
                            name: "self".to_string(),
                            mutable: false,
                            ty: TypeExpr {
                                kind: TypeExprKind::Ref {
                                    mutable: is_mut_ref,
                                    inner: Box::new(TypeExpr {
                                        kind: TypeExprKind::Named("Self".to_string()),
                                        span: self_sp,
                                    }),
                                },
                                span,
                            },
                            span,
                        });
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                        continue;
                    }
                } else if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "self")
                    && !matches!(self.peek_at(1).kind, TokenKind::Colon)
                {
                    let self_sp = self.bump().span;
                    params.push(Param {
                        name: "self".to_string(),
                        mutable: false,
                        ty: TypeExpr {
                            kind: TypeExprKind::Named("Self".to_string()),
                            span: self_sp,
                        },
                        span: self_sp,
                    });
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                    continue;
                } else if self.check(&TokenKind::Mut)
                    && matches!(&self.peek_at(1).kind, TokenKind::Ident(s) if s == "self")
                    && !matches!(self.peek_at(2).kind, TokenKind::Colon)
                {
                    let m_sp = self.bump().span;
                    let self_sp = self.bump().span;
                    let span = m_sp.merge(self_sp);
                    params.push(Param {
                        name: "self".to_string(),
                        mutable: true,
                        ty: TypeExpr {
                            kind: TypeExprKind::Named("Self".to_string()),
                            span: self_sp,
                        },
                        span,
                    });
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                    continue;
                }
            }

            let mutable = self.eat(&TokenKind::Mut);
            let (pname, _) = self.expect_ident()?;
            self.expect(&TokenKind::Colon, "`:`")?;
            let ty = self.parse_type()?;
            let span = p_start.merge(ty.span);
            params.push(Param {
                name: pname,
                mutable,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "`)`")?;
        Ok(params)
    }

    fn parse_fn(&mut self, visibility: Visibility) -> Result<FnDef, ()> {
        self.parse_fn_inner(visibility, false)
    }

    fn parse_fn_inner(&mut self, visibility: Visibility, allow_self: bool) -> Result<FnDef, ()> {
        let mut first_span: Option<Span> = None;
        let mut is_unsafe = false;
        let mut is_async = false;
        loop {
            if !is_unsafe && self.check(&TokenKind::Unsafe) {
                let sp = self.bump().span;
                first_span.get_or_insert(sp);
                is_unsafe = true;
            } else if !is_async && self.check(&TokenKind::Async) {
                let sp = self.bump().span;
                first_span.get_or_insert(sp);
                is_async = true;
            } else {
                break;
            }
        }
        let fn_span = self.expect(&TokenKind::Fn, "`fn`")?.span;
        let start = first_span.unwrap_or(fn_span);
        let (name, _) = self.expect_ident()?;
        let type_params = self.parse_generic_params()?;
        let params = self.parse_fn_params(allow_self)?;
        let return_type = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        let span = start.merge(body.span);
        Ok(FnDef {
            visibility,
            attrs: Vec::new(),
            is_unsafe,
            is_async,
            name,
            type_params,
            params,
            return_type,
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
        let mut params = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
            let p_start = self.peek().span;
            let mutable = self.eat(&TokenKind::Mut);
            let (pname, _) = self.expect_ident()?;
            self.expect(&TokenKind::Colon, "`:`")?;
            let ty = self.parse_type()?;
            let span = p_start.merge(ty.span);
            params.push(Param {
                name: pname,
                mutable,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "`)`")?;
        let return_type = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let end = self.expect(&TokenKind::Semi, "`;`")?.span;
        Ok(ExternFnDecl {
            abi: abi.to_string(),
            name,
            params,
            return_type,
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
        let end = self.expect(&TokenKind::Semi, "`;`")?.span;
        Ok(StaticDef {
            visibility,
            name,
            mutable,
            ty,
            init,
            span: start.merge(end),
        })
    }

    fn parse_type(&mut self) -> Result<TypeExpr, ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::LParen => {
                self.bump();
                let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                Ok(TypeExpr {
                    kind: TypeExprKind::Unit,
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Amp => {
                self.bump();
                let mutable = self.eat(&TokenKind::Mut);
                let inner = self.parse_type()?;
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
                let inner = self.parse_type()?;
                let span = tok.span.merge(inner.span);
                Ok(TypeExpr {
                    kind: TypeExprKind::RawPtr {
                        mutable,
                        inner: Box::new(inner),
                    },
                    span,
                })
            }
            TokenKind::Mut => {
                self.bump();
                let next = self.peek().clone();
                match next.kind {
                    TokenKind::Ident(ref kw) if kw == "view" => {
                        self.bump();
                        let inner = self.parse_type()?;
                        let span = tok.span.merge(inner.span);
                        Ok(TypeExpr {
                            kind: TypeExprKind::Ref {
                                mutable: true,
                                inner: Box::new(inner),
                            },
                            span,
                        })
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0114",
                            format!(
                                "expected `view` after `mut` in type position (use `mut view T` or `&mut T`), found `{:?}`",
                                next.kind
                            ),
                            next.span,
                        ));
                        Err(())
                    }
                }
            }
            TokenKind::Ident(ref name) if name == "view" => {
                self.bump();
                let inner = self.parse_type()?;
                let span = tok.span.merge(inner.span);
                Ok(TypeExpr {
                    kind: TypeExprKind::Ref {
                        mutable: false,
                        inner: Box::new(inner),
                    },
                    span,
                })
            }
            TokenKind::LBracket => {
                self.bump();
                let elem = self.parse_type()?;
                self.expect(&TokenKind::Semi, "`;`")?;
                let len_tok = self.bump();
                let len = match len_tok.kind {
                    TokenKind::IntLit(n) if n >= 0 => n as usize,
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0113",
                            "array length must be a non-negative integer literal",
                            len_tok.span,
                        ));
                        return Err(());
                    }
                };
                let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                Ok(TypeExpr {
                    kind: TypeExprKind::Array {
                        elem: Box::new(elem),
                        len,
                    },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Ident(ref name) if name == "Box" => {
                self.bump();
                self.expect(&TokenKind::Lt, "`<`")?;
                let inner = self.parse_type()?;
                let end = self.expect(&TokenKind::Gt, "`>`")?.span;
                Ok(TypeExpr {
                    kind: TypeExprKind::Box(Box::new(inner)),
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Ident(ref name) if name == "Simd" => {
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
                let end = self.expect(&TokenKind::Gt, "`>`")?.span;
                Ok(TypeExpr {
                    kind: TypeExprKind::Simd {
                        elem: Box::new(elem),
                        lanes,
                    },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Fn => {
                self.bump();
                self.expect(&TokenKind::LParen, "`(`")?;
                let mut params = Vec::new();
                while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                    params.push(self.parse_type()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let rp = self.expect(&TokenKind::RParen, "`)`")?.span;
                let (ret, end) = if self.eat(&TokenKind::Arrow) {
                    let r = self.parse_type()?;
                    let end = r.span;
                    (r, end)
                } else {
                    (
                        TypeExpr {
                            kind: TypeExprKind::Unit,
                            span: rp,
                        },
                        rp,
                    )
                };
                Ok(TypeExpr {
                    kind: TypeExprKind::FnPtr {
                        params,
                        ret: Box::new(ret),
                    },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Ident(name) => {
                self.bump();
                if self.eat(&TokenKind::Lt) {
                    let mut args = Vec::new();
                    while !self.check(&TokenKind::Gt) && !self.check(&TokenKind::Eof) {
                        args.push(self.parse_type()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::Gt, "`>`")?.span;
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
                | TokenKind::Return
                | TokenKind::Break
                | TokenKind::Continue
                | TokenKind::Fn
                | TokenKind::Struct
                | TokenKind::Import => break,
                _ => {
                    self.bump();
                }
            }
        }
    }

    fn parse_block(&mut self) -> Result<Block, ()> {
        let start = self.expect(&TokenKind::LBrace, "`{`")?.span;
        let mut stmts = Vec::new();
        let mut tail_expr = None;

        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let prev_pos = self.pos;
            let stmt_res: Result<Option<Stmt>, ()> = match self.peek().kind {
                TokenKind::Let => self.parse_let_stmt().map(Some),
                TokenKind::If => (|| -> Result<Option<Stmt>, ()> {
                    let expr = self.parse_if_expr()?;
                    if self.check(&TokenKind::RBrace) {
                        if let ExprKind::IfExpr {
                            ref then_block,
                            ref else_block,
                            ..
                        } = expr.kind
                        {
                            if else_block.is_some()
                                && (then_block.tail_expr.is_some()
                                    || else_block
                                        .as_ref()
                                        .and_then(|b| b.tail_expr.as_ref())
                                        .is_some())
                            {
                                tail_expr = Some(Box::new(expr));
                                return Ok(None);
                            }
                        }
                    }
                    let span = expr.span;
                    if let ExprKind::IfExpr {
                        cond,
                        then_block,
                        else_block,
                    } = expr.kind
                    {
                        Ok(Some(Stmt {
                            kind: StmtKind::If {
                                cond: *cond,
                                then_block,
                                else_block,
                            },
                            span,
                        }))
                    } else {
                        unreachable!()
                    }
                })(),
                TokenKind::While => self.parse_while_stmt().map(Some),
                TokenKind::Ident(ref s)
                    if s == "scope" && matches!(self.peek_at(1).kind, TokenKind::LBrace) =>
                {
                    self.parse_scope_stmt().map(Some)
                }
                TokenKind::Return => self.parse_return_stmt().map(Some),
                TokenKind::Break => {
                    let s = self.bump().span;
                    self.expect(&TokenKind::Semi, "`;`").map(|e| {
                        Some(Stmt {
                            kind: StmtKind::Break,
                            span: s.merge(e.span),
                        })
                    })
                }
                TokenKind::Continue => {
                    let s = self.bump().span;
                    self.expect(&TokenKind::Semi, "`;`").map(|e| {
                        Some(Stmt {
                            kind: StmtKind::Continue,
                            span: s.merge(e.span),
                        })
                    })
                }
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
                    let assign_op = match self.peek().kind {
                        TokenKind::Eq => Some(None),
                        TokenKind::PlusEq => Some(Some(BinaryOp::Add)),
                        TokenKind::MinusEq => Some(Some(BinaryOp::Sub)),
                        TokenKind::StarEq => Some(Some(BinaryOp::Mul)),
                        TokenKind::SlashEq => Some(Some(BinaryOp::Div)),
                        _ => None,
                    };
                    if let Some(compound) = assign_op {
                        self.bump();
                        let rhs = self.parse_expr(0)?;
                        let semi = self.expect(&TokenKind::Semi, "`;`")?.span;
                        let span = expr.span.merge(semi);
                        let value = if let Some(op) = compound {
                            let val_span = expr.span.merge(rhs.span);
                            let id = self.alloc_id();
                            Expr {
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
                        // If the next token starts a new statement, recover immediately without
                        // discarding the expression or the next statement.
                        if matches!(
                            tok.kind,
                            TokenKind::Let
                                | TokenKind::If
                                | TokenKind::While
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
                        let err_end = self.tokens[(self.pos.saturating_sub(1)).min(self.tokens.len() - 1)].span;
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
            ExprKind::StringLit(s) => ExprKind::StringLit(s.clone()),
            ExprKind::UnitLit => ExprKind::UnitLit,
            ExprKind::Ident(s) => ExprKind::Ident(s.clone()),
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
            ExprKind::PathCall { path, args } => ExprKind::PathCall {
                path: path.clone(),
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
            ExprKind::Match { scrutinee, arms } => ExprKind::Match {
                scrutinee: Box::new(self.clone_expr_fresh_ids(scrutinee)),
                arms: arms
                    .iter()
                    .map(|a| MatchArm {
                        pattern: a.pattern.clone(),
                        guard: a.guard.as_ref().map(|g| self.clone_expr_fresh_ids(g)),
                        body: self.clone_expr_fresh_ids(&a.body),
                        span: a.span,
                    })
                    .collect(),
            },
            ExprKind::Try(inner) => ExprKind::Try(Box::new(self.clone_expr_fresh_ids(inner))),
            ExprKind::Closure {
                params,
                return_type,
                body,
            } => ExprKind::Closure {
                params: params.clone(),
                return_type: return_type.clone(),
                body: Box::new(self.clone_expr_fresh_ids(body)),
            },
            ExprKind::BlockExpr(b) => ExprKind::BlockExpr(self.clone_block_fresh_ids(b)),
            ExprKind::IfExpr {
                cond,
                then_block,
                else_block,
            } => ExprKind::IfExpr {
                cond: Box::new(self.clone_expr_fresh_ids(cond)),
                then_block: self.clone_block_fresh_ids(then_block),
                else_block: else_block.as_ref().map(|b| self.clone_block_fresh_ids(b)),
            },
            ExprKind::FieldAccess { base, field } => ExprKind::FieldAccess {
                base: Box::new(self.clone_expr_fresh_ids(base)),
                field: field.clone(),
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
            ExprKind::Cast { expr, ty } => ExprKind::Cast {
                expr: Box::new(self.clone_expr_fresh_ids(expr)),
                ty: ty.clone(),
            },
            ExprKind::UnsafeBlock(block) => ExprKind::UnsafeBlock(self.clone_block_fresh_ids(block)),
            ExprKind::Await(inner) => ExprKind::Await(Box::new(self.clone_expr_fresh_ids(inner))),
            ExprKind::Error => ExprKind::Error,
        };
        Expr {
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
                    StmtKind::Scope { body } => StmtKind::Scope {
                        body: self.clone_block_fresh_ids(body),
                    },
                    StmtKind::Return(opt) => {
                        StmtKind::Return(opt.as_ref().map(|e| self.clone_expr_fresh_ids(e)))
                    }
                    StmtKind::Break => StmtKind::Break,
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
            id,
            kind: ExprKind::UnsafeBlock(block),
            span,
        })
    }

    fn parse_let_stmt(&mut self) -> Result<Stmt, ()> {
        let start = self.expect(&TokenKind::Let, "`let`")?.span;
        let mutable = self.eat(&TokenKind::Mut);
        let (name, name_span) = self.expect_ident()?;
        let ty = if self.eat(&TokenKind::Colon) {
            match self.parse_type() {
                Ok(t) => Some(t),
                Err(()) if self.recover_stmts => {
                    let err_span = self.peek().span;
                    // Skip until `=`, `;`, or statement boundary
                    while !matches!(
                        self.peek().kind,
                        TokenKind::Eq
                            | TokenKind::Semi
                            | TokenKind::RBrace
                            | TokenKind::Let
                            | TokenKind::If
                            | TokenKind::While
                            | TokenKind::Return
                            | TokenKind::Eof
                    ) {
                        self.bump();
                    }
                    Some(TypeExpr {
                        kind: TypeExprKind::Error,
                        span: err_span,
                    })
                }
                Err(()) => return Err(()),
            }
        } else {
            None
        };
        if self.expect(&TokenKind::Eq, "`=`").is_err() {
            if self.recover_stmts {
                let err_span = self.peek().span;
                self.sync_stmt();
                let id = self.alloc_id();
                return Ok(Stmt {
                    kind: StmtKind::Let {
                        name,
                        mutable,
                        ty,
                        init: Expr {
                            id,
                            kind: ExprKind::Error,
                            span: err_span,
                        },
                    },
                    span: start.merge(name_span),
                });
            }
            return Err(());
        }
        let init = match self.parse_expr(0) {
            Ok(e) => e,
            Err(()) if self.recover_stmts => {
                let err_span = self.peek().span;
                // Advance to `;` or next statement boundary without consuming next statement
                while !matches!(
                    self.peek().kind,
                    TokenKind::Semi
                        | TokenKind::RBrace
                        | TokenKind::Let
                        | TokenKind::If
                        | TokenKind::While
                        | TokenKind::Return
                        | TokenKind::Break
                        | TokenKind::Continue
                        | TokenKind::Fn
                        | TokenKind::Struct
                        | TokenKind::Eof
                ) {
                    self.bump();
                }
                let id = self.alloc_id();
                Expr {
                    id,
                    kind: ExprKind::Error,
                    span: err_span,
                }
            }
            Err(()) => return Err(()),
        };
        let end = match self.expect(&TokenKind::Semi, "`;`") {
            Ok(tok) => tok.span,
            Err(()) if self.recover_stmts => init.span,
            Err(()) => return Err(()),
        };
        Ok(Stmt {
            kind: StmtKind::Let {
                name,
                mutable,
                ty,
                init,
            },
            span: start.merge(end),
        })
    }

    fn parse_while_stmt(&mut self) -> Result<Stmt, ()> {
        let start = self.expect(&TokenKind::While, "`while`")?.span;
        let cond = self.parse_expr_no_struct_lit()?;
        let body = self.parse_block()?;
        let span = start.merge(body.span);
        Ok(Stmt {
            kind: StmtKind::While { cond, body },
            span,
        })
    }

    fn parse_scope_stmt(&mut self) -> Result<Stmt, ()> {
        let start = self.bump().span; // contextual `scope`
        let body = self.parse_block()?;
        let span = start.merge(body.span);
        Ok(Stmt {
            kind: StmtKind::Scope { body },
            span,
        })
    }

    fn parse_return_stmt(&mut self) -> Result<Stmt, ()> {
        let start = self.expect(&TokenKind::Return, "`return`")?.span;
        let value = if self.check(&TokenKind::Semi) {
            None
        } else {
            Some(self.parse_expr(0)?)
        };
        let end = self.expect(&TokenKind::Semi, "`;`")?.span;
        Ok(Stmt {
            kind: StmtKind::Return(value),
            span: start.merge(end),
        })
    }

    fn parse_expr_no_struct_lit(&mut self) -> Result<Expr, ()> {
        self.parse_expr_inner(0, false)
    }

    fn parse_expr(&mut self, min_prec: u8) -> Result<Expr, ()> {
        self.parse_expr_inner(min_prec, true)
    }

    fn parse_expr_inner(&mut self, min_prec: u8, allow_struct_lit: bool) -> Result<Expr, ()> {
        let mut lhs = self.parse_prefix(allow_struct_lit)?;

        loop {
            // Postfix cast `expr as Type`
            if self.check(&TokenKind::As) && 11 >= min_prec {
                self.bump();
                let ty = self.parse_type()?;
                let span = lhs.span.merge(ty.span);
                let id = self.alloc_id();
                lhs = Expr {
                    id,
                    kind: ExprKind::Cast {
                        expr: Box::new(lhs),
                        ty,
                    },
                    span,
                };
                continue;
            }

            let Some((op, prec)) = binary_op_prec(&self.peek().kind) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            self.bump();
            let rhs = self.parse_expr_inner(prec + 1, allow_struct_lit)?;
            let span = lhs.span.merge(rhs.span);
            let id = self.alloc_id();
            lhs = Expr {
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

    fn parse_prefix(&mut self, allow_struct_lit: bool) -> Result<Expr, ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Minus => {
                self.bump();
                let inner = self.parse_prefix(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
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
                let inner = self.parse_prefix(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    id,
                    kind: ExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(inner),
                    },
                    span,
                })
            }
            TokenKind::Amp => {
                self.bump();
                let mutable = self.eat(&TokenKind::Mut);
                let inner = self.parse_prefix(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    id,
                    kind: ExprKind::Borrow {
                        mutable,
                        expr: Box::new(inner),
                    },
                    span,
                })
            }
            TokenKind::Star => {
                self.bump();
                let inner = self.parse_prefix(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
                    id,
                    kind: ExprKind::Deref(Box::new(inner)),
                    span,
                })
            }
            TokenKind::Await => {
                self.bump();
                let inner = self.parse_prefix(allow_struct_lit)?;
                let span = tok.span.merge(inner.span);
                let id = self.alloc_id();
                Ok(Expr {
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
            match self.peek().kind {
                TokenKind::Dot => {
                    self.bump();
                    if self.check(&TokenKind::Await) {
                        let aspan = self.bump().span;
                        let span = expr.span.merge(aspan);
                        let id = self.alloc_id();
                        expr = Expr {
                            id,
                            kind: ExprKind::Await(Box::new(expr)),
                            span,
                        };
                    } else {
                        let (field, fspan) = self.expect_ident()?;
                        if self.eat(&TokenKind::LParen) {
                            let mut args = Vec::new();
                            while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                                args.push(self.parse_expr(0)?);
                                if !self.eat(&TokenKind::Comma) {
                                    break;
                                }
                            }
                            let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                            let span = expr.span.merge(end);
                            let id = self.alloc_id();
                            expr = Expr {
                                id,
                                kind: ExprKind::MethodCall {
                                    receiver: Box::new(expr),
                                    method: field,
                                    args,
                                },
                                span,
                            };
                        } else {
                            let span = expr.span.merge(fspan);
                            let id = self.alloc_id();
                            expr = Expr {
                                id,
                                kind: ExprKind::FieldAccess {
                                    base: Box::new(expr),
                                    field,
                                },
                                span,
                            };
                        }
                    }
                }
                TokenKind::Question => {
                    let qspan = self.bump().span;
                    let span = expr.span.merge(qspan);
                    let id = self.alloc_id();
                    expr = Expr {
                        id,
                        kind: ExprKind::Try(Box::new(expr)),
                        span,
                    };
                }
                TokenKind::LParen => {
                    self.bump();
                    let mut args = Vec::new();
                    while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                        args.push(self.parse_expr(0)?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                    let span = expr.span.merge(end);
                    let id = self.alloc_id();
                    expr = Expr {
                        id,
                        kind: ExprKind::CallExpr {
                            callee: Box::new(expr),
                            args,
                        },
                        span,
                    };
                }
                TokenKind::LBracket => {
                    self.bump();
                    let index = self.parse_expr(0)?;
                    let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                    let span = expr.span.merge(end);
                    let id = self.alloc_id();
                    expr = Expr {
                        id,
                        kind: ExprKind::Index {
                            base: Box::new(expr),
                            index: Box::new(index),
                        },
                        span,
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self, allow_struct_lit: bool) -> Result<Expr, ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::IntLit(v) => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr { id, kind: ExprKind::IntLit(v), span: tok.span })
            }
            TokenKind::FloatLit(v) => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr { id, kind: ExprKind::FloatLit(v), span: tok.span })
            }
            TokenKind::True => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr { id, kind: ExprKind::BoolLit(true), span: tok.span })
            }
            TokenKind::False => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr { id, kind: ExprKind::BoolLit(false), span: tok.span })
            }
            TokenKind::StringLit(s) => {
                self.bump();
                let id = self.alloc_id();
                Ok(Expr { id, kind: ExprKind::StringLit(s), span: tok.span })
            }
            TokenKind::Match => self.parse_match_expr(),
            TokenKind::If => self.parse_if_expr(),
            TokenKind::LBrace => {
                let blk = self.parse_block()?;
                let span = blk.span;
                let id = self.alloc_id();
                Ok(Expr { id, kind: ExprKind::BlockExpr(blk), span })
            }
            TokenKind::Pipe | TokenKind::PipePipe => self.parse_closure_expr(),
            TokenKind::Unsafe => self.parse_unsafe_block(),
            TokenKind::LParen => {
                self.bump();
                if self.check(&TokenKind::RParen) {
                    let end = self.bump().span;
                    let id = self.alloc_id();
                    Ok(Expr {
                        id,
                        kind: ExprKind::UnitLit,
                        span: tok.span.merge(end),
                    })
                } else {
                    let inner = self.parse_expr(0)?;
                    self.expect(&TokenKind::RParen, "`)`")?;
                    Ok(inner)
                }
            }
            TokenKind::LBracket => {
                self.bump();
                if self.check(&TokenKind::RBracket) {
                    let end = self.bump().span;
                    let id = self.alloc_id();
                    return Ok(Expr {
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
                            self.errors.push(Diagnostic::error(
                                "E0116",
                                "array repeat count must be a non-negative integer literal",
                                len_tok.span,
                            ));
                            return Err(());
                        }
                    };
                    let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                    let id = self.alloc_id();
                    Ok(Expr {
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
                    let end = self.expect(&TokenKind::RBracket, "`]`")?.span;
                    let id = self.alloc_id();
                    Ok(Expr {
                        id,
                        kind: ExprKind::ArrayLit(elems),
                        span: tok.span.merge(end),
                    })
                }
            }
            TokenKind::Ident(name) => {
                if name == "Simd" && self.peek_at(1).kind == TokenKind::Lt {
                    let simd_ty = self.parse_type()?;
                    self.expect(&TokenKind::ColonColon, "`::`")?;
                    let (method, _) = self.expect_ident()?;
                    self.expect(&TokenKind::LParen, "`(`")?;
                    let mut args = Vec::new();
                    while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                        args.push(self.parse_expr(0)?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                    let id = self.alloc_id();
                    return Ok(Expr {
                        id,
                        kind: ExprKind::SimdAssociatedCall {
                            ty: simd_ty,
                            method,
                            args,
                        },
                        span: tok.span.merge(end),
                    });
                }
                self.bump();
                if self.check(&TokenKind::ColonColon) {
                    // Check for turbofish `name::<T>(args)` vs path `A::B` / `A::b(args)` / `A::B { ... }`
                    if self.peek_at(1).kind == TokenKind::Lt {
                        self.bump(); // ::
                        self.bump(); // <
                        let mut type_args = Vec::new();
                        while !self.check(&TokenKind::Gt) && !self.check(&TokenKind::Eof) {
                            type_args.push(self.parse_type()?);
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                        }
                        self.expect(&TokenKind::Gt, "`>`")?;
                        if self.eat(&TokenKind::LBrace) {
                            let mut fields = Vec::new();
                            while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                                let (fname, _) = self.expect_ident()?;
                                self.expect(&TokenKind::Colon, "`:`")?;
                                let fval = self.parse_expr(0)?;
                                fields.push((fname, fval));
                                if !self.eat(&TokenKind::Comma) {
                                    break;
                                }
                            }
                            let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
                            let id = self.alloc_id();
                            return Ok(Expr {
                                id,
                                kind: ExprKind::StructLit {
                                    name,
                                    type_args,
                                    fields,
                                },
                                span: tok.span.merge(end),
                            });
                        }
                        self.expect(&TokenKind::LParen, "`(`")?;
                        let mut args = Vec::new();
                        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                            args.push(self.parse_expr(0)?);
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                        }
                        let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                        let id = self.alloc_id();
                        return Ok(Expr {
                            id,
                            kind: ExprKind::Call {
                                callee: name,
                                type_args,
                                args,
                            },
                            span: tok.span.merge(end),
                        });
                    }
                    let mut path = vec![name];
                    let mut last_span = tok.span;
                    while self.eat(&TokenKind::ColonColon) {
                        let (seg, seg_span) = self.expect_ident()?;
                        last_span = seg_span;
                        path.push(seg);
                    }
                    if self.eat(&TokenKind::LParen) {
                        let mut args = Vec::new();
                        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                            args.push(self.parse_expr(0)?);
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                        }
                        let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                        let id = self.alloc_id();
                        Ok(Expr {
                            id,
                            kind: ExprKind::PathCall { path, args },
                            span: tok.span.merge(end),
                        })
                    } else if allow_struct_lit
                        && self.check(&TokenKind::LBrace)
                        && self.looks_like_struct_lit()
                    {
                        self.bump();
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
                        let variant = path.pop().unwrap();
                        let enum_name = Some(path.join("::"));
                        let id = self.alloc_id();
                        Ok(Expr {
                            id,
                            kind: ExprKind::EnumVariant {
                                enum_name,
                                variant,
                                fields: EnumVariantInit::Struct(fields),
                            },
                            span: tok.span.merge(end),
                        })
                    } else {
                        let variant = path.pop().unwrap();
                        let enum_name = Some(path.join("::"));
                        let id = self.alloc_id();
                        Ok(Expr {
                            id,
                            kind: ExprKind::EnumVariant {
                                enum_name,
                                variant,
                                fields: EnumVariantInit::Unit,
                            },
                            span: tok.span.merge(last_span),
                        })
                    }
                } else if self.check(&TokenKind::LParen) {
                    self.bump();
                    let mut args = Vec::new();
                    while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                        args.push(self.parse_expr(0)?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                    let id = self.alloc_id();
                    Ok(Expr {
                        id,
                        kind: ExprKind::Call {
                            callee: name,
                            type_args: Vec::new(),
                            args,
                        },
                        span: tok.span.merge(end),
                    })
                } else if allow_struct_lit
                    && self.check(&TokenKind::LBrace)
                    && self.looks_like_struct_lit()
                {
                    self.bump();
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
                    let id = self.alloc_id();
                    Ok(Expr {
                        id,
                        kind: ExprKind::StructLit {
                            name,
                            type_args: Vec::new(),
                            fields,
                        },
                        span: tok.span.merge(end),
                    })
                } else {
                    let id = self.alloc_id();
                    Ok(Expr {
                        id,
                        kind: ExprKind::Ident(name),
                        span: tok.span,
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

    fn looks_like_struct_lit(&self) -> bool {
        // After `{`, either `}` (empty struct) or `ident :`
        matches!(self.peek_at(1).kind, TokenKind::RBrace)
            || (matches!(self.peek_at(1).kind, TokenKind::Ident(_))
                && matches!(self.peek_at(2).kind, TokenKind::Colon))
    }

    fn parse_match_expr(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::Match, "`match`")?.span;
        let scrutinee = self.parse_expr_no_struct_lit()?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut arms = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let pat_start = self.peek().span;
            let pattern = self.parse_pattern()?;
            let guard = if self.eat(&TokenKind::If) {
                Some(self.parse_expr(0)?)
            } else {
                None
            };
            self.expect(&TokenKind::FatArrow, "`=>`")?;
            let body = self.parse_expr(0)?;
            let arm_span = pat_start.merge(body.span);
            arms.push(MatchArm {
                pattern,
                guard,
                body,
                span: arm_span,
            });
            let _ = self.eat(&TokenKind::Comma);
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
        let id = self.alloc_id();
        Ok(Expr {
            id,
            kind: ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            span: start.merge(end),
        })
    }

    fn parse_pattern(&mut self) -> Result<Pattern, ()> {
        let first = self.parse_single_pattern()?;
        if self.check(&TokenKind::Pipe) {
            let start = pattern_span(&first);
            let mut pats = vec![first];
            while self.eat(&TokenKind::Pipe) {
                pats.push(self.parse_single_pattern()?);
            }
            let end = pattern_span(pats.last().unwrap());
            Ok(Pattern::Or(pats, start.merge(end)))
        } else {
            Ok(first)
        }
    }

    fn parse_single_pattern(&mut self) -> Result<Pattern, ()> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Minus => {
                self.bump();
                let next = self.bump();
                match next.kind {
                    TokenKind::IntLit(v) => Ok(Pattern::IntLit(-v, tok.span.merge(next.span))),
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0118",
                            format!("expected integer literal after `-` in pattern, found `{:?}`", next.kind),
                            next.span,
                        ));
                        Err(())
                    }
                }
            }
            TokenKind::IntLit(v) => {
                self.bump();
                Ok(Pattern::IntLit(v, tok.span))
            }
            TokenKind::True => {
                self.bump();
                Ok(Pattern::BoolLit(true, tok.span))
            }
            TokenKind::False => {
                self.bump();
                Ok(Pattern::BoolLit(false, tok.span))
            }
            TokenKind::StringLit(s) => {
                self.bump();
                Ok(Pattern::StringLit(s, tok.span))
            }
            TokenKind::Mut => {
                self.bump();
                let (name, nspan) = self.expect_ident()?;
                Ok(Pattern::Ident {
                    name,
                    mutable: true,
                    span: tok.span.merge(nspan),
                })
            }
            TokenKind::Ident(ref s) if s == "_" => {
                self.bump();
                Ok(Pattern::Wildcard(tok.span))
            }
            TokenKind::Ident(name) => {
                self.bump();
                if self.eat(&TokenKind::ColonColon) {
                    let (variant, vspan) = self.expect_ident()?;
                    if self.eat(&TokenKind::LParen) {
                        let mut subpats = Vec::new();
                        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                            subpats.push(self.parse_pattern()?);
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                        }
                        let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                        Ok(Pattern::Variant {
                            enum_name: Some(name),
                            variant,
                            subpatterns: subpats,
                            span: tok.span.merge(end),
                        })
                    } else if self.eat(&TokenKind::LBrace) {
                        // Struct variant pattern: `Enum::Var { a, b: pat }`
                        let mut subpats = Vec::new();
                        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                            let (fname, fspan) = self.expect_ident()?;
                            if self.eat(&TokenKind::Colon) {
                                subpats.push(self.parse_pattern()?);
                            } else {
                                subpats.push(Pattern::Ident {
                                    name: fname,
                                    mutable: false,
                                    span: fspan,
                                });
                            }
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                        }
                        let end = self.expect(&TokenKind::RBrace, "`}`")?.span;
                        Ok(Pattern::Variant {
                            enum_name: Some(name),
                            variant,
                            subpatterns: subpats,
                            span: tok.span.merge(end),
                        })
                    } else {
                        Ok(Pattern::Variant {
                            enum_name: Some(name),
                            variant,
                            subpatterns: Vec::new(),
                            span: tok.span.merge(vspan),
                        })
                    }
                } else if self.eat(&TokenKind::LParen) {
                    // Unqualified tuple variant pattern like `Some(x)`, `Ok(v)`, `Err(e)`
                    let mut subpats = Vec::new();
                    while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                        subpats.push(self.parse_pattern()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen, "`)`")?.span;
                    Ok(Pattern::Variant {
                        enum_name: None,
                        variant: name,
                        subpatterns: subpats,
                        span: tok.span.merge(end),
                    })
                } else {
                    Ok(Pattern::Ident {
                        name,
                        mutable: false,
                        span: tok.span,
                    })
                }
            }
            _ => {
                self.errors.push(Diagnostic::error(
                    "E0118",
                    format!("expected pattern, found `{:?}`", tok.kind),
                    tok.span,
                ));
                Err(())
            }
        }
    }

    fn parse_if_expr(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::If, "`if`")?.span;
        let cond = self.parse_expr_no_struct_lit()?;
        let then_block = self.parse_block()?;
        let else_block = if self.eat(&TokenKind::Else) {
            if self.check(&TokenKind::If) {
                let nested = self.parse_if_expr()?;
                let span = nested.span;
                Some(Block {
                    stmts: Vec::new(),
                    tail_expr: Some(Box::new(nested)),
                    span,
                })
            } else {
                Some(self.parse_block()?)
            }
        } else {
            None
        };
        let end = else_block.as_ref().map(|b| b.span).unwrap_or(then_block.span);
        let id = self.alloc_id();
        Ok(Expr {
            id,
            kind: ExprKind::IfExpr {
                cond: Box::new(cond),
                then_block,
                else_block,
            },
            span: start.merge(end),
        })
    }

    fn parse_closure_expr(&mut self) -> Result<Expr, ()> {
        let start = self.peek().span;
        let mut params = Vec::new();
        if self.eat(&TokenKind::PipePipe) {
            // zero-arg closure `|| body`
        } else {
            self.expect(&TokenKind::Pipe, "`|`")?;
            while !self.check(&TokenKind::Pipe) && !self.check(&TokenKind::Eof) {
                let (pname, pspan) = self.expect_ident()?;
                let ty = if self.eat(&TokenKind::Colon) {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                let span = ty.as_ref().map(|t| pspan.merge(t.span)).unwrap_or(pspan);
                params.push(ClosureParam {
                    name: pname,
                    ty,
                    span,
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::Pipe, "`|`")?;
        }
        let return_type = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let body = self.parse_expr(0)?;
        let span = start.merge(body.span);
        let id = self.alloc_id();
        Ok(Expr {
            id,
            kind: ExprKind::Closure {
                params,
                return_type,
                body: Box::new(body),
            },
            span,
        })
    }
}

fn pattern_span(p: &Pattern) -> Span {
    match p {
        Pattern::Wildcard(s)
        | Pattern::Ident { span: s, .. }
        | Pattern::IntLit(_, s)
        | Pattern::BoolLit(_, s)
        | Pattern::StringLit(_, s)
        | Pattern::Variant { span: s, .. }
        | Pattern::Or(_, s) => *s,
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
}
