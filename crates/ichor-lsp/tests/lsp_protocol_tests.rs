use std::ffi::OsString;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{SystemTime, UNIX_EPOCH};

static ICHOR_STD_PATH_LOCK: RwLock<()> = RwLock::new(());

fn read_std_path_guard() -> RwLockReadGuard<'static, ()> {
    ICHOR_STD_PATH_LOCK
        .read()
        .unwrap_or_else(|e| e.into_inner())
}

struct ScopedStdPathEnv {
    previous: Option<OsString>,
    _guard: RwLockWriteGuard<'static, ()>,
}

impl ScopedStdPathEnv {
    fn set(path: &Path) -> Self {
        let guard = ICHOR_STD_PATH_LOCK
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var_os("ICHOR_STD_PATH");
        std::env::set_var("ICHOR_STD_PATH", path);
        Self {
            previous,
            _guard: guard,
        }
    }
}

impl Drop for ScopedStdPathEnv {
    fn drop(&mut self) {
        if let Some(prev) = self.previous.take() {
            std::env::set_var("ICHOR_STD_PATH", prev);
        } else {
            std::env::remove_var("ICHOR_STD_PATH");
        }
    }
}

use ichor_lsp::protocol::*;
use ichor_lsp::text::path_to_uri;
use ichor_lsp::{run_transport, write_message, read_message, CancellationToken, LspServer, Message, Notification, Request, RequestId};
use serde_json::{json, Value};

fn req(id: i64, method: &str, params: Value) -> Message {
    Message::Request(Request {
        jsonrpc: "2.0".to_string(),
        id: RequestId::Int(id),
        method: method.to_string(),
        params: Some(params),
    })
}

fn notif(method: &str, params: Value) -> Message {
    Message::Notification(Notification::new(method, params))
}

fn unwrap_ok(msgs: Vec<Message>) -> Value {
    for m in msgs {
        if let Message::Response(r) = m {
            assert!(r.error.is_none(), "expected ok response, got error: {:?}", r.error);
            return r.result.unwrap_or(Value::Null);
        }
    }
    panic!("no response message returned");
}

fn unwrap_err(msgs: Vec<Message>) -> ResponseError {
    for m in msgs {
        if let Message::Response(r) = m {
            return r.error.expect("expected error response, got ok");
        }
    }
    panic!("no response message returned");
}

fn extract_diagnostics(msgs: Vec<Message>) -> PublishDiagnosticsParams {
    for m in msgs {
        if let Message::Notification(n) = m {
            if n.method == "textDocument/publishDiagnostics" {
                return serde_json::from_value(n.params.unwrap()).unwrap();
            }
        }
    }
    panic!("no publishDiagnostics notification emitted");
}

fn make_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ichor_lsp_test_{}_{}", label, nanos));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn initialize_advertises_all_ten_capabilities_and_incremental_sync() {
    let mut server = LspServer::new();
    let res = unwrap_ok(server.handle_message(req(1, "initialize", json!({}))));
    let caps = &res["capabilities"];

    // Incremental sync = 2
    assert_eq!(caps["textDocumentSync"]["change"], json!(2));
    assert_eq!(caps["textDocumentSync"]["openClose"], json!(true));
    assert_eq!(caps["hoverProvider"], json!(true));
    assert_eq!(caps["definitionProvider"], json!(true));
    assert_eq!(caps["documentSymbolProvider"], json!(true));
    assert_eq!(caps["workspaceSymbolProvider"], json!(true));
    assert_eq!(caps["foldingRangeProvider"], json!(true));
    assert!(caps["completionProvider"]["triggerCharacters"]
        .as_array()
        .unwrap()
        .contains(&json!(".")));
    assert_eq!(caps["referencesProvider"], json!(true));
    assert_eq!(caps["renameProvider"]["prepareProvider"], json!(true));
    assert!(caps["codeActionProvider"]["codeActionKinds"]
        .as_array()
        .unwrap()
        .contains(&json!("quickfix")));
}

#[test]
fn incremental_sync_and_full_sync_fallback_with_memoization() {
    let dir = make_temp_dir("inc_sync");
    let a_path = dir.join("a.ichor");
    let b_path = dir.join("b.ichor");
    std::fs::write(&a_path, "fn alpha() -> i64 { return 1; }\n").unwrap();
    std::fs::write(&b_path, "fn beta() -> i64 { return 2; }\n").unwrap();
    let a_uri = path_to_uri(&a_path);
    let b_uri = path_to_uri(&b_path);

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));

    // Open both files
    let diags_a = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": a_uri,
                "languageId": "ichor",
                "version": 1,
                "text": "fn alpha() -> i64 {\n    let x = 1;\n    return x;\n}\n"
            }
        }),
    )));
    assert!(diags_a.diagnostics.is_empty());

    let diags_b = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": b_uri,
                "languageId": "ichor",
                "version": 1,
                "text": "fn beta() -> i64 { return 2; }\n"
            }
        }),
    )));
    assert!(diags_b.diagnostics.is_empty());

    let parses_before = server.db.parse_count;

    // Incremental edit on file A: change `1` to `unknown_var`
    let diags_after = extract_diagnostics(server.handle_message(notif(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": a_uri, "version": 2 },
            "contentChanges": [{
                "range": {
                    "start": { "line": 1, "character": 12 },
                    "end": { "line": 1, "character": 13 }
                },
                "text": "unknown_var"
            }]
        }),
    )));
    assert_eq!(diags_after.diagnostics.len(), 1);
    assert_eq!(diags_after.diagnostics[0].code.as_deref(), Some("E0211"));
    // Only file A was re-parsed (parse_count incremented by 1, not 2)
    assert_eq!(server.db.parse_count, parses_before + 1);

    // Full-document sync fallback (`range` omitted)
    let diags_full = extract_diagnostics(server.handle_message(notif(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": a_uri, "version": 3 },
            "contentChanges": [{
                "text": "fn alpha() -> i64 { return 42; }\n"
            }]
        }),
    )));
    assert!(diags_full.diagnostics.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn diagnostics_match_cli_compiler_error_codes_and_spans() {
    let dir = make_temp_dir("diag_parity");
    let file_path = dir.join("bad_borrow.ichor");
    let source = "fn main() {\n    let x = 10;\n    x = 20;\n}\n";
    std::fs::write(&file_path, source).unwrap();
    let uri = path_to_uri(&file_path);

    // Frontend compiler check (same lex -> parse -> typeck -> borrowck pipeline used by CLI)
    let cli_errs = {
        let mut collector = ichor_span::DiagnosticCollector::new();
        let (tokens, lex_errs) = ichor_lexer::lex_lossy(source);
        for d in lex_errs {
            collector.push(d);
        }
        let (ast, parse_errs) = ichor_parser::parse_lossy(&tokens);
        for d in parse_errs {
            collector.push(d);
        }
        let (typed, type_errs) = ichor_typeck::check_program_lossy(&ast);
        for d in type_errs {
            collector.push(d);
        }
        if let Err(borrow_errs) = ichor_borrowck::check_borrows(&ast, &typed) {
            for d in borrow_errs {
                collector.push(d);
            }
        }
        collector.finalize()
    };
    assert!(!cli_errs.is_empty(), "expected E0302 from frontend check");

    // LSP check
    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(1, "initialize", json!({ "rootUri": path_to_uri(&dir) }))));
    let lsp_diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "ichor",
                "version": 1,
                "text": source
            }
        }),
    )));

    assert_eq!(lsp_diags.diagnostics.len(), cli_errs.len());
    assert_eq!(lsp_diags.diagnostics[0].code.as_deref(), Some(cli_errs[0].code));
    assert_eq!(lsp_diags.diagnostics[0].message, cli_errs[0].message);
    assert_eq!(lsp_diags.diagnostics[0].data.as_ref().unwrap()["spanStart"], json!(cli_errs[0].span.start));
    assert_eq!(lsp_diags.diagnostics[0].data.as_ref().unwrap()["spanEnd"], json!(cli_errs[0].span.end));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_code_mid_edit_never_panics_and_preserves_dot_completion_and_hover() {
    let dir = make_temp_dir("malformed");
    let file_path = dir.join("editing.ichor");
    let uri = path_to_uri(&file_path);

    // Incomplete statement `acc.` mid-edit inside a function body
    let source = "\
struct Account {
    id: i64,
    balance: Box<i64>,
}

fn inspect(acc: &mut Account) -> i64 {
    let cur = acc.id;
    acc.
    return cur;
}
";

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(1, "initialize", json!({ "rootUri": path_to_uri(&dir) }))));
    let diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "ichor",
                "version": 1,
                "text": source
            }
        }),
    )));
    // Should report syntax diagnostic without panicking
    assert!(!diags.diagnostics.is_empty());

    // Dot-member completion right after `acc.` on line 7, col 8
    let comp_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 7, "character": 8 }
        }),
    )));
    let comp: CompletionList = serde_json::from_value(comp_val).unwrap();
    let labels: Vec<&str> = comp.items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"id"), "expected `id` in dot completion, got {:?}", labels);
    assert!(labels.contains(&"balance"), "expected `balance` in dot completion, got {:?}", labels);

    // Hover on `cur` on line 6 still works despite later syntax error
    let hover_val = unwrap_ok(server.handle_message(req(
        3,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 6, "character": 9 }
        }),
    )));
    let hover: Hover = serde_json::from_value(hover_val).unwrap();
    assert!(hover.contents.value.contains("i64"), "unexpected hover: {}", hover.contents.value);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn core_read_only_features_hover_definition_symbols_folding() {
    let dir = make_temp_dir("core_features");
    let math_path = dir.join("math.ichor");
    let main_path = dir.join("main.ichor");

    let math_src = "\
// Math helpers
// line 2 of comment

struct Point {
    x: i64,
    y: i64,
}

fn sum_point(p: &Point) -> i64 {
    return p.x + p.y;
}
";
    let main_src = "\
import math;

fn main() {
    let pt = Point { x: 3, y: 4 };
    let total = sum_point(&pt);
    println_i64(total);
}
";
    std::fs::write(&math_path, math_src).unwrap();
    std::fs::write(&main_path, main_src).unwrap();

    let math_uri = path_to_uri(&math_path);
    let main_uri = path_to_uri(&main_path);

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(1, "initialize", json!({ "rootUri": path_to_uri(&dir) }))));
    let diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": { "uri": main_uri, "languageId": "ichor", "version": 1, "text": main_src }
        }),
    )));
    assert!(diags.diagnostics.is_empty(), "unexpected diagnostics: {:?}", diags.diagnostics);

    // 1. Hover on `sum_point` call in main.ichor (line 4, col 18)
    let hover_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/hover",
        json!({ "textDocument": { "uri": main_uri }, "position": { "line": 4, "character": 18 } }),
    )));
    let hover: Hover = serde_json::from_value(hover_val).unwrap();
    assert!(hover.contents.value.contains("fn sum_point(p: &Point) -> i64"));

    // 2. Definition of `sum_point` jumps across files to math.ichor
    let def_val = unwrap_ok(server.handle_message(req(
        3,
        "textDocument/definition",
        json!({ "textDocument": { "uri": main_uri }, "position": { "line": 4, "character": 18 } }),
    )));
    let def: Location = serde_json::from_value(def_val).unwrap();
    assert_eq!(def.uri, math_uri);
    assert_eq!(def.range.start.line, 8);

    // 3. DocumentSymbol on math.ichor returns Point (with x, y children) and sum_point
    let dsym_val = unwrap_ok(server.handle_message(req(
        4,
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": math_uri } }),
    )));
    let dsyms: Vec<DocumentSymbol> = serde_json::from_value(dsym_val).unwrap();
    let point_sym = dsyms.iter().find(|s| s.name == "Point").unwrap();
    assert_eq!(point_sym.children.as_ref().unwrap().len(), 2);
    assert!(dsyms.iter().any(|s| s.name == "sum_point"));

    // 4. WorkspaceSymbol finds symbols across both files
    let wsym_val = unwrap_ok(server.handle_message(req(
        5,
        "workspace/symbol",
        json!({ "query": "point" }),
    )));
    let wsyms: Vec<SymbolInformation> = serde_json::from_value(wsym_val).unwrap();
    let names: Vec<&str> = wsyms.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"Point"));
    assert!(names.contains(&"sum_point"));

    // 5. FoldingRange on math.ichor folds comments, struct, and function
    let fold_val = unwrap_ok(server.handle_message(req(
        6,
        "textDocument/foldingRange",
        json!({ "textDocument": { "uri": math_uri } }),
    )));
    let folds: Vec<FoldingRange> = serde_json::from_value(fold_val).unwrap();
    assert!(folds.iter().any(|f| f.kind.as_deref() == Some("comment") && f.start_line == 0 && f.end_line == 1));
    assert!(folds.iter().any(|f| f.start_line == 3 && f.end_line == 6));
    assert!(folds.iter().any(|f| f.start_line == 8 && f.end_line == 10));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_file_references_and_shadowing_safe_rename() {
    let dir = make_temp_dir("refactor");
    let lib_path = dir.join("lib.ichor");
    let app_path = dir.join("app.ichor");

    let lib_src = "\
fn compute(val: i64) -> i64 {
    let x = val + 1;
    if x > 0 {
        let x = 99;
        println_i64(x);
    }
    return x;
}
";
    let app_src = "\
import lib;

fn main() {
    let res = compute(5);
    println_i64(res);
}
";
    std::fs::write(&lib_path, lib_src).unwrap();
    std::fs::write(&app_path, app_src).unwrap();
    let lib_uri = path_to_uri(&lib_path);
    let app_uri = path_to_uri(&app_path);

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(1, "initialize", json!({ "rootUri": path_to_uri(&dir) }))));

    // Find references to `compute` across lib.ichor and app.ichor
    let refs_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/references",
        json!({
            "textDocument": { "uri": lib_uri },
            "position": { "line": 0, "character": 5 },
            "context": { "includeDeclaration": true }
        }),
    )));
    let refs: Vec<Location> = serde_json::from_value(refs_val).unwrap();
    assert_eq!(refs.len(), 2);
    assert!(refs.iter().any(|l| l.uri == lib_uri));
    assert!(refs.iter().any(|l| l.uri == app_uri));

    // Rename `compute` -> `calculate` produces atomic WorkspaceEdit across both files
    let rename_val = unwrap_ok(server.handle_message(req(
        3,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": app_uri },
            "position": { "line": 3, "character": 16 },
            "newName": "calculate"
        }),
    )));
    let edit: WorkspaceEdit = serde_json::from_value(rename_val).unwrap();
    let changes = edit.changes.unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[&lib_uri].len(), 1);
    assert_eq!(changes[&app_uri].len(), 1);
    assert_eq!(changes[&lib_uri][0].new_text, "calculate");

    // Rename outer `x` (line 1, col 8) -> `outer_x`: MUST NOT touch shadowed inner `x` on lines 3-4!
    let local_rename_val = unwrap_ok(server.handle_message(req(
        4,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": lib_uri },
            "position": { "line": 1, "character": 8 },
            "newName": "outer_x"
        }),
    )));
    let local_edit: WorkspaceEdit = serde_json::from_value(local_rename_val).unwrap();
    let lib_edits = &local_edit.changes.unwrap()[&lib_uri];
    let edited_lines: Vec<u32> = lib_edits.iter().map(|e| e.range.start.line).collect();
    assert!(edited_lines.contains(&1), "expected outer def on line 1");
    assert!(edited_lines.contains(&2), "expected outer use on line 2");
    assert!(edited_lines.contains(&6), "expected outer return on line 6");
    assert!(!edited_lines.contains(&3), "shadowed inner def on line 3 must NOT be renamed");
    assert!(!edited_lines.contains(&4), "shadowed inner use on line 4 must NOT be renamed");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prepare_rename_and_rename_reject_invalid_identifiers_and_external_symbols() {
    let ws_dir = make_temp_dir("rename_ws");
    let ext_dir = make_temp_dir("rename_ext");

    let ext_path = ext_dir.join("ext_mod.ichor");
    let ext_src = "fn external_helper() -> i64 { return 7; }\n";
    std::fs::write(&ext_path, ext_src).unwrap();

    let main_path = ws_dir.join("main.ichor");
    let main_src = "import ext_mod;\nfn main() { let v = external_helper(); println_i64(v); }\n";
    std::fs::write(&main_path, main_src).unwrap();

    let main_uri = path_to_uri(&main_path);

    // Point ICHOR_STD_PATH to ext_dir so `import ext_mod;` resolves outside workspace root
    let _std_path_env = ScopedStdPathEnv::set(&ext_dir);

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(1, "initialize", json!({ "rootUri": path_to_uri(&ws_dir) }))));
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": { "uri": main_uri, "languageId": "ichor", "version": 1, "text": main_src }
        }),
    ));

    // 1. prepareRename on external symbol `external_helper` (line 1, col 22) must fail
    let prep_err = unwrap_err(server.handle_message(req(
        2,
        "textDocument/prepareRename",
        json!({ "textDocument": { "uri": main_uri }, "position": { "line": 1, "character": 22 } }),
    )));
    assert_eq!(prep_err.code, ERR_REQUEST_FAILED);
    assert!(prep_err.message.contains("outside the active workspace"));

    // 2. rename on external symbol must fail and leave external file unchanged
    let ren_ext_err = unwrap_err(server.handle_message(req(
        3,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 1, "character": 22 },
            "newName": "renamed_ext"
        }),
    )));
    assert_eq!(ren_ext_err.code, ERR_REQUEST_FAILED);
    assert_eq!(std::fs::read_to_string(&ext_path).unwrap(), ext_src);

    // 3. rename with invalid identifier (starts with digit / keyword) must fail
    let bad_id_err = unwrap_err(server.handle_message(req(
        4,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 1, "character": 16 },
            "newName": "123bad"
        }),
    )));
    assert_eq!(bad_id_err.code, ERR_INVALID_PARAMS);

    let kw_err = unwrap_err(server.handle_message(req(
        5,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 1, "character": 16 },
            "newName": "while"
        }),
    )));
    assert_eq!(kw_err.code, ERR_INVALID_PARAMS);

    drop(_std_path_env);
    let _ = std::fs::remove_dir_all(&ws_dir);
    let _ = std::fs::remove_dir_all(&ext_dir);
}

#[test]
fn code_actions_provide_quickfixes_for_mutability_and_imports() {
    let _std_path_guard = read_std_path_guard();
    let dir = make_temp_dir("code_actions");
    let helper_path = dir.join("helper.ichor");
    let main_path = dir.join("main.ichor");

    std::fs::write(&helper_path, "fn magic_number() -> i64 { return 42; }\n").unwrap();
    let main_src = "\
fn main() {
    let count = 1;
    count = 2;
    let m = magic_number();
    println_i64(count + m);
}
";
    std::fs::write(&main_path, main_src).unwrap();
    let main_uri = path_to_uri(&main_path);

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(1, "initialize", json!({ "rootUri": path_to_uri(&dir) }))));
    let diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": { "uri": main_uri, "languageId": "ichor", "version": 1, "text": main_src }
        }),
    )));
    assert!(diags.diagnostics.iter().any(|d| d.code.as_deref() == Some("E0302")));
    assert!(diags.diagnostics.iter().any(|d| d.code.as_deref() == Some("E0227")));

    // Request code actions covering the whole file
    let ca_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": main_uri },
            "range": {
                "start": { "line": 0, "character": 0 },
                "end": { "line": 5, "character": 1 }
            },
            "context": { "diagnostics": diags.diagnostics }
        }),
    )));
    let actions: Vec<CodeAction> = serde_json::from_value(ca_val).unwrap();
    assert!(
        actions.iter().any(|a| a.title.contains("Add `mut` to `count`")),
        "expected mutability quickfix, got {:?}",
        actions
    );
    assert!(
        actions.iter().any(|a| a.title.contains("Import `magic_number` from `helper`")),
        "expected auto-import quickfix, got {:?}",
        actions
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn completion_supports_import_paths_and_scope_suggestions() {
    let _std_path_guard = read_std_path_guard();
    let dir = make_temp_dir("import_comp");
    let sub = dir.join("utils");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("codec.ichor"), "fn encode(x: i64) -> i64 { return x; }\n").unwrap();
    let main_path = dir.join("main.ichor");
    let main_uri = path_to_uri(&main_path);
    let src = "import utils::\nfn main() {\n    let local_val = 1;\n    loc\n}\n";

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(1, "initialize", json!({ "rootUri": path_to_uri(&dir) }))));
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({ "textDocument": { "uri": main_uri, "languageId": "ichor", "version": 1, "text": src } }),
    ));

    // Import completion at `import utils::`
    let imp_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/completion",
        json!({ "textDocument": { "uri": main_uri }, "position": { "line": 0, "character": 14 } }),
    )));
    let imp_list: CompletionList = serde_json::from_value(imp_val).unwrap();
    assert!(imp_list.items.iter().any(|i| i.label == "codec"));

    // Scope completion at `    loc`
    let scope_val = unwrap_ok(server.handle_message(req(
        3,
        "textDocument/completion",
        json!({ "textDocument": { "uri": main_uri }, "position": { "line": 3, "character": 7 } }),
    )));
    let scope_list: CompletionList = serde_json::from_value(scope_val).unwrap();
    assert!(scope_list.items.iter().any(|i| i.label == "local_val"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancel_request_and_stale_snapshot_preemption() {
    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(1, "initialize", json!({}))));
    let uri = "file:///tmp/cancel_test.ichor".to_string();
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "ichor",
                "version": 1,
                "text": "fn main() -> i64 { return 1; }\n"
            }
        }),
    ));

    // 1. Batch containing a request followed by $/cancelRequest preempts it with -32800
    let batch_out = server.handle_batch(vec![
        req(
            10,
            "textDocument/hover",
            json!({ "textDocument": { "uri": uri }, "position": { "line": 0, "character": 4 } }),
        ),
        notif("$/cancelRequest", json!({ "id": 10 })),
    ]);
    let cancel_err = unwrap_err(batch_out);
    assert_eq!(cancel_err.code, ERR_REQUEST_CANCELLED);

    // 2. Pre-cancelled CancellationToken aborts request immediately
    let tok = CancellationToken::new();
    tok.cancel();
    let tok_err = unwrap_err(server.handle_message_with_token(
        req(11, "workspace/symbol", json!({ "query": "" })),
        tok,
        None,
    ));
    assert_eq!(tok_err.code, ERR_REQUEST_CANCELLED);

    // 3. Stale revision preemption returns -32801 (ContentModified)
    let stale_rev = server.db.revision;
    server.handle_message(notif(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri, "version": 2 },
            "contentChanges": [{ "text": "fn main() -> i64 { return 2; }\n" }]
        }),
    ));
    let stale_err = unwrap_err(server.handle_message_with_token(
        req(
            12,
            "textDocument/hover",
            json!({ "textDocument": { "uri": uri }, "position": { "line": 0, "character": 4 } }),
        ),
        CancellationToken::new(),
        Some(stale_rev),
    ));
    assert_eq!(stale_err.code, ERR_CONTENT_MODIFIED);
}

#[test]
fn stdio_transport_framing_roundtrip() {
    let mut input_bytes = Vec::new();
    write_message(&mut input_bytes, &req(1, "initialize", json!({}))).unwrap();
    write_message(&mut input_bytes, &notif("initialized", json!({}))).unwrap();
    write_message(&mut input_bytes, &req(2, "shutdown", Value::Null)).unwrap();
    write_message(&mut input_bytes, &notif("exit", Value::Null)).unwrap();

    let mut output_bytes = Vec::new();
    run_transport(Cursor::new(input_bytes), &mut output_bytes).unwrap();

    let mut out_reader = Cursor::new(output_bytes);
    let m1 = read_message(&mut out_reader).unwrap().expect("init response");
    match m1 {
        Message::Response(r) => {
            assert_eq!(r.id, RequestId::Int(1));
            assert!(r.error.is_none());
            assert_eq!(r.result.unwrap()["capabilities"]["textDocumentSync"]["change"], json!(2));
        }
        other => panic!("expected init response, got {:?}", other),
    }

    let m2 = read_message(&mut out_reader).unwrap().expect("shutdown response");
    match m2 {
        Message::Response(r) => {
            assert_eq!(r.id, RequestId::Int(2));
            assert!(r.error.is_none());
        }
        other => panic!("expected shutdown response, got {:?}", other),
    }
}

#[test]
fn document_formatting_provider_formats_document_idempotently() {
    let mut server = LspServer::new();
    let init = unwrap_ok(server.handle_message(req(1, "initialize", json!({}))));
    assert_eq!(init["capabilities"]["documentFormattingProvider"], json!(true));
    server.handle_message(notif("initialized", json!({})));

    let uri = "file:///tmp/fmt_lsp_test.ichor";
    let messy = "fn  main(){\nlet   x=1+2;\nprintln_i64(x);\n}\n";
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "ichor",
                "version": 1,
                "text": messy
            }
        }),
    ));

    let edits = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": uri },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    )));
    let arr = edits.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(
        arr[0]["newText"],
        json!("fn main() {\n    let x = 1 + 2;\n    println_i64(x);\n}\n")
    );
}

#[test]
fn task_cli_opens_cleanly_and_supports_document_symbols_hover_and_definition() {
    let _std_path_guard = read_std_path_guard();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples")
        .join("task_cli");
    let main_path = workspace_root.join("src").join("main.ichor");
    let model_path = workspace_root.join("src").join("model.ichor");

    let main_src = std::fs::read_to_string(&main_path).unwrap();
    let model_src = std::fs::read_to_string(&model_path).unwrap();
    let main_uri = path_to_uri(&main_path);
    let model_uri = path_to_uri(&model_path);

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&workspace_root) }),
    )));
    server.handle_message(notif("initialized", json!({})));

    // 1. Opening examples/task_cli/src/main.ichor publishes zero diagnostics
    let diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": main_uri,
                "languageId": "ichor",
                "version": 1,
                "text": main_src
            }
        }),
    )));
    assert!(
        diags.diagnostics.is_empty(),
        "expected zero diagnostics for examples/task_cli/src/main.ichor, got: {:?}",
        diags.diagnostics
    );

    // 2. textDocument/hover on `t1.weight()` (line 16, col 27) returns Scoreable::weight and i64
    let hover_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 16, "character": 27 }
        }),
    )));
    let hover: Hover = serde_json::from_value(hover_val).unwrap();
    assert!(
        hover.contents.value.contains("Scoreable::weight"),
        "expected hover to mention Scoreable::weight, got: {}",
        hover.contents.value
    );
    assert!(
        hover.contents.value.contains("i64"),
        "expected hover to mention i64 return type, got: {}",
        hover.contents.value
    );

    // 3. textDocument/definition on `t1.weight()` resolves to impl Scoreable for Task in model.ichor
    let def_val = unwrap_ok(server.handle_message(req(
        3,
        "textDocument/definition",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 16, "character": 27 }
        }),
    )));
    let def: Location = serde_json::from_value(def_val).unwrap();
    assert_eq!(def.uri, model_uri);
    assert_eq!(def.range.start.line, 19);

    // 4. Open model.ichor and request textDocument/documentSymbol
    let model_diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": model_uri,
                "languageId": "ichor",
                "version": 1,
                "text": model_src
            }
        }),
    )));
    assert!(
        model_diags.diagnostics.is_empty(),
        "expected zero diagnostics for model.ichor, got: {:?}",
        model_diags.diagnostics
    );

    let dsym_val = unwrap_ok(server.handle_message(req(
        4,
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": model_uri } }),
    )));
    let dsyms: Vec<DocumentSymbol> = serde_json::from_value(dsym_val).unwrap();
    let names: Vec<&str> = dsyms.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "Priority",
            "Task",
            "Scoreable",
            "impl Scoreable for Task",
            "make_task"
        ],
        "unexpected document symbols: {:?}",
        dsyms
    );

    // Verify accurate ranges & children
    let priority = &dsyms[0];
    assert_eq!(priority.kind, SYMBOL_KIND_ENUM);
    assert_eq!(priority.range.start.line, 1);
    assert_eq!(priority.range.end.line, 5);
    let p_children: Vec<&str> = priority
        .children
        .as_ref()
        .unwrap()
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(p_children, vec!["Low", "Medium", "High"]);

    let task = &dsyms[1];
    assert_eq!(task.kind, SYMBOL_KIND_STRUCT);
    assert_eq!(task.range.start.line, 7);
    assert_eq!(task.range.end.line, 12);
    assert_eq!(task.children.as_ref().unwrap().len(), 4);

    let scoreable = &dsyms[2];
    assert_eq!(scoreable.kind, SYMBOL_KIND_INTERFACE);
    assert_eq!(scoreable.range.start.line, 14);
    assert_eq!(scoreable.range.end.line, 16);
    assert_eq!(scoreable.children.as_ref().unwrap()[0].name, "weight");

    let impl_sym = &dsyms[3];
    assert_eq!(impl_sym.kind, SYMBOL_KIND_OBJECT);
    assert_eq!(impl_sym.range.start.line, 18);
    assert_eq!(impl_sym.range.end.line, 29);
    assert_eq!(impl_sym.children.as_ref().unwrap()[0].name, "weight");

    let make_task = &dsyms[4];
    assert_eq!(make_task.kind, SYMBOL_KIND_FUNCTION);
    assert_eq!(make_task.range.start.line, 31);
    assert_eq!(make_task.range.end.line, 38);
}

#[test]
fn mod_ichor_directory_and_ichor_toml_path_dependencies_resolve_cleanly() {
    let _std_path_guard = read_std_path_guard();
    let root = make_temp_dir("manifest_and_mod");
    let dep_dir = root.join("mylib");
    let app_dir = root.join("myapp");
    std::fs::create_dir_all(dep_dir.join("src")).unwrap();
    std::fs::create_dir_all(app_dir.join("src").join("sub")).unwrap();

    // Path dependency package `mylib`
    std::fs::write(
        dep_dir.join("ichor.toml"),
        "[package]\nname = \"mylib\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let dep_lib = dep_dir.join("src").join("lib.ichor");
    std::fs::write(
        &dep_lib,
        "pub fn double_val(x: i64) -> i64 {\n    return x * 2;\n}\n",
    )
    .unwrap();

    // App package with ichor.toml referencing `mylib` and a `sub/mod.ichor` module
    std::fs::write(
        app_dir.join("ichor.toml"),
        "[package]\nname = \"myapp\"\nversion = \"0.1.0\"\n\n[dependencies]\nmylib = { path = \"../mylib\" }\n",
    )
    .unwrap();
    let sub_mod = app_dir.join("src").join("sub").join("mod.ichor");
    std::fs::write(
        &sub_mod,
        "pub struct Counter {\n    pub n: i64,\n}\n\npub fn make_counter(n: i64) -> Counter {\n    return Counter { n: n };\n}\n",
    )
    .unwrap();

    let main_path = app_dir.join("src").join("main.ichor");
    let main_src = "\
import mylib;
mod sub;
use sub::make_counter;

fn main() -> i64 {
    let c = make_counter(21);
    return double_val(c.n);
}
";
    std::fs::write(&main_path, main_src).unwrap();

    let main_uri = path_to_uri(&main_path);
    let sub_uri = path_to_uri(&sub_mod);
    let dep_uri = path_to_uri(&dep_lib);

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&app_dir) }),
    )));
    let diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": main_uri,
                "languageId": "ichor",
                "version": 1,
                "text": main_src
            }
        }),
    )));
    assert!(
        diags.diagnostics.is_empty(),
        "expected zero diagnostics with mod.ichor + path dep, got: {:?}",
        diags.diagnostics
    );

    // Go-to-definition on `make_counter` (line 5, col 14) jumps to sub/mod.ichor
    let def_sub_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/definition",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 5, "character": 14 }
        }),
    )));
    let def_sub: Location = serde_json::from_value(def_sub_val).unwrap();
    assert_eq!(def_sub.uri, sub_uri);

    // Go-to-definition on `double_val` (line 6, col 14) jumps to mylib/src/lib.ichor
    let def_dep_val = unwrap_ok(server.handle_message(req(
        3,
        "textDocument/definition",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 6, "character": 14 }
        }),
    )));
    let def_dep: Location = serde_json::from_value(def_dep_val).unwrap();
    assert_eq!(def_dep.uri, dep_uri);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn unsaved_multi_file_edits_propagate_through_in_memory_overlay() {
    let dir = make_temp_dir("unsaved_overlay");
    let lib_path = dir.join("helper.ichor");
    let main_path = dir.join("main.ichor");

    let lib_v1 = "pub fn answer() -> i64 {\n    return 42;\n}\n";
    let main_src = "mod helper;\nuse helper::answer;\n\nfn main() -> i64 {\n    let x: i64 = answer();\n    return x;\n}\n";
    std::fs::write(&lib_path, lib_v1).unwrap();
    std::fs::write(&main_path, main_src).unwrap();

    let lib_uri = path_to_uri(&lib_path);
    let main_uri = path_to_uri(&main_path);

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));

    // Open both files — initially zero diagnostics
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": { "uri": lib_uri, "languageId": "ichor", "version": 1, "text": lib_v1 }
        }),
    ));
    let init_diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": { "uri": main_uri, "languageId": "ichor", "version": 1, "text": main_src }
        }),
    )));
    assert!(
        init_diags.diagnostics.is_empty(),
        "expected clean initial state, got: {:?}",
        init_diags.diagnostics
    );

    // Edit helper.ichor in memory ONLY (do not write to disk): change return type to `bool`
    let lib_v2 = "pub fn answer() -> bool {\n    return true;\n}\n";
    server.handle_message(notif(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": lib_uri, "version": 2 },
            "contentChanges": [{ "text": lib_v2 }]
        }),
    ));
    // Verify disk still has v1
    assert_eq!(std::fs::read_to_string(&lib_path).unwrap(), lib_v1);

    // Touch main.ichor (no semantic change) to re-run analysis against unsaved helper.ichor
    let err_diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": main_uri, "version": 2 },
            "contentChanges": [{ "text": main_src }]
        }),
    )));
    assert!(
        !err_diags.diagnostics.is_empty(),
        "expected type mismatch diagnostic in main.ichor from unsaved edit in helper.ichor"
    );

    // Revert helper.ichor in memory back to `i64`
    server.handle_message(notif(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": lib_uri, "version": 3 },
            "contentChanges": [{ "text": lib_v1 }]
        }),
    ));
    let clean_diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": main_uri, "version": 3 },
            "contentChanges": [{ "text": main_src }]
        }),
    )));
    assert!(
        clean_diags.diagnostics.is_empty(),
        "expected diagnostics to clear after reverting in-memory edit, got: {:?}",
        clean_diags.diagnostics
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn all_item_variants_and_generic_types_indexed_in_symbols_hover_and_completion() {
    let dir = make_temp_dir("all_items");
    let dep_path = dir.join("dep.ichor");
    std::fs::write(&dep_path, "pub fn dep_fn() -> i64 { return 1; }\n").unwrap();

    let file_path = dir.join("everything.ichor");
    let src = "\
import dep;

const LIMIT: i64 = 100;
static GLOBAL_COUNT: i64 = 0;
type Score = i64;

enum Maybe<T> {
    Just(T),
    Nothing,
}

struct Pair<A, B> {
    first: A,
    second: B,
}

trait Describable {
    fn describe(self) -> i64;
}

impl Pair<i64, i64> {
    fn sum(self) -> i64 {
        return self.first + self.second;
    }
}

impl Describable for Pair<i64, i64> {
    fn describe(self) -> i64 {
        return self.first;
    }
}

effect Logger {
    fn log(code: i64) -> i64;
}

extern \"C\" fn ext_add(a: i64, b: i64) -> i64;

mod inner {
    pub fn inside() -> i64 {
        return 7;
    }
}

fn identity<T>(x: T) -> T {
    return x;
}

fn demo() -> Score {
    let p = Pair { first: 3, second: 4 };
    let m: Maybe<i64> = Maybe::Just(LIMIT);
    let s = p.sum() + p.describe();
    return s;
}
";
    std::fs::write(&file_path, src).unwrap();
    let uri = path_to_uri(&file_path);

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": { "uri": uri, "languageId": "ichor", "version": 1, "text": src }
        }),
    ));

    // 1. textDocument/documentSymbol returns all non-import item kinds
    let dsym_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": uri } }),
    )));
    let dsyms: Vec<DocumentSymbol> = serde_json::from_value(dsym_val).unwrap();
    let names: Vec<&str> = dsyms.iter().map(|s| s.name.as_str()).collect();
    for expected in [
        "LIMIT",
        "GLOBAL_COUNT",
        "Score",
        "Maybe",
        "Pair",
        "Describable",
        "impl Pair<i64, i64>",
        "impl Describable for Pair<i64, i64>",
        "Logger",
        "ext_add",
        "inner",
        "identity",
        "demo",
    ] {
        assert!(
            names.contains(&expected),
            "expected documentSymbol `{}` in {:?}",
            expected,
            names
        );
    }

    // Verify inline mod `inner` has child `inside`
    let inner_sym = dsyms.iter().find(|s| s.name == "inner").unwrap();
    assert_eq!(inner_sym.kind, SYMBOL_KIND_MODULE);
    assert_eq!(inner_sym.children.as_ref().unwrap()[0].name, "inside");

    // Verify effect `Logger` has child op `log`
    let logger_sym = dsyms.iter().find(|s| s.name == "Logger").unwrap();
    assert_eq!(logger_sym.kind, SYMBOL_KIND_INTERFACE);
    assert_eq!(logger_sym.children.as_ref().unwrap()[0].name, "log");

    // 2. workspace/symbol finds enums, traits, consts, type aliases, effects, modules
    let wsym_val = unwrap_ok(server.handle_message(req(
        3,
        "workspace/symbol",
        json!({ "query": "" }),
    )));
    let wsyms: Vec<SymbolInformation> = serde_json::from_value(wsym_val).unwrap();
    let wnames: Vec<&str> = wsyms.iter().map(|s| s.name.as_str()).collect();
    for expected in [
        "LIMIT",
        "GLOBAL_COUNT",
        "Score",
        "Maybe",
        "Pair",
        "Describable",
        "Logger",
        "ext_add",
        "inner",
        "identity",
    ] {
        assert!(
            wnames.contains(&expected),
            "expected workspace/symbol `{}` in {:?}",
            expected,
            wnames
        );
    }

    // 3. Hover on `LIMIT` reference (line 50, col 38) returns const signature
    let hover_const_val = unwrap_ok(server.handle_message(req(
        4,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 50, "character": 38 }
        }),
    )));
    let hover_const: Hover = serde_json::from_value(hover_const_val).unwrap();
    assert!(
        hover_const.contents.value.contains("const LIMIT: i64"),
        "unexpected const hover: {}",
        hover_const.contents.value
    );

    // 4. Hover on `p.describe()` (line 51, col 25) returns Describable::describe
    let hover_method_val = unwrap_ok(server.handle_message(req(
        5,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 51, "character": 25 }
        }),
    )));
    let hover_method: Hover = serde_json::from_value(hover_method_val).unwrap();
    assert!(
        hover_method.contents.value.contains("Describable::describe"),
        "unexpected method hover: {}",
        hover_method.contents.value
    );

    // 5. Scope completion includes consts, enums, traits, type aliases, effects
    let comp_val = unwrap_ok(server.handle_message(req(
        6,
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 52, "character": 4 }
        }),
    )));
    let comp: CompletionList = serde_json::from_value(comp_val).unwrap();
    let clabels: Vec<&str> = comp.items.iter().map(|i| i.label.as_str()).collect();
    for expected in ["LIMIT", "Score", "Maybe", "Describable", "Logger"] {
        assert!(
            clabels.contains(&expected),
            "expected completion `{}` in {:?}",
            expected,
            clabels
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn module_qualified_path_call_resolves_definition_hover_references_and_rename() {
    let dir = make_temp_dir("mod_path_call");
    let helper_path = dir.join("helper.ichor");
    let main_path = dir.join("main.ichor");

    let helper_src = "pub fn greet(x: i64) -> i64 {\n    return x + 1;\n}\n";
    let main_src = "import helper;\n\nfn main() {\n    let v = helper::greet(41);\n    println_i64(v);\n}\n";
    std::fs::write(&helper_path, helper_src).unwrap();
    std::fs::write(&main_path, main_src).unwrap();

    let helper_uri = path_to_uri(&std::fs::canonicalize(&helper_path).unwrap());
    let main_uri = path_to_uri(&std::fs::canonicalize(&main_path).unwrap());

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": main_uri,
                "languageId": "ichor",
                "version": 1,
                "text": main_src
            }
        }),
    ));

    // Line 3: `    let v = helper::greet(41);` -> `greet` starts at col 20
    let pos = json!({ "line": 3, "character": 22 });

    // 1. Definition jumps to helper.ichor at `greet`
    let def_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/definition",
        json!({ "textDocument": { "uri": main_uri }, "position": pos }),
    )));
    let loc: Location = serde_json::from_value(def_val).expect("expected definition location");
    assert_eq!(loc.uri, helper_uri);
    assert_eq!(loc.range.start.line, 0);

    // 2. Hover shows `fn greet(x: i64) -> i64`
    let hover_val = unwrap_ok(server.handle_message(req(
        3,
        "textDocument/hover",
        json!({ "textDocument": { "uri": main_uri }, "position": pos }),
    )));
    let hover: Hover = serde_json::from_value(hover_val).expect("expected hover");
    assert!(
        hover.contents.value.contains("fn greet"),
        "unexpected hover: {}",
        hover.contents.value
    );

    // 3. References include both helper.ichor definition and main.ichor call site
    let refs_val = unwrap_ok(server.handle_message(req(
        4,
        "textDocument/references",
        json!({
            "textDocument": { "uri": main_uri },
            "position": pos,
            "context": { "includeDeclaration": true }
        }),
    )));
    let refs: Vec<Location> = serde_json::from_value(refs_val).unwrap();
    assert!(refs.iter().any(|l| l.uri == helper_uri), "missing def in refs: {:?}", refs);
    assert!(refs.iter().any(|l| l.uri == main_uri), "missing call in refs: {:?}", refs);

    // 4. Rename updates both helper.ichor and main.ichor
    let rename_val = unwrap_ok(server.handle_message(req(
        5,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": main_uri },
            "position": pos,
            "newName": "salute"
        }),
    )));
    let edit: WorkspaceEdit = serde_json::from_value(rename_val).unwrap();
    let changes = edit.changes.expect("expected workspace edit changes");
    assert!(changes.contains_key(&helper_uri), "missing helper.ichor edit");
    assert!(changes.contains_key(&main_uri), "missing main.ichor edit");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn formatting_respects_ichorfmt_toml_and_client_formatting_options() {
    // Part A: workspace with 2-space ichorfmt.toml
    let dir = make_temp_dir("fmt_config");
    std::fs::write(dir.join("ichorfmt.toml"), "indent_width = 2\n").unwrap();
    let file_path = dir.join("main.ichor");
    let src = "fn main() {\n    let x = 1;\n    println_i64(x);\n}\n";
    std::fs::write(&file_path, src).unwrap();
    let uri = path_to_uri(&std::fs::canonicalize(&file_path).unwrap());

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "ichor",
                "version": 1,
                "text": src
            }
        }),
    ));

    let edits_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": uri },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    )));
    let edits: Vec<TextEdit> = serde_json::from_value(edits_val).unwrap();
    assert_eq!(edits.len(), 1, "expected 2-space reformat edit under ichorfmt.toml");
    assert!(
        edits[0].new_text.contains("\n  let x = 1;\n"),
        "expected 2-space indent, got:\n{}",
        edits[0].new_text
    );
    let _ = std::fs::remove_dir_all(&dir);

    // Part B: workspace without ichorfmt.toml falls back to client FormattingOptions.tabSize
    let dir2 = make_temp_dir("fmt_opts_fallback");
    let file2 = dir2.join("main.ichor");
    std::fs::write(&file2, src).unwrap();
    let uri2 = path_to_uri(&std::fs::canonicalize(&file2).unwrap());

    let mut server2 = LspServer::new();
    unwrap_ok(server2.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir2) }),
    )));
    server2.handle_message(notif("initialized", json!({})));
    server2.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri2,
                "languageId": "ichor",
                "version": 1,
                "text": src
            }
        }),
    ));

    let edits_val2 = unwrap_ok(server2.handle_message(req(
        2,
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": uri2 },
            "options": { "tabSize": 2, "insertSpaces": true }
        }),
    )));
    let edits2: Vec<TextEdit> = serde_json::from_value(edits_val2).unwrap();
    assert_eq!(edits2.len(), 1, "expected 2-space edit from FormattingOptions.tabSize");
    assert!(
        edits2[0].new_text.contains("\n  let x = 1;\n"),
        "expected 2-space indent from options, got:\n{}",
        edits2[0].new_text
    );
    let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn code_actions_handle_e0217_missing_fields_and_compiler_diagnostic_fixes() {
    let dir = make_temp_dir("code_actions_e0217_fixes");
    let main_path = dir.join("main.ichor");
    let src = "\
struct Point {
    x: i64,
    y: i64,
}

fn main() {
    let count = 1;
    let p = Point { x: 1 };
    let z = conut;
    println_i64(z);
}
";
    std::fs::write(&main_path, src).unwrap();
    let uri = path_to_uri(&std::fs::canonicalize(&main_path).unwrap());

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));
    let pub_diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "ichor",
                "version": 1,
                "text": src
            }
        }),
    )));

    // Verify E0217 was emitted for missing field `y`
    let e0217 = pub_diags
        .diagnostics
        .iter()
        .find(|d| d.code.as_deref() == Some("E0217"))
        .expect("expected E0217 diagnostic");

    let actions_e0217_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": uri },
            "range": e0217.range,
            "context": { "diagnostics": [e0217] }
        }),
    )));
    let actions_e0217: Vec<CodeAction> = serde_json::from_value(actions_e0217_val).unwrap();
    assert!(
        actions_e0217.iter().any(|a| a.title.contains("y")),
        "expected E0217 quickfix for missing field `y`, got {:?}",
        actions_e0217
    );
    let edit_text = actions_e0217
        .iter()
        .find(|a| a.title.contains("y"))
        .and_then(|a| a.edit.as_ref())
        .and_then(|e| e.changes.as_ref())
        .and_then(|c| c.get(&uri))
        .and_then(|es| es.first())
        .map(|te| te.new_text.as_str())
        .unwrap_or("");
    assert!(
        edit_text.contains("y: 0"),
        "expected E0217 edit to insert `y: 0`, got `{}`",
        edit_text
    );

    // Verify compiler Diagnostic.fixes (near-name suggestion `conut` -> `count`) is converted to CodeAction
    let e0211 = pub_diags
        .diagnostics
        .iter()
        .find(|d| d.code.as_deref() == Some("E0211"))
        .expect("expected E0211 diagnostic");
    let actions_fix_val = unwrap_ok(server.handle_message(req(
        3,
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": uri },
            "range": e0211.range,
            "context": { "diagnostics": [e0211] }
        }),
    )));
    let actions_fix: Vec<CodeAction> = serde_json::from_value(actions_fix_val).unwrap();
    assert!(
        actions_fix.iter().any(|a| a.title.contains("count")),
        "expected compiler Diagnostic.fixes CodeAction replacing `conut` with `count`, got {:?}",
        actions_fix
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_file_secondary_diagnostic_spans_and_notes_resolve_secondary_uri() {
    let dir = make_temp_dir("cross_file_diags");
    let helper_path = dir.join("helper.ichor");
    let main_path = dir.join("main.ichor");

    let helper_src = "// header comment\n\npub fn greet(x: i64) -> i64 {\n    return x + 1;\n}\n";
    let main_src = "import helper;\n\nfn main() {\n    let v = greet(true);\n    println_i64(v);\n}\n";
    std::fs::write(&helper_path, helper_src).unwrap();
    std::fs::write(&main_path, main_src).unwrap();

    let helper_uri = path_to_uri(&std::fs::canonicalize(&helper_path).unwrap());
    let main_uri = path_to_uri(&std::fs::canonicalize(&main_path).unwrap());

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));
    let pub_diags = extract_diagnostics(server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": main_uri,
                "languageId": "ichor",
                "version": 1,
                "text": main_src
            }
        }),
    )));

    let e0226 = pub_diags
        .diagnostics
        .iter()
        .find(|d| d.code.as_deref() == Some("E0226"))
        .expect("expected E0226 argument type mismatch diagnostic");
    let related = e0226
        .related_information
        .as_ref()
        .expect("expected relatedInformation for cross-file callee definition");
    assert!(
        related
            .iter()
            .any(|ri| ri.location.uri == helper_uri && ri.location.range.start.line == 2),
        "expected secondary span pointing to helper.ichor line 2, got {:?}",
        related
    );

    // Also directly test to_lsp_diagnostics with explicit file on secondary span & note
    let fn_offset = helper_src.find("pub fn greet").unwrap();
    let mut synthetic = ichor_span::Diagnostic::error(
        "E0205",
        "type mismatch",
        ichor_span::Span::new(0, 6),
    );
    synthetic.secondary_spans.push(
        ichor_span::LabeledSpan::new(
            ichor_span::Span::new(fn_offset, fn_offset + 12),
            "defined in helper",
        )
        .with_file(helper_path.display().to_string()),
    );
    synthetic.notes.push(
        ichor_span::DiagnosticNote::new(
            "see helper definition",
            Some(ichor_span::Span::new(fn_offset, fn_offset + 12)),
        )
        .with_file(helper_path.display().to_string()),
    );
    let main_doc = server.db.get_document(&main_uri).unwrap().clone();
    let converted = ichor_lsp::handlers::to_lsp_diagnostics(
        &mut server.db,
        &main_uri,
        &main_doc.text,
        &main_doc.line_index,
        &[synthetic],
    );
    let rels = converted[0].related_information.as_ref().unwrap();
    assert_eq!(rels.len(), 2);
    for ri in rels {
        assert_eq!(ri.location.uri, helper_uri);
        assert_eq!(ri.location.range.start.line, 2);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn watched_files_notification_invalidates_unopened_file_caches() {
    let dir = make_temp_dir("watched_files");
    let helper_path = dir.join("helper.ichor");
    let main_path = dir.join("main.ichor");

    std::fs::write(&helper_path, "pub fn compute(x: i64) -> i64 {\n    return x + 1;\n}\n").unwrap();
    let main_src = "import helper;\n\nfn main() {\n    let v = helper::compute(5);\n    println_i64(v);\n}\n";
    std::fs::write(&main_path, main_src).unwrap();

    let helper_uri = path_to_uri(&std::fs::canonicalize(&helper_path).unwrap());
    let main_uri = path_to_uri(&std::fs::canonicalize(&main_path).unwrap());

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": main_uri,
                "languageId": "ichor",
                "version": 1,
                "text": main_src
            }
        }),
    ));

    let pos = json!({ "line": 3, "character": 22 });
    let hover1: Hover = serde_json::from_value(unwrap_ok(server.handle_message(req(
        2,
        "textDocument/hover",
        json!({ "textDocument": { "uri": main_uri }, "position": pos }),
    ))))
    .unwrap();
    assert!(
        hover1.contents.value.contains("-> i64"),
        "expected initial i64 return type, got: {}",
        hover1.contents.value
    );

    // Externally edit unopened helper.ichor on disk to return `bool`
    std::fs::write(&helper_path, "pub fn compute(x: i64) -> bool {\n    return x > 0;\n}\n").unwrap();

    // Send workspace/didChangeWatchedFiles notification
    let out_msgs = server.handle_message(notif(
        "workspace/didChangeWatchedFiles",
        json!({
            "changes": [{ "uri": helper_uri, "type": 2 }]
        }),
    ));
    let refreshed_diags = extract_diagnostics(out_msgs);
    assert!(
        !refreshed_diags.diagnostics.is_empty(),
        "expected refreshed diagnostics on main.ichor after helper.ichor return type changed"
    );

    // Hover must now reflect `-> bool`
    let hover2: Hover = serde_json::from_value(unwrap_ok(server.handle_message(req(
        3,
        "textDocument/hover",
        json!({ "textDocument": { "uri": main_uri }, "position": pos }),
    ))))
    .unwrap();
    assert!(
        hover2.contents.value.contains("-> bool"),
        "expected updated bool return type after didChangeWatchedFiles, got: {}",
        hover2.contents.value
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lsp_3_17_providers_semantic_tokens_inlay_hints_and_signature_help() {
    let dir = make_temp_dir("lsp_3_17_providers");
    let main_path = dir.join("main.ichor");
    // Include a UTF-16 surrogate pair emoji in a comment to verify UTF-16 column encoding
    let src = "\
// 🚀 greeting
fn add(alpha: i64, beta: i64) -> i64 {
    return alpha + beta;
}

fn main() {
    let total = add(10, 20);
    println_i64(total);
}
";
    std::fs::write(&main_path, src).unwrap();
    let uri = path_to_uri(&std::fs::canonicalize(&main_path).unwrap());

    let mut server = LspServer::new();
    let init = unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    let caps = &init["capabilities"];
    assert!(caps["semanticTokensProvider"]["full"].as_bool() == Some(true));
    assert_eq!(caps["inlayHintProvider"], json!(true));
    assert!(caps["signatureHelpProvider"]["triggerCharacters"]
        .as_array()
        .unwrap()
        .contains(&json!("(")));

    server.handle_message(notif("initialized", json!({})));
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "ichor",
                "version": 1,
                "text": src
            }
        }),
    ));

    // 1. textDocument/semanticTokens/full
    let sem_val = unwrap_ok(server.handle_message(req(
        2,
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": uri } }),
    )));
    let sem: SemanticTokens = serde_json::from_value(sem_val).unwrap();
    assert!(!sem.data.is_empty());
    assert_eq!(sem.data.len() % 5, 0, "semantic tokens data must be 5-tuples");
    // First token is line 0 comment `// 🚀 greeting`:
    // "// " (3) + "🚀" (2 UTF-16) + " greeting" (9) = 14 UTF-16 units
    assert_eq!(sem.data[0], 0); // deltaLine
    assert_eq!(sem.data[1], 0); // deltaStart
    assert_eq!(sem.data[2], 14); // UTF-16 length
    assert_eq!(sem.data[3], SEM_TYPE_COMMENT);

    // 2. textDocument/inlayHint
    let hints_val = unwrap_ok(server.handle_message(req(
        3,
        "textDocument/inlayHint",
        json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": { "line": 0, "character": 0 },
                "end": { "line": 10, "character": 0 }
            }
        }),
    )));
    let hints: Vec<InlayHint> = serde_json::from_value(hints_val).unwrap();
    assert!(
        hints
            .iter()
            .any(|h| h.kind == Some(INLAY_HINT_KIND_TYPE) && h.label == ": i64" && h.position.line == 6),
        "expected inferred `: i64` type hint on `let total`, got {:?}",
        hints
    );
    assert!(
        hints
            .iter()
            .any(|h| h.kind == Some(INLAY_HINT_KIND_PARAMETER) && h.label == "alpha:"),
        "expected parameter hint `alpha:`, got {:?}",
        hints
    );
    assert!(
        hints
            .iter()
            .any(|h| h.kind == Some(INLAY_HINT_KIND_PARAMETER) && h.label == "beta:"),
        "expected parameter hint `beta:`, got {:?}",
        hints
    );

    // 3. textDocument/signatureHelp inside `add(10, 20)`
    // Line 6: `    let total = add(10, 20);`
    // Col 21 is inside first arg (`10`), col 25 is inside second arg (`20`)
    let sig1: SignatureHelp = serde_json::from_value(unwrap_ok(server.handle_message(req(
        4,
        "textDocument/signatureHelp",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 6, "character": 21 }
        }),
    ))))
    .unwrap();
    assert_eq!(sig1.active_signature, Some(0));
    assert_eq!(sig1.active_parameter, Some(0));
    assert!(sig1.signatures[0].label.contains("fn add(alpha: i64, beta: i64) -> i64"));
    assert_eq!(sig1.signatures[0].parameters.as_ref().unwrap().len(), 2);

    let sig2: SignatureHelp = serde_json::from_value(unwrap_ok(server.handle_message(req(
        5,
        "textDocument/signatureHelp",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 6, "character": 25 }
        }),
    ))))
    .unwrap();
    assert_eq!(sig2.active_parameter, Some(1));

    let _ = std::fs::remove_dir_all(&dir);
}

fn apply_text_edits(src: &str, edits: &[TextEdit]) -> String {
    let line_index = ichor_lsp::text::LineIndex::new(src);
    let mut byte_edits: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|e| {
            let start = line_index.position_to_offset(src, e.range.start);
            let end = line_index.position_to_offset(src, e.range.end);
            (start, end, e.new_text.as_str())
        })
        .collect();
    byte_edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut out = src.to_string();
    for (start, end, text) in byte_edits {
        out.replace_range(start..end, text);
    }
    out
}

#[test]
fn cross_module_colliding_symbols_do_not_leak_in_rename_references_definition_hover_and_signature_help()
{
    let dir = make_temp_dir("cross_module_collisions");
    let alpha_path = dir.join("alpha.ichor");
    let beta_path = dir.join("beta.ichor");
    let main_path = dir.join("main.ichor");

    let alpha_src = "\
pub struct Config {
    pub x: i64,
}

pub fn helper(a: i64) -> i64 {
    return a + 1;
}
";
    let beta_src = "\
pub struct Config {
    pub flag: bool,
}

pub fn helper(b: bool) -> bool {
    return b;
}
";
    let main_src = "\
import alpha;
import beta;

fn main() {
    let a_cfg: alpha::Config = alpha::Config { x: 1 };
    let b_cfg: beta::Config = beta::Config { flag: true };
    let v1 = alpha::helper(a_cfg.x);
    let v2 = beta::helper(b_cfg.flag);
    println_i64(v1);
    if v2 {
        println_i64(0);
    }
}
";
    std::fs::write(&alpha_path, alpha_src).unwrap();
    std::fs::write(&beta_path, beta_src).unwrap();
    std::fs::write(&main_path, main_src).unwrap();

    let alpha_uri = path_to_uri(&std::fs::canonicalize(&alpha_path).unwrap());
    let beta_uri = path_to_uri(&std::fs::canonicalize(&beta_path).unwrap());
    let main_uri = path_to_uri(&std::fs::canonicalize(&main_path).unwrap());

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));
    for (uri, text) in [
        (&alpha_uri, alpha_src),
        (&beta_uri, beta_src),
        (&main_uri, main_src),
    ] {
        server.handle_message(notif(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": "ichor",
                    "version": 1,
                    "text": text
                }
            }),
        ));
    }

    // 1. References on `alpha::helper` (in alpha.ichor line 4, col 8) must NOT include beta.ichor or beta::helper
    let refs_alpha_helper: Vec<Location> =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            2,
            "textDocument/references",
            json!({
                "textDocument": { "uri": alpha_uri },
                "position": { "line": 4, "character": 8 },
                "context": { "includeDeclaration": true }
            }),
        ))))
        .unwrap();
    assert!(
        refs_alpha_helper.iter().all(|l| l.uri != beta_uri),
        "references to alpha::helper leaked into beta.ichor: {:?}",
        refs_alpha_helper
    );
    assert!(
        refs_alpha_helper.iter().any(|l| l.uri == alpha_uri && l.range.start.line == 4),
        "expected alpha.ichor definition in refs: {:?}",
        refs_alpha_helper
    );
    assert!(
        refs_alpha_helper.iter().any(|l| l.uri == main_uri && l.range.start.line == 6),
        "expected main.ichor alpha::helper call in refs: {:?}",
        refs_alpha_helper
    );
    assert!(
        !refs_alpha_helper.iter().any(|l| l.uri == main_uri && l.range.start.line == 7),
        "beta::helper call on line 7 must not appear in alpha::helper refs: {:?}",
        refs_alpha_helper
    );

    // 2. Rename `alpha::helper` -> `alpha_helper`: zero edits to beta.ichor, preserves `beta::helper`
    let rename_helper: WorkspaceEdit =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            3,
            "textDocument/rename",
            json!({
                "textDocument": { "uri": alpha_uri },
                "position": { "line": 4, "character": 8 },
                "newName": "alpha_helper"
            }),
        ))))
        .unwrap();
    let helper_changes = rename_helper.changes.unwrap();
    assert!(
        !helper_changes.contains_key(&beta_uri),
        "rename of alpha::helper must emit zero edits for beta.ichor: {:?}",
        helper_changes
    );
    let main_after_helper = apply_text_edits(main_src, helper_changes.get(&main_uri).unwrap());
    assert!(
        main_after_helper.contains("alpha::alpha_helper(a_cfg.x)"),
        "expected alpha::alpha_helper in main.ichor, got:\n{}",
        main_after_helper
    );
    assert!(
        main_after_helper.contains("beta::helper(b_cfg.flag)"),
        "beta::helper must remain untouched, got:\n{}",
        main_after_helper
    );

    // 3. Rename `alpha::Config` -> `AlphaConfig`: zero edits to beta.ichor, preserves `alpha::` prefix
    let rename_cfg: WorkspaceEdit =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            4,
            "textDocument/rename",
            json!({
                "textDocument": { "uri": alpha_uri },
                "position": { "line": 0, "character": 12 },
                "newName": "AlphaConfig"
            }),
        ))))
        .unwrap();
    let cfg_changes = rename_cfg.changes.unwrap();
    assert!(
        !cfg_changes.contains_key(&beta_uri),
        "rename of alpha::Config must emit zero edits for beta.ichor: {:?}",
        cfg_changes
    );
    let main_after_cfg = apply_text_edits(main_src, cfg_changes.get(&main_uri).unwrap());
    assert!(
        main_after_cfg.contains("let a_cfg: alpha::AlphaConfig = alpha::AlphaConfig { x: 1 };"),
        "expected alpha::AlphaConfig preserving module prefix, got:\n{}",
        main_after_cfg
    );
    assert!(
        main_after_cfg.contains("let b_cfg: beta::Config = beta::Config { flag: true };"),
        "beta::Config must remain untouched, got:\n{}",
        main_after_cfg
    );

    // 4. Definition on `beta::helper` (line 7, col 20) and `beta::Config` (line 5, col 21) -> beta.ichor
    let def_beta_helper: Location =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            5,
            "textDocument/definition",
            json!({
                "textDocument": { "uri": main_uri },
                "position": { "line": 7, "character": 20 }
            }),
        ))))
        .unwrap();
    assert_eq!(def_beta_helper.uri, beta_uri);
    assert_eq!(def_beta_helper.range.start.line, 4);

    let def_beta_cfg: Location =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            6,
            "textDocument/definition",
            json!({
                "textDocument": { "uri": main_uri },
                "position": { "line": 5, "character": 21 }
            }),
        ))))
        .unwrap();
    assert_eq!(def_beta_cfg.uri, beta_uri);
    assert_eq!(def_beta_cfg.range.start.line, 0);

    // 5. Hover on `beta::helper` vs `alpha::helper` returns module-specific signatures
    let hover_beta_helper: Hover =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            7,
            "textDocument/hover",
            json!({
                "textDocument": { "uri": main_uri },
                "position": { "line": 7, "character": 20 }
            }),
        ))))
        .unwrap();
    assert!(
        hover_beta_helper.contents.value.contains("fn helper(b: bool) -> bool"),
        "expected beta::helper signature, got: {}",
        hover_beta_helper.contents.value
    );

    let hover_alpha_helper: Hover =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            8,
            "textDocument/hover",
            json!({
                "textDocument": { "uri": main_uri },
                "position": { "line": 6, "character": 22 }
            }),
        ))))
        .unwrap();
    assert!(
        hover_alpha_helper.contents.value.contains("fn helper(a: i64) -> i64"),
        "expected alpha::helper signature, got: {}",
        hover_alpha_helper.contents.value
    );

    // 6. Signature help inside `beta::helper(b_cfg.flag)` and `alpha::helper(a_cfg.x)`
    let sig_beta: SignatureHelp =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            9,
            "textDocument/signatureHelp",
            json!({
                "textDocument": { "uri": main_uri },
                "position": { "line": 7, "character": 27 }
            }),
        ))))
        .unwrap();
    assert!(
        sig_beta.signatures[0].label.contains("fn helper(b: bool) -> bool"),
        "expected beta::helper signatureHelp, got: {:?}",
        sig_beta
    );

    let sig_alpha: SignatureHelp =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            10,
            "textDocument/signatureHelp",
            json!({
                "textDocument": { "uri": main_uri },
                "position": { "line": 6, "character": 28 }
            }),
        ))))
        .unwrap();
    assert!(
        sig_alpha.signatures[0].label.contains("fn helper(a: i64) -> i64"),
        "expected alpha::helper signatureHelp, got: {:?}",
        sig_alpha
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_module_colliding_enums_variants_and_consts_are_module_qualified() {
    let dir = make_temp_dir("cross_module_enum_const");
    let alpha_path = dir.join("alpha.ichor");
    let beta_path = dir.join("beta.ichor");
    let main_path = dir.join("main.ichor");

    let alpha_src = "\
pub const LIMIT: i64 = 10;

pub enum Status {
    Ok,
    Err,
}
";
    let beta_src = "\
pub const LIMIT: i64 = 99;

pub enum Status {
    Ok,
    Err,
}
";
    let main_src = "\
import alpha;
import beta;

fn main() {
    let a_lim = alpha::LIMIT;
    let b_lim = beta::LIMIT;
    let a_st: alpha::Status = alpha::Status::Ok;
    let b_st: beta::Status = beta::Status::Ok;
    println_i64(a_lim + b_lim);
}
";
    std::fs::write(&alpha_path, alpha_src).unwrap();
    std::fs::write(&beta_path, beta_src).unwrap();
    std::fs::write(&main_path, main_src).unwrap();

    let alpha_uri = path_to_uri(&std::fs::canonicalize(&alpha_path).unwrap());
    let beta_uri = path_to_uri(&std::fs::canonicalize(&beta_path).unwrap());
    let main_uri = path_to_uri(&std::fs::canonicalize(&main_path).unwrap());

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));
    for (uri, text) in [
        (&alpha_uri, alpha_src),
        (&beta_uri, beta_src),
        (&main_uri, main_src),
    ] {
        server.handle_message(notif(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": "ichor",
                    "version": 1,
                    "text": text
                }
            }),
        ));
    }

    // Definition on `beta::LIMIT` (line 5, col 23) -> beta.ichor line 0
    let def_beta_const: Location =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            2,
            "textDocument/definition",
            json!({
                "textDocument": { "uri": main_uri },
                "position": { "line": 5, "character": 23 }
            }),
        ))))
        .unwrap();
    assert_eq!(def_beta_const.uri, beta_uri);
    assert_eq!(def_beta_const.range.start.line, 0);

    // Definition on `beta::Status::Ok` variant (line 7, col 44) -> beta.ichor line 3
    let def_beta_var: Location =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            3,
            "textDocument/definition",
            json!({
                "textDocument": { "uri": main_uri },
                "position": { "line": 7, "character": 44 }
            }),
        ))))
        .unwrap();
    assert_eq!(def_beta_var.uri, beta_uri);
    assert_eq!(def_beta_var.range.start.line, 3);

    // Rename `alpha::LIMIT` -> `ALPHA_LIMIT`: zero edits in beta.ichor
    let rename_const: WorkspaceEdit =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            4,
            "textDocument/rename",
            json!({
                "textDocument": { "uri": alpha_uri },
                "position": { "line": 0, "character": 12 },
                "newName": "ALPHA_LIMIT"
            }),
        ))))
        .unwrap();
    let const_changes = rename_const.changes.unwrap();
    assert!(!const_changes.contains_key(&beta_uri));
    let main_after_const = apply_text_edits(main_src, const_changes.get(&main_uri).unwrap());
    assert!(main_after_const.contains("alpha::ALPHA_LIMIT"));
    assert!(main_after_const.contains("beta::LIMIT"));

    // Rename `alpha::Status::Ok` -> `Success`: zero edits in beta.ichor
    let rename_var: WorkspaceEdit =
        serde_json::from_value(unwrap_ok(server.handle_message(req(
            5,
            "textDocument/rename",
            json!({
                "textDocument": { "uri": alpha_uri },
                "position": { "line": 3, "character": 5 },
                "newName": "Success"
            }),
        ))))
        .unwrap();
    let var_changes = rename_var.changes.unwrap();
    assert!(!var_changes.contains_key(&beta_uri));
    let main_after_var = apply_text_edits(main_src, var_changes.get(&main_uri).unwrap());
    assert!(main_after_var.contains("alpha::Status::Success"));
    assert!(main_after_var.contains("beta::Status::Ok"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn inline_mod_colliding_symbols_isolated_within_same_file() {
    let dir = make_temp_dir("inline_mod_collisions");
    let main_path = dir.join("main.ichor");
    let main_src = "\
mod a {
    pub fn run(x: i64) -> i64 {
        return x + 1;
    }
}

mod b {
    pub fn run(flag: bool) -> bool {
        return flag;
    }
}

fn main() {
    let v1 = a::run(1);
    let v2 = b::run(true);
    println_i64(v1);
}
";
    std::fs::write(&main_path, main_src).unwrap();
    let main_uri = path_to_uri(&std::fs::canonicalize(&main_path).unwrap());

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));
    server.handle_message(notif(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": main_uri,
                "languageId": "ichor",
                "version": 1,
                "text": main_src
            }
        }),
    ));

    // Definition on `a::run` -> line 1; on `b::run` -> line 7
    let def_a: Location = serde_json::from_value(unwrap_ok(server.handle_message(req(
        2,
        "textDocument/definition",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 13, "character": 17 }
        }),
    ))))
    .unwrap();
    assert_eq!(def_a.uri, main_uri);
    assert_eq!(def_a.range.start.line, 1);

    let def_b: Location = serde_json::from_value(unwrap_ok(server.handle_message(req(
        3,
        "textDocument/definition",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 14, "character": 17 }
        }),
    ))))
    .unwrap();
    assert_eq!(def_b.uri, main_uri);
    assert_eq!(def_b.range.start.line, 7);

    // Hover on `a::run` vs `b::run`
    let hover_a: Hover = serde_json::from_value(unwrap_ok(server.handle_message(req(
        4,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 13, "character": 17 }
        }),
    ))))
    .unwrap();
    assert!(hover_a.contents.value.contains("fn run(x: i64) -> i64"));

    let hover_b: Hover = serde_json::from_value(unwrap_ok(server.handle_message(req(
        5,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 14, "character": 17 }
        }),
    ))))
    .unwrap();
    assert!(hover_b.contents.value.contains("fn run(flag: bool) -> bool"));

    // Rename `a::run` -> `run_a` must leave `b::run` untouched
    let rename_a: WorkspaceEdit = serde_json::from_value(unwrap_ok(server.handle_message(req(
        6,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 1, "character": 12 },
            "newName": "run_a"
        }),
    ))))
    .unwrap();
    let changes = rename_a.changes.unwrap();
    let updated = apply_text_edits(main_src, changes.get(&main_uri).unwrap());
    assert!(updated.contains("pub fn run_a(x: i64) -> i64"));
    assert!(updated.contains("let v1 = a::run_a(1);"));
    assert!(updated.contains("pub fn run(flag: bool) -> bool"));
    assert!(updated.contains("let v2 = b::run(true);"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_forms_alias_glob_and_group_resolve_and_preserve_local_aliases_on_rename() {
    let dir = make_temp_dir("import_forms_alias");
    let alpha_path = dir.join("alpha.ichor");
    let beta_path = dir.join("beta.ichor");
    let alias_path = dir.join("alias_user.ichor");
    let group_path = dir.join("group_user.ichor");
    let glob_path = dir.join("glob_user.ichor");

    let alpha_src = "\
pub struct Config {
    pub n: i64,
}

pub fn helper(x: i64) -> i64 {
    return x + 1;
}
";
    let beta_src = "\
pub fn helper(b: bool) -> bool {
    return b;
}
";
    let alias_src = "\
use alpha::helper as h;

fn main() {
    let v = h(1);
    println_i64(v);
}
";
    let group_src = "\
use alpha::{helper, Config};

fn main() {
    let c: Config = Config { n: helper(2) };
    println_i64(c.n);
}
";
    let glob_src = "\
use alpha::*;

fn main() {
    let v = helper(3);
    println_i64(v);
}
";
    std::fs::write(&alpha_path, alpha_src).unwrap();
    std::fs::write(&beta_path, beta_src).unwrap();
    std::fs::write(&alias_path, alias_src).unwrap();
    std::fs::write(&group_path, group_src).unwrap();
    std::fs::write(&glob_path, glob_src).unwrap();

    let alpha_uri = path_to_uri(&std::fs::canonicalize(&alpha_path).unwrap());
    let beta_uri = path_to_uri(&std::fs::canonicalize(&beta_path).unwrap());
    let alias_uri = path_to_uri(&std::fs::canonicalize(&alias_path).unwrap());
    let group_uri = path_to_uri(&std::fs::canonicalize(&group_path).unwrap());
    let glob_uri = path_to_uri(&std::fs::canonicalize(&glob_path).unwrap());

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));
    for (uri, text) in [
        (&alpha_uri, alpha_src),
        (&beta_uri, beta_src),
        (&alias_uri, alias_src),
        (&group_uri, group_src),
        (&glob_uri, glob_src),
    ] {
        server.handle_message(notif(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": "ichor",
                    "version": 1,
                    "text": text
                }
            }),
        ));
    }

    // Definition on aliased call `h(1)` -> alpha.ichor line 4
    let def_alias: Location = serde_json::from_value(unwrap_ok(server.handle_message(req(
        2,
        "textDocument/definition",
        json!({
            "textDocument": { "uri": alias_uri },
            "position": { "line": 3, "character": 12 }
        }),
    ))))
    .unwrap();
    assert_eq!(def_alias.uri, alpha_uri);
    assert_eq!(def_alias.range.start.line, 4);

    // Definition on group-imported `helper(2)` -> alpha.ichor line 4
    let def_group: Location = serde_json::from_value(unwrap_ok(server.handle_message(req(
        3,
        "textDocument/definition",
        json!({
            "textDocument": { "uri": group_uri },
            "position": { "line": 3, "character": 34 }
        }),
    ))))
    .unwrap();
    assert_eq!(def_group.uri, alpha_uri);
    assert_eq!(def_group.range.start.line, 4);

    // Definition on glob-imported `helper(3)` -> alpha.ichor line 4
    let def_glob: Location = serde_json::from_value(unwrap_ok(server.handle_message(req(
        4,
        "textDocument/definition",
        json!({
            "textDocument": { "uri": glob_uri },
            "position": { "line": 3, "character": 14 }
        }),
    ))))
    .unwrap();
    assert_eq!(def_glob.uri, alpha_uri);
    assert_eq!(def_glob.range.start.line, 4);

    // PrepareRename directly on local alias `h` must be rejected
    let prep_alias_err = unwrap_err(server.handle_message(req(
        5,
        "textDocument/prepareRename",
        json!({
            "textDocument": { "uri": alias_uri },
            "position": { "line": 3, "character": 12 }
        }),
    )));
    assert!(
        prep_alias_err.message.contains("alias"),
        "expected prepareRename on local alias `h` to mention alias, got {:?}",
        prep_alias_err
    );

    // Rename `alpha::helper` -> `alpha_helper`:
    // - Updates alpha.ichor, group_user.ichor, glob_user.ichor
    // - Updates `helper` in `use alpha::helper as h;` WITHOUT overwriting `h` at `as h` or `h(1)`
    // - Emits ZERO edits for beta.ichor
    let rename_res: WorkspaceEdit = serde_json::from_value(unwrap_ok(server.handle_message(req(
        6,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": alpha_uri },
            "position": { "line": 4, "character": 8 },
            "newName": "alpha_helper"
        }),
    ))))
    .unwrap();
    let changes = rename_res.changes.unwrap();
    assert!(!changes.contains_key(&beta_uri));

    let alias_after = apply_text_edits(alias_src, changes.get(&alias_uri).unwrap());
    assert!(
        alias_after.contains("use alpha::alpha_helper as h;"),
        "expected import target renamed while preserving alias `h`, got:\n{}",
        alias_after
    );
    assert!(
        alias_after.contains("let v = h(1);"),
        "local alias call site `h(1)` must NOT be overwritten, got:\n{}",
        alias_after
    );

    let group_after = apply_text_edits(group_src, changes.get(&group_uri).unwrap());
    assert!(
        group_after.contains("use alpha::{alpha_helper, Config};")
            && group_after.contains("n: alpha_helper(2)"),
        "expected group import and call renamed, got:\n{}",
        group_after
    );

    let glob_after = apply_text_edits(glob_src, changes.get(&glob_uri).unwrap());
    assert!(
        glob_after.contains("let v = alpha_helper(3);"),
        "expected glob-imported call renamed, got:\n{}",
        glob_after
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unresolved_symbols_in_incomplete_buffer_degrade_gracefully_without_cross_module_leaks() {
    let dir = make_temp_dir("unresolved_graceful");
    let alpha_path = dir.join("alpha.ichor");
    let broken_path = dir.join("broken.ichor");

    let alpha_src = "pub fn helper(x: i64) -> i64 {\n    return x + 1;\n}\n";
    let broken_src = "fn main() {\n    let a = missing_mod::helper(1);\n    let b = helper(2\n";
    std::fs::write(&alpha_path, alpha_src).unwrap();
    std::fs::write(&broken_path, broken_src).unwrap();

    let alpha_uri = path_to_uri(&std::fs::canonicalize(&alpha_path).unwrap());
    let broken_uri = path_to_uri(&std::fs::canonicalize(&broken_path).unwrap());

    let mut server = LspServer::new();
    unwrap_ok(server.handle_message(req(
        1,
        "initialize",
        json!({ "rootUri": path_to_uri(&dir) }),
    )));
    server.handle_message(notif("initialized", json!({})));
    for (uri, text) in [(&alpha_uri, alpha_src), (&broken_uri, broken_src)] {
        server.handle_message(notif(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": "ichor",
                    "version": 1,
                    "text": text
                }
            }),
        ));
    }

    // Rename on unresolved `missing_mod::helper` must fail cleanly without touching alpha.ichor
    let _rename_broken_err = unwrap_err(server.handle_message(req(
        2,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": broken_uri },
            "position": { "line": 1, "character": 26 },
            "newName": "renamed_helper"
        }),
    )));

    // References on `alpha::helper` must NOT include broken.ichor
    let refs_alpha: Vec<Location> = serde_json::from_value(unwrap_ok(server.handle_message(req(
        3,
        "textDocument/references",
        json!({
            "textDocument": { "uri": alpha_uri },
            "position": { "line": 0, "character": 8 },
            "context": { "includeDeclaration": true }
        }),
    ))))
    .unwrap();
    assert!(
        refs_alpha.iter().all(|l| l.uri == alpha_uri),
        "expected references to alpha::helper to exclude unrelated broken.ichor: {:?}",
        refs_alpha
    );

    // Hover and signatureHelp on broken buffer must not panic
    let _ = server.handle_message(req(
        4,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": broken_uri },
            "position": { "line": 1, "character": 26 }
        }),
    ));
    let _ = server.handle_message(req(
        5,
        "textDocument/signatureHelp",
        json!({
            "textDocument": { "uri": broken_uri },
            "position": { "line": 2, "character": 20 }
        }),
    ));

    let _ = std::fs::remove_dir_all(&dir);
}



