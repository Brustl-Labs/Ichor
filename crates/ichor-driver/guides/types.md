# Ichor Type System

Ichor is statically typed with zero-cost value layouts and explicit conversions.

## Primitive Types

- Signed integers: `i8`, `i16`, `i32`, `i64`
- Unsigned integers: `u8`, `u16`, `u32`, `u64`
- Floating-point: `f32`, `f64`
- Boolean: `bool` (`true`, `false`)
- Unit: `()`

## Compound Types

- **Structs**: `struct Name { field: Type, ... }` (ABI-free reordered layout by default; `@repr(C)` or `@repr(packed)` when interoperating with C).
- **Fixed-size arrays**: `[T; N]` with literal `[a, b, c]` or repeat `[val; N]`.
- **Heap boxes**: `Box<T>` constructed via `box_new(value)` with deterministic RAII `Drop`.
- **SIMD vectors**: `Simd<T, N>` (e.g. `Simd<f64, 4>`) with `simd_splat`, `simd_fma`, `simd_reduce_add`, and friends.

## References and Pointers

- `&T`: shared immutable reference (`Copy`).
- `&mut T`: exclusive mutable reference (non-`Copy`, aliasing-free).
- `*const T` / `*mut T`: raw pointers (dereferencing requires `unsafe`).

## Copy vs Move Types

- Primitive types, `&T`, raw pointers, `Simd<T, N>`, and arrays of `Copy` elements are `Copy`.
- `Box<T>`, structs, and `&mut T` follow move semantics unless borrowed.

## Casts

- Numeric and pointer casts are explicit via `expr as TargetType`.
- Unchecked pointer-to-reference casts require an `unsafe` block (`E0405`).
