# Ichor Standard Library (`std/`)

Ichor ships with a cohesive, memory-safe standard library written in `.ichor` under `std/`.

## Everyday Modules

| Module | Import | Highlights |
| --- | --- | --- |
| `std::prelude` | `import std::prelude;` | Re-exports `std::option`, `std::result`, and `std::string`. (`Option<T>` and `Result<T, E>` are also auto-injected into every compilation unit.) |
| `std::option` | `import std::option;` | `Option<T>` (`Some(T)` / `None`), `option_is_some`, `option_is_none`, `option_unwrap_or`. |
| `std::result` | `import std::result;` | `Result<T, E>` (`Ok(T)` / `Err(E)`), `result_is_ok`, `result_is_err`, `result_unwrap_or`. Works natively with `?`. |
| `std::string` | `import std::string;` | Owned `String` (`string_new`, `string_from`, `string_as_str`, `string_push_byte`, `string_push_str`, `string_push_i64`, `string_from_i64`, `string_eq_str`, `string_free`) and `str` utilities (`str_starts_with`, `str_ends_with`, `str_contains`, `str_trim_ascii`). |
| `std::path` | `import std::path;` | `path_is_absolute`, `path_join`, `path_file_name`, `path_extension`, `path_parent`. |
| `std::fs` | `import std::fs;` | `fs_exists`, `fs_create_dir`, `fs_remove_file`, `fs_write_str`, `fs_read_to_string` returning `Result`. |
| `std::env` | `import std::env;` | `env_args_count`, `env_arg`, `env_var`, `env_set_var`, `env_current_dir`. |
| `std::process` | `import std::process;` | `process_run`, `process_exit`. |
| `std::test` | `import std::test;` | `assert`, `assert_eq_i64`, `assert_ne_i64`, `assert_eq_bool`, `assert_eq_str` for `@test` / `#[test]` suites. |

## Systems & Concurrency Modules

- `std::collections` (`Vec<T>`, `HashMap`, `RingBuf`, `BTreeMap`, etc.)
- `std::io` (low-level buffered I/O)
- `std::sync` (scoped threads, mutexes, channels, atomics)
- `std::tasks` (structured concurrency and async task runtime)
