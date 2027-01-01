# Ichor Standard Library (`std/`)

Ichor ships with a cohesive, memory-safe standard library written in `.ichor` under `std/`.
This guide covers all **26 top-level modules** and their **67 module files**, verified against `ichor map std` by `python3 tools/check_stdlib_docs.py`.

To inspect live compiler-resolved signatures and doc comments for any module or symbol, run:

```bash
ichor map std --sig
ichor doc std
ichor show <symbol>
```

## Core & Everyday Modules

| Module | Submodules | Highlights |
| --- | --- | --- |
| `std::prelude` | — | Re-exports `std::option`, `std::result`, and `std::string`. (`Option<T>` and `Result<T, E>` are also auto-injected into every compilation unit.) |
| `std::option` | — | `Option<T>` (`Some(T)` / `None`), `option_is_some`, `option_is_none`, `option_unwrap_or`, `option_or`, `option_and`. |
| `std::result` | — | `Result<T, E>` (`Ok(T)` / `Err(E)`), `result_is_ok`, `result_is_err`, `result_unwrap_or`, `result_unwrap_err_or`, `ErrorContext`. Works natively with `?`. |
| `std::string` | — | Owned `String` (`string_new`, `string_with_capacity`, `string_from`, `string_as_str`, `string_push_byte`, `string_push_str`, `string_push_i64`, `string_from_i64`, `string_eq_str`, `string_free`) and `str` utilities (`str_starts_with`, `str_ends_with`, `str_contains`, `str_trim_ascii`). |
| `std::num` | — | Checked & wrapping integer arithmetic (`CheckedI64`, `CheckedU64`, `i64_max`, `i64_min`, `u64_max`, `wrapping_add_u64`, `wrapping_sub_u64`, `wrapping_mul_u64`). |
| `std::hash` | — | Deterministic hashing (`FnvHasher`, `fnv_new`, `fnv_write_byte`, `fnv_write_i64`, `fnv_write_str`, `fnv_finish`, `hash_str_fnv1a`, `hash_i64_fnv1a`). |
| `std::time` | — | Monotonic timestamps and durations (`Duration`, `Instant`, `duration_zero`, `duration_from_secs`, `duration_from_millis`, `duration_from_micros`, `duration_from_nanos`, `duration_is_zero`). |
| `std::path` | — | Path manipulation (`path_is_absolute`, `path_join`, `path_file_name`, `path_extension`, `path_parent`). |
| `std::test` | — | Built-in test assertions (`assert_true`, `assert_eq_i64`, `assert_ne_i64`, `assert_eq_bool`, `assert_eq_str`) for `@test` / `#[test]` suites. |

## Memory, Bytes & Low-Level Primitives

| Module | Submodules | Highlights |
| --- | --- | --- |
| `std::alloc` | `std::alloc::allocator` | Explicit allocator abstraction (`Allocator`, `Layout`, `allocator_system`, `alloc_allocate`, `alloc_reallocate`, `alloc_deallocate`, `layout_new`, `layout_array_i64`). |
| `std::mem` | — | Low-level raw memory operations (`mem_rt_alloc`, `mem_rt_realloc`, `mem_rt_free`, `mem_rt_read_u8`, `mem_rt_write_u8`, `mem_rt_read_i64`, `mem_rt_write_i64`, `mem_rt_copy`). |
| `std::bytes` | `std::bytes::bytes`, `std::bytes::cursor`, `std::bytes::slice` | Zero-copy byte slices (`Slice`, `SliceI64`, `slice_fnv1a`), growable byte buffers (`BytesMut`, `bytes_mut_with_capacity`), and binary cursors (`Cursor`). |
| `std::simd` | — | Portable SIMD vectors & CPU feature detection (`simd_has_avx2`, `simd_has_fma`, `simd_has_sse4_2`, `simd_f32x8_splat`, `simd_i32x8_splat`, `simd_u8x32_splat`, `simd_f64x4_splat`, `simd_f32x8_fma`). |
| `std::ffi` | — | Safe C ABI string interop (`CString`, `CStr`, `cstring_from_str`, `cstring_as_ptr`, `ffi_err_interior_nul`, `ffi_err_null_ptr`, `ffi_err_invalid_utf8`). |

## Collections

| Module | Submodules | Highlights |
| --- | --- | --- |
| `std::collections` | `std::collections::vec`, `std::collections::hash_map`, `std::collections::hash_set`, `std::collections::map`, `std::collections::btree_map`, `std::collections::arena`, `std::collections::slot_map`, `std::collections::soa` | Allocator-backed growable `Vec` / `Vec<T>`, SwissTable-inspired `HashMap` / `HashSet` / `Map`, ordered `BTreeMap`, pool `Arena`, generational `SlotMap`, and cache-friendly `SoA` containers. |

## Filesystem, I/O, OS & Process

| Module | Submodules | Highlights |
| --- | --- | --- |
| `std::fs` | `std::fs::file`, `std::fs::mmap`, `std::fs::async_file` | High-level file helpers (`fs_exists`, `fs_create_dir`, `fs_remove_file`, `fs_write_str`, `fs_read_to_string`), raw `FileBytes`, zero-copy `MmapView` (`mmap_open_path_ro`, `mmap_as_slice`), and async file futures (`fs_read_async`, `fs_write_async`, `fs_read_file_async`). |
| `std::io` | `std::io::traits`, `std::io::buffered`, `std::io::stdio`, `std::io::splice` | Unified I/O engine (`io_engine_create`, `io_backend_auto`), `BufReader`, standard streams (`fd_stdin`, `fd_stdout`, `fd_stderr`, `stdout_write`), and Linux zero-copy pipes (`Pipe`, `splice_fd_to_fd`). |
| `std::env` | `std::env::raw` | CLI arguments, environment variables, and working directory (`env_args_count`, `env_arg_copy`, `env_get_copy`, `env_cwd_copy`). |
| `std::process` | `std::process::raw` | Subprocess execution and lifecycle (`process_run`, `process_exec`, `process_pid`, `process_exit`). |
| `std::sys` | `std::sys::ffi`, `std::sys::poll`, `std::sys::random`, `std::sys::uring` | Platform syscalls & runtime FFI (`ichor_rt_*`), `poll`/`epoll`/`kqueue` & monotonic clocks (`os_monotonic_ns`, `os_args_count`), OS CSPRNG (`os_random_u64`), and native Linux `io_uring` (`Uring`, `uring_is_supported`, `io_prep_read_fixed`, `io_prep_write_fixed`). |

## Concurrency & Async Runtime

| Module | Submodules | Highlights |
| --- | --- | --- |
| `std::sync` | `std::sync::atomic`, `std::sync::mutex`, `std::sync::rwlock`, `std::sync::channel`, `std::sync::barrier`, `std::sync::latch`, `std::sync::semaphore`, `std::sync::cell`, `std::sync::cache_padded` | Multi-core synchronization primitives (`AtomicI64`, `Mutex`, `RwLock`, bounded/unbounded `Channel`, `Barrier`, `Latch`, `Semaphore`, `Cell`/`RefCell`/`Rc`, `CachePaddedAtomic`, `hw_concurrency`). |
| `std::tasks` | `std::tasks::executor`, `std::tasks::future`, `std::tasks::scope`, `std::tasks::cancel`, `std::tasks::race` | M:N work-stealing `Executor` (`executor_new`, `executor_spawn`, `executor_spawn_blocking`, `task_join`), stackless `Future`/`Poll`, structured `Scope`, hierarchical `CancelToken`, and `race_two`/`with_timeout`. |

## Ecosystem Modules (Networking, Encoding, Database & UI)

| Module | Submodules | Highlights |
| --- | --- | --- |
| `std::net` | `std::net::tcp`, `std::net::tls`, `std::net::http`, `std::net::grpc` | TCP sockets (`TcpListener`, `TcpStream`, `tcp_listen`, `tcp_connect`), TLS 1.2/1.3 (`TlsConfig`, `tls_is_available`), HTTP/1.1 & HTTP/2 helpers (`http_method_get`, `http_method_post`), and gRPC framing & status codes (`grpc_status_ok`). |
| `std::encoding` | `std::encoding::json`, `std::encoding::protobuf` | Zero-copy ASCII/JSON parsing & formatting (`slice_parse_i64`, `slice_trim_ascii_ws`) and Protocol Buffers wire codecs (`pb_encode_varint`, `pb_decode_varint`, `pb_zigzag_encode`). |
| `std::db` | `std::db::sql`, `std::db::sqlite` | Portable SQL type & status constants (`sql_type_integer`, `sql_row`, `sql_done`) and SQLite C ABI bindings (`SqliteConn`, `SqliteStmt`, `SqliteTx`, `sqlite_open_readwrite`). |
| `std::ui` | `std::ui::gpu`, `std::ui::widgets` | Headless/GPU 2D command buffer & rasterizer (`gpu_backend_headless`, `gpu_backend_vulkan`, `gpu_backend_metal`, `gpu_backend_dx12`, `gpu_op_fill_rect`) and declarative layout widgets (`UiTheme`, `UiVStack`, `UiHStack`). |
