//! Minimal C11 string slice (`ichor_str_t`) helpers for Ichor's `str` primitive.
//!
//! All POSIX OS, memory, `argc`/`argv`, environment, filesystem, and process helpers
//! live in the single-source-of-truth `runtime/ichor_rt.c` (`rt_bridge_c::RT_BRIDGE_C`).

pub const STD_STR_TYPEDEF_AND_HELPERS: &str = include_str!("../../../runtime/ichor_std_rt.c");
