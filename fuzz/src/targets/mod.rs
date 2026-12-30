//! All compiler and standard library fuzz targets.

pub mod borrowck_grammar;
pub mod codegen_grammar;
pub mod cranelift_codegen;
pub mod ffi_eco_rt;
pub mod fmt;
pub mod lexer;
pub mod lint;
pub mod llvm_codegen;
pub mod lsp;
pub mod manifest;
pub mod parser;
pub mod query;
pub mod std_collections;
pub mod std_format;
pub mod std_ichor;
pub mod std_numeric;
pub mod std_utf8;
pub mod typeck_grammar;
