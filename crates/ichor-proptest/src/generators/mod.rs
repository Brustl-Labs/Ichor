//! Composable, bounded-depth generators for `.ichor` tokens, syntax trees,
//! well-typed expressions, ownership scenarios, and collection operations.

pub mod ast;
pub mod collections;
pub mod tokens;
pub mod typed;

/// Keywords and reserved type names excluded from generated identifiers.
pub const RESERVED_WORDS: &[&str] = &[
    "fn", "struct", "let", "mut", "if", "else", "while", "return", "break", "continue", "true",
    "false", "as", "unsafe", "extern", "static", "const", "Box",
];

/// Generates a valid `.ichor` identifier that is never a keyword or `Box`.
pub fn gen_ident(rng: &mut crate::prng::TestRng) -> String {
    const PREFIXES: &[&str] = &[
        "x", "y", "z", "a", "b", "c", "val", "acc", "idx", "sum", "tmp", "node", "item", "count",
        "flag", "ptr",
    ];
    let prefix = *rng.choose(PREFIXES);
    let suffix = rng.gen_inclusive_usize(0, 99);
    if suffix == 0 {
        prefix.to_string()
    } else {
        format!("{}_{}", prefix, suffix)
    }
}

/// Generates a valid `.ichor` PascalCase struct identifier (never `Box`).
pub fn gen_type_ident(rng: &mut crate::prng::TestRng) -> String {
    const NAMES: &[&str] = &[
        "Point", "Pair", "Vec2", "Node", "Account", "Cell", "Buffer", "Record", "State", "Entry",
    ];
    let base = *rng.choose(NAMES);
    let suffix = rng.gen_inclusive_usize(0, 15);
    if suffix == 0 {
        base.to_string()
    } else {
        format!("{}{}", base, suffix)
    }
}
