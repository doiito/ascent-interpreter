//! Bounded workloads for the production acceptance gates.
#![cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use ascent_interpreter::eval::{Engine, SharedJitCompiler, Value};
use ascent_interpreter::ir::Program;

fn engine(source: &str, shared: &SharedJitCompiler) -> Engine {
    let mut e = Engine::new(Program::from_ast(syn::parse_str(source).unwrap()).unwrap());
    e.set_jit_compiler(shared.clone());
    e
}

const COPY: &str = "relation a(i32); relation b(i32); b(x) <-- a(x);";

#[test]
fn cache_limit_preserves_hits_and_isolates_stats() {
    let shared = SharedJitCompiler::with_cache_limit(1);
    let mut first = engine(COPY, &shared);
    first.insert("a", vec![Value::I32(9)]).unwrap();
    first.run().unwrap();
    assert_eq!(first.jit_stats().compiled_strata, 1);
    assert_eq!(first.jit_stats().cache_hits, 0);
    for n in 1..=32 {
        let mut other = engine(
            &format!("relation a(i32); relation b(i32); b(x+{n}) <-- a(x);"),
            &shared,
        );
        other.insert("a", vec![Value::I32(8)]).unwrap();
        other.run().unwrap();
        other.materialize();
        let stats = other.jit_stats();
        assert!(!stats.jit_engaged());
        assert_eq!(stats.fallback_strata.len(), 1);
        assert!(stats.fallback_strata[0].1.contains("cache limit"));
        assert!(other.relation("b").unwrap().contains(&[Value::I32(8 + n)]));
    }
    assert!(first.jit_stats().fallback_strata.is_empty());
    first.run().unwrap();
    assert_eq!(first.jit_stats().cache_hits, 1);
    first.run_incremental(&[], &[]).unwrap();
    assert!(!first.jit_stats().jit_engaged());
}

#[test]
fn shared_compiler_concurrent_fresh_engines() {
    let shared = SharedJitCompiler::with_cache_limit(8);
    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for worker in 0..4 {
            let (shared, barrier) = (&shared, &barrier);
            scope.spawn(move || {
                barrier.wait();
                for epoch in 0..24 {
                    let base = worker * 10000 + epoch * 100;
                    let mut e = engine(
                        "relation a(i32,i32); relation b(i32,i32);
                        b(x,z) <-- a(x,y), a(y,z);",
                        shared,
                    );
                    for i in 0..64 {
                        e.insert("a", vec![Value::I32(base + i), Value::I32(base + i + 1)])
                            .unwrap();
                    }
                    e.run().unwrap();
                    e.materialize();
                    assert!(e.jit_stats().jit_engaged());
                    if epoch > 0 {
                        assert_eq!(e.jit_stats().cache_hits, 1);
                    }
                    let output = e.relation("b").unwrap();
                    assert_eq!(output.len(), 63);
                    for x in base..base + 63 {
                        assert!(output.contains(&[Value::I32(x), Value::I32(x + 2)]));
                    }
                }
            });
        }
    });
}

#[test]
fn batch_boundaries_and_failed_partial_records() {
    let shared = SharedJitCompiler::with_cache_limit(1);
    let source = "relation a(i32,i32); relation b(i32,i32,i32,i32,i32,i32,i32,i32);
        b(x,x,x,x,x,x,x,x/y) <-- a(x,y);";
    for count in [0, 1, 27, 28, 29, 55, 56, 57, 255, 256, 257, 4097] {
        let mut e = engine(source, &shared);
        for x in 0..count {
            e.insert("a", vec![Value::I32(x), Value::I32(1)]).unwrap();
            e.insert("a", vec![Value::I32(-x), Value::I32(0)]).unwrap();
        }
        e.run().unwrap();
        e.materialize();
        assert!(e.jit_stats().jit_engaged());
        let output = e.relation("b").unwrap();
        assert_eq!(output.len(), count as usize);
        for x in 0..count {
            assert!(output.contains(&vec![Value::I32(x); 8]));
        }
    }
}

#[test]
fn deterministic_differential_arithmetic() {
    let mut state = 0xbadc0ffeu32;
    let shared = SharedJitCompiler::with_cache_limit(64);
    for op in ["+", "-", "*", "/", "%", "<<", ">>", "&", "|", "^"] {
        for predicate in ["x >= y", "y == 0 || x / y > 0", "y != 0 && x % y < 1"] {
            let source = format!(
                "relation a(i32,i32); relation b(i32,i32);
                b(x, (x {op} y) + 7) <-- a(x,y), if {predicate};"
            );
            let mut reference =
                Engine::new(Program::from_ast(syn::parse_str(&source).unwrap()).unwrap());
            let mut native = engine(&source, &shared);
            for i in 0..512 {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let x = match i % 8 {
                    0 => i32::MIN,
                    1 => i32::MAX,
                    _ => state as i32,
                };
                let y = [-1, 0, 1, 2, 31, 32, -32, i32::MIN, (state >> 24) as i32][i % 9];
                let row = vec![Value::I32(x), Value::I32(y)];
                reference.insert("a", row.clone()).unwrap();
                native.insert("a", row).unwrap();
            }
            reference.run().unwrap();
            native.run().unwrap();
            native.materialize();
            reference.materialize();
            let stats = native.jit_stats();
            assert!(stats.jit_engaged(), "{source} {stats:?}");
            let expected = reference.relation("b").unwrap();
            let actual = native.relation("b").unwrap();
            assert_eq!(actual.len(), expected.len(), "{source}");
            assert!(
                expected.iter().all(|tuple| actual.contains(tuple)),
                "{source}"
            );
        }
    }
}

#[test]
fn retraction_rebuilds_recursive_indices_without_stale_rows() {
    let source = "relation e(i32,i32); relation p(i32,i32);
        p(x,y) <-- e(x,y);
        p(x,z) <-- e(x,y), p(y,z);";
    let shared = SharedJitCompiler::with_cache_limit(4);
    let mut e = engine(source, &shared);
    let id = e.intern_source("move");
    for i in 0..20 {
        let base = 100 * i;
        if i > 0 {
            assert_eq!(e.retract_source(id), 16);
        }
        for x in base..base + 16 {
            e.insert_with_source("e", vec![Value::I32(x), Value::I32(x + 1)], id)
                .unwrap();
        }
        if i == 0 {
            e.run().unwrap();
        } else {
            e.run_incremental(&["e"], &["e"]).unwrap();
        }
        assert_eq!(e.jit_stats().compiled_strata, 2);
        e.materialize();
        let output = e.relation("p").unwrap();
        assert_eq!(output.len(), 136);
        for x in base..base + 16 {
            for y in x + 1..=base + 16 {
                assert!(output.contains(&[Value::I32(x), Value::I32(y)]));
            }
        }
    }
}

#[test]
fn mixed_signedness_and_bitwise_not_use_value_semantics() {
    let shared = SharedJitCompiler::with_cache_limit(4);
    let source = "relation a(i32); relation b(i32); relation c(i32);
        b(!x) <-- a(x); c(x) <-- a(x), if x == 1u32;";
    let mut e = engine(source, &shared);
    e.insert("a", vec![Value::I32(1)]).unwrap();
    e.run().unwrap();
    e.materialize();
    assert_eq!(e.jit_stats().fallback_strata.len(), 2);
    assert!(e.relation("b").unwrap().contains(&[Value::I32(!1)]));
    assert!(e.relation("c").unwrap().is_empty());
}

#[test]
fn repeated_mixed_aggregate_lifetimes() {
    // Drop a fresh set of relation buffers and reuse only compiled code.
    // The sanitizer gate also checks the descriptor and slot lifetimes.
    let shared = SharedJitCompiler::with_cache_limit(4);
    let source = "relation data(i32); relation median(i32); relation out(i32);
        median(m) <-- agg m = (percentile(50.0))(x) in data(x);
        out(x + 1) <-- median(x);";
    for batch in 0..64 {
        let mut engine = engine(source, &shared);
        for value in batch..batch + 33 {
            engine.insert("data", vec![Value::I32(value)]).unwrap();
        }
        engine.run().unwrap();
        engine.materialize();
        let stats = engine.jit_stats();
        assert_eq!(stats.compiled_strata, 1);
        assert_eq!(stats.cache_hits, usize::from(batch != 0));
        assert!(!stats.fallback_strata.is_empty());
        let result = engine.relation("out").unwrap();
        assert_eq!(result.len(), 1);
        assert!(result.contains(&[Value::I32(batch + 17)]));
    }
}
