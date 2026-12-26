//! Core standard library routines for the Ichor programming language.
//!
//! Provides memory-safe, zero-dependency implementations of UTF-8 validation and
//! decoding, numeric parsing, safe string formatting, and bounded collections.

pub mod collections;
pub mod fmt;
pub mod num;
pub mod utf8;
