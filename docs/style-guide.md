# Ichor Style & Ownership-Predicting Naming Specification

**Status:** Normative Style Guide (v0.1)  
**Applies to:** All `.ichor` standard library modules, packages, linter rules, formatter defaults, and code reviews.  
**Companion Specification:** [`docs/language-spec.md`](language-spec.md)  
**License:** MIT ([`LICENSE`](../LICENSE))

---

## 1. Core Principle: Names Predict Ownership and Allocation Cost

In Ichor, a reader or code reviewer MUST be able to determine from a method or function name **alone** whether a call:
1. **Borrows** without allocating or cloning,
2. **Mutates** in place (requiring `mut`),
3. **Consumes** (moves) its receiver without cloning, or
4. **Clones or heap-allocates** new owned storage.

**Hard Rule — Zero Silent Clones:**
> Standard library and public package APIs MUST NEVER perform a hidden `.clone()` under a borrowing verb (`get`, `first`, `last`, `peek`, `find`, `filter`, `iter`, `as_*`). Any operation that duplicates non-`Copy` values MUST use an explicit opt-in cloning name (`clone`, `*_cloned`, `to_owned`, `to_vec`, `to_string`, `collect`).

---

## 2. Ownership-Predicting Verb Taxonomy

| Category | Receiver Mode | Allocation / Clone Cost | Normative Verbs & Prefixes |
| --- | --- | --- | --- |
| **Borrow / Inspect** | Borrow (`self`) | **Zero** (O(1) or lazy iterator) | `get`, `first`, `last`, `peek`, `find`, `iter`, `keys`, `values`, `entries`, `slice`, `as_*`, `len`, `capacity`, `is_*`, `has_*`, `can_*`, `contains`, `starts_with`, `ends_with` |
| **Mutate in Place** | Exclusive (`mut self`) | **Zero** unless growing capacity | `get_mut`, `first_mut`, `last_mut`, `iter_mut`, `set_*`, `push`, `pop`, `insert`, `remove`, `swap`, `clear`, `truncate`, `retain`, `sort`, `reverse`, `extend`, `append`, `drain`, `reserve` |
| **Consume / Transfer** | Move (`move self`) | **Zero** (transfers ownership) | `into_*`, `into_iter`, `into_inner`, `take`, `unwrap`, `consume`, `close`, `finish`, `build` |
| **Clone / Allocate** | Borrow (`self`) | **Explicit heap/value copy** | `clone`, `*_cloned` (`get_cloned`, `filter_cloned`, `first_cloned`), `copied`, `to_owned`, `to_vec`, `to_string`, `to_*`, `collect`, `new`, `with_capacity`, `repeat` |
| **Fallible Variants** | Any | Same as base verb | Prefix `try_*` when returning a `Result`/status or pair with `fails ErrorType` in the signature |

### 2.1 Conversion Prefix Contract (`as_` vs `to_` vs `into_`)
- **`as_*` (Borrow -> Borrow, free)**: Cheap view reinterpretation, O(1), zero allocation (e.g., `buf.as_slice() -> view [u8]`, `s.as_bytes() -> view [u8]`).
- **`to_*` (Borrow -> Owned, allocates/clones)**: Allocates or duplicates data while leaving the receiver intact (e.g., `slice.to_vec() -> Vec<T>`, `view_str.to_string() -> String`, `x.to_owned()`).
- **`into_*` (Move -> Owned, transfers)**: Consumes `move self` and reuses existing storage where possible without cloning (e.g., `bytes.into_string()`, `vec.into_iter()`).

### 2.2 Collection Method Contract (`Vec<T>` and `Map<K, V>`)
```ichor
// GOOD: borrowing by default, zero hidden clones
let first: Option<view User> = users.get(0)
let admin: Option<view User> = by_id.get(admin_id)
let active_count = users.iter()
    .filter { |u| u.is_active() }
    .count()

// GOOD: explicit opt-in when an owned clone is genuinely needed
let owned_user: Option<User> = users.get_cloned(0)
let active_copies: Vec<User> = users.filter_cloned { |u| u.is_active() }

// GOOD: in-place mutation without allocating a second Vec
users.retain { |u| u.is_active() }
```

---

## 3. Identifier Casing & Naming Rules

| Construct | Convention | Examples |
| --- | --- | --- |
| Modules & packages | `snake_case` | `std::collections`, `hash_map` |
| Functions, methods, variables, fields | `snake_case` | `read_config`, `user_count`, `is_empty` |
| Structs, enums, enum variants, traits, type aliases | `PascalCase` | `HashMap`, `Option::Some`, `Display` |
| Algebraic effects | `PascalCase` (noun/role) | `Logger`, `Clock`, `FileSystem`, `Random` |
| Error types | `PascalCase` ending in `Error` | `IoError`, `ParseError`, `ConfigError` |
| Constants & statics | `SCREAMING_SNAKE_CASE` | `MAX_RETRIES`, `DEFAULT_PORT` |
| Type parameters | Short `PascalCase` | `T`, `K`, `V`, `E`, `Item` |
| Boolean predicates | `is_*`, `has_*`, `can_*`, `contains` | `is_empty()`, `has_key(k)`, `can_read()` |

---

## 4. Signature & Visibility Conventions

### 4.1 Canonical Signature Clause Order
Always order function signature components as:
1. Attributes (`@derive`, `@repr`, `@align`, `@layout`)
2. Visibility (`pub`, `pub(pkg)`, `pub(super)`, or omitted for private)
3. Modifiers (`async`, `unsafe`, `const`)
4. `fn name<Generics>(params)`
5. Return type (`-> ReturnType`, omitted for `()`)
6. Typed error clause (`fails E1 | E2`)
7. Algebraic effect clause (`needs Eff1, Eff2`)
8. Generic bounds (`where T: Bound`)

```ichor
pub async fn fetch_user(id: UserId, mut cache: Cache) -> User
    fails NetError | DecodeError
    needs HttpClient, Logger
{
    Logger::info("fetching user {id.raw}")
    let body = HttpClient::get("/users/{id.raw}").await?
    let user = decode_user(body)?
    cache.insert(id, user.clone())
    user
}
```

### 4.2 Visibility Discipline (Private-by-Default)
- Keep helper functions, internal structs, and invariant-bearing fields **private** (no visibility keyword).
- Use `pub(pkg)` for cross-module internal APIs within a package.
- Reserve `pub` strictly for stable, documented public contracts.
- Never expose `pub` fields on a struct whose invariants could be broken by arbitrary mutation; provide `get_*` / `set_*` methods instead.

### 4.3 Parameter Mode Discipline
- Default to **borrow** (`x: T`) for all read-only inputs.
- Use `mut x: T` only when the callee mutates `x` in place.
- Use `move x: T` only when the callee stores, sends, or consumes `x`.
- Prefer borrowing `str` or `view [T]` over owned `String` or `Vec<T>` in parameters unless ownership is required.

---

## 5. Formatting & Idiomatic Layout

- **Indentation**: 4 ASCII spaces (no tabs).
- **Line width**: Target 100 columns.
- **Semicolons**: Omit trailing semicolons in idiomatic `.ichor` code; rely on newline statement termination. (Semicolons are reserved for multi-statement single-line blocks if ever needed.)
- **Trailing commas**: Include trailing commas in multi-line struct definitions, enum definitions, struct literals, argument lists, and match arms; omit on single-line lists.
- **Method chain continuation**: Break *before* `.` and indent one level (4 spaces):
  ```ichor
  let names = users.iter()
      .filter { |u| u.active }
      .map { |u| u.name }
      .collect()
  ```
- **Control header closures**: Write trailing closures directly in `if`, `while`, `for`, and `match` headers without redundant outer parentheses:
  ```ichor
  if items.iter().any { |x| x > threshold } {
      trigger_alert()
  }
  ```
- **Braces**: Opening `{` on the same line for functions, structs, enums, traits, impls, and control flow; put `{` on its own line only when a multi-line signature has `fails` / `needs` / `where` clauses.

---

## 6. Standard Library & PR Review Checklist

When reviewing a pull request that adds or modifies `.ichor` APIs, verify:
- [ ] **No silent clones**: Every cloning or allocating method uses `clone`, `*_cloned`, `to_*`, `collect`, or a constructor name (`new`, `with_capacity`).
- [ ] **Borrow-by-default**: Read-only parameters omit `mut`/`move`; collection accessors return `Option<view T>` / `view T`.
- [ ] **First-class iterators**: New collections expose `iter()`, `iter_mut()`, and `into_iter()`.
- [ ] **Minimal visibility**: Top-level items and fields are private unless intentionally exported with `pub` or `pub(pkg)`.
- [ ] **Explicit errors & effects**: Fallible operations declare `fails` and side-effecting operations declare `needs` (no hidden panics or globals).
- [ ] **Semicolon-free idiomatic style**: New code omits redundant semicolons and follows Section 5 formatting.
