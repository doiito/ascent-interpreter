use ascent_interpreter::eval::{Value, aggregators::*};

#[test]
fn test_min() {
    let values: Vec<Vec<Value>> = vec![
        vec![Value::I32(3)],
        vec![Value::I32(1)],
        vec![Value::I32(2)],
    ];
    let result = apply_aggregator("min", values.iter().map(|v| v.as_slice()));
    assert_eq!(result, vec![vec![Value::I32(1)]]);
}

#[test]
fn test_min_empty() {
    let values: Vec<Vec<Value>> = vec![];
    let result = apply_aggregator("min", values.iter().map(|v| v.as_slice()));
    assert!(result.is_empty());
}

#[test]
fn test_max() {
    let values: Vec<Vec<Value>> = vec![
        vec![Value::I32(3)],
        vec![Value::I32(1)],
        vec![Value::I32(2)],
    ];
    let result = apply_aggregator("max", values.iter().map(|v| v.as_slice()));
    assert_eq!(result, vec![vec![Value::I32(3)]]);
}

#[test]
fn test_sum() {
    let values: Vec<Vec<Value>> = vec![
        vec![Value::I32(1)],
        vec![Value::I32(2)],
        vec![Value::I32(3)],
    ];
    let result = apply_aggregator("sum", values.iter().map(|v| v.as_slice()));
    assert_eq!(result, vec![vec![Value::I32(6)]]);
}

#[test]
fn test_count() {
    let values: Vec<Vec<Value>> = vec![
        vec![Value::I32(10)],
        vec![Value::I32(20)],
        vec![Value::I32(30)],
    ];
    let result = apply_aggregator("count", values.iter().map(|v| v.as_slice()));
    assert_eq!(result, vec![vec![Value::I64(3)]]);
}

#[test]
fn test_count_empty() {
    let values: Vec<Vec<Value>> = vec![];
    let result = apply_aggregator("count", values.iter().map(|v| v.as_slice()));
    assert_eq!(result, vec![vec![Value::I64(0)]]);
}

#[test]
fn test_mean_exact_int() {
    let values: Vec<Vec<Value>> = vec![
        vec![Value::I32(2)],
        vec![Value::I32(4)],
        vec![Value::I32(6)],
    ];
    let result = apply_aggregator("mean", values.iter().map(|v| v.as_slice()));
    assert_eq!(result, vec![vec![Value::I64(4)]]);
}

#[test]
fn test_mean_inexact_int() {
    let values: Vec<Vec<Value>> = vec![vec![Value::I32(1)], vec![Value::I32(2)]];
    let result = apply_aggregator("mean", values.iter().map(|v| v.as_slice()));
    assert_eq!(result.len(), 1);
    if let Value::F64(ascent_interpreter::eval::value::OrderedFloat(v)) = result[0][0] {
        assert!((v - 1.5).abs() < f64::EPSILON);
    } else {
        panic!("expected f64 for inexact integer mean");
    }
}

#[test]
fn test_mean_with_floats() {
    let values: Vec<Vec<Value>> = vec![
        vec![Value::I32(2)],
        vec![Value::F64(ascent_interpreter::eval::value::OrderedFloat(
            4.0,
        ))],
        vec![Value::I32(6)],
    ];
    let result = apply_aggregator("mean", values.iter().map(|v| v.as_slice()));
    assert_eq!(result.len(), 1);
    if let Value::F64(ascent_interpreter::eval::value::OrderedFloat(v)) = result[0][0] {
        assert!((v - 4.0).abs() < f64::EPSILON);
    } else {
        panic!("expected f64 when floats are present");
    }
}

#[test]
fn test_not_empty() {
    let values: Vec<Vec<Value>> = vec![];
    let result = apply_aggregator("not", values.iter().map(|v| v.as_slice()));
    assert_eq!(result, vec![vec![Value::Unit]]);
}

#[test]
fn test_not_nonempty() {
    let values: Vec<Vec<Value>> = vec![vec![Value::I32(1)]];
    let result = apply_aggregator("not", values.iter().map(|v| v.as_slice()));
    assert!(result.is_empty());
}
