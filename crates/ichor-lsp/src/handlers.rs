use std::collections::HashMap;
use std::path::Path;

use ichor_ast::Item;
use ichor_lexer::TokenKind;
use ichor_span::{Diagnostic, Severity};

use crate::db::{AnalysisDb, CancellationToken, Cancelled, DocumentState};
use crate::index::{
    builtin_signature, format_impl_title, format_type_expr, is_valid_identifier, unwrap_struct_name,
    FileIndex, SymbolKey, SymbolKindTag, ALL_BUILTINS, ALL_KEYWORDS, ALL_PRIMITIVE_TYPES,
};
use crate::protocol::*;
use crate::text::{uri_to_path, LineIndex};

/// Converts compiler `Diagnostic`s into LSP 3.17 `LspDiagnostic`s preserving exact error codes and spans.
pub fn to_lsp_diagnostics(
    uri: &str,
    text: &str,
    line_index: &LineIndex,
    diags: &[Diagnostic],
) -> Vec<LspDiagnostic> {
    diags
        .iter()
        .map(|d| {
            let range = line_index.span_to_range(text, d.span);
            let severity = match d.severity {
                Severity::Error => Some(1),
                Severity::Warning => Some(2),
                Severity::Note => Some(3),
            };
            let mut related: Vec<DiagnosticRelatedInformation> = Vec::new();
            for sec in &d.secondary_spans {
                related.push(DiagnosticRelatedInformation {
                    location: Location {
                        uri: uri.to_string(),
                        range: line_index.span_to_range(text, sec.span),
                    },
                    message: sec.label.clone(),
                });
            }
            for note in &d.notes {
                let note_range = note
                    .span
                    .map(|s| line_index.span_to_range(text, s))
                    .unwrap_or(range);
                related.push(DiagnosticRelatedInformation {
                    location: Location {
                        uri: uri.to_string(),
                        range: note_range,
                    },
                    message: note.message.clone(),
                });
            }
            let related_information = if related.is_empty() {
                None
            } else {
                Some(related)
            };
            LspDiagnostic {
                range,
                severity,
                code: Some(d.code.to_string()),
                source: Some("ichor".to_string()),
                message: d.message.clone(),
                related_information,
                data: Some(serde_json::json!({
                    "code": d.code,
                    "spanStart": d.span.start,
                    "spanEnd": d.span.end,
                })),
            }
        })
        .collect()
}

pub fn handle_hover(
    db: &mut AnalysisDb,
    params: &TextDocumentPositionParams,
    token: &CancellationToken,
) -> Result<Option<Hover>, Cancelled> {
    let uri = &params.text_document.uri;
    let Some(analyzed) = db.analyze_file(uri, token)? else {
        return Ok(None);
    };
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(None);
    };
    let offset = doc.line_index.position_to_offset(&doc.text, params.position);

    if let Some(occ) = analyzed.index.occurrence_at(offset).cloned() {
        let range = doc.line_index.span_to_range(&doc.text, occ.span);

        // Builtin intrinsic hover
        if let SymbolKey::Function(ref fname) = occ.key {
            if let Some((sig, docs)) = builtin_signature(fname) {
                return Ok(Some(Hover {
                    contents: MarkupContent {
                        kind: "markdown".to_string(),
                        value: format!("```ichor\n{}\n```\n\n{}", sig, docs),
                    },
                    range: Some(range),
                }));
            }
        }

        // Module import hover
        if let SymbolKey::Module(ref target) = occ.key {
            return Ok(Some(Hover {
                contents: MarkupContent {
                    kind: "markdown".to_string(),
                    value: format!("```ichor\nimport {};\n```\n\nResolved module: `{}`", occ.name, target),
                },
                range: Some(range),
            }));
        }

        // Definition-backed hover
        if let Some(def) = db.find_definition(uri, &occ.key, token)? {
            let mut value = format!("```ichor\n{}\n```", def.detail);
            if let Some(ty) = &occ.inferred_type {
                if matches!(def.kind, SymbolKindTag::Function | SymbolKindTag::Method) {
                    value.push_str(&format!("\n\nEvaluates to `{}`", ty));
                }
            }
            return Ok(Some(Hover {
                contents: MarkupContent {
                    kind: "markdown".to_string(),
                    value,
                },
                range: Some(range),
            }));
        }

        if let Some(ty) = &occ.inferred_type {
            return Ok(Some(Hover {
                contents: MarkupContent {
                    kind: "markdown".to_string(),
                    value: format!("```ichor\n{}: {}\n```", occ.name, ty),
                },
                range: Some(range),
            }));
        }
    }

    // Fallback: check token under cursor for builtins or primitive types
    if let Some(parsed) = db.parsed_file(uri) {
        for tok in &parsed.tokens {
            if offset >= tok.span.start && offset <= tok.span.end {
                if let TokenKind::Ident(ref name) = tok.kind {
                    if let Some((sig, docs)) = builtin_signature(name) {
                        return Ok(Some(Hover {
                            contents: MarkupContent {
                                kind: "markdown".to_string(),
                                value: format!("```ichor\n{}\n```\n\n{}", sig, docs),
                            },
                            range: Some(doc.line_index.span_to_range(&doc.text, tok.span)),
                        }));
                    }
                    if ALL_PRIMITIVE_TYPES.contains(&name.as_str()) {
                        return Ok(Some(Hover {
                            contents: MarkupContent {
                                kind: "markdown".to_string(),
                                value: format!("```ichor\n{}\n```\n\nBuilt-in Ichor primitive type.", name),
                            },
                            range: Some(doc.line_index.span_to_range(&doc.text, tok.span)),
                        }));
                    }
                }
            }
        }
    }

    Ok(None)
}

pub fn handle_definition(
    db: &mut AnalysisDb,
    params: &TextDocumentPositionParams,
    token: &CancellationToken,
) -> Result<Option<Location>, Cancelled> {
    let uri = &params.text_document.uri;
    let Some(analyzed) = db.analyze_file(uri, token)? else {
        return Ok(None);
    };
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(None);
    };
    let offset = doc.line_index.position_to_offset(&doc.text, params.position);

    let Some(occ) = analyzed.index.occurrence_at(offset).cloned() else {
        return Ok(None);
    };

    if let SymbolKey::Module(ref target_uri) = occ.key {
        if target_uri.starts_with("file://") {
            return Ok(Some(Location {
                uri: target_uri.clone(),
                range: Range::new(Position::new(0, 0), Position::new(0, 0)),
            }));
        }
        return Ok(None);
    }

    let Some(def) = db.find_definition(uri, &occ.key, token)? else {
        return Ok(None);
    };
    if !db.ensure_loaded(&def.uri) {
        return Ok(None);
    }
    let Some(def_doc) = db.get_document(&def.uri) else {
        return Ok(None);
    };
    let range = def_doc.line_index.span_to_range(&def_doc.text, def.name_span);
    Ok(Some(Location {
        uri: def.uri,
        range,
    }))
}

pub fn handle_document_symbol(
    db: &mut AnalysisDb,
    params: &DocumentSymbolParams,
    token: &CancellationToken,
) -> Result<Vec<DocumentSymbol>, Cancelled> {
    let uri = &params.text_document.uri;
    let Some(analyzed) = db.analyze_file(uri, token)? else {
        return Ok(Vec::new());
    };
    let Some(parsed) = db.parsed_file(uri) else {
        return Ok(Vec::new());
    };
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(Vec::new());
    };

    let mut symbols = Vec::new();
    for item in &parsed.program.items {
        symbols.push(item_to_document_symbol(item, &analyzed.index, &doc));
    }

    Ok(symbols)
}

fn item_to_document_symbol(item: &Item, index: &FileIndex, doc: &DocumentState) -> DocumentSymbol {
    match item {
        Item::Import(imp) => {
            let r = doc.line_index.span_to_range(&doc.text, imp.span);
            DocumentSymbol {
                name: imp.path.join("::"),
                detail: Some("import".to_string()),
                kind: SYMBOL_KIND_MODULE,
                range: r,
                selection_range: r,
                children: None,
            }
        }
        Item::Mod(m) => {
            let mod_def = index
                .defs
                .iter()
                .find(|d| d.kind == SymbolKindTag::Module && d.name == m.name);
            let sel_span = mod_def.map(|d| d.name_span).unwrap_or(m.span);
            let children = m.items.as_ref().map(|sub_items| {
                sub_items
                    .iter()
                    .map(|sub| item_to_document_symbol(sub, index, doc))
                    .collect::<Vec<_>>()
            });
            let children = children.filter(|c| !c.is_empty());
            DocumentSymbol {
                name: m.name.clone(),
                detail: Some("mod".to_string()),
                kind: SYMBOL_KIND_MODULE,
                range: doc.line_index.span_to_range(&doc.text, m.span),
                selection_range: doc.line_index.span_to_range(&doc.text, sel_span),
                children,
            }
        }
        Item::Struct(s) => {
            let struct_def = index
                .defs
                .iter()
                .find(|d| d.kind == SymbolKindTag::Struct && d.name == s.name);
            let sel_span = struct_def.map(|d| d.name_span).unwrap_or(s.span);
            let children: Vec<DocumentSymbol> = index
                .defs
                .iter()
                .filter(|d| {
                    d.kind == SymbolKindTag::Field
                        && d.container.as_deref() == Some(s.name.as_str())
                })
                .map(|d| DocumentSymbol {
                    name: d.name.clone(),
                    detail: Some(d.detail.clone()),
                    kind: SYMBOL_KIND_FIELD,
                    range: doc.line_index.span_to_range(&doc.text, d.full_span),
                    selection_range: doc.line_index.span_to_range(&doc.text, d.name_span),
                    children: None,
                })
                .collect();
            DocumentSymbol {
                name: s.name.clone(),
                detail: Some(format!("struct ({} fields)", s.fields.len())),
                kind: SYMBOL_KIND_STRUCT,
                range: doc.line_index.span_to_range(&doc.text, s.span),
                selection_range: doc.line_index.span_to_range(&doc.text, sel_span),
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            }
        }
        Item::Enum(e) => {
            let enum_def = index
                .defs
                .iter()
                .find(|d| d.kind == SymbolKindTag::Enum && d.name == e.name);
            let sel_span = enum_def.map(|d| d.name_span).unwrap_or(e.span);
            let children: Vec<DocumentSymbol> = index
                .defs
                .iter()
                .filter(|d| {
                    d.kind == SymbolKindTag::EnumVariant
                        && d.container.as_deref() == Some(e.name.as_str())
                })
                .map(|d| DocumentSymbol {
                    name: d.name.clone(),
                    detail: Some(d.detail.clone()),
                    kind: SYMBOL_KIND_ENUM_MEMBER,
                    range: doc.line_index.span_to_range(&doc.text, d.full_span),
                    selection_range: doc.line_index.span_to_range(&doc.text, d.name_span),
                    children: None,
                })
                .collect();
            DocumentSymbol {
                name: e.name.clone(),
                detail: Some(format!("enum ({} variants)", e.variants.len())),
                kind: SYMBOL_KIND_ENUM,
                range: doc.line_index.span_to_range(&doc.text, e.span),
                selection_range: doc.line_index.span_to_range(&doc.text, sel_span),
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            }
        }
        Item::Trait(t) => {
            let trait_def = index
                .defs
                .iter()
                .find(|d| d.kind == SymbolKindTag::Trait && d.name == t.name);
            let sel_span = trait_def.map(|d| d.name_span).unwrap_or(t.span);
            let children: Vec<DocumentSymbol> = index
                .defs
                .iter()
                .filter(|d| {
                    d.kind == SymbolKindTag::Method
                        && d.container.as_deref() == Some(t.name.as_str())
                })
                .map(|d| DocumentSymbol {
                    name: d.name.clone(),
                    detail: Some(d.detail.clone()),
                    kind: SYMBOL_KIND_METHOD,
                    range: doc.line_index.span_to_range(&doc.text, d.full_span),
                    selection_range: doc.line_index.span_to_range(&doc.text, d.name_span),
                    children: None,
                })
                .collect();
            DocumentSymbol {
                name: t.name.clone(),
                detail: Some(format!("trait ({} methods)", t.methods.len())),
                kind: SYMBOL_KIND_INTERFACE,
                range: doc.line_index.span_to_range(&doc.text, t.span),
                selection_range: doc.line_index.span_to_range(&doc.text, sel_span),
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            }
        }
        Item::Impl(imp) => {
            let impl_title = format_impl_title(imp);
            let children: Vec<DocumentSymbol> = index
                .defs
                .iter()
                .filter(|d| d.container.as_deref() == Some(impl_title.as_str()))
                .map(|d| {
                    let kind = match d.kind {
                        SymbolKindTag::Method => SYMBOL_KIND_METHOD,
                        SymbolKindTag::Const => SYMBOL_KIND_CONSTANT,
                        SymbolKindTag::TypeAlias => SYMBOL_KIND_TYPE_PARAMETER,
                        _ => SYMBOL_KIND_FUNCTION,
                    };
                    DocumentSymbol {
                        name: d.name.clone(),
                        detail: Some(d.detail.clone()),
                        kind,
                        range: doc.line_index.span_to_range(&doc.text, d.full_span),
                        selection_range: doc.line_index.span_to_range(&doc.text, d.name_span),
                        children: None,
                    }
                })
                .collect();
            DocumentSymbol {
                name: impl_title,
                detail: Some(format!("impl ({} methods)", imp.methods.len())),
                kind: SYMBOL_KIND_OBJECT,
                range: doc.line_index.span_to_range(&doc.text, imp.span),
                selection_range: doc.line_index.span_to_range(&doc.text, imp.target_type.span),
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            }
        }
        Item::TraitImpl(ti) => {
            let label = format!(
                "{}impl {}{} for {}",
                if ti.is_unsafe { "unsafe " } else { "" },
                if ti.is_negative { "!" } else { "" },
                ti.trait_kind,
                ti.target_type
            );
            let r = doc.line_index.span_to_range(&doc.text, ti.span);
            DocumentSymbol {
                name: label,
                detail: Some("marker trait impl".to_string()),
                kind: SYMBOL_KIND_OBJECT,
                range: r,
                selection_range: r,
                children: None,
            }
        }
        Item::Function(f) => {
            let fn_def = index
                .defs
                .iter()
                .find(|d| d.kind == SymbolKindTag::Function && d.name == f.name);
            let sel_span = fn_def.map(|d| d.name_span).unwrap_or(f.span);
            let detail = fn_def.map(|d| d.detail.clone());
            let children: Vec<DocumentSymbol> = index
                .defs
                .iter()
                .filter(|d| {
                    matches!(d.kind, SymbolKindTag::Param | SymbolKindTag::Local)
                        && d.container.as_deref() == Some(f.name.as_str())
                })
                .map(|d| DocumentSymbol {
                    name: d.name.clone(),
                    detail: Some(d.detail.clone()),
                    kind: SYMBOL_KIND_VARIABLE,
                    range: doc.line_index.span_to_range(&doc.text, d.full_span),
                    selection_range: doc.line_index.span_to_range(&doc.text, d.name_span),
                    children: None,
                })
                .collect();
            DocumentSymbol {
                name: f.name.clone(),
                detail,
                kind: SYMBOL_KIND_FUNCTION,
                range: doc.line_index.span_to_range(&doc.text, f.span),
                selection_range: doc.line_index.span_to_range(&doc.text, sel_span),
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            }
        }
        Item::ExternFn(ef) => {
            let ef_def = index
                .defs
                .iter()
                .find(|d| d.kind == SymbolKindTag::Function && d.name == ef.name);
            let sel_span = ef_def.map(|d| d.name_span).unwrap_or(ef.span);
            DocumentSymbol {
                name: ef.name.clone(),
                detail: Some(format!("extern \"{}\" fn", ef.abi)),
                kind: SYMBOL_KIND_FUNCTION,
                range: doc.line_index.span_to_range(&doc.text, ef.span),
                selection_range: doc.line_index.span_to_range(&doc.text, sel_span),
                children: None,
            }
        }
        Item::Static(st) => {
            let st_def = index
                .defs
                .iter()
                .find(|d| d.kind == SymbolKindTag::Static && d.name == st.name);
            let sel_span = st_def.map(|d| d.name_span).unwrap_or(st.span);
            DocumentSymbol {
                name: st.name.clone(),
                detail: Some(if st.mutable {
                    "static mut".to_string()
                } else {
                    "static".to_string()
                }),
                kind: SYMBOL_KIND_VARIABLE,
                range: doc.line_index.span_to_range(&doc.text, st.span),
                selection_range: doc.line_index.span_to_range(&doc.text, sel_span),
                children: None,
            }
        }
        Item::Const(c) => {
            let c_def = index
                .defs
                .iter()
                .find(|d| d.kind == SymbolKindTag::Const && d.name == c.name);
            let sel_span = c_def.map(|d| d.name_span).unwrap_or(c.span);
            DocumentSymbol {
                name: c.name.clone(),
                detail: Some(format!("const: {}", format_type_expr(&c.ty))),
                kind: SYMBOL_KIND_CONSTANT,
                range: doc.line_index.span_to_range(&doc.text, c.span),
                selection_range: doc.line_index.span_to_range(&doc.text, sel_span),
                children: None,
            }
        }
        Item::TypeAlias(ta) => {
            let ta_def = index
                .defs
                .iter()
                .find(|d| d.kind == SymbolKindTag::TypeAlias && d.name == ta.name);
            let sel_span = ta_def.map(|d| d.name_span).unwrap_or(ta.span);
            DocumentSymbol {
                name: ta.name.clone(),
                detail: Some(format!("type = {}", format_type_expr(&ta.ty))),
                kind: SYMBOL_KIND_TYPE_PARAMETER,
                range: doc.line_index.span_to_range(&doc.text, ta.span),
                selection_range: doc.line_index.span_to_range(&doc.text, sel_span),
                children: None,
            }
        }
        Item::Effect(ef) => {
            let ef_def = index
                .defs
                .iter()
                .find(|d| d.kind == SymbolKindTag::Effect && d.name == ef.name);
            let sel_span = ef_def.map(|d| d.name_span).unwrap_or(ef.span);
            let children: Vec<DocumentSymbol> = index
                .defs
                .iter()
                .filter(|d| {
                    d.kind == SymbolKindTag::Method
                        && d.container.as_deref() == Some(ef.name.as_str())
                })
                .map(|d| DocumentSymbol {
                    name: d.name.clone(),
                    detail: Some(d.detail.clone()),
                    kind: SYMBOL_KIND_METHOD,
                    range: doc.line_index.span_to_range(&doc.text, d.full_span),
                    selection_range: doc.line_index.span_to_range(&doc.text, d.name_span),
                    children: None,
                })
                .collect();
            DocumentSymbol {
                name: ef.name.clone(),
                detail: Some(format!("effect ({} ops)", ef.operations.len())),
                kind: SYMBOL_KIND_INTERFACE,
                range: doc.line_index.span_to_range(&doc.text, ef.span),
                selection_range: doc.line_index.span_to_range(&doc.text, sel_span),
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            }
        }
    }
}

pub fn handle_workspace_symbol(
    db: &mut AnalysisDb,
    params: &WorkspaceSymbolParams,
    token: &CancellationToken,
) -> Result<Vec<SymbolInformation>, Cancelled> {
    let query_lower = params.query.to_lowercase();
    let uris = db.all_uris();
    let mut results = Vec::new();

    for uri in uris {
        if token.is_cancelled() {
            return Err(Cancelled);
        }
        if db.is_external_uri(&uri) {
            continue;
        }
        let Some(analyzed) = db.analyze_file(&uri, token)? else {
            continue;
        };
        let Some(doc) = db.get_document(&uri).cloned() else {
            continue;
        };
        for def in &analyzed.index.defs {
            let lsp_kind = match def.kind {
                SymbolKindTag::Function => SYMBOL_KIND_FUNCTION,
                SymbolKindTag::Struct => SYMBOL_KIND_STRUCT,
                SymbolKindTag::Enum => SYMBOL_KIND_ENUM,
                SymbolKindTag::EnumVariant => SYMBOL_KIND_ENUM_MEMBER,
                SymbolKindTag::Trait => SYMBOL_KIND_INTERFACE,
                SymbolKindTag::Method => SYMBOL_KIND_METHOD,
                SymbolKindTag::Field => SYMBOL_KIND_FIELD,
                SymbolKindTag::Const => SYMBOL_KIND_CONSTANT,
                SymbolKindTag::Static => SYMBOL_KIND_VARIABLE,
                SymbolKindTag::TypeAlias => SYMBOL_KIND_TYPE_PARAMETER,
                SymbolKindTag::Effect => SYMBOL_KIND_INTERFACE,
                SymbolKindTag::Module => SYMBOL_KIND_MODULE,
                SymbolKindTag::Impl => SYMBOL_KIND_OBJECT,
                SymbolKindTag::Local | SymbolKindTag::Param => continue,
            };
            if query_lower.is_empty() || def.name.to_lowercase().contains(&query_lower) {
                results.push(SymbolInformation {
                    name: def.name.clone(),
                    kind: lsp_kind,
                    location: Location {
                        uri: def.uri.clone(),
                        range: doc.line_index.span_to_range(&doc.text, def.name_span),
                    },
                    container_name: def.container.clone(),
                });
            }
        }
    }

    Ok(results)
}

pub fn handle_folding_range(
    db: &mut AnalysisDb,
    params: &FoldingRangeParams,
    token: &CancellationToken,
) -> Result<Vec<FoldingRange>, Cancelled> {
    if token.is_cancelled() {
        return Err(Cancelled);
    }
    let Some(parsed) = db.parsed_file(&params.text_document.uri) else {
        return Ok(Vec::new());
    };
    Ok(parsed.folding_ranges)
}

pub fn handle_completion(
    db: &mut AnalysisDb,
    params: &TextDocumentPositionParams,
    token: &CancellationToken,
) -> Result<CompletionList, Cancelled> {
    let uri = &params.text_document.uri;
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(CompletionList {
            is_incomplete: false,
            items: Vec::new(),
        });
    };
    let offset = doc.line_index.position_to_offset(&doc.text, params.position);
    let prefix_text = &doc.text[..offset];
    let current_line = prefix_text.rsplit('\n').next().unwrap_or(prefix_text);

    // 1. Import/use path completion: `import std::collections::...` or `use model::...`
    let trimmed = current_line.trim_start();
    if let Some(after_import) = trimmed
        .strip_prefix("import ")
        .or_else(|| trimmed.strip_prefix("use "))
    {
        let mut raw_segs: Vec<&str> = after_import.split("::").collect();
        let partial = raw_segs.pop().unwrap_or("").trim();
        let prefix_segs: Vec<String> = raw_segs
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let candidates = db.discover_import_segments(uri, &prefix_segs);
        let items = candidates
            .into_iter()
            .filter(|(name, _)| partial.is_empty() || name.starts_with(partial))
            .map(|(name, is_file)| CompletionItem {
                label: name.clone(),
                kind: Some(COMPLETION_KIND_MODULE),
                detail: Some(if is_file {
                    "module (.ichor)".to_string()
                } else {
                    "module directory".to_string()
                }),
                documentation: None,
                insert_text: Some(name),
                sort_text: None,
            })
            .collect();
        return Ok(CompletionList {
            is_incomplete: false,
            items,
        });
    }

    let Some(analyzed) = db.analyze_file(uri, token)? else {
        return Ok(CompletionList {
            is_incomplete: false,
            items: Vec::new(),
        });
    };

    // 2. Dot-member completion: `<ident>.<partial>` (tolerates incomplete syntax mid-edit!)
    let (partial_ident, before_ident) = split_trailing_ident(current_line);
    if let Some(before_dot) = before_ident.strip_suffix('.') {
        let (recv_ident, _) = split_trailing_ident(before_dot.trim_end());
        if !recv_ident.is_empty() {
            let locals = analyzed.index.visible_locals_at(offset);
            let recv_struct = locals
                .iter()
                .find(|b| b.name == recv_ident)
                .and_then(|b| b.ty.as_ref())
                .and_then(unwrap_struct_name)
                .map(str::to_string)
                .or_else(|| {
                    // Fallback: check function return type if receiver was `foo().`
                    analyzed
                        .typed
                        .functions
                        .get(recv_ident)
                        .and_then(|sig| unwrap_struct_name(&sig.return_type))
                        .map(str::to_string)
                });

            if let Some(sname) = recv_struct {
                let mut items: Vec<CompletionItem> = Vec::new();
                if let Some(sinfo) = analyzed.typed.structs.get(&sname) {
                    for (fname, fty) in &sinfo.fields {
                        if !partial_ident.is_empty() && !fname.starts_with(partial_ident) {
                            continue;
                        }
                        items.push(CompletionItem {
                            label: fname.clone(),
                            kind: Some(COMPLETION_KIND_FIELD),
                            detail: Some(format!("{}.{}: {}", sname, fname, fty)),
                            documentation: None,
                            insert_text: Some(fname.clone()),
                            sort_text: Some(format!("0_{}", fname)),
                        });
                    }
                }
                for mdef in db.find_methods_for_type(uri, &sname, token)? {
                    if !partial_ident.is_empty() && !mdef.name.starts_with(partial_ident) {
                        continue;
                    }
                    items.push(CompletionItem {
                        label: mdef.name.clone(),
                        kind: Some(COMPLETION_KIND_METHOD),
                        detail: Some(mdef.detail.clone()),
                        documentation: None,
                        insert_text: Some(mdef.name.clone()),
                        sort_text: Some(format!("1_{}", mdef.name)),
                    });
                }
                return Ok(CompletionList {
                    is_incomplete: false,
                    items,
                });
            }
        }
        return Ok(CompletionList {
            is_incomplete: false,
            items: Vec::new(),
        });
    }

    // 3. Scope completion: locals/params, functions, structs, builtins, types, keywords
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for local in analyzed.index.visible_locals_at(offset) {
        if !partial_ident.is_empty() && !local.name.starts_with(partial_ident) {
            continue;
        }
        if seen.insert(local.name.clone()) {
            let ty_str = local
                .ty
                .as_ref()
                .map(|t| t.to_string())
                .unwrap_or_else(|| "{unknown}".to_string());
            items.push(CompletionItem {
                label: local.name.clone(),
                kind: Some(COMPLETION_KIND_VARIABLE),
                detail: Some(format!(
                    "{}{}: {}",
                    if local.mutable { "mut " } else { "" },
                    local.name,
                    ty_str
                )),
                documentation: None,
                insert_text: Some(local.name.clone()),
                sort_text: Some(format!("0_{}", local.name)),
            });
        }
    }

    let mut fn_names: Vec<&String> = analyzed.typed.functions.keys().collect();
    fn_names.sort();
    for fname in fn_names {
        if !partial_ident.is_empty() && !fname.starts_with(partial_ident) {
            continue;
        }
        if seen.insert(fname.clone()) {
            let sig = &analyzed.typed.functions[fname];
            let params_str: Vec<String> = sig
                .params
                .iter()
                .map(|(n, m, t)| {
                    if *m {
                        format!("mut {}: {}", n, t)
                    } else {
                        format!("{}: {}", n, t)
                    }
                })
                .collect();
            let detail = format!("fn {}({}) -> {}", sig.name, params_str.join(", "), sig.return_type);
            items.push(CompletionItem {
                label: fname.clone(),
                kind: Some(COMPLETION_KIND_FUNCTION),
                detail: Some(detail),
                documentation: None,
                insert_text: Some(fname.clone()),
                sort_text: Some(format!("1_{}", fname)),
            });
        }
    }

    let mut struct_names: Vec<&String> = analyzed.typed.structs.keys().collect();
    struct_names.sort();
    for sname in struct_names {
        if !partial_ident.is_empty() && !sname.starts_with(partial_ident) {
            continue;
        }
        if seen.insert(sname.clone()) {
            let sinfo = &analyzed.typed.structs[sname];
            items.push(CompletionItem {
                label: sname.clone(),
                kind: Some(COMPLETION_KIND_STRUCT),
                detail: Some(format!("struct {} ({} fields)", sname, sinfo.fields.len())),
                documentation: None,
                insert_text: Some(sname.clone()),
                sort_text: Some(format!("2_{}", sname)),
            });
        }
    }

    let mut enum_names: Vec<&String> = analyzed.typed.enums.keys().collect();
    enum_names.sort();
    for ename in enum_names {
        if !partial_ident.is_empty() && !ename.starts_with(partial_ident) {
            continue;
        }
        if seen.insert(ename.clone()) {
            let einfo = &analyzed.typed.enums[ename];
            items.push(CompletionItem {
                label: ename.clone(),
                kind: Some(COMPLETION_KIND_ENUM),
                detail: Some(format!("enum {} ({} variants)", ename, einfo.variants.len())),
                documentation: None,
                insert_text: Some(ename.clone()),
                sort_text: Some(format!("2_{}", ename)),
            });
        }
    }

    for def in &analyzed.index.defs {
        if !partial_ident.is_empty() && !def.name.starts_with(partial_ident) {
            continue;
        }
        let kind_opt = match def.kind {
            SymbolKindTag::Trait | SymbolKindTag::Effect => Some(COMPLETION_KIND_INTERFACE),
            SymbolKindTag::Const => Some(COMPLETION_KIND_CONSTANT),
            SymbolKindTag::Static => Some(COMPLETION_KIND_VARIABLE),
            SymbolKindTag::TypeAlias => Some(COMPLETION_KIND_TYPE_PARAM),
            _ => None,
        };
        if let Some(kind) = kind_opt {
            if seen.insert(def.name.clone()) {
                items.push(CompletionItem {
                    label: def.name.clone(),
                    kind: Some(kind),
                    detail: Some(def.detail.clone()),
                    documentation: None,
                    insert_text: Some(def.name.clone()),
                    sort_text: Some(format!("2_{}", def.name)),
                });
            }
        }
    }

    for &builtin in ALL_BUILTINS {
        if !partial_ident.is_empty() && !builtin.starts_with(partial_ident) {
            continue;
        }
        if seen.insert(builtin.to_string()) {
            let (sig, docs) = builtin_signature(builtin).unwrap_or((builtin, ""));
            items.push(CompletionItem {
                label: builtin.to_string(),
                kind: Some(COMPLETION_KIND_FUNCTION),
                detail: Some(sig.to_string()),
                documentation: Some(MarkupContent {
                    kind: "markdown".to_string(),
                    value: docs.to_string(),
                }),
                insert_text: Some(builtin.to_string()),
                sort_text: Some(format!("3_{}", builtin)),
            });
        }
    }

    for &prim in ALL_PRIMITIVE_TYPES {
        if !partial_ident.is_empty() && !prim.starts_with(partial_ident) {
            continue;
        }
        if seen.insert(prim.to_string()) {
            items.push(CompletionItem {
                label: prim.to_string(),
                kind: Some(COMPLETION_KIND_TYPE_PARAM),
                detail: Some("primitive type".to_string()),
                documentation: None,
                insert_text: Some(prim.to_string()),
                sort_text: Some(format!("4_{}", prim)),
            });
        }
    }

    for &kw in ALL_KEYWORDS {
        if !partial_ident.is_empty() && !kw.starts_with(partial_ident) {
            continue;
        }
        if seen.insert(kw.to_string()) {
            items.push(CompletionItem {
                label: kw.to_string(),
                kind: Some(COMPLETION_KIND_KEYWORD),
                detail: Some("keyword".to_string()),
                documentation: None,
                insert_text: Some(kw.to_string()),
                sort_text: Some(format!("5_{}", kw)),
            });
        }
    }

    Ok(CompletionList {
        is_incomplete: false,
        items,
    })
}

fn split_trailing_ident(s: &str) -> (&str, &str) {
    let bytes = s.as_bytes();
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        i -= 1;
    }
    (&s[i..], &s[..i])
}

pub fn handle_references(
    db: &mut AnalysisDb,
    params: &ReferenceParams,
    token: &CancellationToken,
) -> Result<Vec<Location>, Cancelled> {
    let uri = &params.text_document.uri;
    let Some(analyzed) = db.analyze_file(uri, token)? else {
        return Ok(Vec::new());
    };
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(Vec::new());
    };
    let offset = doc.line_index.position_to_offset(&doc.text, params.position);

    let Some(occ) = analyzed.index.occurrence_at(offset).cloned() else {
        return Ok(Vec::new());
    };

    let target_uris = match &occ.key {
        SymbolKey::Local { uri: def_uri, .. } | SymbolKey::Param { uri: def_uri, .. } => {
            vec![def_uri.clone()]
        }
        _ => db.all_uris(),
    };

    let mut locations = Vec::new();
    for target_uri in target_uris {
        if token.is_cancelled() {
            return Err(Cancelled);
        }
        let Some(file_analyzed) = db.analyze_file(&target_uri, token)? else {
            continue;
        };
        let Some(file_doc) = db.get_document(&target_uri).cloned() else {
            continue;
        };
        for item in &file_analyzed.index.occurrences {
            if item.key == occ.key && (params.context.include_declaration || !item.is_definition) {
                locations.push(Location {
                    uri: target_uri.clone(),
                    range: file_doc.line_index.span_to_range(&file_doc.text, item.span),
                });
            }
        }
    }

    Ok(locations)
}

pub fn handle_prepare_rename(
    db: &mut AnalysisDb,
    params: &TextDocumentPositionParams,
    token: &CancellationToken,
) -> Result<Result<PrepareRenameResult, (i32, String)>, Cancelled> {
    let uri = &params.text_document.uri;
    let Some(analyzed) = db.analyze_file(uri, token)? else {
        return Ok(Err((ERR_REQUEST_FAILED, "document not found".to_string())));
    };
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(Err((ERR_REQUEST_FAILED, "document not found".to_string())));
    };
    let offset = doc.line_index.position_to_offset(&doc.text, params.position);

    let Some(occ) = analyzed.index.occurrence_at(offset).cloned() else {
        return Ok(Err((
            ERR_REQUEST_FAILED,
            "no renameable symbol at cursor position".to_string(),
        )));
    };

    if matches!(occ.key, SymbolKey::Module(_)) {
        return Ok(Err((
            ERR_REQUEST_FAILED,
            "renaming module import paths is not supported".to_string(),
        )));
    }

    if let SymbolKey::Function(ref fname) = occ.key {
        if builtin_signature(fname).is_some() {
            return Ok(Err((
                ERR_REQUEST_FAILED,
                format!("cannot rename built-in intrinsic `{}`", fname),
            )));
        }
    }

    let Some(def) = db.find_definition(uri, &occ.key, token)? else {
        return Ok(Err((
            ERR_REQUEST_FAILED,
            format!("cannot resolve definition for `{}`", occ.name),
        )));
    };

    if def.is_external || db.is_external_uri(&def.uri) {
        return Ok(Err((
            ERR_REQUEST_FAILED,
            format!(
                "cannot rename symbol `{}` defined outside the active workspace (`{}`)",
                def.name, def.uri
            ),
        )));
    }

    let range = doc.line_index.span_to_range(&doc.text, occ.span);
    Ok(Ok(PrepareRenameResult {
        range,
        placeholder: occ.name,
    }))
}

pub fn handle_rename(
    db: &mut AnalysisDb,
    params: &RenameParams,
    token: &CancellationToken,
) -> Result<Result<WorkspaceEdit, (i32, String)>, Cancelled> {
    if !is_valid_identifier(&params.new_name) {
        return Ok(Err((
            ERR_INVALID_PARAMS,
            format!(
                "invalid identifier `{}`: must start with an ASCII letter or `_` and must not be a keyword or built-in",
                params.new_name
            ),
        )));
    }

    let pos_params = TextDocumentPositionParams {
        text_document: TextDocumentIdentifier {
            uri: params.text_document.uri.clone(),
        },
        position: params.position,
    };
    match handle_prepare_rename(db, &pos_params, token)? {
        Ok(_) => {}
        Err(e) => return Ok(Err(e)),
    }

    let ref_params = ReferenceParams {
        text_document: TextDocumentIdentifier {
            uri: params.text_document.uri.clone(),
        },
        position: params.position,
        context: ReferenceContext {
            include_declaration: true,
        },
    };
    let locations = handle_references(db, &ref_params, token)?;

    let mut changes: HashMap<String, Vec<TextEdit>> = HashMap::new();
    for loc in locations {
        if db.is_external_uri(&loc.uri) {
            continue;
        }
        changes.entry(loc.uri).or_default().push(TextEdit {
            range: loc.range,
            new_text: params.new_name.clone(),
        });
    }

    // Deduplicate and sort edits in reverse document order per file
    for edits in changes.values_mut() {
        edits.sort_by(|a, b| {
            b.range
                .start
                .cmp(&a.range.start)
                .then_with(|| b.range.end.cmp(&a.range.end))
        });
        edits.dedup_by(|a, b| a.range == b.range);
    }

    Ok(Ok(WorkspaceEdit {
        changes: Some(changes),
    }))
}

pub fn handle_code_action(
    db: &mut AnalysisDb,
    params: &CodeActionParams,
    token: &CancellationToken,
) -> Result<Vec<CodeAction>, Cancelled> {
    let uri = &params.text_document.uri;
    let Some(analyzed) = db.analyze_file(uri, token)? else {
        return Ok(Vec::new());
    };
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(Vec::new());
    };

    let mut actions = Vec::new();

    // Use diagnostics from client context if provided, otherwise use fresh analysis diagnostics overlapping range
    let diagnostics: Vec<LspDiagnostic> = if !params.context.diagnostics.is_empty() {
        params.context.diagnostics.clone()
    } else {
        to_lsp_diagnostics(uri, &doc.text, &doc.line_index, &analyzed.diagnostics)
            .into_iter()
            .filter(|d| ranges_overlap(d.range, params.range))
            .collect()
    };

    for diag in &diagnostics {
        let code = diag.code.as_deref().unwrap_or("");
        match code {
            // Mutability quick fix: `cannot assign twice to immutable variable `x`` or `cannot borrow `x` as mutable`
            "E0302" | "E0303" => {
                if let Some(var_name) = extract_backticked(&diag.message) {
                    let diag_offset = doc.line_index.position_to_offset(&doc.text, diag.range.start);
                    if let Some(def) = analyzed
                        .index
                        .defs
                        .iter()
                        .filter(|d| {
                            matches!(d.kind, SymbolKindTag::Local | SymbolKindTag::Param)
                                && d.name == var_name
                                && !d.mutable
                                && d.name_span.start <= diag_offset
                        })
                        .max_by_key(|d| d.name_span.start)
                    {
                        let insert_pos = doc
                            .line_index
                            .offset_to_position(&doc.text, def.name_span.start);
                        let mut changes = HashMap::new();
                        changes.insert(
                            uri.clone(),
                            vec![TextEdit {
                                range: Range::new(insert_pos, insert_pos),
                                new_text: "mut ".to_string(),
                            }],
                        );
                        actions.push(CodeAction {
                            title: format!("Add `mut` to `{}`", var_name),
                            kind: Some("quickfix".to_string()),
                            diagnostics: Some(vec![diag.clone()]),
                            is_preferred: Some(true),
                            edit: Some(WorkspaceEdit {
                                changes: Some(changes),
                            }),
                        });
                    }
                }
            }
            // Missing semicolon quick fix
            "E0110" | "E0115" if diag.message.contains("`;`") => {
                let mut changes = HashMap::new();
                changes.insert(
                    uri.clone(),
                    vec![TextEdit {
                        range: Range::new(diag.range.start, diag.range.start),
                        new_text: ";".to_string(),
                    }],
                );
                actions.push(CodeAction {
                    title: "Insert missing `;`".to_string(),
                    kind: Some("quickfix".to_string()),
                    diagnostics: Some(vec![diag.clone()]),
                    is_preferred: Some(true),
                    edit: Some(WorkspaceEdit {
                        changes: Some(changes),
                    }),
                });
            }
            // Missing struct field quick fix
            "E0221" => {
                if let Some(field_name) = extract_backticked(&diag.message) {
                    let end_offset = doc.line_index.position_to_offset(&doc.text, diag.range.end);
                    if let Some(brace_pos) = doc.text[..end_offset].rfind('}') {
                        let insert_pos = doc.line_index.offset_to_position(&doc.text, brace_pos);
                        let mut changes = HashMap::new();
                        changes.insert(
                            uri.clone(),
                            vec![TextEdit {
                                range: Range::new(insert_pos, insert_pos),
                                new_text: format!("{}: 0, ", field_name),
                            }],
                        );
                        actions.push(CodeAction {
                            title: format!("Add missing field `{}`", field_name),
                            kind: Some("quickfix".to_string()),
                            diagnostics: Some(vec![diag.clone()]),
                            is_preferred: Some(true),
                            edit: Some(WorkspaceEdit {
                                changes: Some(changes),
                            }),
                        });
                    }
                }
            }
            // Undefined function or unknown type -> auto-import from workspace module
            "E0202" | "E0227" => {
                if let Some(sym_name) = extract_backticked(&diag.message) {
                    let key = if code == "E0202" {
                        SymbolKey::Struct(sym_name.to_string())
                    } else {
                        SymbolKey::Function(sym_name.to_string())
                    };
                    if let Some(def) = db.find_definition(uri, &key, token)? {
                        if def.uri != *uri {
                            if let Some(mod_path) = compute_import_path(uri, &def.uri, &db.workspace_roots) {
                                let mut changes = HashMap::new();
                                changes.insert(
                                    uri.clone(),
                                    vec![TextEdit {
                                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                                        new_text: format!("import {};\n", mod_path),
                                    }],
                                );
                                actions.push(CodeAction {
                                    title: format!("Import `{}` from `{}`", sym_name, mod_path),
                                    kind: Some("quickfix".to_string()),
                                    diagnostics: Some(vec![diag.clone()]),
                                    is_preferred: Some(true),
                                    edit: Some(WorkspaceEdit {
                                        changes: Some(changes),
                                    }),
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Ok(actions)
}

pub fn handle_formatting(
    db: &mut AnalysisDb,
    params: &DocumentFormattingParams,
    token: &CancellationToken,
) -> Result<Vec<TextEdit>, Cancelled> {
    if token.is_cancelled() {
        return Err(Cancelled);
    }
    let uri = &params.text_document.uri;
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(Vec::new());
    };
    let Ok(formatted) = ichor_fmt::format_source(&doc.text) else {
        return Ok(Vec::new());
    };
    if formatted == doc.text {
        return Ok(Vec::new());
    }
    let full_range = doc
        .line_index
        .span_to_range(&doc.text, ichor_span::Span::new(0, doc.text.len()));
    Ok(vec![TextEdit {
        range: full_range,
        new_text: formatted,
    }])
}

fn ranges_overlap(a: Range, b: Range) -> bool {
    a.start <= b.end && b.start <= a.end
}

fn extract_backticked(msg: &str) -> Option<&str> {
    let start = msg.find('`')? + 1;
    let rest = &msg[start..];
    let end = rest.find('`')?;
    Some(&rest[..end])
}

fn compute_import_path(from_uri: &str, target_uri: &str, roots: &[std::path::PathBuf]) -> Option<String> {
    let target_path = uri_to_path(target_uri)?;
    let rel = roots
        .iter()
        .find_map(|r| target_path.strip_prefix(r).ok())
        .or_else(|| {
            let from_path = uri_to_path(from_uri)?;
            let parent = from_path.parent()?;
            target_path.strip_prefix(parent).ok()
        })?;
    path_to_module_segments(rel)
}

fn path_to_module_segments(rel: &Path) -> Option<String> {
    let mut segs = Vec::new();
    for comp in rel.components() {
        let s = comp.as_os_str().to_str()?;
        segs.push(s.to_string());
    }
    if let Some(last) = segs.last_mut() {
        if let Some(stem) = last.strip_suffix(".ichor") {
            *last = stem.to_string();
        }
    }
    if segs.is_empty() {
        None
    } else {
        Some(segs.join("::"))
    }
}
