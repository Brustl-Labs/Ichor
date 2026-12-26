//! Structure-aware `.ichor` grammar generation and mutation utilities.

pub mod grammar;

/// Deterministic cursor over raw fuzzing bytes.
///
/// Consumes bytes sequentially and yields `0` once exhausted, ensuring every
/// grammar decision is 100% deterministic and reproducible from the input slice.
#[derive(Debug, Clone)]
pub struct ByteCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    pub fn next_u8(&mut self) -> u8 {
        if self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            b
        } else {
            0
        }
    }

    pub fn next_bool(&mut self) -> bool {
        (self.next_u8() & 1) == 1
    }

    pub fn next_range(&mut self, upper_exclusive: usize) -> usize {
        if upper_exclusive <= 1 {
            return 0;
        }
        (self.next_u8() as usize) % upper_exclusive
    }

    pub fn next_i64(&mut self) -> i64 {
        let mut buf = [0u8; 8];
        for b in &mut buf {
            *b = self.next_u8();
        }
        i64::from_le_bytes(buf)
    }

    pub fn choose<'b, T>(&mut self, items: &'b [T]) -> &'b T {
        let idx = self.next_range(items.len());
        &items[idx]
    }
}

/// Fast deterministic PRNG used by `LLVMFuzzerCustomMutator` / smoke fuzzing.
#[derive(Debug, Clone)]
pub struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    pub fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    pub fn next_u8(&mut self) -> u8 {
        (self.next_u64() & 0xFF) as u8
    }

    pub fn next_range(&mut self, upper_exclusive: usize) -> usize {
        if upper_exclusive <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper_exclusive
    }
}

/// Structure-aware mutator for `.ichor` source or grammar-driver byte streams.
///
/// Used by `LLVMFuzzerCustomMutator` and AFL++ custom mutation hooks to produce
/// syntactically valid `.ichor` mutations (toggling `mut`, flipping `&` / `&mut`,
/// swapping operators, splicing statements, or synthesizing fresh `.ichor` programs).
pub fn mutate_ichor_bytes(input: &[u8], max_size: usize, seed: u64) -> Vec<u8> {
    if max_size == 0 {
        return Vec::new();
    }
    let mut rng = XorShift64::new(seed ^ (input.len() as u64).wrapping_mul(0x517C_C1B7_2722_0A95));

    // If the input looks like UTF-8 `.ichor` source containing `fn `, apply
    // syntax-preserving token/source mutations most of the time.
    if let Ok(src) = std::str::from_utf8(input) {
        if src.contains("fn ") && rng.next_range(4) != 0 {
            let mutated = mutate_ichor_source(src, &mut rng);
            let mut bytes = mutated.into_bytes();
            bytes.truncate(max_size);
            return bytes;
        }
    }

    // Otherwise, either synthesize a fresh valid `.ichor` program from PRNG bytes
    // or apply structured byte-level mutations.
    if rng.next_range(2) == 0 {
        let seed_len = 32 + rng.next_range(96);
        let mut raw = Vec::with_capacity(seed_len);
        for _ in 0..seed_len {
            raw.push(rng.next_u8());
        }
        let mode = match rng.next_range(3) {
            0 => grammar::GeneratorMode::TypeCheck,
            1 => grammar::GeneratorMode::BorrowStress,
            _ => grammar::GeneratorMode::CodegenValid,
        };
        let mut bytes = grammar::generate_source(&raw, mode).into_bytes();
        bytes.truncate(max_size);
        return bytes;
    }

    // Byte-level splice/flip fallback for raw grammar-driver inputs.
    let mut out = if input.is_empty() {
        vec![rng.next_u8(), rng.next_u8(), rng.next_u8(), rng.next_u8()]
    } else {
        input.to_vec()
    };

    let edits = 1 + rng.next_range(4);
    for _ in 0..edits {
        match rng.next_range(3) {
            0 if !out.is_empty() => {
                let idx = rng.next_range(out.len());
                out[idx] ^= 1u8 << rng.next_range(8);
            }
            1 if out.len() < max_size => {
                let idx = rng.next_range(out.len() + 1);
                out.insert(idx, rng.next_u8());
            }
            _ if out.len() > 1 => {
                let idx = rng.next_range(out.len());
                out.remove(idx);
            }
            _ => {}
        }
    }
    out.truncate(max_size);
    out
}

fn mutate_ichor_source(src: &str, rng: &mut XorShift64) -> String {
    let strategy = rng.next_range(6);
    match strategy {
        // Toggle `let ` <-> `let mut `
        0 => {
            if src.contains("let mut ") {
                src.replacen("let mut ", "let ", 1)
            } else if src.contains("let ") {
                src.replacen("let ", "let mut ", 1)
            } else {
                src.to_string()
            }
        }
        // Toggle `&mut ` <-> `&`
        1 => {
            if src.contains("&mut ") {
                src.replacen("&mut ", "&", 1)
            } else if src.contains('&') {
                src.replacen('&', "&mut ", 1)
            } else {
                src.to_string()
            }
        }
        // Swap integer types (`i64`, `i32`, `u64`, `f64`)
        2 => {
            let types = ["i64", "i32", "u64", "f64", "bool"];
            let from = types[rng.next_range(types.len())];
            let to = types[rng.next_range(types.len())];
            src.replacen(from, to, 1)
        }
        // Swap binary operators
        3 => {
            let ops = [" + ", " - ", " * ", " / ", " % ", " == ", " != ", " < ", " <= "];
            let from = ops[rng.next_range(ops.len())];
            let to = ops[rng.next_range(ops.len())];
            src.replacen(from, to, 1)
        }
        // Inject a borrow-checker stress snippet before the final `}`
        4 => {
            if let Some(pos) = src.rfind('}') {
                let snippet = match rng.next_range(3) {
                    0 => "\n    let mut _m: Box<i64> = box_new(7);\n    let _r = &_m;\n    println_i64(**_r);\n",
                    1 => "\n    let mut _a: [i64; 4] = [1; 4];\n    _a[0] += 2;\n",
                    _ => "\n    let mut _v: i64 = 10;\n    let _p = &mut _v;\n    *_p = *_p + 1;\n",
                };
                let mut out = String::with_capacity(src.len() + snippet.len());
                out.push_str(&src[..pos]);
                out.push_str(snippet);
                out.push_str(&src[pos..]);
                out
            } else {
                src.to_string()
            }
        }
        // Duplicate or reorder two statements within a function
        _ => {
            let lines: Vec<&str> = src.lines().collect();
            if lines.len() >= 4 {
                let a = 1 + rng.next_range(lines.len() - 2);
                let b = 1 + rng.next_range(lines.len() - 2);
                let mut out_lines = lines;
                if out_lines[a].trim_end().ends_with(';') && out_lines[b].trim_end().ends_with(';') {
                    out_lines.swap(a, b);
                }
                out_lines.join("\n")
            } else {
                src.to_string()
            }
        }
    }
}
