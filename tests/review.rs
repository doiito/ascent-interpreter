//! Regression tests for the external review of the runtime and lowering pipeline.
use ascent_interpreter::eval::{Engine, SourceId, Value};
use ascent_interpreter::ir::Program;
use ascent_interpreter::syntax::{AscentProgram, SourceRegistry};

fn lower(source: &str) -> Result<Program, String> {
    let ast = syn::parse_str::<AscentProgram>(source).expect("valid syntax");
    Program::from_ast(ast)
}

#[test]
fn body_macros_fail_lowering_including_nested_disjunctions() {
    for source in [
        include_str!("../fuzz/seeds/macro_body"),
        include_str!("../fuzz/seeds/macro_disjunction"),
        "relation out(i32); out(x) <-- input!(x);",
    ] {
        let error = lower(source).unwrap_err();
        assert!(
            error.contains("input!") && error.contains("body"),
            "{error}"
        );
    }
}

#[test]
fn head_macros_reject_the_entire_rule_and_included_sources() {
    for source in [include_str!("../fuzz/seeds/macro_head"), "emit!(1);"] {
        let error = lower(source).unwrap_err();
        assert!(error.contains("emit!") && error.contains("head"), "{error}");
    }
    let mut sources = SourceRegistry::default();
    sources
        .register("part", include_str!("../fuzz/seeds/macro_head"))
        .unwrap();
    let ast = sources.parse("include_source!(part);").unwrap();
    assert!(Program::from_ast(ast).unwrap_err().contains("emit!"));
    assert!(
        lower("macro unused() { a(1) }")
            .unwrap_err()
            .contains("unused")
    );
}

#[test]
fn invalid_columns_never_reach_storage() {
    for rule in [
        "b(x,y) <-- a(x,k), a(k,y);",
        "b(x) <-- a(x);",
        "b(x) <-- a(x,k), !a(k);",
    ] {
        let src = format!("relation a(i32,i32); relation b(i32); a(1,1); {rule}");
        let mut engine = Engine::new(lower(&src).unwrap());
        #[cfg(feature = "jit-asm")]
        engine.enable_jit().unwrap();
        assert!(matches!(
            engine.run(),
            Err(ascent_interpreter::eval::EvalError::ArityMismatch { .. })
        ));
        assert_eq!(engine.relation("a").unwrap().len(), 0);
    }
    let mut engine = Engine::new(lower("relation edge(i32,i32);").unwrap());
    let bad = vec![Value::I32(1), Value::Bool(true)];
    assert!(engine.insert("edge", bad.clone()).is_err());
    assert!(engine.insert_with_source("edge", bad, SourceId(7)).is_err());
    assert_eq!(engine.relation("edge").unwrap().len(), 0);
    assert!(
        engine
            .insert("edge", vec![Value::I32(1), Value::I32(3)])
            .unwrap()
    );
}

#[test]
fn tagged_and_nested_inputs_respect_the_schema() {
    use ascent_interpreter::eval::EvalError;
    let mut e =
        Engine::new(lower("relation a(i32, String); relation nested(Option<i32>);").unwrap());
    let tagged = SourceId(8);
    let bad = vec![Value::from("oops"), Value::from("text")];
    assert!(matches!(
        e.insert_with_source("a", bad, tagged),
        Err(EvalError::ColumnTypeMismatch { column: 0, .. })
    ));
    assert!(
        e.insert("a", vec![Value::I64(1), Value::from("text")])
            .is_err()
    );
    assert!(
        e.insert(
            "nested",
            vec![Value::Option(Some(Box::new(Value::Bool(false))))]
        )
        .is_err()
    );
    assert!(e.insert("nested", vec![Value::Option(None)]).unwrap());
    assert!(
        e.insert_with_source("a", vec![Value::I32(1), Value::from("text")], tagged)
            .unwrap()
    );
    assert_eq!(e.retract_source(tagged), 1);
    assert!(matches!(
        Engine::new(lower("relation a(i32); a(true);").unwrap()).run(),
        Err(EvalError::ColumnTypeMismatch { .. })
    ));
}

#[test]
fn parser_only_macro_nodes_remain_inspectable() {
    use ascent_interpreter::syntax::desugar::desugar_program;
    let ast = syn::parse_str::<AscentProgram>("emit!(x) <-- input!(x);").unwrap();
    let ast = desugar_program(ast);
    assert!(ast.rules[0].head_clauses[0].clause().is_none());
    assert!(Program::from_ast(ast).is_err());
}

#[test]
fn checked_arithmetic_fails_in_compiled_and_nested_expressions() {
    use ascent_interpreter::eval::EvalError;
    for (expr, input) in [
        ("x+1", i32::MAX),
        ("1+x", i32::MAX),
        ("x+x", i32::MAX),
        ("x-1", i32::MIN),
        ("-x", i32::MIN),
        ("x.abs()", i32::MIN),
        ("x * (x + 2)", 50000),
        ("x / -1", i32::MIN),
        ("x % -1", i32::MIN),
        ("{ x + 1 }", i32::MAX),
    ] {
        let mut e = Engine::new(
            lower(&format!(
                "relation a(i32); relation b(i32); b({expr}) <-- a(x);"
            ))
            .unwrap(),
        );
        e.set_checked_arithmetic(true);
        e.insert("a", vec![Value::I32(input)]).unwrap();
        let result = e.run();
        assert!(
            matches!(result, Err(EvalError::IntegerOverflow(_))),
            "{expr} got {result:?}"
        );
        e.materialize();
        assert!(e.relation("b").unwrap().is_empty());
    }
}

#[test]
fn checked_conditions_aggregates_and_short_circuit() {
    use ascent_interpreter::eval::EvalError;
    for rule in [
        "b(x) <-- a(x), if x+1 > 0;",
        "b(x) <-- a(x), a(x+1);",
        "b(x) <-- agg x = sum(v) in a(v);",
    ] {
        let mut e =
            Engine::new(lower(&format!("relation a(i32); relation b(i32); {rule}")).unwrap());
        e.set_checked_arithmetic(true);
        e.insert("a", vec![Value::I32(i32::MAX)]).unwrap();
        e.insert("a", vec![Value::I32(1)]).unwrap();
        let result = e.run();
        assert!(
            matches!(result, Err(EvalError::IntegerOverflow(_))),
            "{rule} got {result:?}"
        );
    }
    let mut e = Engine::new(
        lower("relation a(i32); relation b(i32); b(x) <-- a(x), if x > 0 || x + 1 < 2;").unwrap(),
    );
    e.set_checked_arithmetic(true);
    e.insert("a", vec![Value::I32(i32::MAX)]).unwrap();
    e.run().unwrap();
    e.materialize();
    assert_eq!(e.relation("b").unwrap().len(), 1);
    assert_eq!(Value::U64(u64::MAX).checked_add(&Value::U64(1)), None);
    assert_eq!(Value::I128(i128::MIN).checked_sub(&Value::I128(1)), None);
}

#[test]
fn checked_mode_never_runs_a_cached_wrapping_entry() {
    let mut e = Engine::new(lower("relation a(i32);relation b(i32);b(x+1) <-- a(x);").unwrap());
    e.insert("a", vec![Value::I32(i32::MAX)]).unwrap();
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ))]
    e.enable_jit().unwrap();
    e.run().unwrap();
    e.materialize();
    assert!(e.relation("b").unwrap().contains(&[Value::I32(i32::MIN)]));
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ))]
    assert_eq!(e.jit_stats().compiled_strata, 1);
    e.set_checked_arithmetic(true);
    assert!(matches!(
        e.run(),
        Err(ascent_interpreter::eval::EvalError::IntegerOverflow(_))
    ));
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ))]
    {
        assert_eq!(e.jit_stats().compiled_strata + e.jit_stats().cache_hits, 0);
        assert!(e.jit_stats().fallback_strata[0].1.contains("checked"));
    }
}

#[test]
fn row_limit_is_global_and_releases_retractions() {
    use ascent_interpreter::eval::EvalError;
    let mut e = Engine::new(lower("relation a(i32); relation b(i32);").unwrap());
    e.set_relation_limits(Some(1), None).unwrap();
    assert!(
        e.insert_with_source("a", vec![Value::I32(7)], SourceId(1))
            .unwrap()
    );
    assert!(!e.insert("a", vec![Value::I32(7)]).unwrap());
    assert!(matches!(
        e.insert("b", vec![Value::I32(2)]),
        Err(EvalError::RelationLimit {
            resource: "rows",
            limit: 1
        })
    ));
    assert!(e.set_relation_limits(Some(0), None).is_err());
    assert!(e.relation_mut("a").is_none());
    assert_eq!(e.retract_sources([SourceId(1)]), 1);
    assert!(e.insert("b", vec![Value::I32(2)]).unwrap());
    assert!(e.insert("a", vec![Value::I32(7)]).is_err());
    e.set_relation_limits(None, None).unwrap();
    assert!(e.relation_mut("a").is_some());
    assert!(e.insert("a", vec![Value::I32(7)]).unwrap());
}

#[test]
fn byte_limit_charges_nested_values_and_lattice_replacements() {
    use ascent_interpreter::eval::{EvalError, Tuple};
    let mut e =
        Engine::new(lower("relation a(Option<String>); lattice best(i32,String);").unwrap());
    let limit = std::mem::size_of::<Tuple>() + 2 * std::mem::size_of::<Value>() + 3;
    let row = |x: &str| vec![Value::Option(Some(Box::new(Value::from(x))))];
    e.set_relation_limits(None, Some(limit)).unwrap();
    assert!(matches!(
        e.insert("a", row("abcd")),
        Err(EvalError::RelationLimit {
            resource: "bytes",
            ..
        })
    ));
    e.insert_with_source("a", row("abc"), SourceId(2)).unwrap();
    assert_eq!(e.retract_source(SourceId(2)), 1);
    let key = |s: &str| vec![Value::I32(1), Value::from(s)];
    assert!(e.insert("best", key("a")).unwrap());
    assert!(e.insert("best", key("bbb")).unwrap());
    assert!(!e.insert("best", key("aaaaaaa")).unwrap());
    assert!(e.insert("best", key("cccc")).is_err());
    assert!(e.relation("best").unwrap().contains(&key("bbb")));
}

#[test]
fn bounded_generators_and_multiple_heads_discard_partial_results() {
    use ascent_interpreter::eval::EvalError;
    let mut e = Engine::new(
        lower("relation a(i32); relation b(i32); {a(x), b(x)} <-- for x in 0..1000000;").unwrap(),
    );
    e.set_relation_limits(Some(3), None).unwrap();
    assert!(matches!(e.run(), Err(EvalError::RelationLimit { .. })));
    e.materialize();
    for name in ["a", "b"] {
        assert!(e.relation(name).unwrap().is_empty());
    }
    let mut e = Engine::new(lower("relation a(i32); a(1); a(1); a(2);").unwrap());
    e.set_relation_limits(Some(1), None).unwrap();
    assert!(matches!(e.run(), Err(EvalError::RelationLimit { .. })));
    e.materialize();
    assert_eq!(e.relation("a").unwrap().len(), 1);
}

#[test]
fn bounded_incremental_evaluation_refunds_rebuilt_relations() {
    let mut e = Engine::new(lower("relation a(i32);relation b(i32); b(x) <-- a(x);").unwrap());
    e.set_relation_limits(Some(2), None).unwrap();
    e.insert_with_source("a", vec![Value::I32(7)], SourceId(7))
        .unwrap();
    e.run().unwrap();
    assert_eq!(e.retract_source(SourceId(7)), 1);
    e.insert("a", vec![Value::I32(8)]).unwrap();
    e.run_incremental(&["a"], &["a"]).unwrap();
    e.materialize();
    assert!(e.relation("b").unwrap().contains(&[Value::I32(8)]));
    e.set_relation_limits(Some(3), None).unwrap();
    e.insert("a", vec![Value::I32(9)]).unwrap();
    assert!(matches!(
        e.run_incremental(&["a"], &[]),
        Err(ascent_interpreter::eval::EvalError::RelationLimit { .. })
    ));
    e.materialize();
    assert_eq!(e.relation("b").unwrap().len(), 1);
}

#[test]
fn budgets_precede_native_and_parallel_writes() {
    let mut e = Engine::new(
        lower(
            "relation edge(i32,i32); relation path(i32,i32);
        path(x,y) <-- edge(x,y); path(x,z) <-- path(x,y), edge(y,z);",
        )
        .unwrap(),
    );
    for (a, b) in [(1, 2), (1, 3), (2, 4), (3, 4)] {
        e.insert("edge", vec![Value::I32(a), Value::I32(b)])
            .unwrap();
    }
    e.set_join_workers(4).unwrap();
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    e.enable_jit().unwrap();
    e.set_relation_limits(Some(9), None).unwrap();
    e.run().unwrap();
    e.materialize();
    assert_eq!(e.relation("path").unwrap().len(), 5);
    assert_eq!(e.join_stats().evaluations, 0);
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        let stats = e.jit_stats();
        assert_eq!(stats.compiled_strata + stats.cache_hits, 0);
        assert!(
            stats
                .fallback_strata
                .iter()
                .all(|(_, msg)| msg.contains("budget"))
        );
        assert_eq!(stats.fallback_strata.len(), 2);
        e.set_relation_limits(None, None).unwrap();
        e.run().unwrap();
        e.materialize();
        assert_eq!(e.jit_stats().compiled_strata, 2);
        assert_eq!(e.relation("path").unwrap().len(), 5);
    }
}

#[test]
fn bounded_batch_preserves_unique_order_during_rehash() {
    let mut e = Engine::new(
        lower(
            "relation a(i32); lattice b(i32,i32);
        {a(x), b(1,x)} <-- for x in 0..500;",
        )
        .unwrap(),
    );
    e.set_relation_limits(Some(501), None).unwrap();
    e.run().unwrap();
    e.materialize();
    assert_eq!(e.relation("a").unwrap().len(), 500);
    assert!(
        e.relation("b")
            .unwrap()
            .contains(&[Value::I32(1), Value::I32(499)])
    );
}

#[test]
fn updates_cannot_reinterpret_retained_data() {
    let mut e = Engine::new(lower("relation a(Option<i32>);").unwrap());
    e.insert("a", vec![Value::Option(None)]).unwrap();
    e.update_program(lower("relation b(i32);").unwrap())
        .unwrap();
    assert!(e.insert("a", vec![Value::I32(3)]).is_err());
    for next in [
        "relation a(Option<bool>);",
        "relation a(i32,i32);",
        "lattice a(Option<i32>);",
    ] {
        let new = lower(&format!("relation c(i32); {next}")).unwrap();
        assert!(matches!(
            e.update_program(new),
            Err(ascent_interpreter::eval::EvalError::SchemaChange(_))
        ));
        assert!(e.relation("c").is_none());
        assert!(e.program().relations.contains_key("b"));
        assert_eq!(e.relation("a").unwrap().len(), 1);
    }
}

#[test]
fn checked_conversions_and_opaque_payloads() {
    use ascent_interpreter::eval::EvalError;
    let mut e = Engine::new(lower("relation a(u8); a(256);").unwrap());
    e.set_checked_arithmetic(true);
    assert!(matches!(
        e.run(),
        Err(EvalError::IntegerOverflow("head conversion"))
    ));
    #[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
    struct Token;
    impl std::fmt::Display for Token {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "token")
        }
    }
    let mut e = Engine::new(lower("relation a(Token);").unwrap());
    e.set_relation_limits(None, Some(4096)).unwrap();
    assert!(matches!(
        e.insert("a", vec![Value::custom(Token)]),
        Err(EvalError::OpaquePayload)
    ));
    e.set_relation_limits(Some(1), None).unwrap();
    assert!(e.insert("a", vec![Value::custom(Token)]).unwrap());
    assert!(e.set_relation_limits(None, Some(4096)).is_err());
}
