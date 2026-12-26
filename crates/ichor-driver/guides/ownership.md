# Ownership and Borrowing

Ichor enforces compile-time memory safety with zero garbage collection and zero lifetime annotations.

## Core Rules

1. **Single Owner**: Every non-`Copy` value (`Box<T>`, structs) has one owner. Assigning or passing it by value moves ownership; using it afterward triggers `E0301`.
2. **Mutability**: Bindings are immutable by default. Mutating an immutable binding or through `&T` triggers `E0302`–`E0304`.
3. **Aliasing XOR Mutability**: You may hold any number of shared `&T` references OR one exclusive `&mut T` reference to a value at a time (`E0305`–`E0306`).
4. **No Mutation While Borrowed**: Moving or mutating an owner while an active borrow exists triggers `E0307`–`E0308`.
5. **No Dangling References**: Returning a reference to a local variable is rejected at compile time (`E0309`).

## Non-Lexical Lifetimes (NLL)

Borrows end at their last use rather than the end of the enclosing lexical block, allowing subsequent borrows or mutations cleanly.

## Deterministic RAII Drop

Owned heap values (`Box<T>`) are automatically freed along every control-flow exit path during MIR drop elaboration.

## Practical Borrow-Checker Tips

- Explicit reborrowing: pass `&*x` when a function expects `&T` and you hold `&mut T`, or `&mut *x` when reborrowing `&mut T`.
- Hoist field reads into a `let` binding before passing `&mut s.other_field` in the same call expression.
- Use helper functions taking `&mut T` to encapsulate nested field mutations.
