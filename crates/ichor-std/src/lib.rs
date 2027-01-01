//! Host-side Rust reference oracle for Ichor property tests (`ichor-proptest`),
//! Miri checks, and differential fuzzing (`fuzz/`).
//!
//! **Note**: This crate is **not** the production Ichor standard library and is not
//! linked into compiled `.ichor` binaries. The single authoritative Ichor standard
//! library lives in pure `.ichor` sources under `std/`.

pub mod collections;
pub mod fmt;
pub mod num;
pub mod utf8;
