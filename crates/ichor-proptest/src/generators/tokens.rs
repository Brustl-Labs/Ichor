//! Composable generators for `.ichor` lexical tokens (valid and invalid).

use ichor_lexer::TokenKind;

use crate::generators::gen_ident;
use crate::pretty::format_float_literal;
use crate::prng::TestRng;
use crate::strategy::{CandidateTree, Strategy, VecStrategy};

/// Formats a single [`TokenKind`] into its canonical `.ichor` lexeme.
pub fn format_token_kind(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Fn => "fn".into(),
        TokenKind::Async => "async".into(),
        TokenKind::Await => "await".into(),
        TokenKind::Struct => "struct".into(),
        TokenKind::Enum => "enum".into(),
        TokenKind::Trait => "trait".into(),
        TokenKind::Impl => "impl".into(),
        TokenKind::Effect => "effect".into(),
        TokenKind::Type => "type".into(),
        TokenKind::Mod => "mod".into(),
        TokenKind::Import => "import".into(),
        TokenKind::Use => "use".into(),
        TokenKind::Pub => "pub".into(),
        TokenKind::Pkg => "pkg".into(),
        TokenKind::Super => "super".into(),
        TokenKind::Let => "let".into(),
        TokenKind::Mut => "mut".into(),
        TokenKind::Move => "move".into(),
        TokenKind::View => "view".into(),
        TokenKind::If => "if".into(),
        TokenKind::Else => "else".into(),
        TokenKind::While => "while".into(),
        TokenKind::For => "for".into(),
        TokenKind::In => "in".into(),
        TokenKind::Loop => "loop".into(),
        TokenKind::Match => "match".into(),
        TokenKind::Return => "return".into(),
        TokenKind::Break => "break".into(),
        TokenKind::Continue => "continue".into(),
        TokenKind::Provide => "provide".into(),
        TokenKind::Try => "try".into(),
        TokenKind::Catch => "catch".into(),
        TokenKind::Fails => "fails".into(),
        TokenKind::Needs => "needs".into(),
        TokenKind::Where => "where".into(),
        TokenKind::True => "true".into(),
        TokenKind::False => "false".into(),
        TokenKind::As => "as".into(),
        TokenKind::Unsafe => "unsafe".into(),
        TokenKind::Extern => "extern".into(),
        TokenKind::Static => "static".into(),
        TokenKind::Const => "const".into(),
        TokenKind::Ident(s) => s.clone(),
        TokenKind::IntLit(v) => v.to_string(),
        TokenKind::FloatLit(v) => format_float_literal(*v),
        TokenKind::CharLit(c) => format!("'{}'", c),
        TokenKind::StringLit(s) => format!("\"{}\"", s),
        TokenKind::InterpStart(s) => format!("\"{}{{", s),
        TokenKind::InterpMid(s) => format!("}}{}{{", s),
        TokenKind::InterpEnd(s) => format!("}}{}\"", s),
        TokenKind::Plus => "+".into(),
        TokenKind::Minus => "-".into(),
        TokenKind::Star => "*".into(),
        TokenKind::Slash => "/".into(),
        TokenKind::Percent => "%".into(),
        TokenKind::Eq => "=".into(),
        TokenKind::EqEq => "==".into(),
        TokenKind::Bang => "!".into(),
        TokenKind::BangEq => "!=".into(),
        TokenKind::Lt => "<".into(),
        TokenKind::Le => "<=".into(),
        TokenKind::Gt => ">".into(),
        TokenKind::Ge => ">=".into(),
        TokenKind::Amp => "&".into(),
        TokenKind::AmpAmp => "&&".into(),
        TokenKind::Pipe => "|".into(),
        TokenKind::PipePipe => "||".into(),
        TokenKind::Caret => "^".into(),
        TokenKind::Tilde => "~".into(),
        TokenKind::Shl => "<<".into(),
        TokenKind::Shr => ">>".into(),
        TokenKind::PlusEq => "+=".into(),
        TokenKind::MinusEq => "-=".into(),
        TokenKind::StarEq => "*=".into(),
        TokenKind::SlashEq => "/=".into(),
        TokenKind::PercentEq => "%=".into(),
        TokenKind::Arrow => "->".into(),
        TokenKind::FatArrow => "=>".into(),
        TokenKind::Question => "?".into(),
        TokenKind::DotDot => "..".into(),
        TokenKind::DotDotEq => "..=".into(),
        TokenKind::LParen => "(".into(),
        TokenKind::RParen => ")".into(),
        TokenKind::LBrace => "{".into(),
        TokenKind::ClosureOpen => "{".into(),
        TokenKind::RBrace => "}".into(),
        TokenKind::LBracket => "[".into(),
        TokenKind::RBracket => "]".into(),
        TokenKind::Comma => ",".into(),
        TokenKind::Colon => ":".into(),
        TokenKind::ColonColon => "::".into(),
        TokenKind::Semi => ";".into(),
        TokenKind::Dot => ".".into(),
        TokenKind::Hash => "#".into(),
        TokenKind::At => "@".into(),
        TokenKind::Eof => String::new(),
    }
}

/// Formats a slice of non-`Eof` tokens separated by spaces/newlines so adjacent
/// tokens never accidentally fuse into a different lexeme (e.g. `/` + `*` -> `/*`).
pub fn format_token_stream(tokens: &[TokenKind]) -> String {
    let mut out = String::new();
    for (i, tok) in tokens.iter().enumerate() {
        if i > 0 {
            let needs_newline = i % 8 == 0
                || (matches!(tokens[i - 1], TokenKind::LBrace)
                    && matches!(tok, TokenKind::Pipe | TokenKind::PipePipe));
            if needs_newline {
                out.push('\n');
            } else {
                out.push(' ');
            }
        }
        out.push_str(&format_token_kind(tok));
    }
    out
}

/// Strategy generating a single valid non-`Eof` `.ichor` [`TokenKind`].
#[derive(Debug, Clone, Copy)]
pub struct TokenKindStrategy;

fn shrink_token_kind(tok: &TokenKind) -> Vec<TokenKind> {
    match tok {
        TokenKind::IntLit(0) => Vec::new(),
        TokenKind::IntLit(n) => vec![TokenKind::IntLit(0), TokenKind::IntLit(*n / 2)],
        TokenKind::FloatLit(v) if *v == 0.0 => Vec::new(),
        TokenKind::FloatLit(_) => vec![TokenKind::FloatLit(0.0)],
        TokenKind::Ident(s) if s == "x" => Vec::new(),
        TokenKind::Ident(_) => vec![TokenKind::Ident("x".into())],
        _ => Vec::new(),
    }
}

impl Strategy for TokenKindStrategy {
    type Value = TokenKind;
    type Tree = CandidateTree<TokenKind>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let tok = match rng.gen_inclusive_usize(0, 50) {
            0 => TokenKind::Fn,
            1 => TokenKind::Struct,
            2 => TokenKind::Let,
            3 => TokenKind::Mut,
            4 => TokenKind::If,
            5 => TokenKind::Else,
            6 => TokenKind::While,
            7 => TokenKind::Return,
            8 => TokenKind::Break,
            9 => TokenKind::Continue,
            10 => TokenKind::True,
            11 => TokenKind::False,
            12 => TokenKind::As,
            13..=16 => TokenKind::Ident(gen_ident(rng)),
            17..=20 => TokenKind::IntLit(rng.gen_inclusive_i64(0, 1_000_000)),
            21..=23 => {
                // Bounded finite non-negative floats with clean decimal representation.
                let whole = rng.gen_inclusive_usize(0, 10_000);
                let frac = rng.gen_inclusive_usize(0, 999);
                let val: f64 = format!("{}.{}", whole, frac).parse().unwrap();
                TokenKind::FloatLit(val)
            }
            24 => TokenKind::Plus,
            25 => TokenKind::Minus,
            26 => TokenKind::Star,
            27 => TokenKind::Slash,
            28 => TokenKind::Percent,
            29 => TokenKind::Eq,
            30 => TokenKind::EqEq,
            31 => TokenKind::Bang,
            32 => TokenKind::BangEq,
            33 => TokenKind::Lt,
            34 => TokenKind::Le,
            35 => TokenKind::Gt,
            36 => TokenKind::Ge,
            37 => TokenKind::Amp,
            38 => TokenKind::AmpAmp,
            39 => TokenKind::Pipe,
            40 => TokenKind::PipePipe,
            41 => TokenKind::Caret,
            42 => TokenKind::Shl,
            43 => TokenKind::Shr,
            44 => TokenKind::PlusEq,
            45 => TokenKind::MinusEq,
            46 => TokenKind::StarEq,
            47 => TokenKind::SlashEq,
            48 => TokenKind::Arrow,
            49 => rng
                .choose(&[
                    TokenKind::LParen,
                    TokenKind::RParen,
                    TokenKind::LBrace,
                    TokenKind::RBrace,
                    TokenKind::LBracket,
                    TokenKind::RBracket,
                ])
                .clone(),
            _ => rng
                .choose(&[
                    TokenKind::Comma,
                    TokenKind::Colon,
                    TokenKind::Semi,
                    TokenKind::Dot,
                    TokenKind::Hash,
                    TokenKind::At,
                ])
                .clone(),
        };
        CandidateTree::new(tok, shrink_token_kind)
    }
}

/// Strategy generating a bounded valid `.ichor` token stream (`0..=max_len` tokens).
pub fn token_stream_strategy(max_len: usize) -> VecStrategy<TokenKindStrategy> {
    VecStrategy::new(TokenKindStrategy, 0, max_len)
}

/// Strategy generating invalid `.ichor` lexical inputs (unterminated comments,
/// illegal ASCII punctuation, overflowing integer literals) to verify error handling.
#[derive(Debug, Clone, Copy)]
pub struct InvalidLexInputStrategy;

fn shrink_string(s: &str) -> Vec<String> {
    if s.len() <= 1 {
        return Vec::new();
    }
    let mid = s.len() / 2;
    let mut cands = Vec::new();
    if s.is_char_boundary(mid) {
        cands.push(s[..mid].to_string());
        cands.push(s[mid..].to_string());
    }
    cands
}

impl Strategy for InvalidLexInputStrategy {
    type Value = String;
    type Tree = CandidateTree<String>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let bad = match rng.gen_inclusive_usize(0, 3) {
            0 => {
                let ch = *rng.choose(&['$', '`', '\\']);
                let prefix = gen_ident(rng);
                format!("fn {}() {{ {} }}", prefix, ch)
            }
            1 => {
                let body = gen_ident(rng);
                format!("/* unterminated comment {}", body)
            }
            2 => {
                // Overflowing i64 literal (25 digits > i64::MAX)
                let digits: String = (0..25)
                    .map(|_| char::from(b'0' + rng.gen_inclusive_usize(1, 9) as u8))
                    .collect();
                format!("fn main() {{ let x = {}; }}", digits)
            }
            _ => {
                let ch1 = *rng.choose(&['$', '`', '\\']);
                let ch2 = *rng.choose(&['$', '`', '\\']);
                format!("let a = 1; {} /* {}", ch1, ch2)
            }
        };
        CandidateTree::new(bad, |src| shrink_string(src))
    }
}
