use ichor_lexer::TokenKind;
use ichor_span::Diagnostic;

use crate::config::FormatConfig;
use crate::cst::{parse_cst, CstNode, CstToken, Trivia, TriviaKind};

/// Formats `.ichor` source code canonically using the lossless CST and default configuration.
///
/// Guarantees:
/// - Rejects files that fail to lex or parse with structured compiler diagnostics.
/// - Preserves every line comment, doc comment, block comment (including nested), char literal,
///   string literal, and multiline raw string literal byte-for-byte.
/// - Strictly idempotent: `format_source(&format_source(src)?) == format_source(src)`.
/// - 4-space indentation, no tabs, normalized operator/delimiter spacing, max 1 consecutive blank line.
pub fn format_source(source: &str) -> Result<String, Vec<Diagnostic>> {
    format_source_with_config(source, &FormatConfig::default())
}

/// Formats `.ichor` source code using the lossless CST and the provided `FormatConfig`.
///
/// Validates that the input both lexes and parses cleanly before formatting.
pub fn format_source_with_config(
    source: &str,
    config: &FormatConfig,
) -> Result<String, Vec<Diagnostic>> {
    let tokens = ichor_lexer::lex(source)?;
    let _ = ichor_parser::parse(&tokens)?;
    let cst = parse_cst(source)?;
    Ok(format_cst_with_config(&cst, config))
}

/// Formats an already-parsed lossless CST into canonical `.ichor` source text with default config.
pub fn format_cst(cst: &CstNode) -> String {
    format_cst_with_config(cst, &FormatConfig::default())
}

struct WrappedGroup {
    close_idx: usize,
    nested_delims: usize,
}

/// Formats an already-parsed lossless CST into canonical `.ichor` source text using `config`.
pub fn format_cst_with_config(cst: &CstNode, config: &FormatConfig) -> String {
    let tokens = cst.flatten_tokens();
    if tokens.is_empty() {
        return String::new();
    }

    // Precompute matching closing index for every `{` / `(` / `[` and whether the group is multi-line.
    let n = tokens.len();
    let mut match_close = vec![None::<usize>; n];
    let mut group_multiline = vec![false; n];
    let mut open_stack: Vec<(usize, TokenKind)> = Vec::new();

    for (idx, tok) in tokens.iter().enumerate() {
        match tok.kind {
            TokenKind::LBrace | TokenKind::ClosureOpen => open_stack.push((idx, TokenKind::RBrace)),
            TokenKind::LParen => open_stack.push((idx, TokenKind::RParen)),
            TokenKind::LBracket => open_stack.push((idx, TokenKind::RBracket)),
            TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => {
                if let Some((open_idx, expected)) = open_stack.last().cloned() {
                    if expected == tok.kind {
                        open_stack.pop();
                        match_close[open_idx] = Some(idx);
                        let has_nl = tokens[open_idx + 1..=idx]
                            .iter()
                            .any(|t| has_newline(&t.leading_trivia));
                        let has_line_comment = tokens[open_idx + 1..=idx].iter().any(|t| {
                            t.leading_trivia
                                .iter()
                                .any(|tr| matches!(tr.kind, TriviaKind::LineComment | TriviaKind::DocComment))
                        });
                        group_multiline[open_idx] = has_nl || has_line_comment;
                    }
                }
            }
            _ => {}
        }
    }

    // Track generic `< ... >` angle brackets deterministically from token kinds alone.
    let is_generic_angle = compute_generic_angles(&tokens);

    let mut out = String::with_capacity(
        tokens.iter().map(|t| t.text.len() + 2).sum::<usize>() + 64,
    );
    let mut indent_level: usize = 0;
    let mut delim_indent_stack: Vec<bool> = Vec::new();
    let mut single_line_brace_stack: Vec<bool> = Vec::new();
    let mut single_line_brace_depth: usize = 0;
    let mut wrapped_groups: Vec<WrappedGroup> = Vec::new();
    let mut at_line_start = true;
    let mut emitted_any = false;
    let mut prev_tok: Option<&CstToken> = None;
    let mut prev_idx: Option<usize> = None;
    let mut prev_was_unary = false;
    let mut in_closure_params = false;
    let mut continuation_indent = false;

    for (idx, tok) in tokens.iter().enumerate() {
        let is_eof = tok.kind == TokenKind::Eof;
        let is_closing = matches!(
            tok.kind,
            TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket
        );

        let mut closed_wrapped_group = false;
        if let Some(wg) = wrapped_groups.last() {
            if idx == wg.close_idx {
                wrapped_groups.pop();
                if let Some(did_indent) = delim_indent_stack.pop() {
                    if did_indent {
                        indent_level = indent_level.saturating_sub(1);
                    }
                }
                if !at_line_start {
                    out.push('\n');
                    at_line_start = true;
                }
                continuation_indent = false;
                closed_wrapped_group = true;
            }
        }

        // Emit leading trivia (comments + normalized newlines).
        let trivia = &tok.leading_trivia;
        let first_nl = trivia.iter().position(|t| t.is_newline());

        // 1. Any comments BEFORE the first newline are trailing inline comments on the previous line.
        let inline_end = first_nl.unwrap_or(trivia.len());
        let mut had_inline_comment = false;
        for tr in &trivia[..inline_end] {
            if tr.is_comment() {
                if emitted_any && !at_line_start {
                    // Add a single space before an inline comment unless right after `(`/`[`
                    if !out.ends_with(' ') && !out.ends_with('(') && !out.ends_with('[') {
                        out.push(' ');
                    }
                } else if at_line_start {
                    write_indent(&mut out, indent_level, config.indent_width);
                }
                out.push_str(&tr.text);
                emitted_any = true;
                at_line_start = false;
                had_inline_comment = true;
            }
        }

        // 2. Process newlines and standalone comments after the first newline.
        if let Some(nl_pos) = first_nl {
            let mut newline_run = 0usize;
            for tr in &trivia[nl_pos..] {
                match tr.kind {
                    TriviaKind::Newline => {
                        newline_run += 1;
                    }
                    TriviaKind::Whitespace => {}
                    TriviaKind::LineComment | TriviaKind::DocComment | TriviaKind::BlockComment => {
                        if emitted_any {
                            let nls = newline_run.clamp(1, 2);
                            for _ in 0..nls {
                                out.push('\n');
                            }
                        }
                        newline_run = 0;
                        write_indent(&mut out, indent_level, config.indent_width);
                        out.push_str(&tr.text);
                        emitted_any = true;
                        at_line_start = false;
                    }
                }
            }

            if !is_eof && emitted_any && newline_run > 0 {
                // Dedent BEFORE emitting the closing delimiter on its own line.
                if is_closing && !closed_wrapped_group {
                    if let Some(did_indent) = delim_indent_stack.pop() {
                        if did_indent {
                            indent_level = indent_level.saturating_sub(1);
                        }
                    }
                }
                let nls = if is_closing
                    || prev_tok
                        .map(|p| {
                            matches!(
                                p.kind,
                                TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket
                            )
                        })
                        .unwrap_or(false)
                {
                    1
                } else {
                    newline_run.min(2)
                };
                for _ in 0..nls {
                    out.push('\n');
                }
                at_line_start = true;
                // Continuation indent for method chains (`.foo()`), clauses (`fails`/`needs`/`where`),
                // and leading binary continuation operators (`||`, `&&`, `|`, `+`, `-`) when not
                // starting a new item/statement after `,`, `;`, or an opening delimiter.
                let prev_ends_item = prev_tok
                    .map(|p| {
                        matches!(
                            p.kind,
                            TokenKind::Comma
                                | TokenKind::Semi
                                | TokenKind::LParen
                                | TokenKind::LBracket
                                | TokenKind::LBrace
                                | TokenKind::ClosureOpen
                        )
                    })
                    .unwrap_or(true);
                continuation_indent = matches!(
                    tok.kind,
                    TokenKind::Dot | TokenKind::Fails | TokenKind::Needs | TokenKind::Where
                ) || (!prev_ends_item
                    && matches!(
                        tok.kind,
                        TokenKind::PipePipe
                            | TokenKind::AmpAmp
                            | TokenKind::Pipe
                            | TokenKind::Plus
                            | TokenKind::Minus
                    ));
            } else if is_eof {
                // EOF: ensure single trailing newline if anything was emitted.
                if emitted_any && !out.ends_with('\n') {
                    out.push('\n');
                }
                break;
            } else if is_closing && !closed_wrapped_group {
                // Closing delimiter on the same line after a comment without newline
                if let Some(did_indent) = delim_indent_stack.pop() {
                    if did_indent {
                        indent_level = indent_level.saturating_sub(1);
                    }
                }
            }
        } else if is_eof {
            if emitted_any && !out.ends_with('\n') {
                out.push('\n');
            }
            break;
        } else if is_closing && !closed_wrapped_group {
            if let Some(did_indent) = delim_indent_stack.pop() {
                if did_indent {
                    indent_level = indent_level.saturating_sub(1);
                }
            }
        }

        if is_eof {
            break;
        }

        // Emit indentation or inter-token spacing before this token.
        if at_line_start {
            let extra = usize::from(continuation_indent);
            write_indent(&mut out, indent_level + extra, config.indent_width);
            at_line_start = false;
        } else if had_inline_comment {
            // Token follows an inline block comment on the same line.
            if !matches!(
                tok.kind,
                TokenKind::RParen | TokenKind::RBracket | TokenKind::Comma | TokenKind::Semi
            ) && !out.ends_with(' ')
            {
                out.push(' ');
            }
        } else if let Some(prev) = prev_tok {
            let prev_i = prev_idx.unwrap();
            let curr_is_generic = is_generic_angle[idx];
            let prev_is_generic = is_generic_angle[prev_i];
            if needs_space(
                prev,
                tok,
                prev_is_generic,
                curr_is_generic,
                prev_was_unary,
                in_closure_params,
            ) {
                out.push(' ');
            }
        }

        // Determine if current token is a unary operator (depends ONLY on previous token kind).
        let curr_is_unary = is_unary_op(&tok.kind, prev_tok.map(|t| &t.kind));

        // Update closure parameter tracking (`{ |a, b| ... }`, multiline `{\n |a|\n ... }`, and `|a| ...`).
        if matches!(
            tok.kind,
            TokenKind::ClosureOpen | TokenKind::LBrace | TokenKind::RBrace | TokenKind::Semi
        ) {
            in_closure_params = false;
        } else if tok.kind == TokenKind::Pipe {
            if in_closure_params {
                in_closure_params = false;
            } else if prev_tok
                .map(|t| {
                    matches!(
                        t.kind,
                        TokenKind::ClosureOpen
                            | TokenKind::LBrace
                            | TokenKind::LParen
                            | TokenKind::LBracket
                            | TokenKind::Comma
                            | TokenKind::Eq
                            | TokenKind::Return
                            | TokenKind::FatArrow
                            | TokenKind::Arrow
                            | TokenKind::Semi
                            | TokenKind::Colon
                            | TokenKind::Move
                    )
                })
                .unwrap_or(true)
            {
                in_closure_params = true;
            }
        }

        out.push_str(&tok.text);
        emitted_any = true;

        // Track nested delimiters inside an active wrapped group.
        if is_closing && !closed_wrapped_group {
            if let Some(wg) = wrapped_groups.last_mut() {
                wg.nested_delims = wg.nested_delims.saturating_sub(1);
            }
        }
        if tok.kind == TokenKind::RBrace {
            if let Some(was_single_line) = single_line_brace_stack.pop() {
                if was_single_line {
                    single_line_brace_depth = single_line_brace_depth.saturating_sub(1);
                }
            }
        }

        // Push delimiter indent state when opening `{`, `(`, `[`.
        if matches!(
            tok.kind,
            TokenKind::LBrace | TokenKind::ClosureOpen | TokenKind::LParen | TokenKind::LBracket
        ) {
            if matches!(tok.kind, TokenKind::LBrace | TokenKind::ClosureOpen) {
                let is_single_line_brace = !group_multiline[idx];
                single_line_brace_stack.push(is_single_line_brace);
                if is_single_line_brace {
                    single_line_brace_depth += 1;
                }
            }
            if let Some(wg) = wrapped_groups.last_mut() {
                wg.nested_delims += 1;
            }
            let wrap_now = single_line_brace_depth == 0
                && !group_multiline[idx]
                && matches!(tok.kind, TokenKind::LParen | TokenKind::LBracket)
                && match_close[idx]
                    .map(|close_idx| {
                        let line_col = current_line_width(&out);
                        should_wrap_group(
                            &tokens,
                            idx,
                            close_idx,
                            &is_generic_angle,
                            line_col,
                            config.max_width,
                        )
                    })
                    .unwrap_or(false);

            let will_indent = group_multiline[idx] || wrap_now;
            if will_indent {
                indent_level += 1;
            }
            delim_indent_stack.push(will_indent);

            if wrap_now {
                if let Some(close_idx) = match_close[idx] {
                    wrapped_groups.push(WrappedGroup {
                        close_idx,
                        nested_delims: 0,
                    });
                    out.push('\n');
                    at_line_start = true;
                    continuation_indent = false;
                }
            }
        } else if tok.kind == TokenKind::Comma {
            if let Some(wg) = wrapped_groups.last() {
                if wg.nested_delims == 0 {
                    out.push('\n');
                    at_line_start = true;
                    continuation_indent = false;
                }
            }
        }

        prev_tok = Some(tok);
        prev_idx = Some(idx);
        prev_was_unary = curr_is_unary;
    }

    out
}

fn current_line_width(out: &str) -> usize {
    match out.rfind('\n') {
        Some(pos) => out[pos + 1..].chars().count(),
        None => out.chars().count(),
    }
}

fn should_wrap_group(
    tokens: &[&CstToken],
    open_idx: usize,
    close_idx: usize,
    is_generic_angle: &[bool],
    current_col: usize,
    max_width: usize,
) -> bool {
    if close_idx <= open_idx + 1 {
        return false;
    }
    let mut depth = 0usize;
    let mut has_top_level_comma = false;
    let mut flat_len = 0usize;
    let mut prev = tokens[open_idx];
    let mut prev_idx = open_idx;
    let mut prev_was_unary = false;

    for (offset, tok) in tokens[open_idx + 1..=close_idx].iter().enumerate() {
        let idx = open_idx + 1 + offset;
        if tok.leading_trivia.iter().any(|t| t.is_comment()) {
            return false;
        }
        if matches!(tok.kind, TokenKind::LBrace | TokenKind::ClosureOpen) {
            return false;
        }
        if tok.text.contains('\n') {
            return false;
        }
        if depth == 0 && tok.kind == TokenKind::Comma && idx < close_idx {
            has_top_level_comma = true;
        }
        match tok.kind {
            TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RParen | TokenKind::RBracket if idx < close_idx => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
        if needs_space(
            prev,
            tok,
            is_generic_angle[prev_idx],
            is_generic_angle[idx],
            prev_was_unary,
            false,
        ) {
            flat_len += 1;
        }
        flat_len += tok.text.chars().count();
        prev_was_unary = is_unary_op(&tok.kind, Some(&prev.kind));
        prev = tok;
        prev_idx = idx;
    }

    has_top_level_comma && (current_col + flat_len > max_width)
}

fn has_newline(trivia: &[Trivia]) -> bool {
    trivia.iter().any(|t| t.is_newline())
}

fn write_indent(out: &mut String, level: usize, indent_width: usize) {
    for _ in 0..(level * indent_width) {
        out.push(' ');
    }
}

/// Identifies `<` and `>` tokens that belong to generic parameter/argument lists
/// using only token kinds and texts (never whitespace), guaranteeing strict idempotency.
fn compute_generic_angles(tokens: &[&CstToken]) -> Vec<bool> {
    let n = tokens.len();
    let mut flags = vec![false; n];
    let mut i = 0;

    while i < n {
        if tokens[i].kind == TokenKind::Lt && looks_like_generic_open(tokens, i) {
            if let Some(close) = find_matching_generic_close(tokens, i) {
                flags[i] = true;
                flags[close] = true;
                // Also mark nested generic angles inside `i+1..close`
                let mut depth = 1usize;
                for j in (i + 1)..close {
                    if tokens[j].kind == TokenKind::Lt && looks_like_generic_open(tokens, j) {
                        depth += 1;
                        flags[j] = true;
                    } else if tokens[j].kind == TokenKind::Gt && depth > 1 {
                        depth -= 1;
                        flags[j] = true;
                    } else if tokens[j].kind == TokenKind::Shr && depth > 1 {
                        depth = depth.saturating_sub(2);
                        flags[j] = true;
                    }
                }
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }

    flags
}

fn looks_like_generic_open(tokens: &[&CstToken], lt_idx: usize) -> bool {
    if lt_idx == 0 {
        return false;
    }
    let prev = &tokens[lt_idx - 1];
    match &prev.kind {
        TokenKind::ColonColon => true,
        TokenKind::Impl => true,
        TokenKind::Ident(name) => {
            // Generic declaration: `fn foo<T>`, `struct Foo<T>`, `enum E<T>`, `trait T<A>`, `type A<T>`, `effect E<T>`
            if lt_idx >= 2
                && matches!(
                    tokens[lt_idx - 2].kind,
                    TokenKind::Fn
                        | TokenKind::Struct
                        | TokenKind::Enum
                        | TokenKind::Trait
                        | TokenKind::Type
                        | TokenKind::Effect
                )
            {
                return true;
            }
            // PascalCase type name like `Vec<T>`, `Box<i64>`, `Option<User>`, `Simd<f32, 8>`.
            // Reject SCREAMING_SNAKE_CASE / all-uppercase constant identifiers (e.g. `MAX_SIZE < 10`).
            let mut chars = name.chars();
            let starts_upper = chars.next().map(|c| c.is_ascii_uppercase()).unwrap_or(false);
            let has_lower = chars.any(|c| c.is_ascii_lowercase());
            starts_upper && has_lower
        }
        _ => false,
    }
}

fn find_matching_generic_close(tokens: &[&CstToken], lt_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    for (j, tok) in tokens.iter().enumerate().skip(lt_idx) {
        match tok.kind {
            TokenKind::Lt => depth += 1,
            TokenKind::Gt => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(j);
                }
            }
            TokenKind::Shr => {
                // `>>` closes two nested generic angle brackets (e.g., `Vec<Option<i64>>`)
                if depth <= 2 {
                    return Some(j);
                }
                depth -= 2;
            }
            TokenKind::LParen => paren_depth += 1,
            TokenKind::RParen => {
                if paren_depth == 0 {
                    return None;
                }
                paren_depth -= 1;
            }
            TokenKind::LBracket => bracket_depth += 1,
            TokenKind::RBracket => {
                if bracket_depth == 0 {
                    return None;
                }
                bracket_depth -= 1;
            }
            TokenKind::Semi | TokenKind::LBrace | TokenKind::RBrace | TokenKind::Eof => {
                return None;
            }
            _ => {}
        }
    }
    None
}

fn is_unary_op(curr: &TokenKind, prev: Option<&TokenKind>) -> bool {
    if !matches!(
        curr,
        TokenKind::Minus | TokenKind::Bang | TokenKind::Tilde | TokenKind::Star | TokenKind::Amp
    ) {
        return false;
    }
    match prev {
        None => true,
        Some(p) => matches!(
            p,
            TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::LBrace
                | TokenKind::ClosureOpen
                | TokenKind::Comma
                | TokenKind::Semi
                | TokenKind::Colon
                | TokenKind::Eq
                | TokenKind::EqEq
                | TokenKind::BangEq
                | TokenKind::Lt
                | TokenKind::Le
                | TokenKind::Gt
                | TokenKind::Ge
                | TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Percent
                | TokenKind::Amp
                | TokenKind::AmpAmp
                | TokenKind::Pipe
                | TokenKind::PipePipe
                | TokenKind::Caret
                | TokenKind::Shl
                | TokenKind::Shr
                | TokenKind::PlusEq
                | TokenKind::MinusEq
                | TokenKind::StarEq
                | TokenKind::SlashEq
                | TokenKind::PercentEq
                | TokenKind::Arrow
                | TokenKind::FatArrow
                | TokenKind::DotDot
                | TokenKind::DotDotEq
                | TokenKind::Bang
                | TokenKind::Tilde
                | TokenKind::Return
                | TokenKind::If
                | TokenKind::While
                | TokenKind::For
                | TokenKind::In
                | TokenKind::Match
                | TokenKind::Let
                | TokenKind::Mut
                | TokenKind::Const
                | TokenKind::Move
                | TokenKind::View
                | TokenKind::As
                | TokenKind::Impl
        ),
    }
}

fn is_keyword_token(kind: &TokenKind) -> bool {
    matches!(
        kind,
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
            | TokenKind::Const
    )
}

fn needs_space(
    prev: &CstToken,
    curr: &CstToken,
    prev_is_generic: bool,
    curr_is_generic: bool,
    prev_was_unary: bool,
    in_closure_params: bool,
) -> bool {
    use TokenKind::*;

    // Never space after opening parens/brackets, dot, path `::`, `@`, `#`, range `..`/`..=`, or unary ops.
    if matches!(
        prev.kind,
        LParen | LBracket | Dot | ColonColon | At | Hash | DotDot | DotDotEq
    ) {
        return false;
    }
    if prev_was_unary {
        return false;
    }

    // Never space before closing parens/brackets, comma, semicolon, colon, dot, `::`, `?`, `..`, `..=`.
    if matches!(
        curr.kind,
        RParen | RBracket | Comma | Semi | Colon | Dot | ColonColon | Question | DotDot | DotDotEq
    ) {
        return false;
    }

    // Generic angle brackets `<T, U>`: no spaces inside `<` or `>`, no space before `<`.
    if curr_is_generic && curr.kind == Lt {
        return false;
    }
    if prev_is_generic && prev.kind == Lt {
        return false;
    }
    if curr_is_generic && matches!(curr.kind, Gt | Shr) {
        return false;
    }

    // Empty braces `{}` stay compact.
    if prev.kind == LBrace && curr.kind == RBrace {
        return false;
    }

    // Single-line brace interior spacing: `{ x }` and `{ |x| x + 1 }`.
    if matches!(prev.kind, LBrace | ClosureOpen) {
        return true;
    }
    if curr.kind == RBrace {
        return true;
    }

    // Closure pipes: `{ |a, b| expr }` and `{ || expr }`.
    if prev.kind == Pipe && in_closure_params {
        return false;
    }
    if curr.kind == Pipe && in_closure_params {
        return false;
    }

    // `(` immediately after function/type/visibility name (`foo(x)`, `pub(pkg)`, `fn(T)`, `#[cfg(test)]`).
    if curr.kind == LParen {
        return match prev.kind {
            Ident(_) | RParen | RBracket | Pub | Fn => false,
            Gt | Shr if prev_is_generic => false,
            _ => true,
        };
    }

    // `[` immediately after identifier/index (`arr[0]`, `#[test]`).
    if curr.kind == LBracket {
        return !matches!(prev.kind, Ident(_) | RParen | RBracket | Hash);
    }

    // `{` always has a space before it (except after `(`, `[`, handled above).
    if matches!(curr.kind, LBrace | ClosureOpen) {
        return true;
    }

    // After `,` or `:` or `;` on the same line, always add a single space.
    if matches!(prev.kind, Comma | Colon | Semi) {
        return true;
    }

    // Operators and keywords generally take a single space.
    if is_keyword_token(&prev.kind) || is_keyword_token(&curr.kind) {
        return true;
    }

    // Default: space between remaining token pairs (e.g. binary operators and operands).
    true
}
