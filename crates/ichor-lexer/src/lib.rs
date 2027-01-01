use ichor_span::{Diagnostic, Span};

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    // Keywords
    Fn,
    Async,
    Await,
    Struct,
    Enum,
    Trait,
    Impl,
    Effect,
    Type,
    Mod,
    Use,
    Import,
    Pub,
    Pkg,
    Super,
    Let,
    Mut,
    Move,
    View,
    If,
    Else,
    While,
    For,
    In,
    Loop,
    Match,
    Return,
    Break,
    Continue,
    Provide,
    Try,
    Catch,
    Fails,
    Needs,
    Where,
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
    CharLit(char),
    StringLit(String),
    InterpStart(String),
    InterpMid(String),
    InterpEnd(String),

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
    Tilde,
    Shl,
    Shr,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    Arrow,    // ->
    FatArrow, // =>
    Question, // ?
    DotDot,   // ..
    DotDotEq, // ..=

    // Delimiters & Punctuation
    LParen,
    RParen,
    LBrace,
    ClosureOpen, // `{` followed on same line by `|` or `||`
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
    pub newline_before: bool,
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

/// Hard recursion depth limit for nested string interpolations to prevent stack overflow.
const MAX_INTERP_DEPTH: usize = 64;

/// Error-recovering single-pass lexer that always returns all valid tokens alongside any diagnostics.
pub fn lex_lossy(source: &str) -> (Vec<Token>, Vec<Diagnostic>) {
    lex_lossy_with_offset(source, 0, 0)
}

fn lex_lossy_with_offset(
    source: &str,
    base_offset: usize,
    depth: usize,
) -> (Vec<Token>, Vec<Diagnostic>) {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut tokens = Vec::with_capacity(len / 4 + 8);
    let mut errors = Vec::new();
    let mut saw_newline = false;
    let mut interp_limit_reported = false;

    macro_rules! push_tok {
        ($kind:expr, $start:expr, $end:expr) => {{
            tokens.push(Token {
                kind: $kind,
                span: Span::new(base_offset + $start, base_offset + $end),
                newline_before: saw_newline,
            });
            saw_newline = false;
        }};
    }

    while pos < len {
        let b = bytes[pos];
        match b {
            b' ' | b'\t' | b'\r' => {
                pos += 1;
            }
            b'\n' => {
                saw_newline = true;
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
                let mut depth = 1usize;
                while pos < len && depth > 0 {
                    if bytes[pos] == b'\n' {
                        saw_newline = true;
                        pos += 1;
                    } else if pos + 1 < len && bytes[pos] == b'/' && bytes[pos + 1] == b'*' {
                        depth += 1;
                        pos += 2;
                    } else if pos + 1 < len && bytes[pos] == b'*' && bytes[pos + 1] == b'/' {
                        depth -= 1;
                        pos += 2;
                    } else {
                        pos += 1;
                    }
                }
                if depth > 0 {
                    errors.push(Diagnostic::error(
                        "E0101",
                        "unterminated block comment",
                        Span::new(base_offset + start, base_offset + len),
                    ));
                    break;
                }
            }
            b'(' => {
                push_tok!(TokenKind::LParen, pos, pos + 1);
                pos += 1;
            }
            b')' => {
                push_tok!(TokenKind::RParen, pos, pos + 1);
                pos += 1;
            }
            b'{' => {
                let start = pos;
                pos += 1;
                // §2.7: peek past horizontal whitespace and inline block comments for `|`
                let mut scan = pos;
                while scan < len {
                    match bytes[scan] {
                        b' ' | b'\t' | b'\r' => scan += 1,
                        b'/' if scan + 1 < len && bytes[scan + 1] == b'*' => {
                            let mut c = scan + 2;
                            let mut depth = 1usize;
                            let mut has_nl = false;
                            while c < len && depth > 0 {
                                if bytes[c] == b'\n' {
                                    has_nl = true;
                                    break;
                                } else if c + 1 < len && bytes[c] == b'/' && bytes[c + 1] == b'*' {
                                    depth += 1;
                                    c += 2;
                                } else if c + 1 < len && bytes[c] == b'*' && bytes[c + 1] == b'/' {
                                    depth -= 1;
                                    c += 2;
                                } else {
                                    c += 1;
                                }
                            }
                            if has_nl || depth > 0 {
                                break;
                            }
                            scan = c;
                        }
                        _ => break,
                    }
                }
                if scan < len && bytes[scan] == b'|' {
                    push_tok!(TokenKind::ClosureOpen, start, pos);
                } else {
                    push_tok!(TokenKind::LBrace, start, pos);
                }
            }
            b'}' => {
                push_tok!(TokenKind::RBrace, pos, pos + 1);
                pos += 1;
            }
            b'[' => {
                push_tok!(TokenKind::LBracket, pos, pos + 1);
                pos += 1;
            }
            b']' => {
                push_tok!(TokenKind::RBracket, pos, pos + 1);
                pos += 1;
            }
            b',' => {
                push_tok!(TokenKind::Comma, pos, pos + 1);
                pos += 1;
            }
            b':' => {
                if pos + 1 < len && bytes[pos + 1] == b':' {
                    push_tok!(TokenKind::ColonColon, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Colon, pos, pos + 1);
                    pos += 1;
                }
            }
            b';' => {
                push_tok!(TokenKind::Semi, pos, pos + 1);
                pos += 1;
            }
            b'.' => {
                if pos + 1 < len && bytes[pos + 1] == b'.' {
                    if pos + 2 < len && bytes[pos + 2] == b'=' {
                        push_tok!(TokenKind::DotDotEq, pos, pos + 3);
                        pos += 3;
                    } else {
                        push_tok!(TokenKind::DotDot, pos, pos + 2);
                        pos += 2;
                    }
                } else {
                    push_tok!(TokenKind::Dot, pos, pos + 1);
                    pos += 1;
                }
            }
            b'?' => {
                push_tok!(TokenKind::Question, pos, pos + 1);
                pos += 1;
            }
            b'~' => {
                push_tok!(TokenKind::Tilde, pos, pos + 1);
                pos += 1;
            }
            b'#' => {
                push_tok!(TokenKind::Hash, pos, pos + 1);
                pos += 1;
            }
            b'@' => {
                push_tok!(TokenKind::At, pos, pos + 1);
                pos += 1;
            }
            b'%' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    push_tok!(TokenKind::PercentEq, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Percent, pos, pos + 1);
                    pos += 1;
                }
            }
            b'^' => {
                push_tok!(TokenKind::Caret, pos, pos + 1);
                pos += 1;
            }
            b'+' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    push_tok!(TokenKind::PlusEq, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Plus, pos, pos + 1);
                    pos += 1;
                }
            }
            b'-' => {
                if pos + 1 < len && bytes[pos + 1] == b'>' {
                    push_tok!(TokenKind::Arrow, pos, pos + 2);
                    pos += 2;
                } else if pos + 1 < len && bytes[pos + 1] == b'=' {
                    push_tok!(TokenKind::MinusEq, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Minus, pos, pos + 1);
                    pos += 1;
                }
            }
            b'*' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    push_tok!(TokenKind::StarEq, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Star, pos, pos + 1);
                    pos += 1;
                }
            }
            b'/' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    push_tok!(TokenKind::SlashEq, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Slash, pos, pos + 1);
                    pos += 1;
                }
            }
            b'=' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    push_tok!(TokenKind::EqEq, pos, pos + 2);
                    pos += 2;
                } else if pos + 1 < len && bytes[pos + 1] == b'>' {
                    push_tok!(TokenKind::FatArrow, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Eq, pos, pos + 1);
                    pos += 1;
                }
            }
            b'!' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    push_tok!(TokenKind::BangEq, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Bang, pos, pos + 1);
                    pos += 1;
                }
            }
            b'<' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    push_tok!(TokenKind::Le, pos, pos + 2);
                    pos += 2;
                } else if pos + 1 < len && bytes[pos + 1] == b'<' {
                    push_tok!(TokenKind::Shl, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Lt, pos, pos + 1);
                    pos += 1;
                }
            }
            b'>' => {
                if pos + 1 < len && bytes[pos + 1] == b'=' {
                    push_tok!(TokenKind::Ge, pos, pos + 2);
                    pos += 2;
                } else if pos + 1 < len && bytes[pos + 1] == b'>' {
                    push_tok!(TokenKind::Shr, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Gt, pos, pos + 1);
                    pos += 1;
                }
            }
            b'&' => {
                if pos + 1 < len && bytes[pos + 1] == b'&' {
                    push_tok!(TokenKind::AmpAmp, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Amp, pos, pos + 1);
                    pos += 1;
                }
            }
            b'|' => {
                if pos + 1 < len && bytes[pos + 1] == b'|' {
                    push_tok!(TokenKind::PipePipe, pos, pos + 2);
                    pos += 2;
                } else {
                    push_tok!(TokenKind::Pipe, pos, pos + 1);
                    pos += 1;
                }
            }
            b'0'..=b'9' => {
                let start = pos;
                if b == b'0' && pos + 1 < len {
                    let prefix = bytes[pos + 1];
                    if matches!(prefix, b'x' | b'X' | b'b' | b'B' | b'o' | b'O') {
                        let (radix, radix_name): (u32, &str) = match prefix {
                            b'x' | b'X' => (16, "hexadecimal"),
                            b'b' | b'B' => (2, "binary"),
                            _ => (8, "octal"),
                        };
                        pos += 2;
                        let digits_start = pos;
                        while pos < len {
                            let c = bytes[pos];
                            let valid = match radix {
                                16 => c.is_ascii_hexdigit() || c == b'_',
                                2 => c == b'0' || c == b'1' || c == b'_',
                                8 => (b'0'..=b'7').contains(&c) || c == b'_',
                                _ => false,
                            };
                            if valid {
                                pos += 1;
                            } else {
                                break;
                            }
                        }
                        let raw = &source[digits_start..pos];
                        let clean: String = raw.chars().filter(|&c| c != '_').collect();
                        if clean.is_empty() {
                            errors.push(Diagnostic::error(
                                "E0103",
                                format!("empty {} integer literal", radix_name),
                                Span::new(base_offset + start, base_offset + pos),
                            ));
                        } else {
                            match u64::from_str_radix(&clean, radix) {
                                Ok(val) => push_tok!(TokenKind::IntLit(val as i64), start, pos),
                                Err(_) => errors.push(Diagnostic::error(
                                    "E0103",
                                    format!("invalid {} literal `{}`", radix_name, &source[start..pos]),
                                    Span::new(base_offset + start, base_offset + pos),
                                )),
                            }
                        }
                        continue;
                    }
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
                if pos < len && (bytes[pos] == b'e' || bytes[pos] == b'E') {
                    let save = pos;
                    pos += 1;
                    if pos < len && (bytes[pos] == b'+' || bytes[pos] == b'-') {
                        pos += 1;
                    }
                    let exp_start = pos;
                    while pos < len && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
                        pos += 1;
                    }
                    if pos > exp_start {
                        is_float = true;
                    } else {
                        pos = save;
                    }
                }
                let raw = &source[start..pos];
                let clean: String = raw.chars().filter(|&c| c != '_').collect();
                if is_float {
                    match clean.parse::<f64>() {
                        Ok(val) => push_tok!(TokenKind::FloatLit(val), start, pos),
                        Err(_) => errors.push(Diagnostic::error(
                            "E0102",
                            format!("invalid float literal `{}`", raw),
                            Span::new(base_offset + start, base_offset + pos),
                        )),
                    }
                } else {
                    match clean.parse::<i64>() {
                        Ok(val) => push_tok!(TokenKind::IntLit(val), start, pos),
                        Err(_) => errors.push(Diagnostic::error(
                            "E0103",
                            format!("invalid integer literal `{}`", raw),
                            Span::new(base_offset + start, base_offset + pos),
                        )),
                    }
                }
            }
            b'\'' => {
                let start = pos;
                pos += 1;
                if pos >= len || bytes[pos] == b'\'' || bytes[pos] == b'\n' {
                    if pos < len && bytes[pos] == b'\'' {
                        pos += 1;
                    }
                    errors.push(Diagnostic::error(
                        "E0106",
                        "empty or unterminated character literal",
                        Span::new(base_offset + start, base_offset + pos),
                    ));
                    continue;
                }
                let ch = if bytes[pos] == b'\\' {
                    pos += 1;
                    if pos >= len {
                        errors.push(Diagnostic::error(
                            "E0106",
                            "unterminated escape in character literal",
                            Span::new(base_offset + start, base_offset + pos),
                        ));
                        continue;
                    }
                    let esc = match bytes[pos] {
                        b'n' => {
                            pos += 1;
                            '\n'
                        }
                        b'r' => {
                            pos += 1;
                            '\r'
                        }
                        b't' => {
                            pos += 1;
                            '\t'
                        }
                        b'\\' => {
                            pos += 1;
                            '\\'
                        }
                        b'\'' => {
                            pos += 1;
                            '\''
                        }
                        b'"' => {
                            pos += 1;
                            '"'
                        }
                        b'0' => {
                            pos += 1;
                            '\0'
                        }
                        _ => {
                            let c = source[pos..].chars().next().unwrap();
                            pos += c.len_utf8();
                            c
                        }
                    };
                    esc
                } else {
                    let s = &source[pos..];
                    let c = s.chars().next().unwrap();
                    pos += c.len_utf8();
                    c
                };
                if pos < len && bytes[pos] == b'\'' {
                    pos += 1;
                    push_tok!(TokenKind::CharLit(ch), start, pos);
                } else {
                    while pos < len && bytes[pos] != b'\'' && bytes[pos] != b'\n' {
                        pos += 1;
                    }
                    if pos < len && bytes[pos] == b'\'' {
                        pos += 1;
                    }
                    errors.push(Diagnostic::error(
                        "E0106",
                        "character literal must contain a single scalar value",
                        Span::new(base_offset + start, base_offset + pos),
                    ));
                }
            }
            b'r' if pos + 1 < len && bytes[pos + 1] == b'"' => {
                let start = pos;
                pos += 2;
                let content_start = pos;
                let mut closed = false;
                while pos < len {
                    if bytes[pos] == b'"' {
                        let raw_val = source[content_start..pos].to_string();
                        pos += 1;
                        push_tok!(TokenKind::StringLit(raw_val), start, pos);
                        closed = true;
                        break;
                    }
                    pos += 1;
                }
                if !closed {
                    errors.push(Diagnostic::error(
                        "E0105",
                        "unterminated raw string literal",
                        Span::new(base_offset + start, base_offset + len),
                    ));
                }
            }
            b'"' => {
                let start = pos;
                let first_nl = saw_newline;
                saw_newline = false;
                pos += 1;
                let mut seg = String::new();
                let mut seg_start = start;
                let mut has_interp = false;
                let mut closed = false;

                while pos < len {
                    let ch = bytes[pos];
                    if ch == b'"' {
                        pos += 1;
                        closed = true;
                        if has_interp {
                            tokens.push(Token {
                                kind: TokenKind::InterpEnd(seg),
                                span: Span::new(base_offset + seg_start, base_offset + pos),
                                newline_before: false,
                            });
                        } else {
                            tokens.push(Token {
                                kind: TokenKind::StringLit(seg),
                                span: Span::new(base_offset + start, base_offset + pos),
                                newline_before: first_nl,
                            });
                        }
                        break;
                    } else if ch == b'\n' {
                        break;
                    } else if ch == b'\\' && pos + 1 < len {
                        pos += 1;
                        let esc = match bytes[pos] {
                            b'n' => {
                                pos += 1;
                                '\n'
                            }
                            b'r' => {
                                pos += 1;
                                '\r'
                            }
                            b't' => {
                                pos += 1;
                                '\t'
                            }
                            b'\\' => {
                                pos += 1;
                                '\\'
                            }
                            b'"' => {
                                pos += 1;
                                '"'
                            }
                            b'\'' => {
                                pos += 1;
                                '\''
                            }
                            b'0' => {
                                pos += 1;
                                '\0'
                            }
                            b'{' => {
                                pos += 1;
                                '{'
                            }
                            b'}' => {
                                pos += 1;
                                '}'
                            }
                            _ => {
                                let c = source[pos..].chars().next().unwrap();
                                pos += c.len_utf8();
                                c
                            }
                        };
                        seg.push(esc);
                    } else if ch == b'{' {
                        if pos + 1 < len && bytes[pos + 1] == b'{' {
                            seg.push('{');
                            pos += 2;
                        } else {
                            let brace_pos = pos;
                            pos += 1;
                            if !has_interp {
                                tokens.push(Token {
                                    kind: TokenKind::InterpStart(std::mem::take(&mut seg)),
                                    span: Span::new(base_offset + seg_start, base_offset + pos),
                                    newline_before: first_nl,
                                });
                                has_interp = true;
                            } else {
                                tokens.push(Token {
                                    kind: TokenKind::InterpMid(std::mem::take(&mut seg)),
                                    span: Span::new(base_offset + seg_start, base_offset + pos),
                                    newline_before: false,
                                });
                            }

                            // Scan balanced interpolation expression until matching `}`
                            let expr_start = pos;
                            let mut brace_depth = 1usize;
                            let mut paren_depth = 0usize;
                            let mut bracket_depth = 0usize;
                            let mut fmt_colon: Option<usize> = None;
                            let mut in_str = false;
                            let mut in_chr = false;

                            while pos < len && brace_depth > 0 {
                                let c = bytes[pos];
                                if in_str {
                                    if c == b'\\' && pos + 1 < len {
                                        pos += 1;
                                        let escaped = source[pos..].chars().next().unwrap();
                                        pos += escaped.len_utf8();
                                        continue;
                                    }
                                    if c == b'"' {
                                        in_str = false;
                                    }
                                    pos += 1;
                                } else if in_chr {
                                    if c == b'\\' && pos + 1 < len {
                                        pos += 1;
                                        let escaped = source[pos..].chars().next().unwrap();
                                        pos += escaped.len_utf8();
                                        continue;
                                    }
                                    if c == b'\'' {
                                        in_chr = false;
                                    }
                                    pos += 1;
                                } else {
                                    match c {
                                        b'"' => {
                                            in_str = true;
                                            pos += 1;
                                        }
                                        b'\'' => {
                                            in_chr = true;
                                            pos += 1;
                                        }
                                        b'(' => {
                                            paren_depth += 1;
                                            pos += 1;
                                        }
                                        b')' => {
                                            paren_depth = paren_depth.saturating_sub(1);
                                            pos += 1;
                                        }
                                        b'[' => {
                                            bracket_depth += 1;
                                            pos += 1;
                                        }
                                        b']' => {
                                            bracket_depth = bracket_depth.saturating_sub(1);
                                            pos += 1;
                                        }
                                        b'{' => {
                                            brace_depth += 1;
                                            pos += 1;
                                        }
                                        b'}' => {
                                            brace_depth -= 1;
                                            if brace_depth == 0 {
                                                break;
                                            }
                                            pos += 1;
                                        }
                                        b':' if brace_depth == 1
                                            && paren_depth == 0
                                            && bracket_depth == 0
                                            && fmt_colon.is_none() =>
                                        {
                                            if pos + 1 < len && bytes[pos + 1] == b':' {
                                                pos += 2;
                                            } else {
                                                fmt_colon = Some(pos);
                                                pos += 1;
                                            }
                                        }
                                        _ => pos += 1,
                                    }
                                }
                            }

                            if brace_depth > 0 {
                                errors.push(Diagnostic::error(
                                    "E0107",
                                    "unterminated string interpolation `{`",
                                    Span::new(base_offset + brace_pos, base_offset + pos),
                                ));
                                break;
                            }

                            let expr_end = fmt_colon.unwrap_or(pos);
                            let expr_slice = &source[expr_start..expr_end];
                            if expr_slice.trim().is_empty() {
                                errors.push(Diagnostic::error(
                                    "E0107",
                                    "empty string interpolation `{}` is not allowed",
                                    Span::new(base_offset + brace_pos, base_offset + pos + 1),
                                ));
                            } else if depth >= MAX_INTERP_DEPTH {
                                if !interp_limit_reported {
                                    interp_limit_reported = true;
                                    errors.push(
                                        Diagnostic::error(
                                            "E0108",
                                            format!(
                                                "maximum string interpolation nesting depth ({}) exceeded",
                                                MAX_INTERP_DEPTH
                                            ),
                                            Span::new(
                                                base_offset + brace_pos,
                                                base_offset + pos + 1,
                                            ),
                                        )
                                        .with_primary_label(
                                            "interpolation nesting depth limit exceeded here",
                                        ),
                                    );
                                }
                            } else {
                                let (sub_toks, sub_errs) = lex_lossy_with_offset(
                                    expr_slice,
                                    base_offset + expr_start,
                                    depth + 1,
                                );
                                errors.extend(sub_errs);
                                for st in sub_toks {
                                    if st.kind != TokenKind::Eof {
                                        tokens.push(st);
                                    }
                                }
                            }
                            pos += 1; // consume closing `}`
                            seg_start = pos;
                        }
                    } else if ch == b'}' {
                        if pos + 1 < len && bytes[pos + 1] == b'}' {
                            seg.push('}');
                            pos += 2;
                        } else {
                            errors.push(Diagnostic::error(
                                "E0107",
                                "unmatched `}` in string literal (escape as `}}`)",
                                Span::new(base_offset + pos, base_offset + pos + 1),
                            ));
                            pos += 1;
                        }
                    } else {
                        let s = &source[pos..];
                        let c = s.chars().next().unwrap();
                        seg.push(c);
                        pos += c.len_utf8();
                    }
                }
                if !closed {
                    errors.push(Diagnostic::error(
                        "E0105",
                        "unterminated string literal",
                        Span::new(base_offset + start, base_offset + pos),
                    ));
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
                    "trait" => TokenKind::Trait,
                    "impl" => TokenKind::Impl,
                    "effect" => TokenKind::Effect,
                    "type" => TokenKind::Type,
                    "mod" => TokenKind::Mod,
                    "use" => TokenKind::Use,
                    "import" => TokenKind::Import,
                    "pub" => TokenKind::Pub,
                    "pkg" => TokenKind::Pkg,
                    "super" => TokenKind::Super,
                    "let" => TokenKind::Let,
                    "mut" => TokenKind::Mut,
                    "move" => TokenKind::Move,
                    "view" => TokenKind::View,
                    "if" => TokenKind::If,
                    "else" => TokenKind::Else,
                    "while" => TokenKind::While,
                    "for" => TokenKind::For,
                    "in" => TokenKind::In,
                    "loop" => TokenKind::Loop,
                    "match" => TokenKind::Match,
                    "return" => TokenKind::Return,
                    "break" => TokenKind::Break,
                    "continue" => TokenKind::Continue,
                    "provide" => TokenKind::Provide,
                    "try" => TokenKind::Try,
                    "catch" => TokenKind::Catch,
                    "fails" => TokenKind::Fails,
                    "needs" => TokenKind::Needs,
                    "where" => TokenKind::Where,
                    "true" => TokenKind::True,
                    "false" => TokenKind::False,
                    "as" => TokenKind::As,
                    "unsafe" => TokenKind::Unsafe,
                    "extern" => TokenKind::Extern,
                    "static" => TokenKind::Static,
                    "const" => TokenKind::Const,
                    _ => TokenKind::Ident(ident.to_string()),
                };
                push_tok!(kind, start, pos);
            }
            _ => {
                let c = source[pos..].chars().next().unwrap();
                let next = pos + c.len_utf8();
                errors.push(Diagnostic::error(
                    "E0104",
                    format!("unexpected character `{}`", c),
                    Span::new(base_offset + pos, base_offset + next),
                ));
                pos = next;
            }
        }
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        span: Span::new(base_offset + len, base_offset + len),
        newline_before: saw_newline,
    });

    (tokens, errors)
}

/// Classification of lossless source trivia preserved by the trivia-preserving lexer mode.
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

/// A lossless token retaining its exact original source slice and attached leading trivia.
#[derive(Debug, Clone, PartialEq)]
pub struct TriviaToken {
    pub token: Token,
    pub text: String,
    pub leading_trivia: Vec<Trivia>,
}

/// Lossless trivia-preserving lexer mode.
///
/// Retains every comment, whitespace run, newline, and exact literal byte sequence so
/// concatenating all `leading_trivia` and `text` reproduces `source` byte-for-byte.
pub fn lex_with_trivia(source: &str) -> Result<Vec<TriviaToken>, Vec<Diagnostic>> {
    let (tokens, errors) = lex_lossy_with_trivia(source);
    if errors.is_empty() {
        Ok(tokens)
    } else {
        Err(errors)
    }
}

/// Error-recovering lossless trivia-preserving lexer mode.
pub fn lex_lossy_with_trivia(source: &str) -> (Vec<TriviaToken>, Vec<Diagnostic>) {
    let (raw_tokens, errors) = lex_lossy(source);
    let mut out = Vec::with_capacity(raw_tokens.len());
    let mut cursor = 0usize;

    for tok in raw_tokens {
        if tok.kind == TokenKind::Eof {
            let leading_trivia = scan_trivia(source, cursor, source.len());
            out.push(TriviaToken {
                token: Token {
                    kind: TokenKind::Eof,
                    span: Span::new(source.len(), source.len()),
                    newline_before: tok.newline_before,
                },
                text: String::new(),
                leading_trivia,
            });
            cursor = source.len();
            break;
        }

        let start = tok.span.start.min(source.len());
        let end = tok.span.end.min(source.len());
        if end < cursor {
            continue;
        }
        let leading_trivia = if start > cursor {
            scan_trivia(source, cursor, start)
        } else {
            Vec::new()
        };
        let tok_start = start.max(cursor);
        let tok_end = end.max(tok_start);
        out.push(TriviaToken {
            token: tok,
            text: source[tok_start..tok_end].to_string(),
            leading_trivia,
        });
        cursor = tok_end;
    }

    if out
        .last()
        .map(|t| t.token.kind != TokenKind::Eof)
        .unwrap_or(true)
    {
        let leading_trivia = scan_trivia(source, cursor, source.len());
        out.push(TriviaToken {
            token: Token {
                kind: TokenKind::Eof,
                span: Span::new(source.len(), source.len()),
                newline_before: false,
            },
            text: String::new(),
            leading_trivia,
        });
    }

    (out, errors)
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
                if c == b' '
                    || c == b'\t'
                    || (c == b'\r' && !(pos + 1 < end && bytes[pos + 1] == b'\n'))
                {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lex_with_trivia_roundtrips_raw_strings_chars_and_comments_losslessly() {
        let src = "// header comment — café\n/// doc comment\nfn main() {\n    /* outer /* inner */ outer */\n    let c1 = '{';\n    let c2 = '\"';\n    let raw = r\"line 1\n        indented line 2\n\n    trailing backslash \\\";\n    let s = \"val={c1}\";\n}\n";
        let tokens = lex_with_trivia(src).expect("should lex cleanly with trivia");
        let mut reconstructed = String::new();
        for tt in &tokens {
            for tr in &tt.leading_trivia {
                reconstructed.push_str(&tr.text);
            }
            reconstructed.push_str(&tt.text);
        }
        assert_eq!(reconstructed, src);
    }

    #[test]
    #[allow(clippy::approx_constant)]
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

    #[test]
    fn lexes_nested_comments_radix_chars_raw_and_interp() {
        let src = r#"/* outer /* inner */ still outer */
let a = 0b1010_0101
let b = 0o755
let c = 'A'
let d = '\n'
let r = r"raw\path\{no}"
let s = "hello {{world}} {a + 1} {b:.2}"
"#;
        let toks = lex(src).expect("should lex cleanly");
        assert!(toks.iter().any(|t| t.kind == TokenKind::IntLit(0b1010_0101)));
        assert!(toks.iter().any(|t| t.kind == TokenKind::IntLit(0o755)));
        assert!(toks.iter().any(|t| t.kind == TokenKind::CharLit('A')));
        assert!(toks.iter().any(|t| t.kind == TokenKind::CharLit('\n')));
        assert!(toks
            .iter()
            .any(|t| t.kind == TokenKind::StringLit("raw\\path\\{no}".into())));
        assert!(toks
            .iter()
            .any(|t| t.kind == TokenKind::InterpStart("hello {world} ".into())));
    }

    #[test]
    fn lexes_closure_open_disambiguation() {
        let toks = lex("if items.any { |x| x > 0 } { run() }").unwrap();
        let kinds: Vec<_> = toks.iter().map(|t| &t.kind).collect();
        let co = kinds.iter().position(|k| **k == TokenKind::ClosureOpen).unwrap();
        let lb = kinds.iter().position(|k| **k == TokenKind::LBrace).unwrap();
        assert!(co < lb);
    }

    #[test]
    fn rejects_empty_and_unmatched_interpolation() {
        assert!(lex(r#"let s = "hello {}""#).is_err());
        assert!(lex(r#"let s = "broken }""#).is_err());
    }

    #[test]
    fn lexes_escaped_multibyte_utf8_without_panicking() {
        // Regression for Issue #75: escaped multibyte UTF-8 in string literals must not
        // advance `pos` into the middle of a UTF-8 codepoint.
        let src = r#"let a = "\é"; let b = "\🦀"; let c = '\é'; let d = {"\é"}; let e = "{"\é"}";"#;
        let toks = lex(src).expect("should lex escaped multibyte UTF-8 cleanly");
        assert!(toks.iter().any(|t| t.kind == TokenKind::StringLit("é".into())));
        assert!(toks.iter().any(|t| t.kind == TokenKind::StringLit("🦀".into())));
        assert!(toks.iter().any(|t| t.kind == TokenKind::CharLit('é')));

        // Unterminated string ending with escaped multibyte UTF-8
        let (unterm_toks, unterm_errs) = lex_lossy("\"\\é");
        assert_eq!(unterm_toks.last().unwrap().kind, TokenKind::Eof);
        assert!(!unterm_errs.is_empty());

        // Unexpected multibyte UTF-8 outside literals produces a single char-boundary diagnostic
        let (_, bad_errs) = lex_lossy("fn main() { 🦀 }");
        assert_eq!(bad_errs.len(), 1);
        assert_eq!(&"fn main() { 🦀 }"[bad_errs[0].span.start..bad_errs[0].span.end], "🦀");
    }

    fn nested_interp_source(depth: usize, leaf: &str) -> String {
        let mut s = String::with_capacity(depth * 4 + leaf.len() + 24);
        s.push_str("fn main() { let s = ");
        for _ in 0..depth {
            s.push_str("\"{");
        }
        s.push_str(leaf);
        for _ in 0..depth {
            s.push_str("}\"");
        }
        s.push_str("; }");
        s
    }

    #[test]
    fn accepts_string_interpolation_at_max_depth() {
        let src = nested_interp_source(MAX_INTERP_DEPTH, "1");
        let toks = lex(&src).expect("depth 64 string interpolation should lex cleanly");
        assert_eq!(toks.last().unwrap().kind, TokenKind::Eof);
    }

    #[test]
    fn rejects_string_interpolation_beyond_max_depth() {
        let src = nested_interp_source(MAX_INTERP_DEPTH + 1, "1");
        let errs = lex(&src).expect_err("depth 65 string interpolation should fail with E0108");
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].code, "E0108");
        assert_eq!(&src[errs[0].span.start..errs[0].span.end], "{1}");
    }

    #[test]
    fn deep_interp_strings_2000_does_not_overflow_stack() {
        let src = nested_interp_source(2000, "1");
        let (toks, errs) = lex_lossy(&src);
        assert_eq!(toks.last().unwrap().kind, TokenKind::Eof);
        assert!(
            errs.iter().any(|d| d.code == "E0108"),
            "expected E0108 for 2000-deep interpolated string, got {:?}",
            errs
        );
    }

    #[test]
    fn sibling_interpolations_at_max_depth_do_not_emit_duplicate_errors() {
        // 64 levels of nesting wrapping a string containing multiple sibling interpolations
        let src = nested_interp_source(MAX_INTERP_DEPTH, "\"{a}{b}{c}{d}\"");
        let (toks, errs) = lex_lossy(&src);
        assert_eq!(toks.last().unwrap().kind, TokenKind::Eof);
        let e0108_count = errs.iter().filter(|d| d.code == "E0108").count();
        assert_eq!(
            e0108_count, 1,
            "expected exactly one E0108 for sibling over-deep interpolations, got {:?}",
            errs
        );
    }

    #[test]
    fn lex_lossy_with_trivia_roundtrips_over_deep_interpolation_losslessly() {
        let src = nested_interp_source(MAX_INTERP_DEPTH + 5, "x + 1");
        let (tokens, errs) = lex_lossy_with_trivia(&src);
        assert!(
            errs.iter().any(|d| d.code == "E0108"),
            "expected E0108 diagnostic"
        );
        let mut reconstructed = String::new();
        for tt in &tokens {
            for tr in &tt.leading_trivia {
                reconstructed.push_str(&tr.text);
            }
            reconstructed.push_str(&tt.text);
        }
        assert_eq!(reconstructed, src);
    }
}
