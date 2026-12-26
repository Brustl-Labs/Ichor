/// Single-source-of-truth C11/POSIX host runtime & platform API bridge (`runtime/ichor_rt.c`).
/// Automatically embedded by the C backend whenever a program declares any `extern "C" fn ichor_rt_*`.
pub const RT_BRIDGE_C: &str = include_str!("../../../runtime/ichor_rt.c");
