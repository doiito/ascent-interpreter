//! Interpreter and JIT for Ascent Datalog programs.
//!
//! # Platform support
//!
//! The default `jit-asm` feature enables native stratum compilation on x86-64
//! and AArch64. Call `Engine::enable_jit` to opt in and inspect `jit_stats`
//! for fallback reasons. Other targets use the interpreter.
//!
#![deny(unsafe_code)]
#![deny(clippy::undocumented_unsafe_blocks)]
pub mod eval;
pub mod ir;
pub mod syntax;
