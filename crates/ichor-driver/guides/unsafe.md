# Unsafe Blocks and FFI Boundaries

Ichor isolates all memory-unsafe operations behind explicit `unsafe` blocks and enforces capability grants at package boundaries.

## Operations Requiring `unsafe`

- `E0401`: Dereferencing a raw pointer (`*const T` or `*mut T`).
- `E0402`: Calling an `unsafe fn`.
- `E0403`: Calling an `extern "C" fn` FFI function.
- `E0404`: Reading or writing a `static mut` variable.
- `E0405`: Unchecked cast between raw pointers and references.

## Writing Safe Abstractions

```ichor
extern "C" fn abs(x: i32) -> i32;

fn safe_abs(x: i32) -> i32 {
    // SAFETY: libc `abs` is pure for non-INT_MIN inputs.
    unsafe {
        return abs(x);
    }
}
```

Always document every `unsafe` block with a `// SAFETY:` comment explaining the upheld invariant.

## Package Capability Gate

Third-party dependencies cannot use `unsafe` or `extern` unless explicitly granted in the root `ichor.toml` `[grants]` table (`E0501`–`E0503`).
