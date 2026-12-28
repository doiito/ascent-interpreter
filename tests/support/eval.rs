#[cfg(feature = "specialized")]
pub use value::Value;
#[path = "../../src/eval/aggregators.rs"]
pub mod aggregators;
#[path = "../../src/eval/bytecode.rs"]
pub(crate) mod bytecode;
#[path = "../../src/eval/compiled.rs"]
pub(crate) mod compiled;
#[path = "../../src/eval/engine.rs"]
pub(crate) mod engine;
#[path = "../../src/eval/error.rs"]
pub mod error;
#[path = "../../src/eval/expr.rs"]
pub(crate) mod expr;
#[path = "../../src/eval/intern.rs"]
pub mod intern;
#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "../../src/eval/jit/mod.rs"]
pub(crate) mod jit;
#[cfg(feature = "specialized")]
#[path = "../../src/eval/jit_index.rs"]
pub(crate) mod jit_index;
#[path = "../../src/eval/relation.rs"]
pub(crate) mod relation;
#[cfg(feature = "serde")]
#[path = "../../src/eval/serde_bridge.rs"]
pub mod serde_bridge;
#[cfg(feature = "specialized")]
#[path = "../../src/eval/specialized.rs"]
pub(crate) mod specialized;
#[path = "../../src/eval/value.rs"]
pub mod value;

#[path = "bytecode_tests.rs"]
mod bytecode_tests;
#[path = "expr_tests.rs"]
mod expr_tests;
#[cfg(feature = "specialized")]
#[path = "jit_index_tests.rs"]
mod jit_index_tests;
#[path = "relation_tests.rs"]
mod relation_tests;
#[cfg(feature = "specialized")]
#[path = "specialized_tests.rs"]
mod specialized_tests;
