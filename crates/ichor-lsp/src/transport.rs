use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use crate::db::CancellationToken;
use crate::protocol::{CancelParams, Message, RequestId};
use crate::server::LspServer;

/// Maximum allowed LSP JSON-RPC payload size (16 MiB) to prevent OOM on untrusted headers.
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Reads a single LSP Content-Length framed JSON-RPC message from `reader`.
/// Returns `Ok(None)` on clean EOF.
pub fn read_message<R: BufRead>(reader: &mut R) -> io::Result<Option<Message>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            if name.eq_ignore_ascii_case("Content-Length") {
                if let Ok(len) = val.trim().parse::<usize>() {
                    content_length = Some(len);
                }
            }
        }
    }

    let len = content_length.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length header")
    })?;
    if len > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Content-Length {} exceeds maximum {}", len, MAX_MESSAGE_BYTES),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    let msg: Message = serde_json::from_slice(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some(msg))
}

/// Writes a single LSP Content-Length framed JSON-RPC message to `writer`.
pub fn write_message<W: Write>(writer: &mut W, msg: &Message) -> io::Result<()> {
    let payload = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write!(writer, "Content-Length: {}\r\n\r\n", payload.len())?;
    writer.write_all(&payload)?;
    writer.flush()
}

/// Runs the LSP 3.17 server over standard input/output with concurrent `$/cancelRequest` handling.
pub fn run_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    run_transport(BufReader::new(stdin), BufWriter::new(stdout))
}

/// Runs the LSP server over arbitrary `BufRead` + `Write` streams.
/// A dedicated reader thread decodes incoming frames and immediately signals `CancellationToken`s
/// when `$/cancelRequest` arrives while another request is being analyzed.
pub fn run_transport<R, W>(mut reader: R, mut writer: W) -> io::Result<()>
where
    R: BufRead + Send + 'static,
    W: Write,
{
    let (tx, rx) = mpsc::channel::<(Message, CancellationToken)>();
    let tokens: Arc<Mutex<HashMap<RequestId, CancellationToken>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let tokens_reader = Arc::clone(&tokens);

    let reader_handle = thread::spawn(move || {
        while let Ok(Some(msg)) = read_message(&mut reader) {
            if let Message::Notification(ref n) = msg {
                if n.method == "$/cancelRequest" {
                    if let Some(params) = &n.params {
                        if let Ok(cp) = serde_json::from_value::<CancelParams>(params.clone()) {
                            if let Ok(guard) = tokens_reader.lock() {
                                if let Some(tok) = guard.get(&cp.id) {
                                    tok.cancel();
                                }
                            }
                        }
                    }
                    let _ = tx.send((msg, CancellationToken::new()));
                    continue;
                }
            }
            let tok = CancellationToken::new();
            if let Message::Request(ref r) = msg {
                if let Ok(mut guard) = tokens_reader.lock() {
                    guard.insert(r.id.clone(), tok.clone());
                }
            }
            if tx.send((msg, tok)).is_err() {
                break;
            }
        }
    });

    let mut server = LspServer::new();
    while let Ok((msg, tok)) = rx.recv() {
        let req_id = match &msg {
            Message::Request(r) => Some(r.id.clone()),
            _ => None,
        };
        let outputs = server.handle_message_with_token(msg, tok, None);
        if let Some(id) = req_id {
            if let Ok(mut guard) = tokens.lock() {
                guard.remove(&id);
            }
        }
        for out in outputs {
            write_message(&mut writer, &out)?;
        }
        if server.should_exit {
            break;
        }
    }

    let _ = reader_handle.join();
    Ok(())
}
