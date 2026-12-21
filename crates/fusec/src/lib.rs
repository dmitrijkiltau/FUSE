// Unused here, but native AOT linking needs the rlib from `cargo build -p fusec`
// (see `crates/fuse/src/aot.rs`).
use bincode as _;

pub mod ast;
pub mod builtin_sigs;
pub mod callbind;
pub mod cli;
pub mod concurrency_metrics;
pub mod db;
pub mod diag;
pub mod diag_render;
pub mod format;
pub mod frontend;
pub mod html_tags;
mod http_client;
pub mod i18n;
pub mod i18n_catalog;
pub mod interp;
pub mod ir;
pub mod lexer;
#[cfg(not(feature = "seed-lexer"))]
mod lexer_fuse;
pub mod loader;
pub mod manifest;
pub mod native;
pub mod observability;
pub mod openapi;
pub mod parser;
pub mod refinement;
pub mod runtime_assets;
mod runtime_capabilities;
mod runtime_io;
mod runtime_svg;
mod runtime_tooling;
pub mod runtime_types;
pub mod sema;
pub mod span;
mod task_pool;
pub mod token;

use crate::diag::Diagnostics;

pub use loader::{
    ModuleExports, ModuleId, ModuleLink, ModuleMap, ModuleRegistry, ModuleUnit, load_program,
    load_program_with_modules, load_program_with_modules_and_deps,
};

pub fn parse_source(src: &str) -> (ast::Program, Vec<diag::Diag>) {
    let mut diags = Diagnostics::default();
    let tokens = lexer::lex(src, &mut diags);
    let mut parser = parser::Parser::new(&tokens, &mut diags);
    let program = parser.parse_program();
    (program, diags.into_vec())
}
