//! Isolated unsafe concurrency, atomic memory-ordering, synchronization primitive,
//! and M:N work-stealing executor C11 runtime helpers used exclusively by
//! `std/sync/` and `std/tasks/` modules.
//!
//! Only emitted when the MIR program actually calls at least one `sync_*` or `task_rt_*` intrinsic.

pub const SYNC_RUNTIME_HEADERS: &str = r#"#if defined(__linux__) && !defined(_GNU_SOURCE)
#define _GNU_SOURCE
#endif
"#;

pub const SYNC_RUNTIME_BODY: &str = include_str!("../../../runtime/ichor_sync_rt.c");
