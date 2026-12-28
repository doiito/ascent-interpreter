//! Cold compilation, cross-stratum transitions and bounded binary joins.
use ascent_interpreter::eval::{Engine, Value};
use ascent_interpreter::ir::Program;

fn engine(src: &str) -> Engine {
    Engine::new(Program::from_ast(syn::parse_str(src).unwrap()).unwrap())
}

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn one_buffer_per_executed_stratum() {
    let mut e = engine(
        "relation edge(i32,i32); relation path(i32,i32);
        path(x,y) <-- edge(x,y); path(x,z) <-- edge(x,y),path(y,z);",
    );
    e.enable_jit().unwrap();
    e.set_profiling(true);
    for x in 0..16 {
        e.insert("edge", vec![Value::I32(x), Value::I32(x + 1)])
            .unwrap();
    }
    for warm in [false, true] {
        e.run().unwrap();
        e.materialize();
        assert_eq!(e.relation("path").unwrap().len(), 136);
        let s = e.jit_stats();
        assert_eq!(s.compiled_strata, 2);
        assert_eq!(s.cache_hits, if warm { 2 } else { 0 });
        assert_eq!(s.emitted_buffers, if warm { 0 } else { 2 });
        assert!(s.timings.is_some());
    }
    e.set_profiling(false);
    e.run().unwrap();
    assert!(e.jit_stats().timings.is_none());
}

#[test]
fn projection_then_inner_probe_survives_retraction() {
    let mut e = engine(
        "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
        b(x,y) <-- a(x,y); c(x,z) <-- a(x,y), b(y,z);",
    );
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    e.enable_jit().unwrap();
    let tag = e.intern_source("batch");
    e.insert("a", vec![Value::I32(1), Value::I32(2)]).unwrap();
    for z in [3, 4, 5] {
        e.insert_with_source("a", vec![Value::I32(2), Value::I32(z)], tag)
            .unwrap();
        if z == 3 {
            e.run().unwrap();
        } else {
            e.run_incremental(&[], &["a"]).unwrap();
        }
        e.materialize();
        let rows = e.relation("c").unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows.contains(&[Value::I32(1), Value::I32(z)]));
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        assert_eq!(e.jit_stats().compiled_strata, 2);
        assert_eq!(e.retract_source(tag), 1);
    }
}

const JOIN: &str = "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
    c(x,z) <-- a(x,y), b(y,z);";

fn pairs(e: &Engine) -> Vec<Vec<Value>> {
    e.relation("c")
        .unwrap()
        .iter()
        .map(|r| r.to_vec())
        .collect()
}

#[test]
fn parallel_join_preserves_order_and_limits() {
    let mut expected = Vec::new();
    for n in [0, 1, 2, 4] {
        let mut e = engine(JOIN);
        e.set_compact_joins(n != 0);
        if n > 0 {
            e.set_join_workers(n).unwrap();
        }
        for i in 0..4096 {
            e.insert("a", vec![Value::I32(i), Value::I32(i % 64)])
                .unwrap();
        }
        for i in 0..128 {
            e.insert("b", vec![Value::I32(i % 64), Value::I32(i)])
                .unwrap();
        }
        e.run().unwrap();
        e.materialize();
        assert_eq!(e.join_stats().peak_workers, n);
        assert_eq!(e.join_stats().parallel_evaluations, usize::from(n > 1));
        assert_eq!(e.relation("c").unwrap().len(), 8192);
        if n == 0 {
            expected = pairs(&e);
        } else {
            assert_eq!(pairs(&e), expected);
        }
    }
}

#[test]
fn sparse_keys_reverse_columns_and_retractions() {
    let mut e = engine(
        "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
        c(z,x) <-- a(y,x),b(z,y);",
    );
    let tag = e.intern_source("left");
    for key in [i32::MIN, -1, i32::MAX] {
        e.insert_with_source("a", vec![Value::I32(key), Value::I32(key)], tag)
            .unwrap();
        e.insert("b", vec![Value::I32(5), Value::I32(key)]).unwrap();
    }
    e.run().unwrap();
    e.materialize();
    assert_eq!(e.join_stats().sparse_indices, 1);
    assert_eq!(pairs(&e).len(), 3);
    assert_eq!(e.retract_source(tag), 3);
    e.run_incremental(&[], &["a"]).unwrap();
    e.materialize();
    assert!(pairs(&e).is_empty());
    e.insert("a", vec![Value::I32(-1), Value::I32(41)]).unwrap();
    e.run_incremental(&["a"], &[]).unwrap();
    e.materialize();
    assert_eq!(pairs(&e), vec![vec![Value::I32(5), Value::I32(41)]]);
}

#[test]
fn worker_configuration_timeout_and_generic_fallback() {
    use ascent_interpreter::eval::EvalError;
    let mut e = engine(
        "relation a(i32,i32);relation b(i32,i32);relation c(i32,i32);
         a(1,2); b(2,3); c(x,z+1) <-- a(x,y),b(y,z);",
    );
    for n in [0, 33, usize::MAX] {
        assert!(matches!(
            e.set_join_workers(n),
            Err(EvalError::JoinWorker(_))
        ));
    }
    e.set_join_workers(4).unwrap();
    e.set_timeout(Some(std::time::Duration::ZERO));
    assert!(matches!(e.run(), Err(EvalError::Timeout { .. })));
    assert_eq!(e.join_stats().evaluations, 0);
    e.set_timeout(None);
    e.run().unwrap();
    e.materialize();
    assert_eq!(e.join_stats().evaluations, 0);
    assert_eq!(pairs(&e), vec![vec![Value::I32(1), Value::I32(4)]]);
}

#[test]
fn compact_membership_matches_generic_with_signed_conditions() {
    let src = "relation a(i32,i32); relation c(i32,i32,i32);
        c(x,y,z) <-- a(x,y),a(y,z),a(x,z),if x<y,if y<z;";
    let mut outputs = Vec::new();
    for compact in [false, true] {
        let mut e = engine(src);
        e.set_compact_joins(compact);
        for i in -8..8 {
            for j in -8..8 {
                if (i * 9 + j) % 5 != 0 {
                    e.insert("a", vec![Value::I32(i), Value::I32(j)]).unwrap();
                }
            }
        }
        e.run().unwrap();
        e.materialize();
        assert_eq!(e.join_stats().evaluations > 0, compact);
        outputs.push(pairs(&e));
    }
    assert!(!outputs[0].is_empty());
    assert_eq!(outputs[0], outputs[1]);
}

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn machine_code_has_priority_and_capacity_rejection_uses_compact_join() {
    use ascent_interpreter::eval::SharedJitCompiler;
    for capacity in [0, 1] {
        let mut e = engine(JOIN);
        e.set_jit_compiler(SharedJitCompiler::with_cache_limit(capacity));
        e.insert("a", vec![Value::I32(1), Value::I32(2)]).unwrap();
        e.insert("b", vec![Value::I32(2), Value::I32(3)]).unwrap();
        e.run().unwrap();
        e.materialize();
        assert_eq!(pairs(&e), vec![vec![Value::I32(1), Value::I32(3)]]);
        assert_eq!(e.jit_stats().compiled_strata, capacity);
        assert_eq!(e.join_stats().evaluations, 1 - capacity);
    }
}

#[test]
fn output_budget_falls_back_before_inserting_candidates() {
    let mut e = engine(
        "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
        c(x,y) <-- a(x,y),b(y,z);",
    );
    for i in 0..513 {
        e.insert("a", vec![Value::I32(i), Value::I32(1)]).unwrap();
        e.insert("b", vec![Value::I32(1), Value::I32(i)]).unwrap();
    }
    e.run().unwrap();
    e.materialize();
    assert_eq!(e.join_stats().capacity_fallbacks, 1);
    assert_eq!(e.join_stats().evaluations, 0);
    assert_eq!(e.relation("c").unwrap().len(), 513);
}

#[test]
fn recursive_join_and_repeated_input_deltas_match_generic() {
    let src = "relation a(i32,i32); relation c(i32,i32);
        c(x,y) <-- a(x,y); c(x,z) <-- c(x,y),c(y,z);";
    let mut outputs = Vec::new();
    for compact in [false, true] {
        let mut e = engine(src);
        e.set_compact_joins(compact);
        for i in 0..24 {
            e.insert("a", vec![Value::I32(i), Value::I32(i + 1)])
                .unwrap();
        }
        e.run().unwrap();
        e.insert("a", vec![Value::I32(24), Value::I32(0)]).unwrap();
        e.run_incremental(&["a"], &[]).unwrap();
        e.materialize();
        assert_eq!(e.relation("c").unwrap().len(), 625);
        outputs.push(pairs(&e));
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn mutually_recursive_heads_drive_each_other() {
    let mut e = engine(
        "relation seed(i32); relation a(i32); relation b(i32);
         a(x) <-- seed(x);
         b(x+1) <-- a(x), if x < 8;
         a(x+1) <-- b(x), if x < 8;",
    );
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    e.enable_jit().unwrap();
    e.insert("seed", vec![Value::I32(0)]).unwrap();
    e.run().unwrap();
    e.materialize();
    for (name, start, len) in [("a", 0, 5), ("b", 1, 4)] {
        let rows = e.relation(name).unwrap();
        assert_eq!(rows.len(), len);
        for value in (start..=8).step_by(2) {
            assert!(rows.contains(&[Value::I32(value)]));
        }
    }
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    assert_eq!(e.jit_stats().compiled_strata, 2);
}
