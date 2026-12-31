//! In-process fuzz target for `ichor-lsp` Content-Length framing, JSON-RPC message decoding,
//! and sans-I/O `LspServer` request/notification handling.

use std::io::Cursor;

use ichor_lsp::{read_message, LspServer, Message, Notification, Request, RequestId};
use serde_json::json;

use crate::FuzzTarget;

pub struct LspTarget;

impl FuzzTarget for LspTarget {
    const NAME: &'static str = "fuzz_lsp";

    fn run(data: &[u8]) {
        // 1. Fuzz raw LSP Content-Length framing and JSON-RPC deserialization.
        let mut cursor = Cursor::new(data);
        let mut server = LspServer::new();
        let mut decoded_count = 0usize;
        while decoded_count < 16 {
            match read_message(&mut cursor) {
                Ok(Some(msg)) => {
                    let _ = server.handle_message(msg);
                    decoded_count += 1;
                }
                _ => break,
            }
        }

        // 2. Fuzz raw JSON-RPC message parsing directly (without framing headers).
        if let Ok(msg) = serde_json::from_slice::<Message>(data) {
            let _ = server.handle_message(msg);
        }

        // 3. Fuzz sans-I/O document analysis and editor queries with arbitrary `.ichor` text.
        let text = String::from_utf8_lossy(data);
        let uri = "file:///fuzz/main.ichor";
        let _ = server.handle_message(Message::Request(Request {
            jsonrpc: "2.0".to_string(),
            id: RequestId::Int(1),
            method: "initialize".to_string(),
            params: Some(json!({})),
        }));
        let _ = server.handle_message(Message::Notification(Notification {
            jsonrpc: "2.0".to_string(),
            method: "textDocument/didOpen".to_string(),
            params: Some(json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": "ichor",
                    "version": 1,
                    "text": text.as_ref(),
                }
            })),
        }));
        let line = data.first().copied().unwrap_or(0) as u32 % 16;
        let col = data.get(1).copied().unwrap_or(0) as u32 % 32;
        for (idx, method) in [
            "textDocument/hover",
            "textDocument/completion",
            "textDocument/definition",
            "textDocument/documentSymbol",
            "textDocument/formatting",
        ]
        .iter()
        .enumerate()
        {
            let _ = server.handle_message(Message::Request(Request {
                jsonrpc: "2.0".to_string(),
                id: RequestId::Int((idx + 2) as i64),
                method: (*method).to_string(),
                params: Some(json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line, "character": col },
                    "options": { "tabSize": 4, "insertSpaces": true },
                })),
            }));
        }
    }
}
