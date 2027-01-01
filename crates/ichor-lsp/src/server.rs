use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde_json::Value;

use crate::db::{AnalysisDb, CancellationToken, Cancelled};
use crate::handlers;
use crate::protocol::*;
use crate::text::{apply_content_changes, uri_to_path};

/// Sans-I/O LSP 3.17 server state machine decoupled from stdio transport.
/// Deterministic unit tests can feed JSON-RPC `Message`s directly and inspect outputs.
pub struct LspServer {
    pub db: AnalysisDb,
    pub initialized: bool,
    pub shutdown_requested: bool,
    pub should_exit: bool,
    cancelled_ids: HashSet<RequestId>,
    active_tokens: HashMap<RequestId, CancellationToken>,
}

impl Default for LspServer {
    fn default() -> Self {
        Self::new()
    }
}

impl LspServer {
    pub fn new() -> Self {
        Self {
            db: AnalysisDb::new(),
            initialized: false,
            shutdown_requested: false,
            should_exit: false,
            cancelled_ids: HashSet::new(),
            active_tokens: HashMap::new(),
        }
    }

    /// Marks `id` as cancelled and triggers any active `CancellationToken` for it.
    pub fn cancel_request(&mut self, id: RequestId) {
        if let Some(tok) = self.active_tokens.get(&id) {
            tok.cancel();
        }
        self.cancelled_ids.insert(id);
    }

    /// Processes a batch of queued messages, applying any `$/cancelRequest` notifications first
    /// so superseded or cancelled requests are preempted immediately.
    pub fn handle_batch(&mut self, messages: Vec<Message>) -> Vec<Message> {
        let mut remaining = Vec::with_capacity(messages.len());
        for msg in messages {
            if let Message::Notification(ref n) = msg {
                if n.method == "$/cancelRequest" {
                    if let Some(params) = &n.params {
                        if let Ok(cp) = serde_json::from_value::<CancelParams>(params.clone()) {
                            self.cancel_request(cp.id);
                        }
                    }
                    continue;
                }
            }
            remaining.push(msg);
        }

        let mut outputs = Vec::new();
        for msg in remaining {
            outputs.extend(self.handle_message(msg));
        }
        outputs
    }

    /// Processes a single JSON-RPC message synchronously and returns outgoing responses/notifications.
    pub fn handle_message(&mut self, msg: Message) -> Vec<Message> {
        self.handle_message_with_token(msg, CancellationToken::new(), None)
    }

    /// Processes a single JSON-RPC message with an explicit `CancellationToken` and optional
    /// expected workspace revision (if `expected_revision` is `Some(r)` and `r != db.revision`,
    /// the request is preempted with `ERR_CONTENT_MODIFIED`).
    pub fn handle_message_with_token(
        &mut self,
        msg: Message,
        token: CancellationToken,
        expected_revision: Option<u64>,
    ) -> Vec<Message> {
        match msg {
            Message::Notification(notif) => self.handle_notification(notif),
            Message::Request(req) => {
                if self.cancelled_ids.remove(&req.id) || token.is_cancelled() {
                    return vec![Message::Response(Response::err(
                        req.id,
                        ERR_REQUEST_CANCELLED,
                        "request was cancelled",
                    ))];
                }
                if let Some(rev) = expected_revision {
                    if rev != self.db.revision {
                        return vec![Message::Response(Response::err(
                            req.id,
                            ERR_CONTENT_MODIFIED,
                            "workspace content modified; stale request preempted",
                        ))];
                    }
                }
                self.active_tokens.insert(req.id.clone(), token.clone());
                let resp = self.handle_request(req.clone(), &token);
                self.active_tokens.remove(&req.id);
                vec![Message::Response(resp)]
            }
            Message::Response(_) => Vec::new(),
        }
    }

    fn handle_notification(&mut self, notif: Notification) -> Vec<Message> {
        match notif.method.as_str() {
            "initialized" => {
                self.initialized = true;
                Vec::new()
            }
            "exit" => {
                self.should_exit = true;
                Vec::new()
            }
            "$/cancelRequest" => {
                if let Some(params) = notif.params {
                    if let Ok(cp) = serde_json::from_value::<CancelParams>(params) {
                        self.cancel_request(cp.id);
                    }
                }
                Vec::new()
            }
            "textDocument/didOpen" => {
                let Some(params) = notif.params else {
                    return Vec::new();
                };
                let Ok(p) = serde_json::from_value::<DidOpenTextDocumentParams>(params) else {
                    return Vec::new();
                };
                let uri = p.text_document.uri.clone();
                self.db
                    .open_document(uri.clone(), p.text_document.version, p.text_document.text);
                self.publish_diagnostics_for(&uri)
            }
            "textDocument/didChange" => {
                let Some(params) = notif.params else {
                    return Vec::new();
                };
                let Ok(p) = serde_json::from_value::<DidChangeTextDocumentParams>(params) else {
                    return Vec::new();
                };
                let uri = p.text_document.uri.clone();
                let mut text = self
                    .db
                    .get_document(&uri)
                    .map(|d| d.text.clone())
                    .unwrap_or_default();
                apply_content_changes(&mut text, &p.content_changes);
                self.db
                    .update_document(&uri, p.text_document.version, text);
                self.publish_diagnostics_for(&uri)
            }
            "textDocument/didSave" => {
                let Some(params) = notif.params else {
                    return Vec::new();
                };
                let Ok(p) = serde_json::from_value::<DidSaveTextDocumentParams>(params) else {
                    return Vec::new();
                };
                let uri = p.text_document.uri.clone();
                if let Some(text) = p.text {
                    let ver = self
                        .db
                        .get_document(&uri)
                        .and_then(|d| d.version)
                        .unwrap_or(0);
                    self.db.update_document(&uri, ver, text);
                }
                self.publish_diagnostics_for(&uri)
            }
            "textDocument/didClose" => {
                let Some(params) = notif.params else {
                    return Vec::new();
                };
                let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(params) else {
                    return Vec::new();
                };
                self.db.close_document(&p.text_document.uri);
                // Clear diagnostics for closed document
                vec![Message::Notification(Notification::new(
                    "textDocument/publishDiagnostics",
                    serde_json::to_value(PublishDiagnosticsParams {
                        uri: p.text_document.uri,
                        version: None,
                        diagnostics: Vec::new(),
                    })
                    .unwrap_or(Value::Null),
                ))]
            }
            "workspace/didChangeWatchedFiles" => {
                let Some(params) = notif.params else {
                    return Vec::new();
                };
                let Ok(p) = serde_json::from_value::<DidChangeWatchedFilesParams>(params) else {
                    return Vec::new();
                };
                let mut invalidated = false;
                for change in &p.changes {
                    if self.db.handle_watched_file_change(&change.uri, change.typ) {
                        invalidated = true;
                    }
                }
                if !invalidated {
                    return Vec::new();
                }
                let open_uris: Vec<String> = self
                    .db
                    .documents
                    .iter()
                    .filter(|(_, d)| d.is_open)
                    .map(|(u, _)| u.clone())
                    .collect();
                let mut out = Vec::new();
                for open_uri in open_uris {
                    out.extend(self.publish_diagnostics_for(&open_uri));
                }
                out
            }
            _ => Vec::new(),
        }
    }

    fn publish_diagnostics_for(&mut self, uri: &str) -> Vec<Message> {
        let token = CancellationToken::new();
        let Ok(Some(analyzed)) = self.db.analyze_file(uri, &token) else {
            return Vec::new();
        };
        let Some(doc) = self.db.get_document(uri).cloned() else {
            return Vec::new();
        };
        let diags = handlers::to_lsp_diagnostics(
            &mut self.db,
            uri,
            &doc.text,
            &doc.line_index,
            &analyzed.diagnostics,
        );
        let params = PublishDiagnosticsParams {
            uri: uri.to_string(),
            version: doc.version,
            diagnostics: diags,
        };
        vec![Message::Notification(Notification::new(
            "textDocument/publishDiagnostics",
            serde_json::to_value(params).unwrap_or(Value::Null),
        ))]
    }

    fn handle_request(&mut self, req: Request, token: &CancellationToken) -> Response {
        if !self.initialized && req.method != "initialize" && req.method != "shutdown" {
            // Allow requests right after `initialize` even if client hasn't sent `initialized` yet,
            // except before `initialize` was ever called.
            if self.db.workspace_roots.is_empty() && self.db.documents.is_empty() {
                return Response::err(
                    req.id,
                    ERR_SERVER_NOT_INITIALIZED,
                    "server not initialized",
                );
            }
        }

        match req.method.as_str() {
            "initialize" => {
                let init_params: InitializeParams = req
                    .params
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let mut roots: Vec<PathBuf> = Vec::new();
                if let Some(folders) = init_params.workspace_folders {
                    for f in folders {
                        if let Some(p) = uri_to_path(&f.uri) {
                            roots.push(p);
                        }
                    }
                }
                if roots.is_empty() {
                    if let Some(root_uri) = init_params.root_uri {
                        if let Some(p) = uri_to_path(&root_uri) {
                            roots.push(p);
                        }
                    } else if let Some(root_path) = init_params.root_path {
                        roots.push(PathBuf::from(root_path));
                    }
                }
                if !roots.is_empty() {
                    self.db.set_workspace_roots(roots);
                }
                self.initialized = true;
                Response::ok(req.id, initialize_result())
            }
            "shutdown" => {
                self.shutdown_requested = true;
                Response::ok(req.id, Value::Null)
            }
            "textDocument/hover" => {
                let Ok(params) = parse_params::<TextDocumentPositionParams>(req.params) else {
                    return Response::err(req.id, ERR_INVALID_PARAMS, "invalid hover params");
                };
                match handlers::handle_hover(&mut self.db, &params, token) {
                    Ok(Some(hover)) => Response::ok(req.id, serde_json::to_value(hover).unwrap()),
                    Ok(None) => Response::ok(req.id, Value::Null),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/definition" => {
                let Ok(params) = parse_params::<TextDocumentPositionParams>(req.params) else {
                    return Response::err(req.id, ERR_INVALID_PARAMS, "invalid definition params");
                };
                match handlers::handle_definition(&mut self.db, &params, token) {
                    Ok(Some(loc)) => Response::ok(req.id, serde_json::to_value(loc).unwrap()),
                    Ok(None) => Response::ok(req.id, Value::Null),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/documentSymbol" => {
                let Ok(params) = parse_params::<DocumentSymbolParams>(req.params) else {
                    return Response::err(
                        req.id,
                        ERR_INVALID_PARAMS,
                        "invalid documentSymbol params",
                    );
                };
                match handlers::handle_document_symbol(&mut self.db, &params, token) {
                    Ok(syms) => Response::ok(req.id, serde_json::to_value(syms).unwrap()),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "workspace/symbol" => {
                let Ok(params) = parse_params::<WorkspaceSymbolParams>(req.params) else {
                    return Response::err(
                        req.id,
                        ERR_INVALID_PARAMS,
                        "invalid workspace/symbol params",
                    );
                };
                match handlers::handle_workspace_symbol(&mut self.db, &params, token) {
                    Ok(syms) => Response::ok(req.id, serde_json::to_value(syms).unwrap()),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/foldingRange" => {
                let Ok(params) = parse_params::<FoldingRangeParams>(req.params) else {
                    return Response::err(
                        req.id,
                        ERR_INVALID_PARAMS,
                        "invalid foldingRange params",
                    );
                };
                match handlers::handle_folding_range(&mut self.db, &params, token) {
                    Ok(ranges) => Response::ok(req.id, serde_json::to_value(ranges).unwrap()),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/completion" => {
                let Ok(params) = parse_params::<TextDocumentPositionParams>(req.params) else {
                    return Response::err(req.id, ERR_INVALID_PARAMS, "invalid completion params");
                };
                match handlers::handle_completion(&mut self.db, &params, token) {
                    Ok(list) => Response::ok(req.id, serde_json::to_value(list).unwrap()),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/references" => {
                let Ok(params) = parse_params::<ReferenceParams>(req.params) else {
                    return Response::err(req.id, ERR_INVALID_PARAMS, "invalid references params");
                };
                match handlers::handle_references(&mut self.db, &params, token) {
                    Ok(locs) => Response::ok(req.id, serde_json::to_value(locs).unwrap()),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/prepareRename" => {
                let Ok(params) = parse_params::<TextDocumentPositionParams>(req.params) else {
                    return Response::err(
                        req.id,
                        ERR_INVALID_PARAMS,
                        "invalid prepareRename params",
                    );
                };
                match handlers::handle_prepare_rename(&mut self.db, &params, token) {
                    Ok(Ok(res)) => Response::ok(req.id, serde_json::to_value(res).unwrap()),
                    Ok(Err((code, msg))) => Response::err(req.id, code, msg),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/rename" => {
                let Ok(params) = parse_params::<RenameParams>(req.params) else {
                    return Response::err(req.id, ERR_INVALID_PARAMS, "invalid rename params");
                };
                match handlers::handle_rename(&mut self.db, &params, token) {
                    Ok(Ok(edit)) => Response::ok(req.id, serde_json::to_value(edit).unwrap()),
                    Ok(Err((code, msg))) => Response::err(req.id, code, msg),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/codeAction" => {
                let Ok(params) = parse_params::<CodeActionParams>(req.params) else {
                    return Response::err(req.id, ERR_INVALID_PARAMS, "invalid codeAction params");
                };
                match handlers::handle_code_action(&mut self.db, &params, token) {
                    Ok(actions) => Response::ok(req.id, serde_json::to_value(actions).unwrap()),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/formatting" => {
                let Ok(params) = parse_params::<DocumentFormattingParams>(req.params) else {
                    return Response::err(req.id, ERR_INVALID_PARAMS, "invalid formatting params");
                };
                match handlers::handle_formatting(&mut self.db, &params, token) {
                    Ok(edits) => Response::ok(req.id, serde_json::to_value(edits).unwrap()),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/semanticTokens/full" => {
                let Ok(params) = parse_params::<SemanticTokensParams>(req.params) else {
                    return Response::err(
                        req.id,
                        ERR_INVALID_PARAMS,
                        "invalid semanticTokens params",
                    );
                };
                match handlers::handle_semantic_tokens_full(&mut self.db, &params, token) {
                    Ok(tokens) => Response::ok(req.id, serde_json::to_value(tokens).unwrap()),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/inlayHint" => {
                let Ok(params) = parse_params::<InlayHintParams>(req.params) else {
                    return Response::err(req.id, ERR_INVALID_PARAMS, "invalid inlayHint params");
                };
                match handlers::handle_inlay_hint(&mut self.db, &params, token) {
                    Ok(hints) => Response::ok(req.id, serde_json::to_value(hints).unwrap()),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            "textDocument/signatureHelp" => {
                let Ok(params) = parse_params::<TextDocumentPositionParams>(req.params) else {
                    return Response::err(
                        req.id,
                        ERR_INVALID_PARAMS,
                        "invalid signatureHelp params",
                    );
                };
                match handlers::handle_signature_help(&mut self.db, &params, token) {
                    Ok(Some(help)) => Response::ok(req.id, serde_json::to_value(help).unwrap()),
                    Ok(None) => Response::ok(req.id, Value::Null),
                    Err(Cancelled) => {
                        Response::err(req.id, ERR_REQUEST_CANCELLED, "request cancelled")
                    }
                }
            }
            other => Response::err(
                req.id,
                ERR_METHOD_NOT_FOUND,
                format!("method not found: `{}`", other),
            ),
        }
    }
}

fn parse_params<T: serde::de::DeserializeOwned>(params: Option<Value>) -> Result<T, ()> {
    let val = params.ok_or(())?;
    serde_json::from_value(val).map_err(|_| ())
}
