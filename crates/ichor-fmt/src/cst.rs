use ichor_lexer::{lex_lossy, Token, TokenKind};
use ichor_span::{Diagnostic, Span};

/// Classification of lossless source trivia preserved by the CST.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriviaKind {
    /// Horizontal spaces or tabs (`' '`, `'\t'`, standalone `'\r'`).
    Whitespace,
    /// Line break (`"\n"` or `"\r\n"`).
    Newline,
    /// Single-line comment (`// ...`, excluding trailing newline).
    LineComment,
    /// Doc comment (`/// ...` or `//! ...`, excluding trailing newline).
    DocComment,
    /// Block comment (`/* ... */`, supporting arbitrary nesting).
    BlockComment,
}

/// A single lossless trivia piece carrying its exact source text and byte span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trivia {
    pub kind: TriviaKind,
    pub text: String,
    pub span: Span,
}

impl Trivia {
    pub fn is_comment(&self) -> bool {
        matches!(
            self.kind,
            TriviaKind::LineComment | TriviaKind::DocComment | TriviaKind::BlockComment
        )
    }

    pub fn is_newline(&self) -> bool {
        self.kind == TriviaKind::Newline
    }

    pub fn is_whitespace(&self) -> bool {
        self.kind == TriviaKind::Whitespace
    }
}

/// A lossless CST token preserving exact original lexeme text and attached leading trivia.
#[derive(Debug, Clone, PartialEq)]
pub struct CstToken {
    pub kind: TokenKind,
    pub text: String,
    pub span: Span,
    pub leading_trivia: Vec<Trivia>,
    pub is_interpolated_string: bool,
}

/// Kind of hierarchical Concrete Syntax Tree node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CstNodeKind {
    File,
    BraceGroup,
    ParenGroup,
    BracketGroup,
}

/// Element inside a CST node: either a nested subtree or a leaf token.
#[derive(Debug, Clone, PartialEq)]
pub enum CstElement {
    Node(CstNode),
    Token(CstToken),
}

/// A hierarchical, 100% lossless Concrete Syntax Tree node.
#[derive(Debug, Clone, PartialEq)]
pub struct CstNode {
    pub kind: CstNodeKind,
    pub children: Vec<CstElement>,
    pub span: Span,
}

impl CstNode {
    /// Reconstructs the exact original source text byte-for-byte from the CST.
    pub fn to_source_text(&self) -> String {
        let mut out = String::new();
        self.write_source_text(&mut out);
        out
    }

    fn write_source_text(&self, out: &mut String) {
        for child in &self.children {
            match child {
                CstElement::Node(node) => node.write_source_text(out),
                CstElement::Token(tok) => {
                    for trivia in &tok.leading_trivia {
                        out.push_str(&trivia.text);
                    }
                    out.push_str(&tok.text);
                }
            }
        }
    }

    /// Flattens all leaf tokens (including `Eof`) in source order.
    pub fn flatten_tokens(&self) -> Vec<&CstToken> {
        let mut out = Vec::new();
        self.collect_tokens(&mut out);
        out
    }

    fn collect_tokens<'a>(&'a self, out: &mut Vec<&'a CstToken>) {
        for child in &self.children {
            match child {
                CstElement::Node(node) => node.collect_tokens(out),
                CstElement::Token(tok) => out.push(tok),
            }
        }
    }

    /// Collects all comments preserved in this CST in source order.
    pub fn all_comments(&self) -> Vec<&Trivia> {
        let mut comments = Vec::new();
        for tok in self.flatten_tokens() {
            for t in &tok.leading_trivia {
                if t.is_comment() {
                    comments.push(t);
                }
            }
        }
        comments
    }
}

/// Parses `.ichor` source into a lossless CST, failing if lexing produces errors.
pub fn parse_cst(source: &str) -> Result<CstNode, Vec<Diagnostic>> {
    let (cst, errors) = parse_cst_lossy(source);
    if errors.is_empty() {
        Ok(cst)
    } else {
        Err(errors)
    }
}

/// Error-recovering lossless CST parser that always preserves 100% of input bytes.
pub fn parse_cst_lossy(source: &str) -> (CstNode, Vec<Diagnostic>) {
    let (raw_tokens, errors) = lex_lossy(source);
    let cst_tokens = build_cst_tokens(source, &raw_tokens);
    let root = build_cst_tree(cst_tokens, source.len());
    (root, errors)
}

fn build_cst_tokens(source: &str, raw_tokens: &[Token]) -> Vec<CstToken> {
    let mut out = Vec::with_capacity(raw_tokens.len());
    let mut cursor = 0usize;
    let mut i = 0usize;

    while i < raw_tokens.len() {
        let tok = &raw_tokens[i];
        if tok.kind == TokenKind::Eof {
            let leading_trivia = scan_trivia(source, cursor, source.len());
            out.push(CstToken {
                kind: TokenKind::Eof,
                text: String::new(),
                span: Span::new(source.len(), source.len()),
                leading_trivia,
                is_interpolated_string: false,
            });
            cursor = source.len();
            break;
        }

        // Collapse interpolated string sequences (`InterpStart .. InterpEnd`) into an atomic
        // verbatim token so formatting never mutates bytes inside string literals.
        if matches!(tok.kind, TokenKind::InterpStart(_)) {
            let start = tok.span.start.min(source.len());
            let mut end = tok.span.end.min(source.len());
            let mut depth = 1usize;
            let mut j = i + 1;
            while j < raw_tokens.len() && depth > 0 {
                match raw_tokens[j].kind {
                    TokenKind::InterpStart(_) => depth += 1,
                    TokenKind::InterpEnd(_) => {
                        depth -= 1;
                        if depth == 0 {
                            end = raw_tokens[j].span.end.min(source.len());
                        }
                    }
                    TokenKind::Eof => break,
                    _ => {}
                }
                j += 1;
            }
            let leading_trivia = if start >= cursor {
                scan_trivia(source, cursor, start)
            } else {
                Vec::new()
            };
            let slice_start = start.max(cursor).min(source.len());
            let slice_end = end.max(slice_start).min(source.len());
            out.push(CstToken {
                kind: TokenKind::StringLit(source[slice_start..slice_end].to_string()),
                text: source[slice_start..slice_end].to_string(),
                span: Span::new(slice_start, slice_end),
                leading_trivia,
                is_interpolated_string: true,
            });
            cursor = slice_end;
            i = j;
            continue;
        }

        let start = tok.span.start.min(source.len());
        let end = tok.span.end.min(source.len());
        if end < cursor {
            // Skip overlapping recovery tokens if any.
            i += 1;
            continue;
        }
        let leading_trivia = if start > cursor {
            scan_trivia(source, cursor, start)
        } else {
            Vec::new()
        };
        let tok_start = start.max(cursor);
        let tok_end = end.max(tok_start);
        out.push(CstToken {
            kind: tok.kind.clone(),
            text: source[tok_start..tok_end].to_string(),
            span: Span::new(tok_start, tok_end),
            leading_trivia,
            is_interpolated_string: false,
        });
        cursor = tok_end;
        i += 1;
    }

    if out.last().map(|t| t.kind != TokenKind::Eof).unwrap_or(true) {
        let leading_trivia = scan_trivia(source, cursor, source.len());
        out.push(CstToken {
            kind: TokenKind::Eof,
            text: String::new(),
            span: Span::new(source.len(), source.len()),
            leading_trivia,
            is_interpolated_string: false,
        });
    }

    out
}

/// Scans `source[start..end]` into exact, contiguous, lossless `Trivia` pieces.
pub fn scan_trivia(source: &str, start: usize, end: usize) -> Vec<Trivia> {
    let mut out = Vec::new();
    let bytes = source.as_bytes();
    let mut pos = start;

    while pos < end {
        let b = bytes[pos];
        if b == b'\n' {
            out.push(Trivia {
                kind: TriviaKind::Newline,
                text: "\n".to_string(),
                span: Span::new(pos, pos + 1),
            });
            pos += 1;
        } else if b == b'\r' && pos + 1 < end && bytes[pos + 1] == b'\n' {
            out.push(Trivia {
                kind: TriviaKind::Newline,
                text: "\r\n".to_string(),
                span: Span::new(pos, pos + 2),
            });
            pos += 2;
        } else if b == b' ' || b == b'\t' || b == b'\r' {
            let ws_start = pos;
            pos += 1;
            while pos < end {
                let c = bytes[pos];
                if c == b' ' || c == b'\t' || (c == b'\r' && !(pos + 1 < end && bytes[pos + 1] == b'\n')) {
                    pos += 1;
                } else {
                    break;
                }
            }
            out.push(Trivia {
                kind: TriviaKind::Whitespace,
                text: source[ws_start..pos].to_string(),
                span: Span::new(ws_start, pos),
            });
        } else if b == b'/' && pos + 1 < end && bytes[pos + 1] == b'/' {
            let c_start = pos;
            pos += 2;
            while pos < end && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                pos += 1;
            }
            let text = &source[c_start..pos];
            let kind = if (text.starts_with("///") && !text.starts_with("////"))
                || text.starts_with("//!")
            {
                TriviaKind::DocComment
            } else {
                TriviaKind::LineComment
            };
            out.push(Trivia {
                kind,
                text: text.to_string(),
                span: Span::new(c_start, pos),
            });
        } else if b == b'/' && pos + 1 < end && bytes[pos + 1] == b'*' {
            let c_start = pos;
            pos += 2;
            let mut depth = 1usize;
            while pos < end && depth > 0 {
                if pos + 1 < end && bytes[pos] == b'/' && bytes[pos + 1] == b'*' {
                    depth += 1;
                    pos += 2;
                } else if pos + 1 < end && bytes[pos] == b'*' && bytes[pos + 1] == b'/' {
                    depth -= 1;
                    pos += 2;
                } else {
                    pos += 1;
                }
            }
            out.push(Trivia {
                kind: TriviaKind::BlockComment,
                text: source[c_start..pos].to_string(),
                span: Span::new(c_start, pos),
            });
        } else {
            // Defensive fallback for unexpected bytes during error recovery so we stay 100% lossless.
            let raw_start = pos;
            pos += 1;
            while pos < end && !source.is_char_boundary(pos) {
                pos += 1;
            }
            out.push(Trivia {
                kind: TriviaKind::Whitespace,
                text: source[raw_start..pos].to_string(),
                span: Span::new(raw_start, pos),
            });
        }
    }

    out
}

fn build_cst_tree(tokens: Vec<CstToken>, source_len: usize) -> CstNode {
    struct Frame {
        kind: CstNodeKind,
        expected_close: Option<TokenKind>,
        children: Vec<CstElement>,
        start: usize,
    }

    let mut stack = vec![Frame {
        kind: CstNodeKind::File,
        expected_close: None,
        children: Vec::new(),
        start: 0,
    }];

    for tok in tokens {
        match tok.kind {
            TokenKind::LBrace | TokenKind::ClosureOpen => {
                let start = tok
                    .leading_trivia
                    .first()
                    .map(|t| t.span.start)
                    .unwrap_or(tok.span.start);
                stack.push(Frame {
                    kind: CstNodeKind::BraceGroup,
                    expected_close: Some(TokenKind::RBrace),
                    children: vec![CstElement::Token(tok)],
                    start,
                });
            }
            TokenKind::LParen => {
                let start = tok
                    .leading_trivia
                    .first()
                    .map(|t| t.span.start)
                    .unwrap_or(tok.span.start);
                stack.push(Frame {
                    kind: CstNodeKind::ParenGroup,
                    expected_close: Some(TokenKind::RParen),
                    children: vec![CstElement::Token(tok)],
                    start,
                });
            }
            TokenKind::LBracket => {
                let start = tok
                    .leading_trivia
                    .first()
                    .map(|t| t.span.start)
                    .unwrap_or(tok.span.start);
                stack.push(Frame {
                    kind: CstNodeKind::BracketGroup,
                    expected_close: Some(TokenKind::RBracket),
                    children: vec![CstElement::Token(tok)],
                    start,
                });
            }
            TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => {
                let matches_top = stack
                    .last()
                    .and_then(|f| f.expected_close.as_ref())
                    .map(|exp| *exp == tok.kind)
                    .unwrap_or(false);
                if matches_top && stack.len() > 1 {
                    let mut frame = stack.pop().unwrap();
                    let end = tok.span.end;
                    frame.children.push(CstElement::Token(tok));
                    let node = CstNode {
                        kind: frame.kind,
                        children: frame.children,
                        span: Span::new(frame.start, end),
                    };
                    stack.last_mut().unwrap().children.push(CstElement::Node(node));
                } else {
                    stack.last_mut().unwrap().children.push(CstElement::Token(tok));
                }
            }
            TokenKind::Eof => {
                // Close any unclosed frames gracefully before attaching Eof to File root.
                while stack.len() > 1 {
                    let frame = stack.pop().unwrap();
                    let node = CstNode {
                        kind: frame.kind,
                        children: frame.children,
                        span: Span::new(frame.start, source_len),
                    };
                    stack.last_mut().unwrap().children.push(CstElement::Node(node));
                }
                stack.last_mut().unwrap().children.push(CstElement::Token(tok));
            }
            _ => {
                stack.last_mut().unwrap().children.push(CstElement::Token(tok));
            }
        }
    }

    while stack.len() > 1 {
        let frame = stack.pop().unwrap();
        let node = CstNode {
            kind: frame.kind,
            children: frame.children,
            span: Span::new(frame.start, source_len),
        };
        stack.last_mut().unwrap().children.push(CstElement::Node(node));
    }

    let root = stack.pop().unwrap();
    CstNode {
        kind: CstNodeKind::File,
        children: root.children,
        span: Span::new(0, source_len),
    }
}
