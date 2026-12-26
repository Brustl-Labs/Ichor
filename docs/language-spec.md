# The Ichor Programming Language (`.ichor`) — Normative Specification

**Status:** Normative Specification (v0.1)  
**File Extension:** `.ichor`  
**Formal Grammar:** [`docs/grammar/ichor.ebnf`](grammar/ichor.ebnf) (strictly LALR(1), 0 shift-reduce / 0 reduce-reduce conflicts)  
**Companion Specifications:**
- Ownership & Origin Inference: [`docs/ownership-spec.md`](ownership-spec.md)
- Memory Layout & LLVM IR Aliasing: [`docs/layout-and-ir-aliasing.md`](layout-and-ir-aliasing.md)
- `unsafe` Blocks & Capability Manifests: [`docs/unsafe-and-capabilities.md`](unsafe-and-capabilities.md)
- Style & Ownership-Predicting Naming: [`docs/style-guide.md`](style-guide.md)  
**License:** MIT ([`LICENSE`](../LICENSE))

---

## Chapter 1: Scope, Design Principles, and Conformance

### 1.1 Purpose
This document defines the canonical lexical, syntactic, and core semantic contract for `.ichor` source files. It serves as the single source of truth for the Ichor compiler (`ichor-lexer`, `ichor-parser`, `ichor-typeck`, `ichor-borrowck`, `ichor-mir`, `ichor-codegen`) and all downstream developer tooling (error recovery, diagnostics, formatter, linter, LSP, and editor grammars).

### 1.2 Core Ergonomic Principles
1. **Lifetime-Free Compile-Time Memory Safety**: Borrow-by-default function parameters, explicit `mut` and `move` modes, and local origin-inferred `view T` / `mut view T` types eliminate lifetime annotations (`'a`) and silent heap clones without GC or hidden reference counting.
2. **Typed Errors and Algebraic Effects in Signatures**: Fallible behavior (`fails`) and ambient capabilities/effects (`needs` / `provide`) are first-class, statically checked parts of function signatures.
3. **Semicolon-Free, Low-Noise Syntax**: Statements terminate at newlines under deterministic, single-pass line-continuation rules, while explicit `;` remains accepted for full backward compatibility with the kickoff compiler scaffold.
4. **Zero-Trap Daily Ergonomics**: Ichor explicitly eliminates every ergonomic pitfall recorded in `anomalyco/blood` (`traps.md` and `docs/style.md`):
   - Borrow-by-default `Vec<T>` and `Map<K, V>` accessors (never silent clones).
   - First-class `Vec.iter()` and `Map.iter()` iterators.
   - Unambiguous unparenthesized trailing closures in `if`, `while`, `for`, and `match` headers under single-pass lookahead.
   - Private-by-default top-level visibility.
5. **Strict Single-Pass Unambiguity**: The normative grammar in `docs/grammar/ichor.ebnf` is verified by `python3 tools/spec_check.py` to contain **zero shift-reduce conflicts and zero reduce-reduce conflicts** under canonical LALR(1) lookahead, keeping parser error recovery fast and simple.

### 1.3 Compatibility with the Kickoff Compiler Scaffold
All existing `.ichor` source files written for the kickoff compiler scaffold (semicolon-terminated statements, `&T` / `&mut T` shorthands, `view T` / `mut view T`, `@repr` / `@align` / `@layout` attributes, `#[...]` function attributes, `Simd<T, N>::splat(...)`, `unsafe { ... }`, `extern "C"`, `static mut`) are valid subsets of this normative specification and parse cleanly under `docs/grammar/ichor.ebnf`.

---

## Chapter 2: Lexical Structure

### 2.1 Encoding and Whitespace
- `.ichor` source files MUST be valid UTF-8.
- Horizontal whitespace characters are ASCII space (`0x20`), horizontal tab (`0x09`), and carriage return (`0x0D`).
- Line endings are LF (`\n`) or CRLF (`\r\n`); CRLF is normalized to `\n` before tokenization.

### 2.2 Comments
- **Line comments**: `//` through the end of the line (not consuming `\n`).
- **Block comments**: `/* ... */`. Block comments **nest** (`/* outer /* inner */ outer */`). Unterminated block comments are a lexical error (`E0101`).

### 2.3 Identifiers and Keywords
Identifiers match `[A-Za-z_][A-Za-z0-9_]*`.

**Reserved Keywords:**
```text
as        async     await     break     catch     const     continue
effect    else      enum      extern    fails     false     fn
for       if        impl      import    in        let       loop
match     mod       move      mut       needs     pkg       provide
pub       return    Simd      static    struct    super     trait
true      try       type      unsafe    use       view      where
while
```

- **Contextual `view` identifier**: `view` is reserved in type expressions (`view T`, `mut view T`) and casts (`as view T`), but is accepted as an identifier in non-type value, field, parameter, and pattern positions (e.g., `let view: view i64 = ...`, `mmap.view`).
- **Contextual `scope` block**: `scope` is NOT a reserved keyword; it may be used freely as an identifier and introduces a structured concurrency `scope { ... }` block only when immediately followed by `{` (see Section 2.8).

### 2.4 Literals
- **Integer literals**: Decimal (`42`, `1_000_000`), hexadecimal (`0xFF_00`), binary (`0b1010_0110`), octal (`0o755`). Underscores `_` may separate digits; empty radix prefixes (`0x`, `0b`, `0o`) are lexical errors (`E0103`).
- **Floating-point literals**: Decimal fraction and/or exponent (`3.14`, `1_000.5`, `1e9`, `2.5e-3`).
- **Boolean literals**: `true`, `false`.
- **Character literals**: Single UTF-8 scalar or escape in single quotes (`'a'`, `'\n'`, `'\0'`). Empty `''` or multi-character literals are lexical errors.
- **String literals**: Double-quoted single-line strings (`"hello\n"`) with escapes `\n`, `\r`, `\t`, `\\`, `\"`, `\'`, `\0`, `\{`, `\}`.
- **Raw string literals**: `r"..."` disable escape and interpolation processing.

### 2.5 String Interpolation
Unescaped `{expr}` inside a double-quoted string literal performs compile-time string interpolation:

```ichor
let msg = "user {user.name} has {count + 1} items (ratio: {ratio:.2})"
```

- **Lexical emission**: A string containing `{...}` emits `INTERP_START`, followed by the recursively lexed tokens of each interpolated expression separated by `INTERP_MID`, and terminated by `INTERP_END`.
- **Literal braces**: `{{` produces a literal `{` and `}}` produces a literal `}`. An unmatched single `}` or empty `{}` is a lexical error.
- **Format specifiers**: An optional `:fmt` suffix at top-level brace depth (excluding `::` path separators) formats the interpolated value (e.g., `{value:.2}`, `{addr:x}`).
- **Type safety**: Every interpolated expression MUST implement `Display` (or `Format` for format specifiers).

### 2.6 Semicolon-Free Statement Termination (`STMT_END`)
Ichor is **semicolon-free by default** while permitting explicit `;` terminators. The lexer inserts a virtual `STMT_END` token at a newline `\n` if and only if **all three** conditions hold:

1. **Previous token can terminate a statement**: The immediately preceding token is one of `IDENT`, `view` (contextual identifier), `INT_LIT`, `FLOAT_LIT`, `CHAR_LIT`, `STRING_LIT`, `INTERP_END`, `true`, `false`, `return`, `break`, `continue`, `await`, `)`, `]`, `}`, `>`, `?`, or `*` (for glob imports `import foo::*`, including at EOF).
2. **Not inside grouping delimiters**: Parenthesis `(...)` and bracket `[...]` nesting depth is `0`.
3. **Next token is not a continuation token**: The next non-whitespace/non-comment token is NOT one of `.`, `else`, `where`, `fails`, `needs`, `catch`, `{`, `CLOSURE_OPEN`, `=>`, `||`, `&&`, `+`, `|`, `}`, `,`, `)`, `]`, or `;`.

Consecutive `STMT_END` tokens (e.g., `let x = 1;\n`) coalesce into a single `STMT_END`.

**Line Continuation Rules (Deterministic):**
- **Trailing operator continuation**: Binary operators (`+`, `-`, `*`, `/`, `&&`, `||`, `==`, `=`, etc.) are NOT in the statement-ending set, so breaking a line *after* an operator always continues the expression.
- **Leading binary operator continuation**: `||`, `&&`, `+`, and bitwise `|` are in the continuation set, so multi-line boolean, additive, and bitmask expressions broken *before* `||`, `&&`, `+`, or `|` continue without inserting `STMT_END`. (A standalone inline closure starting a new statement after a semicolon-free statement can be separated with `;` or parenthesized.)
- **Leading dot continuation**: `.` is in the continuation set, so fluent method chains broken *before* `.` always continue:
  ```ichor
  let total = items.iter()
      .filter { |x| x > 0 }
      .map { |x| x * 2 }
      .sum()
  ```
- **Delimiter continuation**: Breaking inside `(...)` or `[...]` always continues without inserting `STMT_END`.
- **Clause continuation**: Breaking before `else`, `where`, `fails`, `needs`, `catch`, or `{` always continues the enclosing signature or control statement.

### 2.7 Single-Pass `CLOSURE_OPEN` Disambiguation
When the lexer encounters `{`, it peeks past horizontal whitespace (` `, `\t`, `\r`) and inline block comments `/* ... */`:
- If the next character is `|` (beginning `|params|` or `||`), the lexer emits **`CLOSURE_OPEN`**.
- Otherwise, the lexer emits **`LBRACE`**.

Because `CLOSURE_OPEN` and `LBRACE` are disjoint terminals, trailing closures (`items.any { |x| x > 0 }`) and control-flow bodies (`{ ... }`) are **100% unambiguous under single-pass LALR(1) lookahead** in every context, including `if`, `while`, `for`, `match`, and `provide` headers.

### 2.8 Single-Pass `SCOPE_OPEN` Disambiguation
Structured concurrency blocks (`scope { ... }`; see [`docs/concurrency-spec.md`](concurrency-spec.md)) avoid reserving `scope` as a hard keyword via single-pass lexical disambiguation:
- When the lexer scans identifier `scope` immediately followed (skipping whitespace and comments) by `{` (non-closure `LBRACE`) and not immediately preceded by a declaration, header, or path-segment token (`if`, `while`, `match`, `in`, `struct`, `enum`, `trait`, `impl`, `mod`, `effect`, `.`, `::`), it emits **`SCOPE_OPEN`**.
- In all other positions (e.g., `let scope = ...`, `fn f(scope: i64)`), `scope` lexes as a normal `IDENT`.

---

## Chapter 3: Modules, Imports, and Visibility

### 3.1 Private-by-Default Top-Level Visibility
Eliminating `anomalyco/blood`'s public-by-default trap, **every top-level item** (`fn`, `struct`, `enum`, `trait`, `effect`, `type`, `const`, `static`, `mod`) and **every struct field** in `.ichor` is **private to its declaring module by default**.

Explicit visibility modifiers:

| Modifier | Visibility Scope |
| --- | --- |
| *(omitted)* | Private to the declaring module and its child submodules. |
| `pub` | Public to all modules and external packages. |
| `pub(pkg)` | Public anywhere within the current package (`ichor.toml`), private to external consumers. |
| `pub(super)` | Public to the immediate parent module. |

### 3.2 Module Declarations (`mod`)
Modules may be declared inline or mapped to sibling files (`<name>.ichor` or `<name>/mod.ichor`):

```ichor
mod internal_helpers
pub mod api {
    pub fn version() -> i64 { 1 }
}
```

### 3.3 Imports (`import` / `use`)
Imports bring items into lexical scope using either `import` or its alias `use`, supporting paths, aliases (`as`), grouped lists, and globs (`*`):

```ichor
import std::collections::Vec
import std::collections::{Map, Set}
import std::io::File as IoFile
import std::simd::*
```

---

## Chapter 4: Attributes and `@derive`

Ichor uses `@name` and `@name(args...)` as its primary attribute syntax (while continuing to accept legacy `#[name(args...)]` function attributes from the kickoff scaffold).

### 4.1 `@derive(...)`
`@derive` generates standard trait implementations at compile time without reflection or runtime overhead:

```ichor
@derive(Debug, Clone, PartialEq, Eq, Hash)
pub struct UserId {
    pub raw: u64
}
```

Standard derivable traits: `Debug`, `Clone`, `Copy`, `PartialEq`, `Eq`, `PartialOrd`, `Ord`, `Hash`, `Default`.

### 4.2 Layout and Optimization Attributes
Normatively specified in [`docs/layout-and-ir-aliasing.md`](layout-and-ir-aliasing.md):
- `@repr(C)` / `@repr(packed)` — explicit memory layout overrides (default is ABI-free `@repr(ichor)` field reordering).
- `@align(N)` — minimum power-of-two alignment in bytes.
- `@layout(SoA)` — Structure-of-Arrays container layout transformation.

---

## Chapter 5: Type System

### 5.1 Primitive and Built-In Types
- Signed integers: `i8`, `i16`, `i32`, `i64`
- Unsigned integers: `u8`, `u16`, `u32`, `u64`
- IEEE-754 floats: `f32`, `f64`
- Logical & text: `bool`, `char`, `str`
- Unit: `()`
- Tuples: `(T1, T2, ...)` (1-tuple `(T,)`)
- Fixed-size arrays: `[T; N]`
- Borrowed slices: `[T]` (accessed via `view [T]` / `mut view [T]`)
- Owned heap box: `Box<T>`
- Portable SIMD vectors: `Simd<T, N>` (e.g., `Simd<f32, 8>`)
- Function pointer types: `fn(T1, T2) -> R`

### 5.2 Reference, View, and Raw Pointer Types
- `view T` (shorthand `&T`): lifetime-free shared immutable borrow (`Copy`).
- `mut view T` (shorthand `&mut T`): lifetime-free exclusive mutable borrow (affine / move-only).
- `*const T` and `*mut T`: raw pointers (dereferencing and unchecked casts require `unsafe`; see [`docs/unsafe-and-capabilities.md`](unsafe-and-capabilities.md)).
- To prevent precedence ambiguity, stacking `mut view` directly inside `&` or `&mut` requires explicit grouping parentheses (`&(mut view T)`).

### 5.3 User-Defined Types and Generics
- **Structs**: Named-field structs (`struct Point { x: f64, y: f64 }`), tuple structs (`struct Meters(f64)`), and unit structs (`struct Marker`).
- **Enums (Tagged Unions)**: Unit, tuple, and struct variants (`enum Option<T> { Some(T), None }`).
- **Traits & Impls**: `trait Display { fn fmt(self, mut buf: Buffer) }`, inherent `impl Vec<T> { ... }`, trait `impl Display for Point { ... }`, audited marker overrides `unsafe impl Send for Mutex {}`, and negative marker opt-outs `impl !Sync for Cell {}`.
- **Type Aliases**: `type Result<T, E> = ...`.
- **Generics & `where` Clauses**: Type parameters `<T: Ord, U>` and const generics `<const N: usize>` with full monomorphization by default.

---

## Chapter 6: Functions and Lifetime-Free Ownership Modes

Ichor unifies ergonomic parameter modes with the compile-time origin-inference model defined in [`docs/ownership-spec.md`](ownership-spec.md) (`OWN-01` through `OWN-16`).

### 6.1 Parameter Ownership Modes
Every function parameter uses one of three explicit ownership modes—never requiring lifetime annotations:

| Syntax | Mode | Semantics | Call-Site Requirement |
| --- | --- | --- | --- |
| `x: T` | **Borrow (default)** | Shared immutable borrow (`view T`). Zero copies, zero heap allocations. | Pass value or view (`foo(x)`). |
| `mut x: T` | **Mutable borrow** | Exclusive mutable borrow (`mut view T`). Enforces aliasing XOR mutability (`OWN-08`). | Caller marks exclusive borrow (`foo(mut x)` or `&mut x`). |
| `move x: T` | **Ownership transfer** | Consumes ownership of `T`. Source becomes `Moved` (`OWN-02`). | Caller transfers ownership (`foo(move x)` or owned rvalue). |

> **Compatibility note**: Method receivers support `self`, `mut self`, `move self`, `&self`, and `&mut self` shorthands (equivalent to `self: Self`, `mut self: Self`, `move self: Self`, `self: &Self`, and `self: &mut Self`). Explicit `view T` / `mut view T` and `&T` / `&mut T` parameter annotations remain fully supported for return types, local bindings, and kickoff-scaffold compatibility. Combining `mut` and `move` on the same parameter (`mut move x: T`) is a syntax error.

```ichor
// Borrow-by-default: `account` is immutably borrowed with no lifetime annotations
fn summary(account: Account) -> str {
    "Account #{account.id}: {account.balance}"
}

// Explicit mutable borrow: exclusive access enforced at compile time
fn deposit(mut account: Account, amount: i64) {
    account.balance += amount
}

// Explicit ownership transfer: `account` is consumed and deterministically dropped
fn close_account(move account: Account) -> i64 {
    account.balance
}
```

### 6.2 Function Qualifiers and Signature Order
Canonical signature order:
```text
[attributes] [visibility] [async] [unsafe | const] fn name<Generics>(params) [-> ReturnType] [fails ErrorUnion] [needs EffectList] [where Bounds] { body }
```

---

## Chapter 7: Typed Errors (`fails`) and Algebraic Effects (`needs` / `provide`)

### 7.1 Typed Error Propagation (`fails` and `?`)
Functions that may fail declare their error type(s) directly in the signature using `fails`:

```ichor
pub fn load_config(path: str) -> Config fails IoError | ParseError {
    let raw = read_file(path)?
    let cfg = parse_toml(raw)?
    cfg
}
```

- **Union error types**: `fails E1 | E2 | E3` declares an anonymous closed error union; callers must handle or propagate every variant.
- **Propagation operator `?`**: Applied to a fallible expression, `?` unwraps the success value or immediately returns the error into the enclosing function's `fails` union (requiring every propagated error type to be a member of the caller's `fails` set).
- **Local error handling (`try` / `catch`)**:
  ```ichor
  let cfg = try {
      load_config("app.toml")?
  } catch (err) {
      default_config()
  }
  ```

### 7.2 Algebraic Effects (`effect`, `needs`, `provide`)
Side effects and ambient dependencies are modeled as statically checked algebraic effects rather than hidden globals:

```ichor
pub effect Logger {
    fn info(msg: str)
    fn error(msg: str)
}

pub effect Clock {
    fn now_ms() -> u64
}

pub fn audit_login(user: str) needs Logger, Clock {
    let ts = Clock::now_ms()
    Logger::info("login user={user} at {ts}")
}

pub fn run_app() {
    provide Logger = ConsoleLogger::new(), Clock = SystemClock::new() {
        audit_login("alice")
    }
}
```

- **`effect` declarations**: Define an effect interface as a set of typed operation signatures.
- **`needs` clauses**: List the effects a function requires. A function without `needs` is effect-pure (cannot invoke effect operations).
- **`provide` blocks**: Scoped lexical handlers that satisfy one or more effects (`provide Eff = handler { ... }`) for the dynamic extent of the block, eliminating those effects from the enclosing function's `needs` set.
- **Zero-cost lowering**: Static `provide` handlers monomorphize directly to inline calls with zero heap allocation or dynamic dispatch overhead.

---

## Chapter 8: Expressions, Statements, and Precedence

### 8.1 Expression Categories
To ensure zero ambiguity in semicolon-free blocks, expressions divide cleanly into:
- **Block expressions (`expr_with_block`)**: `if`, `match`, `loop`, `unsafe { ... }`, `scope { ... }`, `provide ... { ... }`, `try { ... } catch (p) { ... }`, and standalone `{ ... }`. These do not require a trailing `STMT_END` when used as statements.
- **Non-block expressions (`expr_without_block`)**: assignments, ranges, binary/unary operators, casts, postfix chains, literals, paths, struct literals, and inline closures.

### 8.2 Operator Precedence (Highest to Lowest)
1. **Primary & Postfix**: literals, paths, calls `f(x)`, field access `a.b`, tuple index `a.0`, `.await`, indexing `a[i]`, error propagation `e?`, trailing closure `e { |x| ... }`
2. **Unary prefix**: `-x`, `!x`, `~x`, `*x`, `&x`, `&mut x`, `await x`, `move x`
3. **Type cast**: `x as T` (left-associative; `T` is a non-generic primitive, pointer, or view type)
4. **Multiplicative**: `*`, `/`, `%` (left-associative)
5. **Additive**: `+`, `-` (left-associative)
6. **Bitwise shift**: `<<`, `>>` (left-associative)
7. **Bitwise AND**: `&` (left-associative)
8. **Bitwise XOR**: `^` (left-associative)
9. **Bitwise OR**: `|` (left-associative)
10. **Relational**: `<`, `<=`, `>`, `>=` (left-associative)
11. **Equality**: `==`, `!=` (left-associative)
12. **Logical AND**: `&&` (left-associative, short-circuiting)
13. **Logical OR**: `||` (left-associative, short-circuiting)
14. **Range**: `a..b`, `a..=b` (non-associative)
15. **Assignment & Inline Closure**: `=`, `+=`, `-=`, `*=`, `/=`, `%=` (right-associative); `|params| expr`

---

## Chapter 9: Control Flow, Unambiguous Header Closures, and Pattern Matching

### 9.1 Unambiguous Trailing Closures in Control Headers
In `anomalyco/blood`, unparenthesized trailing closures inside `if`, `while`, `for`, and `match` headers are rejected because `{` collides with the control-flow body.

Ichor **eliminates this trap** via two coordinated grammar rules:
1. Control headers parse `header_expr`, which forbids unparenthesized struct literals (`Ident { ... }` must be parenthesized as `(Ident { ... })` inside a control header).
2. The lexer emits `CLOSURE_OPEN` for `{` followed by `|` or `||`, distinct from `LBRACE`.

Consequently, all four control headers accept unparenthesized trailing closures with **zero lookahead conflicts**:

```ichor
if items.iter().any { |x| x > 10 } {
    handle_large(items)
}

while queue.iter().any { |job| job.is_ready() } {
    run_next(mut queue)
}

for item in items.iter().filter { |x| x.active } {
    process(item)
}

match items.iter().find { |x| x.id == target } {
    Some(found) => use_item(found)
    None => report_missing(target)
}
```

### 9.2 Pattern Matching (`match`)
`match` expressions MUST be exhaustive over the scrutinee's type. Supported patterns:
- Wildcard `_` and identifier bindings `x`, `mut x`
- Literals (`0`, `-1`, `'a'`, `"ok"`, `true`, `false`)
- Exclusive/inclusive integer ranges (`0..10`, `1..=5`)
- Or-patterns (`Red | Yellow | Green`)
- Tuple & slice patterns (`(a, b)`, `[head, tail]`)
- Enum variant & struct destructuring (`Option::Some(v)`, `Point { x, y: 0, .. }`)
- Optional guards (`Some(n) if n > 0 => ...`)

---

## Chapter 10: Borrow-by-Default Collections & Trap Elimination

To eliminate the silent-clone and missing-iterator traps documented in `anomalyco/blood` `skills/blood/references/traps.md`, the Ichor standard library (`Vec<T>` and `Map<K, V>`) MUST conform to the following normative ergonomics contract:

### 10.1 `Vec<T>` Contract
- `vec.get(index: usize) -> Option<view T>` — **Borrows** element at `index`. Zero allocation, zero cloning.
- `vec.get_mut(index: usize) -> Option<mut view T>` — Exclusive mutable borrow.
- `vec.get_cloned(index: usize) -> Option<T> where T: Clone` — Explicit opt-in clone.
- `vec.iter() -> VecIter<T>` — First-class lazy borrowing iterator yielding `view T`.
- `vec.iter_mut() -> VecIterMut<T>` — Lazy mutable iterator yielding `mut view T`.
- `vec.into_iter() -> VecIntoIter<T>` — Consuming (`move`) iterator yielding owned `T`.
- `vec.iter().filter(pred)` — Lazy borrowing iterator (never silently clones elements).
- `vec.retain(pred)` — In-place mutating filter (`mut` receiver, zero cloning).
- `vec.filter_cloned(pred) -> Vec<T> where T: Clone` — Explicit opt-in cloning filter.

### 10.2 `Map<K, V>` Contract
- `map.get(key: K) -> Option<view V>` — **Borrows** value for `key`. Zero cloning.
- `map.get_mut(key: K) -> Option<mut view V>` — Exclusive mutable borrow.
- `map.get_cloned(key: K) -> Option<V> where V: Clone` — Explicit opt-in clone.
- `map.iter() -> MapIter<K, V>` — First-class lazy borrowing iterator yielding `(view K, view V)`.
- `map.iter_mut() -> MapIterMut<K, V>` — Lazy iterator yielding `(view K, mut view V)`.
- `map.into_iter() -> MapIntoIter<K, V>` — Consuming (`move`) iterator yielding `(K, V)`.
- `map.keys()` / `map.values()` — Lazy borrowing iterators yielding `view K` / `view V`.

### 10.3 Side-by-Side Elimination of `anomalyco/blood` Ergonomic Traps

| `anomalyco/blood` Trap (`traps.md` / `style.md`) | Ichor Normative Resolution |
| --- | --- |
| `Vec.get` silently clones elements | `Vec.get` returns `Option<view T>` (borrow-by-default); cloning requires explicit `get_cloned`. |
| `Vec.filter` silently clones matching elements | `Vec.iter().filter(...)` is lazy & borrowing; `retain` mutates in place; cloning requires `filter_cloned`. |
| `Map.get` silently clones values | `Map.get` returns `Option<view V>` (borrow-by-default); cloning requires explicit `get_cloned`. |
| Missing `Vec.iter()` and `Map.iter()` | First-class `Vec.iter()`, `Vec.iter_mut()`, `Vec.into_iter()`, `Map.iter()`, `Map.keys()`, `Map.values()`. |
| Unparenthesized trailing closures rejected in `if`/`while`/`for`/`match` headers | `CLOSURE_OPEN` lexical disambiguation + struct-literal-free `header_expr` make all 4 headers unambiguous with 0 LALR(1) conflicts. |
| Public-by-default top-level items | Private-by-default top-level visibility; explicit `pub`, `pub(pkg)`, `pub(super)`. |

---

## Chapter 11: Formal Grammar & Ambiguity Verification

The complete, machine-readable grammar lives in [`docs/grammar/ichor.ebnf`](grammar/ichor.ebnf).

To verify zero ambiguity and execute the conformance suite:
```bash
python3 tools/spec_check.py
```

The checker parses `docs/grammar/ichor.ebnf`, lowers EBNF to BNF, verifies reachability and productivity of all non-terminals, builds canonical LALR(1) parse tables, and asserts:
- **0 shift-reduce conflicts**
- **0 reduce-reduce conflicts**
- **100% pass rate** on `tests/conformance/spec/pass/**/*.ichor`
- **100% expected rejection rate** on `tests/conformance/spec/fail/**/*.ichor`
- **100% pass rate** across all valid non-failing `.ichor` files in the repository (`std/`, `compiler/`, `examples/`, `bench/`, `benchmarks/`, `fuzz/`, and `tests/`)
- **100% pass rate** across all fenced `.ichor` code blocks in `docs/language-spec.md`, `docs/concurrency-spec.md`, and `docs/ownership-spec.md`.

---

## Chapter 12: Conformance Suite & Downstream Tooling Contract

The executable conformance corpus in [`tests/conformance/spec/`](../tests/conformance/spec/) is organized into 11 chapter-aligned categories, each containing both positive (`pass/`) and negative (`fail/`) `.ichor` fixtures.

Downstream teams targeting `.ichor` MUST validate against this corpus:
- **Parser & Error Recovery (`ichor-parser`)**: Must accept all `pass/` fixtures and emit structured diagnostics without panicking on all `fail/` fixtures.
- **Diagnostics (`ichor-span` / `ichor-driver`)**: Must emit stable `E01xx` (lex/parse), `E02xx` (type/effect/error), `E03xx` (ownership), `E04xx` (`unsafe`), and `E05xx` (capability) codes.
- **Formatter & Linter**: Must preserve semantics across all `pass/` fixtures and enforce [`docs/style-guide.md`](style-guide.md) ownership-predicting naming rules.
- **LSP & Editor Grammars (`ichor-lsp`, `editors/`)**: Must highlight, index, and complete every construct in Chapters 2–10 without ad-hoc syntax extensions.
