use ichor_span::{Diagnostic, Span};

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    // Keywords
    Fn,
    Async,
    Await,
    Struct,
    Enum,
    Match,
    Trait,
    Impl,
    For,
    Mod,
    Pub,
    Use,
    Import,
    Let,
    Mut,
    If,
    Else,
    While,
    Return,
    Break,
    Continue,
    True,
    False,
    As,
    Unsafe,
    Extern,
    Static,
    Const,

    // Identifiers & Literals
    Ident(String),
    IntLit(i64),
    FloatLit(f64),
    StringLit(String),

    // Operators
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    EqEq,
    Bang,
    BangEq,
    Lt,
    Le,
    Gt,
    Ge,
    Amp,
    AmpAmp,
    Pipe,
    PipePipe,
    Caret,
    Shl,
    Shr,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    Arrow,    // ->
    FatArrow, // =>
    Question, // ?

    // Delimiters & Punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    ColonColon,
    Semi,
    Dot,
    Hash,
    At,

    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Fast single-pass byte-slice lexer.
pub fn lex(source: &str) -> Result<Vec<Token>, Vec<Diagnostic>> {
    let (tokens, errors) = lex_lossy(source);
    if errors.is_empty() {
        Ok(tokens)
    } else {
        Err(errors)
    }
}

/// Error-recovering single-pass lexer that always returns all valid tokens alongside any diagnostics.
pub fn lex_lossy(source: &str) -> (Vec<Token>, Vec<Diagnostic>) {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut tokens = Vec::with_capacity(len / 4 + 8);
    let mut errors = Vec::new();

    while pos < len {
        let b = bytes[pos];
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => {
                pos += 1;
            }
            b'/' if pos + 1 < len && bytes[pos + 1] == b'/' => {
                pos += 2;
                while pos < len && bytes[pos] != b'\n' {
                    pos += 1;
                }
            }
            b'/' if pos + 1 < len && bytes[pos + 1] == b'*' => {
                let start = pos;
                pos += 2;
                let mut closed = false;
                while pos + 1 < len {
                    if bytes[pos] == b'*' && bytes[pos + 1] == b'/' {
                        pos += 2;
                        closed = true;
                        break;
                    }
                    pos += 1;
                }
                if !closed {
                    errors.push(Diagnostic::error(
                        "E0101",
                        "unterminated block comment",
                        Span::new(start, len),
                    ));
                    break;
                }
            }
            b'(' => {
                tokens.push(Token { kind: TokenKind::LParen, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b')' => {
                tokens.push(Token { kind: TokenKind::RParen, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b'{' => {
                tokens.push(Token { kind: TokenKind::LBrace, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b'}' => {
                tokens.push(Token { kind: TokenKind::RBrace, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b'[' => {
                tokens.push(Token { kind: TokenKind::LBracket, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b']' => {
                tokens.push(Token { kind: TokenKind::RBracket, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b',' => {
                tokens.push(Token { kind: TokenKind::Comma, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b':' => {
                if pos + 1 < len && bytes[pos + 1] == b':' {
                    tokens.push(Token { kind: TokenKind::ColonColon, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Colon, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b';' => {
                tokens.push(Token { kind: TokenKind::Semi, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b'.' => {
                tokens.push(Token { kind: TokenKind::Dot, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b'#' => {
                tokens.push(Token { kind: TokenKind::Hash, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b'?' => {
                tokens.push(Token { kind: TokenKind::Question, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b'@' => {
                tokens.push(Token { kind: TokenKind::At, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b'%' => {
                tokens.push(Token { kind: TokenKind::Percent, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b'^' => {
                tokens.push(Token { kind: TokenKind::Caret, span: Span::new(pos, pos + 1) });
                pos += 1;
            }
            b'+' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    tokens.push(Token { kind: TokenKind::PlusEq, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Plus, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b'-' => {
                if pos + 1 < len && bytes[pos + 1] == b'>' {
                    tokens.push(Token { kind: TokenKind::Arrow, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else if pos + 1 < len && bytes[pos + 1] == b'=' {
                    tokens.push(Token { kind: TokenKind::MinusEq, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Minus, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b'*' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    tokens.push(Token { kind: TokenKind::StarEq, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Star, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b'/' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    tokens.push(Token { kind: TokenKind::SlashEq, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Slash, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b'=' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    tokens.push(Token { kind: TokenKind::EqEq, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else if pos + 1 < len && bytes[pos + 1] == b'>' {
                    tokens.push(Token { kind: TokenKind::FatArrow, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Eq, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b'!' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    tokens.push(Token { kind: TokenKind::BangEq, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Bang, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b'<' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    tokens.push(Token { kind: TokenKind::Le, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else if pos + 1 < len && bytes[pos + 1] == b'<' {
                    tokens.push(Token { kind: TokenKind::Shl, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Lt, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b'>' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    tokens.push(Token { kind: TokenKind::Ge, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else if pos + 1 < len && bytes[pos + 1] == b'>' {
                    tokens.push(Token { kind: TokenKind::Shr, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Gt, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b'&' => {
                if pos + 1 < len && bytes[pos + 1] == b'&' {
                    tokens.push(Token { kind: TokenKind::AmpAmp, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Amp, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b'|' => {
                if pos + 1 < len && bytes[pos + 1] == b'|' {
                    tokens.push(Token { kind: TokenKind::PipePipe, span: Span::new(pos, pos + 2) });
                    pos += 2;
                } else {
                    tokens.push(Token { kind: TokenKind::Pipe, span: Span::new(pos, pos + 1) });
                    pos += 1;
                }
            }
            b'0'..=b'9' => {
                let start = pos;
                if b == b'0' && pos + 1 < len && (bytes[pos + 1] == b'x' || bytes[pos + 1] == b'X') {
                    pos += 2;
                    let hex_start = pos;
                    while pos < len && (bytes[pos].is_ascii_hexdigit() || bytes[pos] == b'_') {
                        pos += 1;
                    }
                    let raw = &source[hex_start..pos];
                    let clean: String = raw.chars().filter(|&c| c != '_').collect();
                    if clean.is_empty() {
                        errors.push(Diagnostic::error(
                            "E0103",
                            "empty hexadecimal integer literal",
                            Span::new(start, pos),
                        ));
                    } else {
                        match u64::from_str_radix(&clean, 16) {
                            Ok(val) => tokens.push(Token {
                                kind: TokenKind::IntLit(val as i64),
                                span: Span::new(start, pos),
                            }),
                            Err(_) => errors.push(Diagnostic::error(
                                "E0103",
                                format!("invalid hexadecimal literal `0x{}`", raw),
                                Span::new(start, pos),
                            )),
                        }
                    }
                    continue;
                }
                let mut is_float = false;
                while pos < len && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
                    pos += 1;
                }
                if pos + 1 < len && bytes[pos] == b'.' && bytes[pos + 1].is_ascii_digit() {
                    is_float = true;
                    pos += 1;
                    while pos < len && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
                        pos += 1;
                    }
                }
                let raw = &source[start..pos];
                let clean: String = raw.chars().filter(|&c| c != '_').collect();
                if is_float {
                    match clean.parse::<f64>() {
                        Ok(val) => tokens.push(Token {
                            kind: TokenKind::FloatLit(val),
                            span: Span::new(start, pos),
                        }),
                        Err(_) => errors.push(Diagnostic::error(
                            "E0102",
                            format!("invalid float literal `{}`", raw),
                            Span::new(start, pos),
                        )),
                    }
                } else {
                    match clean.parse::<i64>() {
                        Ok(val) => tokens.push(Token {
                            kind: TokenKind::IntLit(val),
                            span: Span::new(start, pos),
                        }),
                        Err(_) => errors.push(Diagnostic::error(
                            "E0103",
                            format!("invalid integer literal `{}`", raw),
                            Span::new(start, pos),
                        )),
                    }
                }
            }
            b'"' => {
                let start = pos;
                pos += 1;
                let mut val = String::new();
                let mut closed = false;
                while pos < len {
                    let ch = bytes[pos];
                    if ch == b'"' {
                        pos += 1;
                        closed = true;
                        break;
                    } else if ch == b'\\' && pos + 1 < len {
                        pos += 1;
                        let esc = match bytes[pos] {
                            b'n' => '\n',
                            b'r' => '\r',
                            b't' => '\t',
                            b'\\' => '\\',
                            b'"' => '"',
                            b'0' => '\0',
                            other => other as char,
                        };
                        val.push(esc);
                        pos += 1;
                    } else {
                        val.push(ch as char);
                        pos += 1;
                    }
                }
                if !closed {
                    errors.push(Diagnostic::error(
                        "E0105",
                        "unterminated string literal",
                        Span::new(start, len),
                    ));
                } else {
                    tokens.push(Token {
                        kind: TokenKind::StringLit(val),
                        span: Span::new(start, pos),
                    });
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = pos;
                pos += 1;
                while pos < len && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                    pos += 1;
                }
                let ident = &source[start..pos];
                let kind = match ident {
                    "fn" => TokenKind::Fn,
                    "async" => TokenKind::Async,
                    "await" => TokenKind::Await,
                    "struct" => TokenKind::Struct,
                    "enum" => TokenKind::Enum,
                    "match" => TokenKind::Match,
                    "trait" => TokenKind::Trait,
                    "impl" => TokenKind::Impl,
                    "for" => TokenKind::For,
                    "mod" => TokenKind::Mod,
                    "pub" => TokenKind::Pub,
                    "use" => TokenKind::Use,
                    "import" => TokenKind::Import,
                    "let" => TokenKind::Let,
                    "mut" => TokenKind::Mut,
                    "if" => TokenKind::If,
                    "else" => TokenKind::Else,
                    "while" => TokenKind::While,
                    "return" => TokenKind::Return,
                    "break" => TokenKind::Break,
                    "continue" => TokenKind::Continue,
                    "true" => TokenKind::True,
                    "false" => TokenKind::False,
                    "as" => TokenKind::As,
                    "unsafe" => TokenKind::Unsafe,
                    "extern" => TokenKind::Extern,
                    "static" => TokenKind::Static,
                    "const" => TokenKind::Const,
                    _ => TokenKind::Ident(ident.to_string()),
                };
                tokens.push(Token { kind, span: Span::new(start, pos) });
            }
            _ => {
                errors.push(Diagnostic::error(
                    "E0104",
                    format!("unexpected character `{}`", b as char),
                    Span::new(pos, pos + 1),
                ));
                pos += 1;
            }
        }
    }

    tokens.push(Token { kind: TokenKind::Eof, span: Span::new(len, len) });

    (tokens, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_function_and_literals() {
        let src = "fn main() -> i64 { let x = 1_000; let y = 3.14; return x; }";
        let tokens = lex(src).unwrap();
        assert_eq!(tokens[0].kind, TokenKind::Fn);
        assert_eq!(tokens[1].kind, TokenKind::Ident("main".into()));
        assert!(tokens.iter().any(|t| t.kind == TokenKind::IntLit(1000)));
        assert!(tokens.iter().any(|t| t.kind == TokenKind::FloatLit(3.14)));
        assert_eq!(tokens.last().unwrap().kind, TokenKind::Eof);
    }

    #[test]
    fn lexes_layout_attributes() {
        let src = "@repr(C) @align(64) @layout(SoA) struct Foo { a: i64 }";
        let tokens = lex(src).unwrap();
        assert_eq!(tokens[0].kind, TokenKind::At);
        assert_eq!(tokens[1].kind, TokenKind::Ident("repr".into()));
    }

    #[test]
    fn rejects_invalid_character() {
        let res = lex("fn main() { $ }");
        assert!(res.is_err());
    }
}
