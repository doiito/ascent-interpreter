//! Regression coverage for repeated execution, aggregation and diagnostics.
use ascent_interpreter::eval::{Engine, EvalError, ExecutionPath, Value};
use ascent_interpreter::ir::Program;

fn program(src: &str) -> Program {
    Program::from_ast(syn::parse_str(src).unwrap()).unwrap()
}

const COPY: &str = "relation a(i32); relation b(i32); b(x) <-- a(x);";

#[test]
fn profiles_reset_and_record_real_interpreter_work() {
    let mut engine = Engine::new(program(COPY));
    assert!(engine.execution_profile().is_none());
    engine.insert("a", vec![Value::I32(1)]).unwrap();
    engine.set_profiling(true);
    engine.run().unwrap();
    let profile = engine.execution_profile().unwrap();
    assert!(!profile.reused_plan);
    let layer = &profile.strata[0];
    assert_eq!(layer.path, ExecutionPath::Interpreter);
    assert!(!layer.failed);
    let timing = layer.rules[0].timing.as_ref().unwrap();
    assert!(timing.attempts >= 1);
    assert!(layer.elapsed >= timing.elapsed);
    engine.insert("a", vec![Value::I32(2)]).unwrap();
    engine.run_incremental(&["a"], &[]).unwrap();
    let profile = engine.execution_profile().unwrap();
    assert!(profile.reused_plan);
    assert_eq!(profile.strata.len(), 1);
    assert_eq!(profile.strata[0].path, ExecutionPath::Delta);
    engine.run_incremental(&[], &[]).unwrap();
    assert!(engine.execution_profile().unwrap().strata.is_empty());
    engine.set_profiling(false);
    engine.run().unwrap();
    assert!(engine.execution_profile().is_none());
}

#[test]
fn plan_reuse_invalidates_on_program_change() {
    let mut engine = Engine::new(program(COPY));
    engine.set_profiling(true);
    engine.insert("a", vec![Value::I32(10)]).unwrap();
    engine.run().unwrap();
    engine.run().unwrap();
    assert!(engine.execution_profile().unwrap().reused_plan);
    engine
        .update_program(program(
            "relation a(i32); relation c(i32); c(y+5) <-- a(y);",
        ))
        .unwrap();
    engine.run().unwrap();
    assert!(!engine.execution_profile().unwrap().reused_plan);
    engine.materialize();
    assert!(engine.relation("c").unwrap().contains(&[Value::I32(15)]));
    engine.set_max_iterations(0);
    engine.insert("a", vec![Value::I32(11)]).unwrap();
    assert!(matches!(
        engine.run(),
        Err(EvalError::IterationLimitExceeded { .. })
    ));
    assert!(engine.execution_profile().unwrap().strata[0].failed);
    engine.set_timeout(Some(std::time::Duration::ZERO));
    assert!(matches!(engine.run(), Err(EvalError::Timeout { .. })));
    assert!(engine.execution_profile().unwrap().strata.is_empty());
}

#[test]
fn unknown_method_is_not_an_aggregate_wildcard() {
    let mut engine = Engine::new(program(
        "relation a(i32); relation b(i32); relation n(i64);
        n(c) <-- a(k), agg c = count() in b(k.no_such_method());",
    ));
    engine.insert("a", vec![Value::I32(1)]).unwrap();
    engine.insert("b", vec![Value::I32(9)]).unwrap();
    assert!(matches!(
        engine.run(),
        Err(EvalError::UnsupportedExpression(_))
    ));
}

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn native_profile_distinguishes_cache_hits() {
    let mut engine = Engine::new(program(COPY));
    engine.enable_jit().unwrap();
    engine.set_profiling(true);
    engine.insert("a", vec![Value::I32(1)]).unwrap();
    for expected in [ExecutionPath::Jit, ExecutionPath::CachedJit] {
        engine.run().unwrap();
        let layer = &engine.execution_profile().unwrap().strata[0];
        assert_eq!(layer.path, expected);
        assert!(layer.rules[0].timing.is_none());
        assert!(engine.jit_stats().jit_engaged());
    }
}

use ascent_interpreter::eval::{AggregateMode, OrderedFloat};

#[test]
fn typed_aggregates_match_reference_and_keep_legacy_behavior() {
    use ascent::aggregators::{count, mean, sum};
    let reference = ascent::ascent_run! {
        relation input(i32);
        relation blank(i32);
        relation total(i32);
        relation mean_out(i32);
        relation size(usize);
        input(3), input(9);
        total(s) <-- agg s = sum(x) in blank(x);
        mean_out(m as i32) <-- agg m = mean(x) in input(x);
        size(c) <-- agg c = count() in input(_);
    };
    let source = "relation input(i32); relation blank(i32); relation total(i32);
        relation avg(f64); relation size(usize); relation empty(f64);
        input(3),input(9);
        total(s) <-- agg s = sum(x) in blank(x);
        avg(m) <-- agg m = mean(x) in input(x);
        size(n) <-- agg n = count() in input(_);
        empty(m) <-- agg m = mean(x) in blank(x);";
    let mut engine = Engine::with_aggregate_mode(program(source), AggregateMode::Ascent);
    engine.run().unwrap();
    engine.materialize();
    assert!(
        engine
            .relation("total")
            .unwrap()
            .contains(&[Value::I32(reference.total[0].0)])
    );
    assert!(
        engine
            .relation("avg")
            .unwrap()
            .contains(&[Value::F64(OrderedFloat(reference.mean_out[0].0 as f64))])
    );
    assert!(
        engine
            .relation("size")
            .unwrap()
            .contains(&[Value::Usize(reference.size[0].0)])
    );
    assert!(engine.relation("empty").unwrap().is_empty());
    let mut legacy = Engine::new(program(source));
    legacy.run().unwrap();
    legacy.materialize();
    assert!(legacy.relation("total").unwrap().is_empty());
}

#[test]
fn typed_intermediates_and_checked_overflow() {
    let source = "relation a(i32); relation b(i32);
        b(1) <-- agg n = count() in a(_), if n == 2usize;
        b(2) <-- agg m = mean(x) in a(x), if m == 3.0;
        a(2), a(4);";
    let mut engine = Engine::with_aggregate_mode(program(source), AggregateMode::Ascent);
    engine.run().unwrap();
    engine.materialize();
    assert_eq!(engine.relation("b").unwrap().len(), 2);
    let mut overflow = Engine::with_aggregate_mode(
        program("relation a(i32); relation b(i32); b(s) <-- agg s = sum(x) in a(x);"),
        AggregateMode::Ascent,
    );
    overflow.insert("a", vec![Value::I32(i32::MAX)]).unwrap();
    overflow.insert("a", vec![Value::I32(1)]).unwrap();
    assert!(matches!(
        overflow.run(),
        Err(EvalError::InvalidAggregator(_))
    ));
    let mut wrong = Engine::with_aggregate_mode(
        program("relation a(bool); relation b(bool); a(true); b(s) <-- agg s = sum(x) in a(x);"),
        AggregateMode::Ascent,
    );
    assert!(matches!(wrong.run(), Err(EvalError::InvalidAggregator(_))));
    assert_eq!(wrong.relation("a").unwrap().len(), 0);
}

#[test]
fn registered_aggregates_are_scoped_and_recomputed() {
    let source = "relation key(i32); relation a(i32,i32); relation b(i32,i32);
        b(k,m) <-- key(k), agg m = span(x) in a(k,x);";
    let mut engine = Engine::new(program(source));
    let mut other = Engine::new(program(source));
    assert!(matches!(other.run(), Err(EvalError::UnknownAggregator(_))));
    engine
        .register_aggregator("span", "i32", "i32", |values| {
            let mut ints = values.iter().map(|v| v.as_i32().unwrap());
            let Some(first) = ints.next() else {
                return Ok(None);
            };
            let (min, max) = ints.fold((first, first), |(lo, hi), x| (lo.min(x), hi.max(x)));
            Ok(Some(Value::I32(max - min)))
        })
        .unwrap();
    assert!(
        engine
            .register_aggregator("span", "i32", "i32", |_| Ok(None))
            .is_err()
    );
    assert!(
        engine
            .register_aggregator("sum", "i32", "i32", |_| Ok(None))
            .is_err()
    );
    assert!(
        engine
            .register_aggregator("bad name", "i32", "i32", |_| Ok(None))
            .is_err()
    );
    for k in 1..=2 {
        engine.insert("key", vec![Value::I32(k)]).unwrap();
    }
    for v in [5, 10] {
        engine
            .insert("a", vec![Value::I32(1), Value::I32(v)])
            .unwrap();
    }
    engine.run().unwrap();
    engine.materialize();
    assert_eq!(engine.relation("b").unwrap().len(), 1);
    assert!(
        engine
            .relation("b")
            .unwrap()
            .contains(&[Value::I32(1), Value::I32(5)])
    );
    engine
        .insert("a", vec![Value::I32(1), Value::I32(17)])
        .unwrap();
    engine.run_incremental(&["a"], &[]).unwrap();
    engine.materialize();
    assert_eq!(engine.relation("b").unwrap().len(), 1);
    assert!(
        engine
            .relation("b")
            .unwrap()
            .contains(&[Value::I32(1), Value::I32(12)])
    );
    assert!(matches!(other.run(), Err(EvalError::UnknownAggregator(_))));
}

#[test]
fn bad_callbacks_and_signatures_fail_explicitly() {
    let source = "relation a(i32); relation b(i32); a(2); b(v) <-- agg v = host(x) in a(x);";
    let mut engine = Engine::new(program(source));
    engine
        .register_aggregator("host", "u32", "i32", |_| panic!("invalid input"))
        .unwrap();
    assert!(matches!(engine.run(), Err(EvalError::InvalidAggregator(_))));
    assert!(engine.relation("a").unwrap().is_empty());
    let mut engine = Engine::new(program(source));
    engine
        .register_aggregator("host", "i32", "i32", |_| Ok(Some(Value::Bool(true))))
        .unwrap();
    assert!(matches!(engine.run(), Err(EvalError::InvalidAggregator(_))));
    let mut engine = Engine::new(program(source));
    engine
        .register_aggregator("host", "i32", "i32", |_| {
            Err(EvalError::InvalidAggregator("host rejected".into()))
        })
        .unwrap();
    assert!(
        matches!(engine.run(),Err(EvalError::InvalidAggregator(message)) if message=="host rejected")
    );
}

#[test]
fn wildcard_and_expression_filters_preserve_empty_groups() {
    let source =
        "relation a(i32,i32); relation key(i32); relation result(i32,i64); relation none(i32);
        a(1,1),a(2,1),a(2,2); key(1),key(2),key(3);
        result(k,n) <-- key(k), agg n = count() in a(k,_);
        none(k) <-- key(k), !a(k,_);";
    let mut engine = Engine::new(program(source));
    engine.run().unwrap();
    engine.materialize();
    let r = engine.relation("result").unwrap();
    assert_eq!(r.len(), 3);
    for (k, n) in [(1, 1), (2, 2), (3, 0)] {
        assert!(r.contains(&[Value::I32(k), Value::I64(n)]));
    }
    assert!(engine.relation("none").unwrap().contains(&[Value::I32(3)]));
    assert_eq!(engine.relation("none").unwrap().len(), 1);
}

#[cfg(feature = "method-registry")]
#[test]
fn registered_method_filters_aggregate_inputs() {
    use ascent_interpreter::eval::MethodReceiverKind;
    let mut engine = Engine::new(program(
        "relation a(i32); relation b(i32); relation n(i64);
        a(2); b(2),b(4),b(6); n(c) <-- a(k), agg c = count() in b(k.twice());",
    ));
    engine.register_method(
        MethodReceiverKind::Named("i32".into()),
        "twice",
        |recv, _| recv.as_i32().map(|v| Value::I32(v * 2)),
    );
    engine.run().unwrap();
    engine.materialize();
    assert!(engine.relation("n").unwrap().contains(&[Value::I64(1)]));
}

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn typed_fallback_keeps_adjacent_native_layers() {
    let mut engine = Engine::with_aggregate_mode(
        program(
            "relation a(i32); relation b(i32); relation c(i32);
        b(s) <-- agg s = sum(x) in a(x); c(x+1) <-- b(x);",
        ),
        AggregateMode::Ascent,
    );
    engine.enable_jit().unwrap();
    engine.set_profiling(true);
    engine.run().unwrap();
    engine.materialize();
    assert!(engine.relation("c").unwrap().contains(&[Value::I32(1)]));
    assert_eq!(engine.jit_stats().compiled_strata, 1);
    assert!(
        engine.jit_stats().fallback_strata[0]
            .1
            .contains("typed aggregation")
    );
    let report = engine.execution_profile().unwrap();
    assert_eq!(report.strata[0].path, ExecutionPath::Interpreter);
    assert_eq!(report.strata[1].path, ExecutionPath::Jit);
}

#[test]
fn missing_aggregate_column_is_rejected_before_writes() {
    for source in [
        "relation data(i32); relation totals(i32); data(9);
         totals(n) <-- agg n = sum(missing) in data(value);",
        "relation data(i32); relation totals(i32); data(9);
         totals(n) <-- data(missing), agg n = max(missing) in data(value);",
    ] {
        for mode in [AggregateMode::Legacy, AggregateMode::Ascent] {
            let mut engine = Engine::with_aggregate_mode(program(source), mode);
            assert!(
                matches!(engine.run(), Err(EvalError::InvalidAggregator(msg)) if msg.contains("missing"))
            );
            assert!(engine.relation("data").unwrap().is_empty());
            assert!(engine.relation("totals").unwrap().is_empty());
        }
    }
}
