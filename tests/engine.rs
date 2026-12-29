#![allow(unused_mut)]
use ascent_interpreter::eval::{Engine, Tuple, Value};
use ascent_interpreter::ir::Program;
use ascent_interpreter::syntax::AscentProgram;
use rustc_hash::FxHashSet;

fn run_program(input: &str) -> Engine {
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine.run().unwrap();
    engine
}

fn run_with_facts(input: &str, facts: Vec<(&str, Vec<Tuple>)>) -> Engine {
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);

    for (rel, tuples) in facts {
        for tuple in tuples {
            engine.insert(rel, tuple).unwrap();
        }
    }

    engine.run().unwrap();
    engine
}

#[cfg(feature = "field-access")]
#[test]
fn test_field_access_tuple_index() {
    let mut engine = run_program(
        r#"
            relation pairs(i32, (i32, i32));
            relation firsts(i32, i32);
            pairs(1, (10, 20));
            pairs(2, (30, 40));
            firsts(x, t.0) <-- pairs(x, t);
        "#,
    );
    let firsts = engine.relation("firsts").unwrap();
    assert!(firsts.contains(&[Value::I32(1), Value::I32(10)]));
    assert!(firsts.contains(&[Value::I32(2), Value::I32(30)]));
}

#[cfg(feature = "field-access")]
#[test]
fn test_index_access() {
    let mut engine = run_program(
        r#"
            relation pairs(i32, (i32, i32));
            relation seconds(i32, i32);
            pairs(1, (10, 20));
            seconds(x, t[1]) <-- pairs(x, t);
        "#,
    );
    let seconds = engine.relation("seconds").unwrap();
    assert!(seconds.contains(&[Value::I32(1), Value::I32(20)]));
}

#[cfg(feature = "field-access")]
#[test]
fn test_nested_field_access() {
    // `t.0.1` — projecting one level, then projecting again on the result —
    // should fall out for free from the recursive Field evaluation.
    let mut engine = run_program(
        r#"
            relation nested(i32, ((i32, i32), i32));
            relation projected(i32, i32);
            nested(1, ((10, 20), 30));
            projected(x, t.0.1) <-- nested(x, t);
        "#,
    );
    let projected = engine.relation("projected").unwrap();
    assert!(projected.contains(&[Value::I32(1), Value::I32(20)]));
}

#[cfg(feature = "field-access")]
#[test]
fn test_repeated_var_field_access_desugar() {
    // `foo(x, x.0)` repeats `x` within one clause (once bare, once under
    // field-access), which `desugar_repeated_vars` rewrites to
    // `foo(x, tmp), if tmp == x.0`. This exercises the interaction between
    // that pre-existing desugaring and the new field-access evaluation.
    let mut engine = run_program(
        r#"
            relation foo((i32, i32), i32);
            relation matched((i32, i32));
            foo((1, 2), 1);
            foo((3, 4), 99);
            matched(x) <-- foo(x, x.0);
        "#,
    );
    let matched = engine.relation("matched").unwrap();
    assert!(matched.contains(&[Value::tuple(vec![Value::I32(1), Value::I32(2)])]));
    assert!(!matched.contains(&[Value::tuple(vec![Value::I32(3), Value::I32(4)])]));
}

/// Regression test for the discarded-arg-vals bug: the compiled/bytecode
/// evaluator's `MethodCall` arm used to evaluate method-call arguments
/// and then throw them away (`let _arg_vals = ...`), and didn't handle
/// `eq` at all — so `x.eq(y)` in a rule body silently filtered every
/// tuple regardless of `y`. With `method-registry`, `eq` is looked up in
/// the shared registry and actually uses its argument.
#[cfg(feature = "method-registry")]
#[test]
fn test_eq_method_call_compiled_path_uses_argument() {
    let mut engine = run_program(
        r#"
            relation nums(i32, i32);
            relation matched(i32, i32);
            nums(1, 1);
            nums(2, 3);
            matched(x, y) <-- nums(x, y), if x.eq(y);
        "#,
    );
    let matched = engine.relation("matched").unwrap();
    assert!(matched.contains(&[Value::I32(1), Value::I32(1)]));
    assert!(!matched.contains(&[Value::I32(2), Value::I32(3)]));
}

/// Registers a new (non-builtin) method through `Engine::register_method`
/// and calls it via the compiled/bytecode path (an ascent program run
/// through `Engine::run`) — proving the same registry that the
/// tree-walking evaluator uses (see `expr.rs`'s
/// `test_custom_registered_method_tree_walking`) is also reachable from
/// the compiled evaluator, i.e. one registry really does serve both
/// dispatch shapes.
#[cfg(feature = "method-registry")]
#[test]
fn test_custom_method_registry_compiled_path() {
    use ascent_interpreter::eval::MethodReceiverKind;

    let ast: AscentProgram = syn::parse_str(
        r#"
            relation nums(i32);
            relation doubled(i32);
            nums(5);
            nums(7);
            doubled(x.double()) <-- nums(x);
        "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine.register_method(
        MethodReceiverKind::Named("i32".to_string()),
        "double",
        |recv, _args| recv.as_i32().map(|v| Value::I32(v * 2)),
    );
    engine.run().unwrap();

    let doubled = engine.relation("doubled").unwrap();
    assert!(doubled.contains(&[Value::I32(10)]));
    assert!(doubled.contains(&[Value::I32(14)]));
}

#[test]
fn test_unsuffixed_literal_coercion() {
    // Unsuffixed literals default to i32 in the evaluator, but should be
    // coerced to the declared column type (e.g. u32) at head insertion time.
    let mut engine = run_program(
        r#"
            relation node(u32);
            relation edge(u32, u32);
            relation path(u32, u32);
            node(0);
            node(1);
            edge(0, 1);
            path(x, y) <-- edge(x, y);
        "#,
    );

    let node = engine.relation("node").unwrap();
    assert!(node.contains(&[Value::U32(0)]));
    assert!(node.contains(&[Value::U32(1)]));

    let path = engine.relation("path").unwrap();
    assert!(path.contains(&[Value::U32(0), Value::U32(1)]));
}

/// A condition that genuinely evaluates to `false` must still just
/// filter the tuple — no error, no run failure. Regression guard for the
/// `EvalError::UnsupportedExpression` wiring: "false" and "unsupported"
/// must not collapse back into the same outcome.
#[test]
fn test_condition_false_still_filters_normally() {
    let ast: AscentProgram = syn::parse_str(
        r#"
            relation nums(i32);
            relation big(i32);
            nums(1);
            nums(100);
            big(x) <-- nums(x), if x > 10;
        "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine
        .run()
        .expect("a genuinely-false condition must not error");

    let big = engine.relation("big").unwrap();
    assert!(big.contains(&[Value::I32(100)]));
    assert!(!big.contains(&[Value::I32(1)]));
}

/// A condition using a genuinely unsupported expression shape — here, a
/// method name no evaluator (registry or hardcoded match) recognizes —
/// must surface as `EvalError::UnsupportedExpression` from `run()`,
/// aborting the whole run, instead of silently filtering every tuple as
/// if the condition had evaluated to `false`. Not feature-gated: the
/// hardcoded fallback (no `method-registry`) and the registry-miss path
/// (with `method-registry`) both reach the same "unsupported" outcome.
#[test]
fn test_unsupported_expression_in_condition_aborts_run() {
    let ast: AscentProgram = syn::parse_str(
        r#"
            relation nums(i32);
            relation big(i32);
            nums(1);
            big(x) <-- nums(x), if x.definitely_not_a_real_method();
        "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    let result = engine.run();
    assert!(
        matches!(
            result,
            Err(ascent_interpreter::eval::error::EvalError::UnsupportedExpression(_))
        ),
        "expected UnsupportedExpression, got {result:?}"
    );
}

#[test]
fn test_fact_with_literals() {
    let mut engine = run_program(
        r#"
            relation edge(i32, i32);
            edge(1, 2);
            edge(2, 3);
        "#,
    );

    let edge = engine.relation("edge").unwrap();
    assert!(edge.contains(&[Value::I32(1), Value::I32(2)]));
    assert!(edge.contains(&[Value::I32(2), Value::I32(3)]));
    assert_eq!(edge.len(), 2);
}

#[test]
fn test_transitive_closure() {
    let mut engine = run_with_facts(
        r#"
            relation edge(i32, i32);
            relation path(i32, i32);
            path(x, y) <-- edge(x, y);
            path(x, z) <-- edge(x, y), path(y, z);
        "#,
        vec![(
            "edge",
            vec![
                vec![Value::I32(1), Value::I32(2)],
                vec![Value::I32(2), Value::I32(3)],
                vec![Value::I32(3), Value::I32(4)],
            ],
        )],
    );

    let path = engine.relation("path").unwrap();
    assert!(path.contains(&[Value::I32(1), Value::I32(2)]));
    assert!(path.contains(&[Value::I32(1), Value::I32(3)]));
    assert!(path.contains(&[Value::I32(1), Value::I32(4)]));
    assert!(path.contains(&[Value::I32(2), Value::I32(3)]));
    assert!(path.contains(&[Value::I32(2), Value::I32(4)]));
    assert!(path.contains(&[Value::I32(3), Value::I32(4)]));
    assert_eq!(path.len(), 6);
}

#[test]
fn test_transitive_closure_from_facts() {
    let mut engine = run_program(
        r#"
            relation edge(i32, i32);
            relation path(i32, i32);
            edge(1, 2);
            edge(2, 3);
            edge(3, 4);
            path(x, y) <-- edge(x, y);
            path(x, z) <-- edge(x, y), path(y, z);
        "#,
    );

    let path = engine.relation("path").unwrap();
    assert_eq!(path.len(), 6);
}

#[test]
fn test_join() {
    let mut engine = run_with_facts(
        r#"
            relation r(i32, i32);
            relation s(i32, i32);
            relation joined(i32, i32, i32);
            joined(a, b, c) <-- r(a, b), s(b, c);
        "#,
        vec![
            (
                "r",
                vec![
                    vec![Value::I32(1), Value::I32(2)],
                    vec![Value::I32(3), Value::I32(4)],
                ],
            ),
            (
                "s",
                vec![
                    vec![Value::I32(2), Value::I32(5)],
                    vec![Value::I32(4), Value::I32(6)],
                ],
            ),
        ],
    );

    let joined = engine.relation("joined").unwrap();
    assert!(joined.contains(&[Value::I32(1), Value::I32(2), Value::I32(5)]));
    assert!(joined.contains(&[Value::I32(3), Value::I32(4), Value::I32(6)]));
    assert_eq!(joined.len(), 2);
}

#[test]
fn test_condition_filter() {
    let mut engine = run_program(
        r#"
            relation number(i32);
            relation even(i32);
            number(1);
            number(2);
            number(3);
            number(4);
            number(5);
            even(x) <-- number(x), if x % 2 == 0;
        "#,
    );

    let even = engine.relation("even").unwrap();
    assert!(even.contains(&[Value::I32(2)]));
    assert!(even.contains(&[Value::I32(4)]));
    assert_eq!(even.len(), 2);
}

#[test]
fn test_generator() {
    let mut engine = run_program(
        r#"
            relation number(i32);
            number(x) <-- for x in 0..5;
        "#,
    );

    let number = engine.relation("number").unwrap();
    assert_eq!(number.len(), 5);
    assert!(number.contains(&[Value::I32(0)]));
    assert!(number.contains(&[Value::I32(4)]));
}

#[test]
fn test_arithmetic_in_head() {
    let mut engine = run_program(
        r#"
            relation input(i32);
            relation doubled(i32);
            input(1);
            input(2);
            input(3);
            doubled(x * 2) <-- input(x);
        "#,
    );

    let doubled = engine.relation("doubled").unwrap();
    assert!(doubled.contains(&[Value::I32(2)]));
    assert!(doubled.contains(&[Value::I32(4)]));
    assert!(doubled.contains(&[Value::I32(6)]));
    assert_eq!(doubled.len(), 3);
}

#[test]
fn test_generator_with_condition() {
    let mut engine = run_program(
        r#"
            relation number(i32);
            relation small_even(i32);
            number(x) <-- for x in 0..20;
            small_even(x) <-- number(x), if x % 2 == 0, if x < 10;
        "#,
    );

    let small_even = engine.relation("small_even").unwrap();
    assert_eq!(small_even.len(), 5); // 0, 2, 4, 6, 8
    assert!(small_even.contains(&[Value::I32(0)]));
    assert!(small_even.contains(&[Value::I32(8)]));
    assert!(!small_even.contains(&[Value::I32(10)]));
}

#[test]
fn test_fibonacci_like() {
    let mut engine = run_program(
        r#"
            relation fib(i32, i32);
            fib(0, 1);
            fib(1, 1);
            fib(n + 1, a + b) <-- fib(n, a), fib(n - 1, b), if n < 10;
        "#,
    );

    let fib = engine.relation("fib").unwrap();
    assert!(fib.contains(&[Value::I32(0), Value::I32(1)]));
    assert!(fib.contains(&[Value::I32(1), Value::I32(1)]));
    assert!(fib.contains(&[Value::I32(2), Value::I32(2)]));
    assert!(fib.contains(&[Value::I32(3), Value::I32(3)]));
    assert!(fib.contains(&[Value::I32(4), Value::I32(5)]));
    assert!(fib.contains(&[Value::I32(5), Value::I32(8)]));
}

#[test]
fn test_aggregation_min() {
    let mut engine = run_program(
        r#"
            relation number(i32);
            relation lowest(i32);
            number(5);
            number(3);
            number(8);
            number(1);
            number(7);
            lowest(y) <-- agg y = min(x) in number(x);
        "#,
    );

    let lowest = engine.relation("lowest").unwrap();
    assert_eq!(lowest.len(), 1);
    assert!(lowest.contains(&[Value::I32(1)]));
}

#[test]
fn test_aggregation_max() {
    let mut engine = run_program(
        r#"
            relation number(i32);
            relation highest(i32);
            number(5);
            number(3);
            number(8);
            highest(y) <-- agg y = max(x) in number(x);
        "#,
    );

    let highest = engine.relation("highest").unwrap();
    assert_eq!(highest.len(), 1);
    assert!(highest.contains(&[Value::I32(8)]));
}

#[test]
fn test_aggregation_sum() {
    let mut engine = run_program(
        r#"
            relation number(i32);
            relation total(i32);
            number(1);
            number(2);
            number(3);
            total(s) <-- agg s = sum(x) in number(x);
        "#,
    );

    let total = engine.relation("total").unwrap();
    assert_eq!(total.len(), 1);
    assert!(total.contains(&[Value::I32(6)]));
}

#[test]
fn test_aggregation_count() {
    let mut engine = run_program(
        r#"
            relation number(i32);
            relation card(i32);
            number(10);
            number(20);
            number(30);
            card(n) <-- agg n = count() in number(_);
        "#,
    );

    let card = engine.relation("card").unwrap();
    assert_eq!(card.len(), 1);
    assert!(card.contains(&[Value::I32(3)]));
}

#[test]
fn test_negation_as_aggregation() {
    let mut engine = run_program(
        r#"
            relation a(i32);
            relation b(i32);
            relation only_a(i32);
            a(1);
            a(2);
            a(3);
            b(2);
            only_a(x) <-- a(x), !b(x);
        "#,
    );

    let only_a = engine.relation("only_a").unwrap();
    assert!(only_a.contains(&[Value::I32(1)]));
    assert!(only_a.contains(&[Value::I32(3)]));
    assert!(!only_a.contains(&[Value::I32(2)]));
    assert_eq!(only_a.len(), 2);
}

#[test]
fn test_stratification_agg_after_recursion() {
    // Aggregation over a recursively-computed relation.
    // fib_max should see the complete fib relation, not partial results.
    let mut engine = run_program(
        r#"
            relation fib(i32, i32);
            relation fib_max(i32);
            fib(0, 1);
            fib(1, 1);
            fib(n + 1, a + b) <-- fib(n, a), fib(n - 1, b), if n < 10;
            fib_max(m) <-- agg m = max(v) in fib(_, v);
        "#,
    );

    let fib_max = engine.relation("fib_max").unwrap();
    assert_eq!(fib_max.len(), 1);
    assert!(fib_max.contains(&[Value::I32(89)]));
}

#[test]
fn test_negation_with_recursive_input() {
    // Negation (which uses aggregation internally) should see complete
    // recursive results thanks to stratification.
    let mut engine = run_program(
        r#"
            relation edge(i32, i32);
            relation path(i32, i32);
            relation unreachable(i32);
            relation node(i32);
            edge(1, 2);
            edge(2, 3);
            node(1);
            node(2);
            node(3);
            node(4);
            path(x, y) <-- edge(x, y);
            path(x, z) <-- edge(x, y), path(y, z);
            unreachable(x) <-- node(x), !path(1, x);
        "#,
    );

    let unreachable = engine.relation("unreachable").unwrap();
    // Node 4 is unreachable from node 1; node 1 is unreachable from itself
    assert!(unreachable.contains(&[Value::I32(4)]));
    assert!(unreachable.contains(&[Value::I32(1)]));
    assert_eq!(unreachable.len(), 2);
}

// ─── SCC stratification tests ────────────────────────────────────

#[test]
fn test_scc_multi_stratum_chain() {
    // Three strata: base facts → recursive path → aggregation on path
    let mut engine = run_program(
        r#"
            relation edge(i32, i32);
            relation path(i32, i32);
            relation path_count(i32);
            relation max_dest(i32, i32);

            edge(1, 2);
            edge(2, 3);
            edge(3, 4);

            path(x, y) <-- edge(x, y);
            path(x, z) <-- edge(x, y), path(y, z);

            path_count(c) <-- agg c = count() in path(_, _);
            max_dest(src, m) <-- path(src, _), agg m = max(d) in path(src, d);
        "#,
    );

    // 6 paths: (1,2),(1,3),(1,4),(2,3),(2,4),(3,4)
    assert_eq!(engine.relation("path").unwrap().len(), 6);
    assert!(
        engine
            .relation("path_count")
            .unwrap()
            .contains(&[Value::I32(6)])
    );
    // max_dest: 1→4, 2→4, 3→4
    let max_dest = engine.relation("max_dest").unwrap();
    assert!(max_dest.contains(&[Value::I32(1), Value::I32(4)]));
    assert!(max_dest.contains(&[Value::I32(2), Value::I32(4)]));
    assert!(max_dest.contains(&[Value::I32(3), Value::I32(4)]));
    assert_eq!(max_dest.len(), 3);
}

#[test]
fn test_scc_independent_sccs() {
    // Two independent recursive computations that don't depend on each other
    let mut engine = run_program(
        r#"
            relation a_edge(i32, i32);
            relation a_path(i32, i32);
            relation b_edge(i32, i32);
            relation b_path(i32, i32);

            a_edge(1, 2);
            a_edge(2, 3);
            a_path(x, y) <-- a_edge(x, y);
            a_path(x, z) <-- a_edge(x, y), a_path(y, z);

            b_edge(10, 20);
            b_edge(20, 30);
            b_edge(30, 40);
            b_path(x, y) <-- b_edge(x, y);
            b_path(x, z) <-- b_edge(x, y), b_path(y, z);
        "#,
    );

    // a_path: (1,2),(1,3),(2,3)
    assert_eq!(engine.relation("a_path").unwrap().len(), 3);
    // b_path: (10,20),(10,30),(10,40),(20,30),(20,40),(30,40)
    assert_eq!(engine.relation("b_path").unwrap().len(), 6);
}

#[test]
fn test_scc_aggregation_feeds_downstream() {
    // Aggregation result used by a subsequent non-aggregation rule
    let mut engine = run_program(
        r#"
            relation score(i32, i32);
            relation total(i32);
            relation is_high(i32);

            score(1, 10);
            score(2, 20);
            score(3, 30);

            total(s) <-- agg s = sum(x) in score(_, x);
            is_high(t) <-- total(t), if *t > 50;
        "#,
    );

    assert!(
        engine
            .relation("total")
            .unwrap()
            .contains(&[Value::I32(60)])
    );
    // 60 > 50, so is_high should have (60)
    assert!(
        engine
            .relation("is_high")
            .unwrap()
            .contains(&[Value::I32(60)])
    );
}

#[test]
fn test_scc_cascading_aggregations() {
    // Multiple layers of aggregation: data → grouped agg → global agg
    let mut engine = run_program(
        r#"
            relation score(i32, i32);
            relation best(i32, i32);
            relation overall_best(i32);

            score(1, 10);
            score(1, 20);
            score(2, 30);
            score(2, 15);

            best(player, m) <-- score(player, _), agg m = max(s) in score(player, s);
            overall_best(m) <-- agg m = max(s) in best(_, s);
        "#,
    );

    let best = engine.relation("best").unwrap();
    assert!(best.contains(&[Value::I32(1), Value::I32(20)]));
    assert!(best.contains(&[Value::I32(2), Value::I32(30)]));
    assert_eq!(best.len(), 2);

    // overall_best: max(20, 30) = 30
    assert!(
        engine
            .relation("overall_best")
            .unwrap()
            .contains(&[Value::I32(30)])
    );
}

#[test]
fn test_scc_negation_after_recursion() {
    // Negation (desugared to aggregation) depends on recursive relation
    let mut engine = run_program(
        r#"
            relation edge(i32, i32);
            relation node(i32);
            relation reach(i32, i32);
            relation isolated(i32);

            node(1); node(2); node(3); node(4); node(5);
            edge(1, 2); edge(2, 3);

            reach(x, y) <-- edge(x, y);
            reach(x, z) <-- edge(x, y), reach(y, z);

            isolated(x) <-- node(x), !reach(x, _), !reach(_, x);
        "#,
    );

    let reach = engine.relation("reach").unwrap();
    // reach: (1,2),(1,3),(2,3)
    assert_eq!(reach.len(), 3);

    let isolated = engine.relation("isolated").unwrap();
    // Nodes 4 and 5 have no edges at all
    assert!(isolated.contains(&[Value::I32(4)]));
    assert!(isolated.contains(&[Value::I32(5)]));
    assert_eq!(isolated.len(), 2);
}

// ─── Lattice tests ──────────────────────────────────────────────

#[test]
fn test_lattice_max_value() {
    // Lattice relation keeps the max value per key
    let mut engine = run_program(
        r#"
            lattice best_score(i32, i32);
            best_score(1, 10);
            best_score(1, 20);
            best_score(1, 5);
            best_score(2, 30);
            best_score(2, 15);
        "#,
    );

    let best = engine.relation("best_score").unwrap();
    // Key 1: max(10, 20, 5) = 20
    assert!(best.contains(&[Value::I32(1), Value::I32(20)]));
    // Key 2: max(30, 15) = 30
    assert!(best.contains(&[Value::I32(2), Value::I32(30)]));
    assert_eq!(best.len(), 2);
}

#[test]
fn test_lattice_dual_shortest_path() {
    // Shortest path using Dual (reverses ordering so join = min)
    let mut engine = run_program(
        r#"
            relation edge(i32, i32, i32);
            lattice shortest(i32, i32, Dual<i32>);

            edge(1, 2, 1);
            edge(2, 3, 2);
            edge(1, 3, 10);

            shortest(x, y, Dual(*w)) <-- edge(x, y, w);
            shortest(x, z, Dual(w + l)) <-- edge(x, y, w), shortest(y, z, ?Dual(l));
        "#,
    );

    let sp = engine.relation("shortest").unwrap();
    // 1→2: direct = 1
    assert!(sp.contains(&[
        Value::I32(1),
        Value::I32(2),
        Value::Dual(Box::new(Value::I32(1)))
    ]));
    // 2→3: direct = 2
    assert!(sp.contains(&[
        Value::I32(2),
        Value::I32(3),
        Value::Dual(Box::new(Value::I32(2)))
    ]));
    // 1→3: min(10, 1+2) = 3
    assert!(sp.contains(&[
        Value::I32(1),
        Value::I32(3),
        Value::Dual(Box::new(Value::I32(3)))
    ]));
    assert_eq!(sp.len(), 3);
}

#[test]
fn test_lattice_recursive_max() {
    // Lattice with recursive rule: max propagates through edges
    let mut engine = run_program(
        r#"
            relation edge(i32, i32);
            relation source_val(i32, i32);
            lattice max_reach(i32, i32);

            edge(1, 2);
            edge(2, 3);
            edge(3, 4);
            source_val(1, 100);
            source_val(2, 50);
            source_val(3, 75);

            max_reach(x, v) <-- source_val(x, v);
            max_reach(y, v) <-- edge(x, y), max_reach(x, v);
        "#,
    );

    let mr = engine.relation("max_reach").unwrap();
    // Node 1: 100 (own value only)
    assert!(mr.contains(&[Value::I32(1), Value::I32(100)]));
    // Node 2: max(50, 100) = 100 (from node 1)
    assert!(mr.contains(&[Value::I32(2), Value::I32(100)]));
    // Node 3: max(75, 100) = 100 (propagated through)
    assert!(mr.contains(&[Value::I32(3), Value::I32(100)]));
    // Node 4: max(100) = 100 (propagated from node 3)
    assert!(mr.contains(&[Value::I32(4), Value::I32(100)]));
    assert_eq!(mr.len(), 4);
}

#[test]
fn test_lattice_with_pattern_match() {
    // Pattern matching with ?Dual(x) to extract inner value
    let mut engine = run_program(
        r#"
            lattice best(i32, Dual<i32>);
            relation result(i32, i32);

            best(1, Dual(10));
            best(1, Dual(5));
            best(2, Dual(20));
            best(2, Dual(3));

            result(k, v) <-- best(k, ?Dual(v));
        "#,
    );

    let best = engine.relation("best").unwrap();
    // Dual join = min: Dual(min(10, 5)) = Dual(5)
    assert!(best.contains(&[Value::I32(1), Value::Dual(Box::new(Value::I32(5)))]));
    assert!(best.contains(&[Value::I32(2), Value::Dual(Box::new(Value::I32(3)))]));

    let result = engine.relation("result").unwrap();
    assert!(result.contains(&[Value::I32(1), Value::I32(5)]));
    assert!(result.contains(&[Value::I32(2), Value::I32(3)]));
}

// ─── Custom type (BYOD) tests ──────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Point {
    x: i32,
    y: i32,
}

impl std::fmt::Display for Point {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "({}, {})", self.x, self.y)
    }
}

#[test]
fn test_custom_type_in_relation() {
    // Insert custom values directly and query them
    let ast: AscentProgram = syn::parse_str(
        r#"
            relation point(i32, Point);
            relation has_point(i32);
            has_point(id) <-- point(id, _);
            "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);

    engine
        .insert(
            "point",
            vec![Value::I32(1), Value::custom(Point { x: 10, y: 20 })],
        )
        .unwrap();
    engine
        .insert(
            "point",
            vec![Value::I32(2), Value::custom(Point { x: 30, y: 40 })],
        )
        .unwrap();
    engine.run().unwrap();

    let hp = engine.relation("has_point").unwrap();
    assert!(hp.contains(&[Value::I32(1)]));
    assert!(hp.contains(&[Value::I32(2)]));
    assert_eq!(hp.len(), 2);
}

#[test]
fn test_custom_type_equality_join() {
    // Two relations sharing custom values can join on equality
    let ast: AscentProgram = syn::parse_str(
        r#"
            relation r(i32, Point);
            relation s(Point, i32);
            relation joined(i32, i32);
            joined(a, c) <-- r(a, b), s(b, c);
            "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);

    let p = Value::custom(Point { x: 1, y: 2 });
    engine.insert("r", vec![Value::I32(1), p.clone()]).unwrap();
    engine.insert("s", vec![p, Value::I32(99)]).unwrap();
    engine.run().unwrap();

    let joined = engine.relation("joined").unwrap();
    assert!(joined.contains(&[Value::I32(1), Value::I32(99)]));
    assert_eq!(joined.len(), 1);
}

#[test]
fn test_register_type_constructor() {
    let ast: AscentProgram = syn::parse_str(
        r#"
            relation data(i32, Point);
            data(1, Point(10, 20));
            data(2, Point(30, 40));
            "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);

    engine.register_type(
        "Point",
        |args| {
            let x = args.first()?.as_i32()?;
            let y = args.get(1)?.as_i32()?;
            Some(Value::custom(Point { x, y }))
        },
        |val| {
            let p = val.downcast_custom::<Point>()?;
            Some(vec![Value::I32(p.x), Value::I32(p.y)])
        },
    );

    engine.run().unwrap();

    let data = engine.relation("data").unwrap();
    assert_eq!(data.len(), 2);
    assert!(data.contains(&[Value::I32(1), Value::custom(Point { x: 10, y: 20 })]));
    assert!(data.contains(&[Value::I32(2), Value::custom(Point { x: 30, y: 40 })]));
}

#[test]
fn test_downcast_custom() {
    let v = Value::custom(Point { x: 5, y: 10 });
    let point = v.downcast_custom::<Point>().unwrap();
    assert_eq!(point.x, 5);
    assert_eq!(point.y, 10);
}

// ─── Custom type destructuring tests ──────────────────────────────

fn register_point(engine: &mut Engine) {
    engine.register_type(
        "Point",
        |args| {
            let x = args.first()?.as_i32()?;
            let y = args.get(1)?.as_i32()?;
            Some(Value::custom(Point { x, y }))
        },
        |val| {
            let p = val.downcast_custom::<Point>()?;
            Some(vec![Value::I32(p.x), Value::I32(p.y)])
        },
    );
}

#[test]
fn test_custom_type_if_let_destructure() {
    // Destructure a custom type via `if let Point(x, y) = expr`
    let ast: AscentProgram = syn::parse_str(
        r#"
            relation data(i32, Point);
            relation coords(i32, i32, i32);
            coords(id, x, y) <-- data(id, p), if let Point(x, y) = p;
            "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    register_point(&mut engine);

    engine
        .insert(
            "data",
            vec![Value::I32(1), Value::custom(Point { x: 10, y: 20 })],
        )
        .unwrap();
    engine
        .insert(
            "data",
            vec![Value::I32(2), Value::custom(Point { x: 30, y: 40 })],
        )
        .unwrap();
    engine.run().unwrap();

    let coords = engine.relation("coords").unwrap();
    assert_eq!(coords.len(), 2);
    assert!(coords.contains(&[Value::I32(1), Value::I32(10), Value::I32(20)]));
    assert!(coords.contains(&[Value::I32(2), Value::I32(30), Value::I32(40)]));
}

#[test]
fn test_custom_type_clause_pattern_arg() {
    // Use `?Point(x, y)` in clause body (desugared to if-let by parser)
    let ast: AscentProgram = syn::parse_str(
        r#"
            relation data(i32, Point);
            relation coords(i32, i32, i32);
            coords(id, x, y) <-- data(id, ?Point(x, y));
            "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    register_point(&mut engine);

    engine
        .insert(
            "data",
            vec![Value::I32(1), Value::custom(Point { x: 5, y: 15 })],
        )
        .unwrap();
    engine.run().unwrap();

    let coords = engine.relation("coords").unwrap();
    assert_eq!(coords.len(), 1);
    assert!(coords.contains(&[Value::I32(1), Value::I32(5), Value::I32(15)]));
}

#[test]
fn test_custom_type_destructure_with_wildcard() {
    // Destructure with wildcard: `if let Point(x, _) = p`
    let ast: AscentProgram = syn::parse_str(
        r#"
            relation data(i32, Point);
            relation x_only(i32, i32);
            x_only(id, x) <-- data(id, p), if let Point(x, _) = p;
            "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    register_point(&mut engine);

    engine
        .insert(
            "data",
            vec![Value::I32(1), Value::custom(Point { x: 7, y: 99 })],
        )
        .unwrap();
    engine.run().unwrap();

    let x_only = engine.relation("x_only").unwrap();
    assert_eq!(x_only.len(), 1);
    assert!(x_only.contains(&[Value::I32(1), Value::I32(7)]));
}

#[test]
fn test_custom_type_destructure_wrong_type() {
    // Destructuring a non-matching value returns false, doesn't crash
    let ast: AscentProgram = syn::parse_str(
        r#"
            relation data(i32, i32);
            relation coords(i32, i32, i32);
            coords(id, x, y) <-- data(id, p), if let Point(x, y) = p;
            "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    register_point(&mut engine);

    // Insert a plain i32 instead of a Point — should not match
    engine
        .insert("data", vec![Value::I32(1), Value::I32(42)])
        .unwrap();
    engine.run().unwrap();

    let coords = engine.relation("coords").unwrap();
    assert_eq!(coords.len(), 0);
}

#[test]
fn test_custom_type_construct_and_destructure() {
    // Round-trip: construct with Point(x, y) in head, destructure in body
    let ast: AscentProgram = syn::parse_str(
        r#"
            relation input(i32, i32, i32);
            relation wrapped(i32, Point);
            relation unwrapped(i32, i32, i32);
            input(1, 10, 20);
            input(2, 30, 40);
            wrapped(id, Point(x, y)) <-- input(id, x, y);
            unwrapped(id, a, b) <-- wrapped(id, p), if let Point(a, b) = p;
            "#,
    )
    .unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    register_point(&mut engine);
    engine.run().unwrap();

    let unwrapped = engine.relation("unwrapped").unwrap();
    assert_eq!(unwrapped.len(), 2);
    assert!(unwrapped.contains(&[Value::I32(1), Value::I32(10), Value::I32(20)]));
    assert!(unwrapped.contains(&[Value::I32(2), Value::I32(30), Value::I32(40)]));
}

// ─── Serde registration tests ───────────────────────────────────

#[cfg(feature = "serde")]
mod serde_tests {
    use super::*;
    use std::fmt;

    #[derive(
        Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
    )]
    struct Point {
        x: i32,
        y: i32,
    }

    impl fmt::Display for Point {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "({}, {})", self.x, self.y)
        }
    }

    #[test]
    fn test_register_serde_type_round_trip() {
        let ast: AscentProgram = syn::parse_str(
            r#"
                relation input(i32, i32, i32);
                relation wrapped(i32, Point);
                relation unwrapped(i32, i32, i32);
                input(1, 10, 20);
                input(2, 30, 40);
                wrapped(id, Point(x, y)) <-- input(id, x, y);
                unwrapped(id, a, b) <-- wrapped(id, p), if let Point(a, b) = p;
                "#,
        )
        .unwrap();
        let program = Program::from_ast(ast).expect("lowering should succeed");
        let mut engine = Engine::new(program);
        engine.register_serde_type::<Point>("Point");
        engine.run().unwrap();

        let unwrapped = engine.relation("unwrapped").unwrap();
        assert_eq!(unwrapped.len(), 2);
        assert!(unwrapped.contains(&[Value::I32(1), Value::I32(10), Value::I32(20)]));
        assert!(unwrapped.contains(&[Value::I32(2), Value::I32(30), Value::I32(40)]));
    }
}

// ─── Incremental re-evaluation tests ────────────────────────────

#[test]
fn test_run_incremental_empty_dirty_set_is_noop() {
    let input = r#"
            relation edge(i32, i32);
            relation path(i32, i32);
            path(x, y) <-- edge(x, y);
            path(x, z) <-- edge(x, y), path(y, z);
        "#;
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine
        .insert("edge", vec![Value::I32(1), Value::I32(2)])
        .unwrap();
    engine.run().unwrap();

    let rederived = engine.run_incremental(&[], &[]).unwrap();
    assert!(rederived.is_empty());
    // path should still have its data
    assert_eq!(engine.relation("path").unwrap().len(), 1);
}

#[test]
fn test_run_incremental_retract_and_rederive() {
    let input = r#"
            relation edge(i32, i32);
            relation path(i32, i32);
            path(x, y) <-- edge(x, y);
            path(x, z) <-- edge(x, y), path(y, z);
        "#;
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);

    let src = engine.intern_source("initial");
    engine
        .insert_with_source("edge", vec![Value::I32(1), Value::I32(2)], src)
        .unwrap();
    engine
        .insert_with_source("edge", vec![Value::I32(2), Value::I32(3)], src)
        .unwrap();
    engine.run().unwrap();
    assert_eq!(engine.relation("path").unwrap().len(), 3); // (1,2), (2,3), (1,3)

    // Retract and add different edges
    engine.retract_source(src);
    let src2 = engine.intern_source("updated");
    engine
        .insert_with_source("edge", vec![Value::I32(10), Value::I32(20)], src2)
        .unwrap();

    let rederived = engine.run_incremental(&["edge"], &["edge"]).unwrap();

    assert!(rederived.contains("path"));
    let path = engine.relation("path").unwrap();
    assert_eq!(path.len(), 1);
    assert!(path.contains(&[Value::I32(10), Value::I32(20)]));
}

#[test]
fn test_run_incremental_multi_level_propagation() {
    // A → B → C chain: dirtying A should re-derive B and C
    let input = r#"
            relation a(i32);
            relation b(i32);
            relation c(i32);
            relation unrelated(i32);
            b(x) <-- a(x);
            c(x) <-- b(x);
            unrelated(42);
        "#;
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine.insert("a", vec![Value::I32(1)]).unwrap();
    engine.run().unwrap();

    assert_eq!(engine.relation("b").unwrap().len(), 1);
    assert_eq!(engine.relation("c").unwrap().len(), 1);
    assert_eq!(engine.relation("unrelated").unwrap().len(), 1);

    // Change a's contents
    engine.relation_mut("a").unwrap().clear();
    engine.insert("a", vec![Value::I32(2)]).unwrap();
    engine.insert("a", vec![Value::I32(3)]).unwrap();

    let rederived = engine.run_incremental(&["a"], &["a"]).unwrap();

    assert!(rederived.contains("b"));
    assert!(rederived.contains("c"));
    // unrelated should NOT be in rederived
    assert!(!rederived.contains("unrelated"));

    let b = engine.relation("b").unwrap();
    assert_eq!(b.len(), 2);
    assert!(b.contains(&[Value::I32(2)]));
    assert!(b.contains(&[Value::I32(3)]));

    let c = engine.relation("c").unwrap();
    assert_eq!(c.len(), 2);

    // unrelated should still have its original data
    assert_eq!(engine.relation("unrelated").unwrap().len(), 1);
}

#[test]
fn test_run_incremental_returns_affected_relations() {
    let input = r#"
            relation src(i32);
            relation derived(i32);
            derived(x) <-- src(x);
        "#;
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine.insert("src", vec![Value::I32(1)]).unwrap();
    engine.run().unwrap();

    let rederived = engine.run_incremental(&["src"], &[]).unwrap();
    assert_eq!(rederived, FxHashSet::from_iter(["derived".to_string()]));
}

// ─── Incremental addition (delta-only) tests ─────────────────────

#[test]
fn test_incremental_addition_monotone_preserves_old_and_adds_new() {
    // Monotone transitive closure: adding edges should preserve old paths
    // and derive only new ones via delta-only evaluation.
    let input = r#"
            relation edge(i32, i32);
            relation path(i32, i32);
            path(x, y) <-- edge(x, y);
            path(x, z) <-- edge(x, y), path(y, z);
        "#;
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine
        .insert("edge", vec![Value::I32(1), Value::I32(2)])
        .unwrap();
    engine
        .insert("edge", vec![Value::I32(2), Value::I32(3)])
        .unwrap();
    engine.run().unwrap();
    assert_eq!(engine.relation("path").unwrap().len(), 3); // (1,2), (2,3), (1,3)

    // Add a new edge — old paths should be preserved, new ones derived
    engine
        .insert("edge", vec![Value::I32(3), Value::I32(4)])
        .unwrap();
    engine.run_incremental(&["edge"], &[]).unwrap();

    let path = engine.relation("path").unwrap();
    // Old: (1,2), (2,3), (1,3)
    // New: (3,4), (2,4), (1,4)
    assert_eq!(path.len(), 6);
    assert!(path.contains(&[Value::I32(1), Value::I32(2)]));
    assert!(path.contains(&[Value::I32(2), Value::I32(3)]));
    assert!(path.contains(&[Value::I32(1), Value::I32(3)]));
    assert!(path.contains(&[Value::I32(3), Value::I32(4)]));
    assert!(path.contains(&[Value::I32(2), Value::I32(4)]));
    assert!(path.contains(&[Value::I32(1), Value::I32(4)]));
}

#[test]
fn test_incremental_addition_negation_clears_and_rederives() {
    // Non-monotone SCC (contains negation) should clear and re-derive.
    let input = r#"
            relation node(i32);
            relation excluded(i32);
            relation included(i32);
            included(x) <-- node(x), !excluded(x);
        "#;
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine.insert("node", vec![Value::I32(1)]).unwrap();
    engine.insert("node", vec![Value::I32(2)]).unwrap();
    engine.insert("node", vec![Value::I32(3)]).unwrap();
    engine.run().unwrap();
    assert_eq!(engine.relation("included").unwrap().len(), 3);

    // Add an exclusion — negation SCC must re-derive from scratch
    engine.insert("excluded", vec![Value::I32(2)]).unwrap();
    engine.run_incremental(&["excluded"], &[]).unwrap();

    let included = engine.relation("included").unwrap();
    assert_eq!(included.len(), 2);
    assert!(included.contains(&[Value::I32(1)]));
    assert!(included.contains(&[Value::I32(3)]));
    assert!(!included.contains(&[Value::I32(2)]));
}

#[test]
fn test_incremental_monotone_feeds_nonmonotone() {
    // Monotone SCC A feeds non-monotone SCC B.
    // A should use delta-only; B should clear and re-derive.
    let input = r#"
            relation raw(i32);
            relation derived(i32);
            relation excluded(i32);
            relation filtered(i32);
            derived(x) <-- raw(x);
            filtered(x) <-- derived(x), !excluded(x);
        "#;
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine.insert("raw", vec![Value::I32(1)]).unwrap();
    engine.insert("raw", vec![Value::I32(2)]).unwrap();
    engine.insert("excluded", vec![Value::I32(2)]).unwrap();
    engine.run().unwrap();

    let filtered = engine.relation("filtered").unwrap();
    assert_eq!(filtered.len(), 1);
    assert!(filtered.contains(&[Value::I32(1)]));

    // Add more raw data — derived uses delta, filtered re-derives
    engine.insert("raw", vec![Value::I32(3)]).unwrap();
    engine.run_incremental(&["raw"], &[]).unwrap();

    let derived = engine.relation("derived").unwrap();
    assert_eq!(derived.len(), 3);

    let filtered = engine.relation("filtered").unwrap();
    assert_eq!(filtered.len(), 2);
    assert!(filtered.contains(&[Value::I32(1)]));
    assert!(filtered.contains(&[Value::I32(3)]));
}

#[test]
fn test_incremental_monotone_downstream_of_nonmonotone_falls_back() {
    // Non-monotone SCC clears relation R, monotone SCC downstream reads R.
    // The downstream monotone SCC should fall back to full eval.
    let input = r#"
            relation node(i32);
            relation excluded(i32);
            relation kept(i32);
            relation doubled(i32);
            kept(x) <-- node(x), !excluded(x);
            doubled(x) <-- kept(x);
        "#;
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine.insert("node", vec![Value::I32(1)]).unwrap();
    engine.insert("node", vec![Value::I32(2)]).unwrap();
    engine.insert("node", vec![Value::I32(3)]).unwrap();
    engine.run().unwrap();
    assert_eq!(engine.relation("doubled").unwrap().len(), 3);

    // Exclude node 2 — kept clears (non-monotone), doubled must also re-derive
    engine.insert("excluded", vec![Value::I32(2)]).unwrap();
    engine.run_incremental(&["excluded"], &[]).unwrap();

    let kept = engine.relation("kept").unwrap();
    assert_eq!(kept.len(), 2);
    let doubled = engine.relation("doubled").unwrap();
    assert_eq!(doubled.len(), 2);
    assert!(doubled.contains(&[Value::I32(1)]));
    assert!(doubled.contains(&[Value::I32(3)]));
    assert!(!doubled.contains(&[Value::I32(2)]));
}

#[test]
fn test_incremental_addition_no_change_is_noop() {
    // If no new deltas exist in a monotone SCC, run_stratum_incremental
    // should return immediately.
    let input = r#"
            relation src(i32);
            relation dst(i32);
            dst(x) <-- src(x);
        "#;
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    let program = Program::from_ast(ast).expect("lowering should succeed");
    let mut engine = Engine::new(program);
    engine.insert("src", vec![Value::I32(1)]).unwrap();
    engine.run().unwrap();
    assert_eq!(engine.relation("dst").unwrap().len(), 1);

    // Insert same fact again (deduplication means no actual delta)
    engine.insert("src", vec![Value::I32(1)]).unwrap();
    engine.run_incremental(&["src"], &[]).unwrap();

    // Should still have exactly 1 tuple
    assert_eq!(engine.relation("dst").unwrap().len(), 1);
}
