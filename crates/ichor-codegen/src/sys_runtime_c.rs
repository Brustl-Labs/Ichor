/// Emits the isolated POSIX / Linux io_uring / epoll / macOS kqueue / mmap / splice
/// C11 runtime helpers used exclusively by `std/sys/` modules.
/// Only emitted when the MIR program actually calls at least one `sys_*` intrinsic.
pub const SYS_RUNTIME_HEADERS: &str = r#"#if defined(__linux__) && !defined(_GNU_SOURCE)
#define _GNU_SOURCE
#endif
"#;

pub const SYS_RUNTIME_BODY: &str = include_str!("../../../runtime/ichor_sys_rt.c");
