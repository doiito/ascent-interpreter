//! Internal contracts for private bytecode, storage and index modules.
#![allow(dead_code)]
#[path = "support/eval.rs"]
mod eval;
#[path = "../src/ir.rs"]
mod ir;
#[cfg(target_pointer_width = "64")]
#[path = "support/rel_index.rs"]
mod rel_index;
#[allow(unused_imports)]
#[path = "../src/syntax/mod.rs"]
mod syntax;

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn native_iteration_timeout_stops_even_initial_advance() {
    for initializing in [true, false] {
        let timer = eval::engine::RunTimer::start(Some(std::time::Duration::ZERO));
        let mut rounds = eval::jit::Iterations::new(100, initializing, timer);
        assert!(!rounds.advance(true));
        assert!(matches!(
            rounds.check(),
            Err(eval::error::EvalError::Timeout { .. })
        ));
    }
}
