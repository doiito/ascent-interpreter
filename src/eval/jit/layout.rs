//! `Value` and `Option<Value>` size constants and compile-time assertions for JIT codegen.

use std::mem;

use crate::eval::value::Value;

/// Size of a `Value` enum in bytes.
pub const VALUE_SIZE: usize = mem::size_of::<Value>();

/// Alignment of a `Value` enum in bytes.
#[allow(dead_code)]
pub const VALUE_ALIGN: usize = mem::align_of::<Value>();

/// Size of an `Option<Value>` (one binding slot) in bytes.
pub const SLOT_SIZE: usize = mem::size_of::<Option<Value>>();

/// Size of a `usize` in bytes (pointer-width).
pub const PTR_SIZE: usize = mem::size_of::<usize>();

// Compile-time assertions: ensure our constants match actual layout.
const _: () = {
    // Option<Value> should be the same size as Value (niche optimization or +discriminant).
    // We don't rely on niche optimization; just assert sizes are sane.
    assert!(SLOT_SIZE >= VALUE_SIZE);
    assert!(VALUE_SIZE > 0);
    assert!(SLOT_SIZE > 0);
    assert!(PTR_SIZE == 8); // We assume 64-bit pointers throughout JIT codegen.
};
