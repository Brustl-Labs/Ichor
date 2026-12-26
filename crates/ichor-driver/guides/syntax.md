# Ichor Syntax Reference

Ichor source files use the `.ichor` file extension.

## Functions

```ichor
/// Adds two 64-bit signed integers.
fn add(a: i64, b: i64) -> i64 {
    return a + b;
}

fn main() -> i64 {
    println_i64(add(20, 22));
    return 0;
}
```

- Parameters are immutable by default; mark mutable parameters with `mut`.
- Functions without a return type return unit `()`.
- `async fn` declares an asynchronous function; `unsafe fn` requires an `unsafe { ... }` block at call sites.

## Structs and Attributes

```ichor
@repr(C)
struct Point {
    x: f64,
    y: f64,
}
```

- Supported struct attributes: `@repr(C)`, `@repr(packed)`, `@align(N)`, `@layout(SoA)`.
- Supported function attributes: `#[inline]`, `#[fast_math]`.

## Variables and Control Flow

```ichor
let x: i64 = 10;
let mut acc: i64 = 0;

if x > 0 {
    acc = acc + x;
} else {
    acc = 0;
}

while acc > 0 {
    acc = acc - 1;
}
```

- Note: `&&` and `||` evaluate both operands; use nested `if` blocks for short-circuiting guards.
- Integer literals are decimal `i64` values; use `as <type>` for explicit numeric casts.

## Modules and Imports

```ichor
import std::collections::vec;
import my_lib::math;
```

- Imports resolve against declared dependencies in `ichor.toml`, ancestor directories, `ICHOR_STD_PATH`, and the current working directory.

## Doc Comments

- Use `///` comments immediately above functions, structs, fields, statics, or `extern` declarations.
- `ichor map` and `ichor show --docs` extract doc comments directly from the compiler frontend.
