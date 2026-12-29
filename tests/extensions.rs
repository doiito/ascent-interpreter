//! Explicit rule expansion and independent stratum scheduling.
use ascent_interpreter::eval::{Engine, Value};
use ascent_interpreter::ir::Program;
use ascent_interpreter::syntax::SourceRegistry;

fn expand(source: &str) -> Result<Program, String> {
    Program::from_ast_with_macros(syn::parse_str(source).map_err(|e| e.to_string())?)
}

fn engine(source: &str) -> Engine {
    Engine::new(Program::from_ast(syn::parse_str(source).unwrap()).unwrap())
}

fn output(e: &Engine, name: &str) -> Vec<Vec<Value>> {
    e.relation(name)
        .unwrap()
        .iter()
        .map(|r| r.to_vec())
        .collect()
}

#[test]
fn nested_macro_heads_and_bodies_reach_native_execution() {
    let src = include_str!("../examples/macros.dl");
    let mut expanded = Engine::new(expand(src).unwrap());
    let mut original = engine(
        "relation edge(i32,i32); relation two_hop(i32,i32);
        relation mirror(i32,i32); edge(1,2); edge(2,3); edge(3,4);
        {two_hop(x,y), mirror(y,x)} <-- edge(x,z), edge(z,y);",
    );
    original.set_compact_joins(false);
    original.run().unwrap();
    #[cfg(feature = "jit-asm")]
    expanded.enable_jit().unwrap();
    expanded.run().unwrap();
    expanded.materialize();
    for name in ["two_hop", "mirror"] {
        assert_eq!(output(&original, name), output(&expanded, name));
        assert_eq!(expanded.relation(name).unwrap().len(), 2);
    }
    #[cfg(feature = "jit-asm")]
    assert_eq!(expanded.jit_stats().compiled_strata, 1);
}

#[test]
fn macros_expand_early_and_preserve_expression_precedence() {
    let mut registry = SourceRegistry::default();
    registry
        .register(
            "defs",
            "macro read($x: ident) { a($x) }
        macro emit($x: expr) { b($x * 2) }",
        )
        .unwrap();
    let ast = registry
        .parse(
            "include_source!(defs); relation a(i32); relation b(i32);
        a(3); emit!(x + 1) <-- (read!(x) | (a(x) | read!(x)));",
        )
        .unwrap();
    let program = Program::from_ast_with_macros(ast).unwrap();
    assert_eq!(program.rules.len(), 4);
    let mut e = Engine::new(program);
    e.run().unwrap();
    assert_eq!(output(&e, "b"), vec![vec![Value::I32(8)]]);
    for seed in [
        include_str!("../fuzz/seeds/macro_head"),
        include_str!("../fuzz/seeds/macro_body"),
    ] {
        assert!(expand(seed).is_ok());
    }
    assert!(expand(include_str!("../fuzz/seeds/macro_disjunction")).is_err());
}

#[test]
fn macros_reject_captures_invalid_calls_and_recursion() {
    for (src, reason) in [
        ("macro m($x: ident){a($x)} m!(1 + 2);", "identifier"),
        ("macro m($x: expr){a($x)} {b(1), m!()};", "expects"),
        ("macro m(){a($x)} m!();", "unknown macro parameter"),
        ("macro m(){a(x)} b(x) <-- m!();", "implicit"),
        ("macro m(){a(1) if x != 0} b(1) <-- m!();", "implicit"),
        ("macro m(){} m!();", "empty"),
        ("macro m(){a(1)} macro m(){b(1)} m!();", "duplicate"),
        ("macro m($x: expr,$x: ident){a($x)} m!(1,x);", "duplicate"),
        ("macro m(){n!()} macro n(){m!()} m!();", "recursive"),
        ("macro m(){n!()} a(1) <-- m!();", "unknown"),
        ("macro m(){ a(1); b(1) } m!();", "head"),
    ] {
        let error = expand(src).unwrap_err();
        assert!(error.contains(reason), "{src} => {error}");
    }
}

#[test]
fn expansion_bounds_apply_before_disjunction_desugaring() {
    let mut src = String::from("macro m0(){ a(1) }");
    for i in 1..=13 {
        src.push_str(&format!("macro m{i}(){{m{}!()}}", i - 1));
    }
    assert!(expand(&(src + "m13!();")).unwrap_err().contains("limit"));
    let product = vec!["m!()"; 20].join(",");
    let source = format!("macro m(){{ (a(1) | a(2)) }} b(1) <-- {product};");
    assert!(expand(&source).unwrap_err().contains("limit"));
    let oversize = "1+".repeat(80);
    let source = format!("macro m($x: expr) {{ a($x) }} m!({oversize}1);");
    assert!(expand(&source).unwrap_err().contains("token limit"));
}

const PARALLEL: &str = "relation a(i32,i32); relation b(i32,i32);
    relation c(i32,i32); relation d(i32,i32); relation f(i32,i32);
    c(x,z) <-- a(x,y), b(y,z);
    d(z,x) <-- a(x,y), b(y,z);
    f(y,z) <-- a(x,y), b(y,z) if x < z;";

fn graph(src: &str, workers: usize) -> Engine {
    let mut e = engine(src);
    e.set_layer_workers(workers).unwrap();
    for x in -512..512 {
        e.insert("a", vec![Value::I32(x), Value::I32(x % 7)])
            .unwrap();
    }
    for x in -6..=6 {
        for y in [-12, 12] {
            e.insert("b", vec![Value::I32(x), Value::I32(y)]).unwrap();
        }
    }
    e
}

#[test]
fn parallel_strata_preserve_order_and_share_read_only_inputs() {
    let mut serial = graph(PARALLEL, 1);
    serial.set_compact_joins(false);
    serial.run().unwrap();
    let mut e = graph(PARALLEL, 3);
    assert!(e.set_layer_workers(0).is_err());
    assert!(e.set_layer_workers(33).is_err());
    e.set_join_workers(4).unwrap();
    e.set_profiling(true);
    for _ in 0..2 {
        e.run().unwrap();
        for name in ["c", "d", "f"] {
            assert_eq!(output(&e, name), output(&serial, name));
        }
        let stats = e.join_stats();
        assert_eq!(
            (
                stats.parallel_strata,
                stats.peak_layer_workers,
                stats.layer_batches
            ),
            (3, 3, 1)
        );
        assert_eq!(stats.parallel_evaluations, 0);
        assert_eq!(e.execution_profile().unwrap().strata.len(), 3);
    }
    e.insert("a", vec![Value::I32(600), Value::I32(2)]).unwrap();
    e.run_incremental(&["a"], &[]).unwrap();
    assert_eq!(e.join_stats().parallel_strata, 0);
    assert_eq!(e.relation("c").unwrap().len(), 2050);
}

#[test]
fn dependencies_repeated_writes_and_negation_are_barriers() {
    for tail in [
        "d(x,z) <-- c(x,y), b(y,z);",
        "c(z,x) <-- a(x,y), b(y,z);",
        "d(x,z) <-- a(x,z), !c(x,z);",
        "d(x,z) <-- a(x,y), agg z = count() in c(x,_);",
    ] {
        let src = format!(
            "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
          relation d(i32,i32); c(x,z) <-- a(x,y), b(y,z); {tail}"
        );
        let mut e = graph(&src, 4);
        let mut serial = graph(&src, 1);
        serial.run().unwrap();
        e.run().unwrap();
        assert_eq!(e.join_stats().parallel_strata, 0);
        for name in ["c", "d"] {
            assert_eq!(output(&e, name), output(&serial, name));
        }
    }
}

#[test]
fn layer_limits_and_native_priority_prevent_dispatch() {
    let mut e = graph(PARALLEL, 2);
    e.set_relation_limits(Some(1100), None).unwrap();
    assert!(e.run().is_err());
    assert_eq!(e.join_stats().parallel_strata, 0);
    e.set_relation_limits(None, None).unwrap();
    e.set_max_iterations(0);
    assert!(e.run().is_err());
    assert_eq!(e.join_stats().parallel_strata, 0);
    let mut e = graph(PARALLEL, 2);
    e.set_compact_joins(false);
    e.run().unwrap();
    assert_eq!(e.join_stats().parallel_strata, 0);
    #[cfg(feature = "jit-asm")]
    {
        let mut e = graph(PARALLEL, 2);
        e.enable_jit().unwrap();
        e.run().unwrap();
        assert_eq!(e.join_stats().parallel_strata, 0);
        if cfg!(target_arch = "x86_64") {
            assert_eq!(e.jit_stats().fallback_strata.len(), 3);
            assert!(
                e.jit_stats()
                    .fallback_strata
                    .iter()
                    .all(|(_, reason)| reason.contains("reserved empty key"))
            );
        } else {
            assert_eq!(e.jit_stats().compiled_strata, 3);
        }
        let mut native = engine(PARALLEL);
        native.set_layer_workers(2).unwrap();
        native.enable_jit().unwrap();
        for x in 0..1024 {
            native
                .insert("a", vec![Value::I32(x), Value::I32(0)])
                .unwrap();
        }
        native
            .insert("b", vec![Value::I32(0), Value::I32(7)])
            .unwrap();
        native.run().unwrap();
        native.materialize();
        assert_eq!(native.jit_stats().compiled_strata, 3);
        assert_eq!(native.join_stats().parallel_strata, 0);
        assert_eq!(native.relation("c").unwrap().len(), 1024);
    }
}

#[test]
fn oversized_parallel_batch_replays_without_partial_output() {
    for overflow in [false, true] {
        let mut e = engine(
            "relation a(i32,i32); relation b(i32,i32);
            relation c(i32,i32); relation d(i32,i32);
            c(y,z) <-- a(x,y), b(y,z); d(z,y) <-- a(x,y), b(y,z) if y < z;",
        );
        for i in 0..1024 {
            e.insert("a", vec![Value::I32(i), Value::I32(0)]).unwrap();
        }
        for i in 1..=128 {
            e.insert("b", vec![Value::I32(0), Value::I32(i)]).unwrap();
        }
        // Two tasks produce exactly 2^18 candidates. Only c accepts the
        // extra match, so one more ticket must discard the entire batch.
        if overflow {
            e.insert("a", vec![Value::I32(1024), Value::I32(1)])
                .unwrap();
            e.insert("b", vec![Value::I32(1), Value::I32(0)]).unwrap();
        }
        e.set_layer_workers(2).unwrap();
        e.run().unwrap();
        let s = e.join_stats();
        assert_eq!(s.layer_capacity_fallbacks, usize::from(overflow));
        assert_eq!(s.adjacency_reuses, 1);
        assert_eq!(s.adjacency_builds, if overflow { 3 } else { 1 });
        assert_eq!(s.parallel_strata, if overflow { 0 } else { 2 });
        assert_eq!(e.relation("c").unwrap().len(), 128 + usize::from(overflow));
        assert_eq!(e.relation("d").unwrap().len(), 128);
        assert_eq!(
            e.relation("c")
                .unwrap()
                .contains(&[Value::I32(1), Value::I32(0)]),
            overflow
        );
    }
}

#[path = "support/ring.rs"]
mod ring;

#[test]
fn large_recursive_layer_isolates_changes_and_rejects_zero_capacity() {
    let mut reference = engine(&ring::ring(32, false));
    reference.insert("r1", vec![Value::I32(8)]).unwrap();
    reference.run().unwrap();
    for i in 0..32 {
        assert_eq!(
            output(&reference, &format!("r{i}")),
            vec![vec![Value::I32(8)]]
        );
    }
    #[cfg(feature = "jit-asm")]
    {
        use ascent_interpreter::eval::SharedJitCompiler;
        for limit in [0, 2] {
            let compiler = SharedJitCompiler::with_cache_limit(limit);
            for (changed, hot) in [(false, false), (false, true), (true, false), (false, true)] {
                let mut e = engine(&ring::ring(32, changed));
                e.set_jit_compiler(compiler.clone());
                e.insert("r1", vec![Value::I32(8)]).unwrap();
                e.run().unwrap();
                e.materialize();
                let stats = e.jit_stats();
                if limit == 0 {
                    assert_eq!(stats.compiled_strata, 0);
                    assert!(stats.fallback_strata[0].1.contains("cache limit"));
                } else {
                    assert_eq!(stats.compiled_strata, 1);
                    assert_eq!(stats.cache_hits, usize::from(hot));
                    assert_eq!(stats.emitted_buffers, usize::from(!hot));
                }
                assert_eq!(stats.emitted_code_bytes > 0, limit > 0 && !hot);
                for i in 0..32 {
                    let name = format!("r{i}");
                    if changed && i == 0 {
                        assert!(output(&e, &name).is_empty());
                    } else {
                        assert_eq!(output(&e, &name), output(&reference, &name));
                    }
                }
            }
        }
    }
}

#[test]
fn layer_indices_are_shared_by_relation_and_key_only() {
    let src = "relation a(i32,i32); relation b(i32,i32); relation other(i32,i32);
        relation c(i32,i32); relation d(i32,i32); relation f(i32,i32); relation g(i32,i32);
        c(x,z) <-- a(x,y), b(y,z);
        d(z,x) <-- a(x,y), b(y,z);
        f(x,z) <-- a(x,y), b(z,y);
        g(x,z) <-- a(x,y), other(y,z);";
    let mut e = engine(src);
    e.set_layer_workers(4).unwrap();
    let mut serial = engine(src);
    serial.set_compact_joins(false);
    let tag = e.intern_source("right");
    for e in [&mut serial, &mut e] {
        for x in 0..1024 {
            e.insert("a", vec![Value::I32(x), Value::I32(x % 2)])
                .unwrap();
        }
        for y in [0, 1, i32::MIN] {
            e.insert("other", vec![Value::I32(y), Value::I32(42)])
                .unwrap();
        }
    }
    for z in [8, 9] {
        for e in [&mut serial, &mut e] {
            let tag = e.intern_source("right");
            for (a, b) in [(0, z), (1, i32::MIN), (i32::MAX, 1)] {
                e.insert_with_source("b", vec![Value::I32(a), Value::I32(b)], tag)
                    .unwrap();
            }
        }
        serial.run().unwrap();
        e.run().unwrap();
        let s = e.join_stats();
        assert_eq!((s.parallel_strata, s.layer_batches), (4, 1));
        assert_eq!((s.adjacency_builds, s.adjacency_reuses), (3, 1));
        assert_eq!((s.snapshot_reuses, s.sparse_indices), (5, 3));
        assert_eq!(
            s.packed_views,
            if cfg!(feature = "specialized") { 3 } else { 0 }
        );
        for name in ["c", "d", "f", "g"] {
            assert_eq!(output(&e, name), output(&serial, name));
        }
        assert!(
            e.relation("c")
                .unwrap()
                .contains(&[Value::I32(0), Value::I32(z)])
        );
        assert_eq!(e.retract_source(tag), 3);
        let old = serial.intern_source("right");
        assert_eq!(serial.retract_source(old), 3);
    }
}

#[test]
fn signed_filter_bounds_preserve_order_and_split_rows() {
    let src = "relation a(i32,i32); relation b(i32,i32);
        relation c(i32,i32); relation d(i32,i32); relation f(i32,i32); relation g(i32,i32);
        c(x,z) <-- a(x,y), b(z,y) if x < z;
        d(x,z) <-- a(x,y), b(z,y) if z < x;
        f(y,z) <-- a(x,y) if x < y, b(z,y) if y < z;
        g(y,z) <-- a(x,y), b(z,y) if z < z;";
    let create = || {
        let mut base = engine(src);
        // 4097 left rows of degree six put all three cuts inside a list.
        for x in (-2048..2047).chain([i32::MIN, i32::MAX]) {
            base.insert("a", vec![Value::I32(x), Value::I32(x % 4)])
                .unwrap();
        }
        for y in -3..=3 {
            for z in [4, -8, 0, -2, 8, 1] {
                base.insert("b", vec![Value::I32(z), Value::I32(y)])
                    .unwrap();
            }
        }
        base
    };
    let mut reference = create();
    reference.set_compact_joins(false);
    reference.run().unwrap();
    for (layers, workers) in [(4, 1), (1, 4), (1, 1)] {
        let mut e = create();
        e.set_layer_workers(layers).unwrap();
        e.set_join_workers(workers).unwrap();
        e.run().unwrap();
        let s = e.join_stats();
        assert_eq!(s.evaluations, 4);
        assert_eq!(s.peak_workers, workers);
        assert_eq!(s.parallel_strata, if layers == 1 { 0 } else { 4 });
        assert!(s.pruned_probes >= 10_000);
        for name in ["c", "d", "f", "g"] {
            assert_eq!(output(&e, name), output(&reference, name));
        }
    }
}
