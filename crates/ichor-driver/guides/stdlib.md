# Ichor Standard Library and Built-ins

Explore live standard library modules with `ichor map std --sig` and `ichor show <symbol> --docs`.

## Standard Library Modules

- `std::alloc::allocator` — explicit allocator abstraction and system allocator
- `std::bytes` (`bytes`, `slice`, `cursor`) — byte buffers, slices, and cursors
- `std::collections` (`vec`, `hash_map`, `btree_map`, `slot_map`, `arena`, `soa`) — allocator-backed collections
- `std::fs::mmap` — memory-mapped file I/O
- `std::io` (`traits`, `buffered`, `splice`) — buffered and zero-copy I/O
- `std::simd` — SIMD vector helpers
- `std::sync` (`atomic`, `mutex`, `rwlock`, `channel`, `barrier`, `latch`, `semaphore`, `cell`, `cache_padded`)
- `std::sys` (`poll`, `uring`) — OS event loop and `io_uring` interfaces
- `std::tasks` (`scope`, `executor`, `future`, `cancel`, `race`) — structured concurrency and async runtime

## Compiler Built-ins

- Printing: `print_i64`, `println_i64`, `print_f64`, `println_f64`, `print_bool`, `println_bool`
- Heap allocation: `box_new<T>(value: T) -> Box<T>`
- Assertions & math: `assert`, `abs_i64`, `min_i64`, `max_i64`, `sqrt_f64`
- SIMD intrinsics: `simd_splat`, `simd_fma`, `simd_reduce_add`, `simd_load`, `simd_store`

## Everyday Batteries (`std/`)

- `std::prelude` — `Option<T>`, `Result<T, E>`, `String`, and `str` helpers.
- `std::option` & `std::result` — ergonomic algebraic error handling with `?`.
- `std::string` & `std::path` — growable UTF-8 `String`, slice search/trimming, and path manipulation.
- `std::fs`, `std::env`, `std::process` — everyday filesystem, environment, CLI args, and process APIs.
- `std::test` — assertions for `@test` / `#[test]` test functions run via `ichor test`.
