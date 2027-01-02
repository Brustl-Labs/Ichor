use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ichor_ast::{Block, Expr, ExprKind, Item, StmtKind};
use ichor_lexer::TokenKind;
use ichor_span::{Diagnostic, FixApplicability, Severity, Span};
use ichor_typeck::Type;

use crate::db::{AnalysisDb, CancellationToken, Cancelled, DocumentState};
use crate::index::{
    builtin_signature, find_ident_span_in, format_impl_title, format_type_expr,
    is_valid_identifier, unwrap_struct_name, FileIndex, ModuleScope, SymbolKey, SymbolKindTag,
    ALL_BUILTINS, ALL_KEYWORDS, ALL_PRIMITIVE_TYPES,
};
use crate::protocol::*;
use crate::text::{path_to_uri, uri_to_path, LineIndex};

/// Resolves a diagnostic's optional `file` field to a canonical URI string.
fn resolve_diagnostic_file_uri(
    db: &AnalysisDb,
    primary_uri: &str,
    file_opt: Option<&str>,
) -> String {
    let Some(file_str) = file_opt else {
        return primary_uri.to_string();
    };
    if file_str.is_empty() {
        return primary_uri.to_string();
    }
    if file_str.starts_with("file://") {
        if let Some(p) = uri_to_path(file_str) {
            let canon = std::fs::canonicalize(&p).unwrap_or(p);
            return path_to_uri(&canon);
        }
        return file_str.to_string();
    }
    let raw_path = PathBuf::from(file_str);
    if raw_path.is_absolute() {
        let canon = std::fs::canonicalize(&raw_path).unwrap_or(raw_path);
        return path_to_uri(&canon);
    }
    if let Some(primary_path) = uri_to_path(primary_uri) {
        if let Some(parent) = primary_path.parent() {
            let candidate = parent.join(&raw_path);
            if candidate.is_file() {
                let canon = std::fs::canonicalize(&candidate).unwrap_or(candidate);
                return path_to_uri(&canon);
            }
        }
    }
    for root in &db.workspace_roots {
        let candidate = root.join(&raw_path);
        if candidate.is_file() {
            let canon = std::fs::canonicalize(&candidate).unwrap_or(candidate);
            return path_to_uri(&canon);
        }
    }
    path_to_uri(&raw_path)
}

/// Resolves a diagnostic span in either the primary document or a secondary file.
fn resolve_diagnostic_location(
    db: &mut AnalysisDb,
    primary_uri: &str,
    primary_text: &str,
    primary_line_index: &LineIndex,
    file_opt: Option<&str>,
    span: Span,
) -> Location {
    let target_uri = resolve_diagnostic_file_uri(db, primary_uri, file_opt);
    if target_uri == primary_uri {
        return Location {
            uri: target_uri,
            range: primary_line_index.span_to_range(primary_text, span),
        };
    }
    db.ensure_loaded(&target_uri);
    let range = db
        .get_document(&target_uri)
        .map(|doc| doc.line_index.span_to_range(&doc.text, span))
        .unwrap_or_default();
    Location {
        uri: target_uri,
        range,
    }
}

/// Converts compiler `Diagnostic`s into LSP 3.17 `LspDiagnostic`s preserving exact error codes and spans.
pub fn to_lsp_diagnostics(
    db: &mut AnalysisDb,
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
                let location = resolve_diagnostic_location(
                    db,
                    uri,
                    text,
                    line_index,
                    sec.file.as_deref(),
                    sec.span,
                );
                related.push(DiagnosticRelatedInformation {
                    location,
                    message: sec.label.clone(),
                });
            }
            for note in &d.notes {
                let location = match note.span {
                    Some(s) => resolve_diagnostic_location(
                        db,
                        uri,
                        text,
                        line_index,
                        note.file.as_deref(),
                        s,
                    ),
                    None => {
                        let target_uri =
                            resolve_diagnostic_file_uri(db, uri, note.file.as_deref());
                        let note_range = if target_uri == uri {
                            range
                        } else {
                            Range::new(Position::new(0, 0), Position::new(0, 0))
                        };
                        Location {
                            uri: target_uri,
                            range: note_range,
                        }
                    }
                };
                related.push(DiagnosticRelatedInformation {
                    location,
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
        if let SymbolKey::Function {
            module: ModuleScope::Builtin,
            name: ref fname,
        } = occ.key
        {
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

        // Module import or inline module hover
        if let SymbolKey::Module { ref target } = occ.key {
            let resolved_desc = match target {
                ModuleScope::File { uri, mod_path } if mod_path.is_empty() => uri.clone(),
                ModuleScope::File { uri, mod_path } => format!("{}::{}", uri, mod_path.join("::")),
                ModuleScope::Builtin => "builtin".to_string(),
                ModuleScope::Unresolved => occ.name.clone(),
            };
            return Ok(Some(Hover {
                contents: MarkupContent {
                    kind: "markdown".to_string(),
                    value: format!(
                        "```ichor\nimport {};\n```\n\nResolved module: `{}`",
                        occ.name, resolved_desc
                    ),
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

    if let SymbolKey::Module { ref target } = occ.key {
        match target {
            ModuleScope::File {
                uri: target_uri,
                mod_path,
            } if mod_path.is_empty() => {
                if target_uri.starts_with("file://") {
                    return Ok(Some(Location {
                        uri: target_uri.clone(),
                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                    }));
                }
                return Ok(None);
            }
            ModuleScope::File { .. } => {
                // Inline module — fall through to `db.find_definition`.
            }
            ModuleScope::Builtin | ModuleScope::Unresolved => {
                return Ok(None);
            }
        }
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

fn collect_references(
    db: &mut AnalysisDb,
    uri: &str,
    position: Position,
    include_declaration: bool,
    include_aliases: bool,
    token: &CancellationToken,
) -> Result<Vec<Location>, Cancelled> {
    let Some(analyzed) = db.analyze_file(uri, token)? else {
        return Ok(Vec::new());
    };
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(Vec::new());
    };
    let offset = doc.line_index.position_to_offset(&doc.text, position);

    let Some(occ) = analyzed.index.occurrence_at(offset).cloned() else {
        return Ok(Vec::new());
    };

    let target_uris = match &occ.key {
        SymbolKey::Local { uri: def_uri, .. } | SymbolKey::Param { uri: def_uri, .. } => {
            vec![def_uri.clone()]
        }
        key if key.is_unresolved() || key.is_builtin() => vec![uri.to_string()],
        key => {
            if let Some(def_uri) = key.defining_uri() {
                let mut uris = db.candidate_uris_for_module(def_uri);
                if !uris.iter().any(|u| u == uri) {
                    uris.push(uri.to_string());
                }
                uris
            } else {
                vec![uri.to_string()]
            }
        }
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
            if item.key == occ.key
                && (include_declaration || !item.is_definition)
                && (include_aliases || !item.is_alias)
            {
                locations.push(Location {
                    uri: target_uri.clone(),
                    range: file_doc.line_index.span_to_range(&file_doc.text, item.span),
                });
            }
        }
    }

    Ok(locations)
}

pub fn handle_references(
    db: &mut AnalysisDb,
    params: &ReferenceParams,
    token: &CancellationToken,
) -> Result<Vec<Location>, Cancelled> {
    collect_references(
        db,
        &params.text_document.uri,
        params.position,
        params.context.include_declaration,
        true,
        token,
    )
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

    if matches!(occ.key, SymbolKey::Module { .. }) {
        return Ok(Err((
            ERR_REQUEST_FAILED,
            "renaming module import paths is not supported".to_string(),
        )));
    }

    if occ.is_alias {
        return Ok(Err((
            ERR_REQUEST_FAILED,
            format!("cannot rename local import alias `{}`", occ.name),
        )));
    }

    if occ.key.is_builtin() {
        return Ok(Err((
            ERR_REQUEST_FAILED,
            format!("cannot rename built-in intrinsic `{}`", occ.name),
        )));
    }

    if occ.key.is_unresolved() {
        return Ok(Err((
            ERR_REQUEST_FAILED,
            format!("cannot resolve definition for `{}`", occ.name),
        )));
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

    let locations = collect_references(
        db,
        &params.text_document.uri,
        params.position,
        true,
        false,
        token,
    )?;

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
    let fresh_lsp_diags =
        to_lsp_diagnostics(db, uri, &doc.text, &doc.line_index, &analyzed.diagnostics);

    // 1. Convert compiler `Diagnostic.fixes` for any overlapping diagnostics into LSP CodeActions.
    for (comp_diag, lsp_diag) in analyzed.diagnostics.iter().zip(fresh_lsp_diags.iter()) {
        if comp_diag.fixes.is_empty() {
            continue;
        }
        let overlaps_req = ranges_overlap(lsp_diag.range, params.range)
            || params
                .context
                .diagnostics
                .iter()
                .any(|cd| cd.code == lsp_diag.code && ranges_overlap(cd.range, lsp_diag.range));
        if !overlaps_req {
            continue;
        }
        for fix in &comp_diag.fixes {
            let loc = resolve_diagnostic_location(
                db,
                uri,
                &doc.text,
                &doc.line_index,
                fix.file.as_deref(),
                fix.span,
            );
            let mut changes = HashMap::new();
            changes.insert(
                loc.uri,
                vec![TextEdit {
                    range: loc.range,
                    new_text: fix.replacement.clone(),
                }],
            );
            actions.push(CodeAction {
                title: fix.message.clone(),
                kind: Some("quickfix".to_string()),
                diagnostics: Some(vec![lsp_diag.clone()]),
                is_preferred: Some(fix.applicability == FixApplicability::MachineApplicable),
                edit: Some(WorkspaceEdit {
                    changes: Some(changes),
                }),
            });
        }
    }

    // Use diagnostics from client context if provided, otherwise use fresh analysis diagnostics overlapping range
    let diagnostics: Vec<LspDiagnostic> = if !params.context.diagnostics.is_empty() {
        params.context.diagnostics.clone()
    } else {
        fresh_lsp_diags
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
            // Missing struct field quick fix (`E0217`: struct_field_count_mismatch)
            "E0217" => {
                let start_offset = doc.line_index.position_to_offset(&doc.text, diag.range.start);
                let end_offset = doc.line_index.position_to_offset(&doc.text, diag.range.end);
                if let Some(brace_pos) = doc.text[..end_offset].rfind('}') {
                    let lit_slice = &doc.text[start_offset.min(brace_pos)..brace_pos];
                    let missing_fields: Vec<(String, String)> =
                        if let Some(name) = extract_backticked(&diag.message) {
                            if let Some(sinfo) = analyzed.typed.structs.get(name) {
                                let present = collect_struct_lit_field_names(lit_slice);
                                sinfo
                                    .fields
                                    .iter()
                                    .filter(|(fname, _)| !present.contains(fname.as_str()))
                                    .map(|(fname, fty)| {
                                        (fname.clone(), default_placeholder_for_type(fty))
                                    })
                                    .collect()
                            } else {
                                vec![(name.to_string(), "0".to_string())]
                            }
                        } else {
                            Vec::new()
                        };

                    if !missing_fields.is_empty() {
                        let insert_pos = doc.line_index.offset_to_position(&doc.text, brace_pos);
                        let trimmed_before = lit_slice.trim_end();
                        let needs_leading_comma =
                            !trimmed_before.ends_with('{') && !trimmed_before.ends_with(',');
                        let fields_text: Vec<String> = missing_fields
                            .iter()
                            .map(|(f, v)| format!("{}: {}", f, v))
                            .collect();
                        let new_text = if needs_leading_comma {
                            format!(", {} ", fields_text.join(", "))
                        } else {
                            format!("{} ", fields_text.join(", "))
                        };
                        let title = if missing_fields.len() == 1 {
                            format!("Add missing field `{}`", missing_fields[0].0)
                        } else {
                            format!("Add {} missing fields", missing_fields.len())
                        };
                        let mut changes = HashMap::new();
                        changes.insert(
                            uri.clone(),
                            vec![TextEdit {
                                range: Range::new(insert_pos, insert_pos),
                                new_text,
                            }],
                        );
                        actions.push(CodeAction {
                            title,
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
                        SymbolKey::Struct {
                            module: ModuleScope::Unresolved,
                            name: sym_name.to_string(),
                        }
                    } else {
                        SymbolKey::Function {
                            module: ModuleScope::Unresolved,
                            name: sym_name.to_string(),
                        }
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

    // Precedence: workspace `ichorfmt.toml` > client `FormattingOptions` > `FormatConfig::default()`.
    let mut config_from_file: Option<ichor_fmt::FormatConfig> = None;
    if let Some(doc_path) = uri_to_path(uri) {
        if let Some(cfg_path) = ichor_fmt::find_config_file(&doc_path) {
            if let Ok(cfg) = ichor_fmt::FormatConfig::from_file(&cfg_path) {
                config_from_file = Some(cfg);
            }
        }
    }
    if config_from_file.is_none() {
        for root in &db.workspace_roots {
            if let Some(cfg_path) = ichor_fmt::find_config_file(root) {
                if let Ok(cfg) = ichor_fmt::FormatConfig::from_file(&cfg_path) {
                    config_from_file = Some(cfg);
                    break;
                }
            }
        }
    }

    let config = match config_from_file {
        Some(cfg) => cfg,
        None => {
            let mut cfg = ichor_fmt::FormatConfig::default();
            if let Some(ref opts) = params.options {
                if let Some(ts) = opts.tab_size {
                    let ts_usize = ts as usize;
                    if (1..=16).contains(&ts_usize) {
                        cfg.indent_width = ts_usize;
                    }
                }
            }
            cfg
        }
    };

    let Ok(formatted) = ichor_fmt::format_source_with_config(&doc.text, &config) else {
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

pub fn handle_semantic_tokens_full(
    db: &mut AnalysisDb,
    params: &SemanticTokensParams,
    token: &CancellationToken,
) -> Result<SemanticTokens, Cancelled> {
    if token.is_cancelled() {
        return Err(Cancelled);
    }
    let uri = &params.text_document.uri;
    let Some(analyzed) = db.analyze_file(uri, token)? else {
        return Ok(SemanticTokens { data: Vec::new() });
    };
    let Some(parsed) = db.parsed_file(uri) else {
        return Ok(SemanticTokens { data: Vec::new() });
    };
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(SemanticTokens { data: Vec::new() });
    };

    // Each raw token entry is (line, start_utf16_col, length_utf16, token_type, token_modifiers).
    let mut raw_tokens: Vec<(u32, u32, u32, u32, u32)> = Vec::new();

    // Helper to split a byte span across newlines so every emitted token is single-line (LSP 3.17).
    let mut push_span = |span: Span, tok_type: u32, tok_mods: u32| {
        if span.start >= span.end || span.end > doc.text.len() {
            return;
        }
        let mut cursor = span.start;
        while cursor < span.end {
            let slice = &doc.text[cursor..span.end];
            let seg_len = slice.find('\n').unwrap_or(slice.len());
            let mut seg_end = cursor + seg_len;
            if seg_end > cursor && doc.text.as_bytes()[seg_end - 1] == b'\r' {
                seg_end -= 1;
            }
            if seg_end > cursor {
                let start_pos = doc.line_index.offset_to_position(&doc.text, cursor);
                let end_pos = doc.line_index.offset_to_position(&doc.text, seg_end);
                let utf16_len = end_pos.character.saturating_sub(start_pos.character);
                if utf16_len > 0 {
                    raw_tokens.push((
                        start_pos.line,
                        start_pos.character,
                        utf16_len,
                        tok_type,
                        tok_mods,
                    ));
                }
            }
            cursor += seg_len + 1;
        }
    };

    // 1. Comments via lossless trivia scanner
    for trivia in ichor_fmt::scan_trivia(&doc.text, 0, doc.text.len()) {
        if matches!(
            trivia.kind,
            ichor_fmt::TriviaKind::LineComment
                | ichor_fmt::TriviaKind::DocComment
                | ichor_fmt::TriviaKind::BlockComment
        ) {
            push_span(trivia.span, SEM_TYPE_COMMENT, 0);
        }
    }

    // 2. Lexer tokens enriched with semantic index occurrences
    for tok in &parsed.tokens {
        if token.is_cancelled() {
            return Err(Cancelled);
        }
        match &tok.kind {
            TokenKind::Fn
            | TokenKind::Async
            | TokenKind::Await
            | TokenKind::Struct
            | TokenKind::Enum
            | TokenKind::Trait
            | TokenKind::Impl
            | TokenKind::Effect
            | TokenKind::Type
            | TokenKind::Mod
            | TokenKind::Use
            | TokenKind::Import
            | TokenKind::Pub
            | TokenKind::Pkg
            | TokenKind::Super
            | TokenKind::Let
            | TokenKind::Mut
            | TokenKind::Move
            | TokenKind::View
            | TokenKind::If
            | TokenKind::Else
            | TokenKind::While
            | TokenKind::For
            | TokenKind::In
            | TokenKind::Loop
            | TokenKind::Match
            | TokenKind::Return
            | TokenKind::Break
            | TokenKind::Continue
            | TokenKind::Provide
            | TokenKind::Try
            | TokenKind::Catch
            | TokenKind::Fails
            | TokenKind::Needs
            | TokenKind::Where
            | TokenKind::True
            | TokenKind::False
            | TokenKind::As
            | TokenKind::Unsafe
            | TokenKind::Extern
            | TokenKind::Static
            | TokenKind::Const => {
                push_span(tok.span, SEM_TYPE_KEYWORD, 0);
            }
            TokenKind::IntLit(_) | TokenKind::FloatLit(_) => {
                push_span(tok.span, SEM_TYPE_NUMBER, 0);
            }
            TokenKind::CharLit(_)
            | TokenKind::StringLit(_)
            | TokenKind::InterpStart(_)
            | TokenKind::InterpMid(_)
            | TokenKind::InterpEnd(_) => {
                push_span(tok.span, SEM_TYPE_STRING, 0);
            }
            TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Percent
            | TokenKind::Eq
            | TokenKind::EqEq
            | TokenKind::Bang
            | TokenKind::BangEq
            | TokenKind::Lt
            | TokenKind::Le
            | TokenKind::Gt
            | TokenKind::Ge
            | TokenKind::Amp
            | TokenKind::AmpAmp
            | TokenKind::Pipe
            | TokenKind::PipePipe
            | TokenKind::Caret
            | TokenKind::Tilde
            | TokenKind::Shl
            | TokenKind::Shr
            | TokenKind::PlusEq
            | TokenKind::MinusEq
            | TokenKind::StarEq
            | TokenKind::SlashEq
            | TokenKind::PercentEq
            | TokenKind::Arrow
            | TokenKind::FatArrow
            | TokenKind::Question
            | TokenKind::DotDot
            | TokenKind::DotDotEq => {
                push_span(tok.span, SEM_TYPE_OPERATOR, 0);
            }
            TokenKind::Ident(name) => {
                let classified = if let Some(occ) = analyzed.index.occurrence_at(tok.span.start) {
                    if occ.span.start <= tok.span.start && tok.span.end <= occ.span.end {
                        let mut mods = if occ.is_definition {
                            SEM_MOD_DECLARATION
                        } else {
                            0
                        };
                        let ty = match &occ.key {
                            SymbolKey::Module { .. } => SEM_TYPE_NAMESPACE,
                            SymbolKey::Struct { .. } => SEM_TYPE_STRUCT,
                            SymbolKey::Enum { .. } => SEM_TYPE_ENUM,
                            SymbolKey::EnumVariant { .. } => SEM_TYPE_ENUM_MEMBER,
                            SymbolKey::Trait { .. } | SymbolKey::Effect { .. } => {
                                SEM_TYPE_INTERFACE
                            }
                            SymbolKey::TypeAlias { .. } => SEM_TYPE_TYPE,
                            SymbolKey::Function {
                                module,
                                name: fname,
                            } => {
                                if module.is_builtin() || builtin_signature(fname).is_some() {
                                    mods |= SEM_MOD_DEFAULT_LIBRARY;
                                }
                                SEM_TYPE_FUNCTION
                            }
                            SymbolKey::Method { .. }
                            | SymbolKey::TraitMethod { .. }
                            | SymbolKey::EffectOp { .. } => SEM_TYPE_METHOD,
                            SymbolKey::Field { .. } => SEM_TYPE_PROPERTY,
                            SymbolKey::Param { .. } => SEM_TYPE_PARAMETER,
                            SymbolKey::Const { .. } => {
                                mods |= SEM_MOD_READONLY;
                                SEM_TYPE_VARIABLE
                            }
                            SymbolKey::Local { .. } | SymbolKey::Static { .. } => SEM_TYPE_VARIABLE,
                            SymbolKey::Impl { .. } => SEM_TYPE_TYPE,
                        };
                        Some((ty, mods))
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some((ty, mods)) = classified {
                    push_span(tok.span, ty, mods);
                } else if name == "self" || name == "Self" {
                    push_span(tok.span, SEM_TYPE_KEYWORD, 0);
                } else if ALL_PRIMITIVE_TYPES.contains(&name.as_str()) {
                    push_span(tok.span, SEM_TYPE_TYPE, SEM_MOD_DEFAULT_LIBRARY);
                } else if builtin_signature(name).is_some() {
                    push_span(tok.span, SEM_TYPE_FUNCTION, SEM_MOD_DEFAULT_LIBRARY);
                }
            }
            _ => {}
        }
    }

    // Sort by (line, start_col) and deduplicate overlapping spans
    raw_tokens.sort_by_key(|t| (t.0, t.1));
    let mut data = Vec::with_capacity(raw_tokens.len() * 5);
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;
    let mut last_end: Option<(u32, u32)> = None;

    for (line, start, len, tok_type, tok_mods) in raw_tokens {
        if let Some((le_line, le_col)) = last_end {
            if line == le_line && start < le_col {
                continue;
            }
        }
        let delta_line = line - prev_line;
        let delta_start = if delta_line == 0 {
            start - prev_start
        } else {
            start
        };
        data.push(delta_line);
        data.push(delta_start);
        data.push(len);
        data.push(tok_type);
        data.push(tok_mods);
        prev_line = line;
        prev_start = start;
        last_end = Some((line, start + len));
    }

    Ok(SemanticTokens { data })
}

pub fn handle_inlay_hint(
    db: &mut AnalysisDb,
    params: &InlayHintParams,
    token: &CancellationToken,
) -> Result<Vec<InlayHint>, Cancelled> {
    if token.is_cancelled() {
        return Err(Cancelled);
    }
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

    let mut hints = Vec::new();
    for item in &parsed.program.items {
        if token.is_cancelled() {
            return Err(Cancelled);
        }
        collect_item_inlay_hints(
            item,
            &parsed.tokens,
            &analyzed.typed,
            &doc,
            params.range,
            &mut hints,
        );
    }
    hints.sort_by_key(|h| h.position);
    Ok(hints)
}

fn collect_item_inlay_hints(
    item: &Item,
    tokens: &[ichor_lexer::Token],
    typed: &ichor_typeck::TypedProgram,
    doc: &DocumentState,
    req_range: Range,
    out: &mut Vec<InlayHint>,
) {
    match item {
        Item::Function(f) => {
            collect_block_inlay_hints(&f.body, tokens, typed, doc, req_range, out);
        }
        Item::Impl(imp) => {
            for m in &imp.methods {
                collect_block_inlay_hints(&m.body, tokens, typed, doc, req_range, out);
            }
        }
        Item::Mod(m) => {
            if let Some(sub_items) = &m.items {
                for sub in sub_items {
                    collect_item_inlay_hints(sub, tokens, typed, doc, req_range, out);
                }
            }
        }
        _ => {}
    }
}

fn collect_block_inlay_hints(
    block: &Block,
    tokens: &[ichor_lexer::Token],
    typed: &ichor_typeck::TypedProgram,
    doc: &DocumentState,
    req_range: Range,
    out: &mut Vec<InlayHint>,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let { name, ty, init, .. } => {
                if ty.is_none() {
                    if let Some(inferred) = typed.expr_types.get(&init.key()) {
                        if !inferred.is_error() {
                            let name_span = find_ident_span_in(
                                tokens,
                                name,
                                Span::new(stmt.span.start, init.span.start.max(stmt.span.start)),
                            );
                            let pos = doc.line_index.offset_to_position(&doc.text, name_span.end);
                            if pos >= req_range.start && pos <= req_range.end {
                                out.push(InlayHint {
                                    position: pos,
                                    label: format!(": {}", inferred),
                                    kind: Some(INLAY_HINT_KIND_TYPE),
                                    padding_left: Some(false),
                                    padding_right: Some(false),
                                });
                            }
                        }
                    }
                }
                collect_expr_inlay_hints(init, tokens, typed, doc, req_range, out);
            }
            StmtKind::LetPat { init, .. } => {
                collect_expr_inlay_hints(init, tokens, typed, doc, req_range, out);
            }
            StmtKind::Assign { target, value } => {
                collect_expr_inlay_hints(target, tokens, typed, doc, req_range, out);
                collect_expr_inlay_hints(value, tokens, typed, doc, req_range, out);
            }
            StmtKind::Expr(e) => {
                collect_expr_inlay_hints(e, tokens, typed, doc, req_range, out);
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                collect_expr_inlay_hints(cond, tokens, typed, doc, req_range, out);
                collect_block_inlay_hints(then_block, tokens, typed, doc, req_range, out);
                if let Some(eb) = else_block {
                    collect_block_inlay_hints(eb, tokens, typed, doc, req_range, out);
                }
            }
            StmtKind::While { cond, body } => {
                collect_expr_inlay_hints(cond, tokens, typed, doc, req_range, out);
                collect_block_inlay_hints(body, tokens, typed, doc, req_range, out);
            }
            StmtKind::For { iter, body, .. } => {
                collect_expr_inlay_hints(iter, tokens, typed, doc, req_range, out);
                collect_block_inlay_hints(body, tokens, typed, doc, req_range, out);
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => {
                collect_block_inlay_hints(body, tokens, typed, doc, req_range, out);
            }
            StmtKind::Return(opt) | StmtKind::BreakVal(opt) => {
                if let Some(e) = opt {
                    collect_expr_inlay_hints(e, tokens, typed, doc, req_range, out);
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
        }
    }
    if let Some(tail) = &block.tail_expr {
        collect_expr_inlay_hints(tail, tokens, typed, doc, req_range, out);
    }
}

fn collect_expr_inlay_hints(
    expr: &Expr,
    tokens: &[ichor_lexer::Token],
    typed: &ichor_typeck::TypedProgram,
    doc: &DocumentState,
    req_range: Range,
    out: &mut Vec<InlayHint>,
) {
    match &expr.kind {
        ExprKind::Call { callee, args, .. } => {
            if let Some(sig) = typed.functions.get(callee) {
                emit_call_param_hints(&sig.params, args, doc, req_range, out);
            }
            for a in args {
                collect_expr_inlay_hints(a, tokens, typed, doc, req_range, out);
            }
        }
        ExprKind::PathCall { path, args, .. } => {
            if let Some(tail) = path.last() {
                if let Some(sig) = typed.functions.get(tail) {
                    emit_call_param_hints(&sig.params, args, doc, req_range, out);
                }
            }
            for a in args {
                collect_expr_inlay_hints(a, tokens, typed, doc, req_range, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            collect_expr_inlay_hints(receiver, tokens, typed, doc, req_range, out);
            for a in args {
                collect_expr_inlay_hints(a, tokens, typed, doc, req_range, out);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            collect_expr_inlay_hints(callee, tokens, typed, doc, req_range, out);
            for a in args {
                collect_expr_inlay_hints(a, tokens, typed, doc, req_range, out);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_expr_inlay_hints(lhs, tokens, typed, doc, req_range, out);
            collect_expr_inlay_hints(rhs, tokens, typed, doc, req_range, out);
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Borrow { expr: inner, .. }
        | ExprKind::Deref(inner)
        | ExprKind::TryOp(inner)
        | ExprKind::Await(inner)
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::FieldAccess { base: inner, .. }
        | ExprKind::TupleIndex { base: inner, .. } => {
            collect_expr_inlay_hints(inner, tokens, typed, doc, req_range, out);
        }
        ExprKind::Index { base, index } => {
            collect_expr_inlay_hints(base, tokens, typed, doc, req_range, out);
            collect_expr_inlay_hints(index, tokens, typed, doc, req_range, out);
        }
        ExprKind::Range { start, end, .. } => {
            collect_expr_inlay_hints(start, tokens, typed, doc, req_range, out);
            collect_expr_inlay_hints(end, tokens, typed, doc, req_range, out);
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, fval) in fields {
                collect_expr_inlay_hints(fval, tokens, typed, doc, req_range, out);
            }
        }
        ExprKind::ArrayLit(es) | ExprKind::Tuple(es) => {
            for e in es {
                collect_expr_inlay_hints(e, tokens, typed, doc, req_range, out);
            }
        }
        ExprKind::UnsafeBlock(b) => {
            collect_block_inlay_hints(b, tokens, typed, doc, req_range, out);
        }
        ExprKind::Closure { body, .. } => {
            collect_expr_inlay_hints(body, tokens, typed, doc, req_range, out);
        }
        _ => {}
    }
}

fn emit_call_param_hints(
    params: &[(String, bool, Type)],
    args: &[Expr],
    doc: &DocumentState,
    req_range: Range,
    out: &mut Vec<InlayHint>,
) {
    for (arg, (pname, _, _)) in args.iter().zip(params.iter()) {
        if pname.is_empty() || pname == "_" {
            continue;
        }
        if let ExprKind::Ident(ref arg_ident) = arg.kind {
            if arg_ident == pname {
                continue;
            }
        }
        let pos = doc.line_index.offset_to_position(&doc.text, arg.span.start);
        if pos >= req_range.start && pos <= req_range.end {
            out.push(InlayHint {
                position: pos,
                label: format!("{}:", pname),
                kind: Some(INLAY_HINT_KIND_PARAMETER),
                padding_left: Some(false),
                padding_right: Some(true),
            });
        }
    }
}

pub fn handle_signature_help(
    db: &mut AnalysisDb,
    params: &TextDocumentPositionParams,
    token: &CancellationToken,
) -> Result<Option<SignatureHelp>, Cancelled> {
    if token.is_cancelled() {
        return Err(Cancelled);
    }
    let uri = &params.text_document.uri;
    let Some(analyzed) = db.analyze_file(uri, token)? else {
        return Ok(None);
    };
    let Some(doc) = db.get_document(uri).cloned() else {
        return Ok(None);
    };
    let offset = doc.line_index.position_to_offset(&doc.text, params.position);

    let Some((open_paren_offset, active_param)) = find_enclosing_call_paren(&doc.text[..offset])
    else {
        return Ok(None);
    };

    let before_paren = doc.text[..open_paren_offset].trim_end();
    // Skip optional turbofish / generic args like `foo::<i64>(`
    let before_generics = strip_trailing_generics(before_paren).trim_end();
    let (callee_name, prefix_before_callee) = split_trailing_ident(before_generics);
    if callee_name.is_empty() {
        return Ok(None);
    }

    let callee_start = before_generics.len().saturating_sub(callee_name.len());
    let is_dot_call = prefix_before_callee.trim_end().ends_with('.');

    // Prefer module-qualified resolution from the indexed symbol occurrence at the callee site.
    if let Some(occ) = analyzed.index.occurrence_at(callee_start).cloned() {
        match &occ.key {
            SymbolKey::Function {
                module: ModuleScope::Builtin,
                name: fname,
            } => {
                if let Some((sig, docs)) = builtin_signature(fname) {
                    return Ok(Some(build_signature_help_from_label(
                        sig,
                        Some(docs),
                        active_param,
                        false,
                    )));
                }
            }
            SymbolKey::Function { .. } | SymbolKey::Method { .. } if !occ.key.is_unresolved() => {
                if let Some(def) = db.find_definition(uri, &occ.key, token)? {
                    return Ok(Some(build_signature_help_from_label(
                        &def.detail,
                        None,
                        active_param,
                        is_dot_call,
                    )));
                }
            }
            _ => {}
        }
    }

    // Case 1: Dot-method call `recv.method(`
    if let Some(before_dot) = prefix_before_callee.trim_end().strip_suffix('.') {
        let (recv_ident, _) = split_trailing_ident(before_dot.trim_end());
        if !recv_ident.is_empty() {
            let locals = analyzed.index.visible_locals_at(open_paren_offset);
            let recv_struct = locals
                .iter()
                .find(|b| b.name == recv_ident)
                .and_then(|b| b.ty.as_ref())
                .and_then(unwrap_struct_name)
                .map(str::to_string)
                .or_else(|| {
                    analyzed
                        .typed
                        .functions
                        .get(recv_ident)
                        .and_then(|sig| unwrap_struct_name(&sig.return_type))
                        .map(str::to_string)
                });
            if let Some(sname) = recv_struct {
                for mdef in db.find_methods_for_type(uri, &sname, token)? {
                    if mdef.name == callee_name {
                        return Ok(Some(build_signature_help_from_label(
                            &mdef.detail,
                            None,
                            active_param,
                            true,
                        )));
                    }
                }
            }
        }
        return Ok(None);
    }

    // Case 2: Path call `head::tail(` (mid-edit fallback when AST has no Call/PathCall node)
    if let Some(before_colons) = prefix_before_callee.trim_end().strip_suffix("::") {
        let (head, _) = split_trailing_ident(before_colons.trim_end());
        if !head.is_empty() {
            // Check if `head` is an imported module qualifier
            let mut matched_mod_uri: Option<String> = None;
            for (imp_path, target_uri) in &analyzed.resolved_imports {
                if imp_path.last().map(String::as_str) == Some(head) {
                    matched_mod_uri = Some(target_uri.clone());
                    break;
                }
            }
            if let Some(target_uri) = matched_mod_uri {
                let qkey = SymbolKey::Function {
                    module: ModuleScope::file_root(target_uri),
                    name: callee_name.to_string(),
                };
                if let Some(def) = db.find_definition(uri, &qkey, token)? {
                    return Ok(Some(build_signature_help_from_label(
                        &def.detail,
                        None,
                        active_param,
                        false,
                    )));
                }
            }
            // Check if `head` is a local inline `mod`
            let inline_key = SymbolKey::Function {
                module: ModuleScope::file_mod(uri.to_string(), vec![head.to_string()]),
                name: callee_name.to_string(),
            };
            if let Some(def) = db.find_definition(uri, &inline_key, token)? {
                return Ok(Some(build_signature_help_from_label(
                    &def.detail,
                    None,
                    active_param,
                    false,
                )));
            }
            // Otherwise check associated methods on a struct
            if analyzed.typed.structs.contains_key(head) {
                for mdef in db.find_methods_for_type(uri, head, token)? {
                    if mdef.name == callee_name {
                        return Ok(Some(build_signature_help_from_label(
                            &mdef.detail,
                            None,
                            active_param,
                            false,
                        )));
                    }
                }
            }
        }
    }

    // Case 3: Function call (bare `foo(` or module-qualified `mod::foo(`)
    if let Some(sig) = analyzed.typed.functions.get(callee_name) {
        let param_labels: Vec<String> = sig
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
        let label = format!(
            "fn {}({}) -> {}",
            sig.name,
            param_labels.join(", "),
            sig.return_type
        );
        let parameters: Vec<ParameterInformation> = param_labels
            .into_iter()
            .map(|p| ParameterInformation {
                label: p,
                documentation: None,
            })
            .collect();
        let clamped_active = if parameters.is_empty() {
            0
        } else {
            active_param.min((parameters.len() - 1) as u32)
        };
        return Ok(Some(SignatureHelp {
            signatures: vec![SignatureInformation {
                label,
                documentation: None,
                parameters: Some(parameters),
                active_parameter: Some(clamped_active),
            }],
            active_signature: Some(0),
            active_parameter: Some(clamped_active),
        }));
    }

    if let Some((sig, docs)) = builtin_signature(callee_name) {
        return Ok(Some(build_signature_help_from_label(
            sig,
            Some(docs),
            active_param,
            false,
        )));
    }

    if let Some(def) = db.find_definition(
        uri,
        &SymbolKey::Function {
            module: ModuleScope::Unresolved,
            name: callee_name.to_string(),
        },
        token,
    )? {
        return Ok(Some(build_signature_help_from_label(
            &def.detail,
            None,
            active_param,
            false,
        )));
    }

    Ok(None)
}

/// Scans backward from the end of `prefix` to find the innermost unclosed `(`
/// and counts top-level commas after it.
fn find_enclosing_call_paren(prefix: &str) -> Option<(usize, u32)> {
    let bytes = prefix.as_bytes();
    let mut i = bytes.len();
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut commas = 0u32;

    while i > 0 {
        i -= 1;
        let b = bytes[i];
        match b {
            b'"' => {
                // Skip string literal backward
                while i > 0 {
                    i -= 1;
                    if bytes[i] == b'"' {
                        let mut bs = 0usize;
                        let mut j = i;
                        while j > 0 && bytes[j - 1] == b'\\' {
                            bs += 1;
                            j -= 1;
                        }
                        if bs.is_multiple_of(2) {
                            break;
                        }
                    }
                }
            }
            b')' => paren_depth += 1,
            b'(' => {
                if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 {
                    return Some((i, commas));
                }
                paren_depth = paren_depth.saturating_sub(1);
            }
            b']' => bracket_depth += 1,
            b'[' => bracket_depth = bracket_depth.saturating_sub(1),
            b'}' => brace_depth += 1,
            b'{' => {
                if brace_depth == 0 {
                    // Reached enclosing block boundary without finding an open call paren
                    return None;
                }
                brace_depth -= 1;
            }
            b',' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                commas += 1;
            }
            b';' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                return None;
            }
            _ => {}
        }
    }
    None
}

fn strip_trailing_generics(s: &str) -> &str {
    if !s.ends_with('>') {
        return s;
    }
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b'>' => depth += 1,
            b'<' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let before = &s[..i];
                    return before.strip_suffix("::").unwrap_or(before);
                }
            }
            _ => {}
        }
    }
    s
}

fn build_signature_help_from_label(
    label: &str,
    docs: Option<&str>,
    active_param: u32,
    skip_self_param: bool,
) -> SignatureHelp {
    let params_list = extract_params_from_signature_label(label, skip_self_param);
    let parameters: Vec<ParameterInformation> = params_list
        .into_iter()
        .map(|p| ParameterInformation {
            label: p,
            documentation: None,
        })
        .collect();
    let clamped_active = if parameters.is_empty() {
        0
    } else {
        active_param.min((parameters.len() - 1) as u32)
    };
    let documentation = docs.map(|d| MarkupContent {
        kind: "markdown".to_string(),
        value: d.to_string(),
    });
    SignatureHelp {
        signatures: vec![SignatureInformation {
            label: label.to_string(),
            documentation,
            parameters: Some(parameters),
            active_parameter: Some(clamped_active),
        }],
        active_signature: Some(0),
        active_parameter: Some(clamped_active),
    }
}

fn extract_params_from_signature_label(label: &str, skip_self_param: bool) -> Vec<String> {
    let Some(open) = label.find('(') else {
        return Vec::new();
    };
    let mut depth = 0usize;
    let mut close = None;
    for (idx, ch) in label[open..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close_idx) = close else {
        return Vec::new();
    };
    let inner = label[open + 1..close_idx].trim();
    if inner.is_empty() {
        return Vec::new();
    }

    // Split top-level commas respecting `<...>` and `(...)`
    let mut parts = Vec::new();
    let mut angle = 0usize;
    let mut paren = 0usize;
    let mut start = 0usize;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '<' => angle += 1,
            '>' => angle = angle.saturating_sub(1),
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            ',' if angle == 0 && paren == 0 => {
                let seg = inner[start..idx].trim();
                if !seg.is_empty() {
                    parts.push(seg.to_string());
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        parts.push(tail.to_string());
    }

    if skip_self_param {
        if let Some(first) = parts.first() {
            let t = first.trim();
            if t == "self" || t == "&self" || t == "&mut self" || t == "mut self" {
                parts.remove(0);
            }
        }
    }
    parts
}

fn collect_struct_lit_field_names(lit_slice: &str) -> std::collections::HashSet<&str> {
    let mut present = std::collections::HashSet::new();
    let Some(open_brace) = lit_slice.find('{') else {
        return present;
    };
    let body = &lit_slice[open_brace + 1..];
    let mut depth = 0usize;
    let mut start = 0usize;
    let bytes = body.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                if let Some(name) = extract_field_name(&body[start..i]) {
                    present.insert(name);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if let Some(name) = extract_field_name(&body[start..]) {
        present.insert(name);
    }
    present
}

fn extract_field_name(entry: &str) -> Option<&str> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return None;
    }
    let name = trimmed.split(':').next()?.trim();
    if !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        Some(name)
    } else {
        None
    }
}

fn default_placeholder_for_type(ty: &Type) -> String {
    match ty {
        Type::Bool => "false".to_string(),
        Type::F32 | Type::F64 => "0.0".to_string(),
        Type::Str => "\"\"".to_string(),
        Type::Char => "' '".to_string(),
        Type::Unit => "()".to_string(),
        _ => "0".to_string(),
    }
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
