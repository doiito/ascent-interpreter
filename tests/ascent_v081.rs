//! Executable contract against the pinned Ascent release.
use ascent_interpreter::eval::{Engine, EvalError, Value};
use ascent_interpreter::ir::Program;
use ascent_interpreter::syntax::{AscentProgram, SourceRegistry};

mod base {
    ascent::ascent_source! {
        paths:
        relation edge(i32, i32);
        relation reach(i32, i32);
        reach(x,y) <-- edge(x,y);
        reach(x,z) <-- reach(x,y), edge(y,z);
    }
}

fn runtime(ast: AscentProgram) -> Engine {
    Engine::new(Program::from_ast(ast).unwrap())
}

fn run(src: &str) -> Engine {
    let mut engine = runtime(syn::parse_str(src).unwrap());
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    engine.enable_jit().unwrap();
    engine.run().unwrap();
    engine.materialize();
    engine
}

#[test]
fn included_source_matches_macro() {
    let reference = ascent::ascent_run! {
        include_source!(base::paths);
        edge(1,2), edge(2,3), edge(3,4);
    };
    let mut registry = SourceRegistry::default();
    registry
        .register(
            "base::paths",
            "relation edge(i32,i32); relation reach(i32,i32);
        reach(x,y) <-- edge(x,y); reach(x,z) <-- reach(x,y), edge(y,z);",
        )
        .unwrap();
    for _ in 0..2 {
        let mut engine = runtime(
            registry
                .parse("include_source!(base :: paths); edge(1,2), edge(2,3), edge(3,4);")
                .unwrap(),
        );
        engine.run().unwrap();
        let reach = engine.relation("reach").unwrap();
        assert_eq!(reach.len(), reference.reach.len());
        for &(x, y) in &reference.reach {
            assert!(reach.contains(&[Value::I32(x), Value::I32(y)]));
        }
    }
}

#[test]
fn source_registry_rejects_ambiguous_includes() {
    let mut registry = SourceRegistry::default();
    registry.register("base", "relation a(i32);").unwrap();
    assert!(registry.register("base", "relation b(i32);").is_err());
    assert!(registry.register("bad name", "").is_err());
    assert!(
        registry
            .register("nested", "include_source!(base);")
            .is_err()
    );
    for input in [
        "include_source!(missing);",
        "include_source!(base, extra);",
        "include_source!(base); relation a(i32);",
        "include_source!(base); include_source!(base);",
        "include_source!(\"file.dl\");",
        "include_source!(base)",
    ] {
        assert!(registry.parse(input).is_err(), "{input}");
    }
    let parsed = registry
        .parse("include_source!(base); relation s(String); s(\"include_source!(missing);\");")
        .unwrap();
    assert_eq!(parsed.relations[0].name, "a");
    assert_eq!(parsed.rules.len(), 1);
}

#[test]
fn percentile_matches_reference_ranks() {
    let values = [45, -3, 17, 0, 9, 999];
    for p in [0.0, 25.0, 50.0, 99.99] {
        let expected = ascent::aggregators::percentile(p)(values.iter().map(|n| (n,)))
            .next()
            .unwrap();
        let engine = run(&format!(
            "relation sample(i32); relation pct(i32);
            sample(45),sample(-3),sample(17),sample(0),sample(9),sample(999);
            pct(y) <-- agg y = (ascent::aggregators::percentile({p}))(x) in sample(x);"
        ));
        let pct = engine.relation("pct").unwrap();
        assert_eq!(pct.len(), 1);
        assert!(pct.contains(&[Value::I32(expected)]), "{p}");
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        assert!(
            engine
                .jit_stats()
                .fallback_strata
                .iter()
                .any(|(_, why)| why.contains("aggregation"))
        );
    }
}

#[test]
fn grouped_percentile_in_mixed_program() {
    use ascent::aggregators::percentile;
    let reference = ascent::ascent_run! {
        relation key(i32);
        relation sample(i32,i32);
        relation pct(i32,i32);
        relation result(i32,i32);
        key(1),key(2),key(3);
        sample(1,4),sample(1,7),sample(2,8),sample(2,2),sample(2,3);
        pct(k,v) <-- key(k), agg v = (percentile(50.0))(x) in sample(k,x);
        result(k,v) <-- pct(k,v);
    };
    let engine = run("relation key(i32); relation sample(i32,i32); relation pct(i32,i32); relation result(i32,i32);
        key(1),key(2),key(3);
        sample(1,4),sample(1,7),sample(2,8),sample(2,2),sample(2,3);
        pct(k,v) <-- key(k), agg v = (percentile(50.0))(x) in sample(k,x);
        result(k,v) <-- pct(k,v);");
    let output = engine.relation("result").unwrap();
    assert_eq!(reference.result.len(), 2);
    assert_eq!(output.len(), reference.result.len());
    for (k, v) in reference.result {
        assert!(output.contains(&[Value::I32(k), Value::I32(v)]));
    }
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    assert!(engine.jit_stats().jit_engaged());
}

#[test]
fn invalid_aggregate_fails_before_writes() {
    for call in [
        "percentile(x)",
        "(percentile(100.0))(x)",
        "(percentile(-0.1))(x)",
        "(percentile(p))(x)",
        "(percentile(25,50))(x)",
        "(percentile(50))(other)",
        "(sum(2))(x)",
        "missing(x)",
        "unknown::sum(x)",
    ] {
        let src = format!(
            "relation sample(i32); relation result(i32); sample(1); result(p) <-- agg p = {call} in sample(x);"
        );
        let mut engine = runtime(syn::parse_str(&src).unwrap());
        let err = engine.run().unwrap_err();
        if call == "unknown::sum(x)" {
            assert!(matches!(err, EvalError::UnknownAggregator(name) if name=="unknown::sum"));
        } else if call == "missing(x)" {
            assert!(matches!(err, EvalError::UnknownAggregator(name) if name=="missing"));
        } else {
            assert!(matches!(err, EvalError::InvalidAggregator(_)), "{err}");
        }
        assert!(engine.relation("sample").unwrap().is_empty());
        assert!(engine.run_incremental(&["sample"], &[]).is_err());
    }
}

#[test]
fn mean_avoids_i64_accumulator_overflow() {
    let values = [[Value::I64(i64::MAX)], [Value::I64(i64::MAX - 2)]];
    let output = ascent_interpreter::eval::aggregators::apply_aggregator(
        "mean",
        values.iter().map(|v| v.as_slice()),
    );
    assert_eq!(output, vec![vec![Value::I64(i64::MAX - 1)]]);
}

#[test]
fn run_timeout_resets_for_each_invocation() {
    use std::time::Duration;
    let mut engine =
        runtime(syn::parse_str("relation a(i32); relation b(i32); a(1); b(x) <-- a(x);").unwrap());
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    engine.enable_jit().unwrap();
    engine.set_timeout(Some(Duration::ZERO));
    assert!(matches!(engine.run(), Err(EvalError::Timeout { .. })));
    assert!(matches!(
        engine.run_incremental(&["a"], &[]),
        Err(EvalError::Timeout { .. })
    ));
    assert!(engine.relation("a").unwrap().is_empty());
    engine.set_timeout(Some(Duration::MAX));
    engine.run().unwrap();
    engine.materialize();
    assert!(engine.relation("b").unwrap().contains(&[Value::I32(1)]));
    engine.set_timeout(None);
    engine.run().unwrap();
}

#[test]
fn repeated_aggregate_columns_require_equality() {
    let engine = run(
        "relation pair(i32,i32); relation result(i32); relation diag(i32);
        pair(5,5), pair(1,9), pair(8,8), pair(0,12);
        result(v) <-- agg v = (percentile(50.0))(x) in pair(x,x);
        diag(n) <-- agg n = count() in pair(k,k);",
    );
    assert!(
        engine
            .relation("result")
            .unwrap()
            .contains(&[Value::I32(8)])
    );
    assert!(engine.relation("diag").unwrap().contains(&[Value::I32(2)]));
}

#[test]
fn empty_positive_input_does_not_hide_negation_or_count() {
    let mut engine = runtime(
        syn::parse_str(
            "relation a(i32); relation b(i32); relation matched(i32);
        relation absent(i32); relation total(i32);
        matched(x) <-- a(x), b(x);
        absent(x) <-- a(x), !b(x);
        total(n) <-- agg n = count() in b(_);",
        )
        .unwrap(),
    );
    engine.insert("a", vec![Value::I32(42)]).unwrap();
    engine.run().unwrap();
    assert!(engine.relation("matched").unwrap().is_empty());
    assert_eq!(engine.relation("absent").unwrap().len(), 1);
    assert!(engine.relation("total").unwrap().contains(&[Value::I32(0)]));
    engine.insert("b", vec![Value::I32(42)]).unwrap();
    engine.run_incremental(&["b"], &[]).unwrap();
    assert_eq!(engine.relation("matched").unwrap().len(), 1);
    assert!(engine.relation("absent").unwrap().is_empty());
    assert!(engine.relation("total").unwrap().contains(&[Value::I32(1)]));
}
