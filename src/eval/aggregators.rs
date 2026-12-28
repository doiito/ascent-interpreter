//! Built-in aggregators for the interpreter.
//!
//! Aggregators consume an iterator of bound-variable slices and return
//! zero or more result tuples. Percentiles require one reference per matching row.

use crate::eval::value::Value;

/// Result of an aggregation: zero or more result tuples.
pub type AggResult = Vec<Vec<Value>>;

/// The parameter is validated once during rule compilation. Selection uses
/// Ascent's zero-based floor(n * p / 100) rank, without sorting the whole group.
pub(super) fn apply_compiled<'a>(
    agg: &super::compiled::CAggregation,
    values: impl Iterator<Item = &'a [Value]>,
) -> AggResult {
    let Some(p) = agg.percentile else {
        return apply_aggregator(&agg.aggregator_name, values);
    };
    let mut rows: Vec<_> = values.filter_map(|tuple| tuple.first()).collect();
    let Some(&first) = rows.first() else {
        return vec![];
    };
    if rows.iter().any(|value| first.try_cmp(value).is_none()) {
        return vec![];
    }
    let index = ((rows.len() as f64 * p / 100.0) as usize).min(rows.len() - 1);
    let (_, value, _) = rows.select_nth_unstable_by(index, |a, b| {
        a.try_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
    });
    vec![vec![(**value).clone()]]
}

/// Apply a named aggregator to a stream of bound-variable tuples.
///
/// Unknown aggregator names produce an empty result (no tuples) and emit a
/// warning to stderr. The return type is `AggResult` (not `Result`) so callers
/// cannot distinguish "unknown aggregator" from "aggregator matched zero tuples"
/// at the type level.
pub fn apply_aggregator<'a>(name: &str, values: impl Iterator<Item = &'a [Value]>) -> AggResult {
    match name {
        "min" => agg_min(values),
        "max" => agg_max(values),
        "sum" => agg_sum(values),
        "count" => agg_count(values),
        "mean" => agg_mean(values),
        "not" => agg_not(values),
        _ => {
            eprintln!("warning: unknown aggregator '{name}', producing no results");
            vec![]
        }
    }
}

/// `min(x)` - returns the minimum value.
fn agg_min<'a>(values: impl Iterator<Item = &'a [Value]>) -> AggResult {
    let mut min_val: Option<&Value> = None;
    for tuple in values {
        if let Some(val) = tuple.first() {
            if let Some(current_min) = min_val {
                if val.try_cmp(current_min).is_some_and(|o| o.is_lt()) {
                    min_val = Some(val);
                }
            } else {
                min_val = Some(val);
            }
        }
    }

    min_val.map(|v| vec![vec![v.clone()]]).unwrap_or_default()
}

/// `max(x)` - returns the maximum value.
fn agg_max<'a>(values: impl Iterator<Item = &'a [Value]>) -> AggResult {
    let mut max_val: Option<&Value> = None;
    for tuple in values {
        if let Some(val) = tuple.first() {
            if let Some(current_max) = max_val {
                if val.try_cmp(current_max).is_some_and(|o| o.is_gt()) {
                    max_val = Some(val);
                }
            } else {
                max_val = Some(val);
            }
        }
    }

    max_val.map(|v| vec![vec![v.clone()]]).unwrap_or_default()
}

/// `sum(x)` - returns the sum of values.
fn agg_sum<'a>(values: impl Iterator<Item = &'a [Value]>) -> AggResult {
    let mut acc: Option<Value> = None;
    for tuple in values {
        if let Some(val) = tuple.first() {
            acc = Some(match acc {
                Some(a) => a.add(val).unwrap_or(a),
                None => val.clone(),
            });
        }
    }

    acc.map(|v| vec![vec![v]]).unwrap_or_default()
}

/// `count()` - returns the number of tuples.
fn agg_count(values: impl Iterator<Item = impl Sized>) -> AggResult {
    vec![vec![Value::I64(values.count() as i64)]]
}

/// `mean(x)` - returns the average of numeric values.
///
/// Returns `Value::I64` when all inputs are integers and the mean is exact,
/// `Value::F64` when any input is a float or the integer mean has a remainder.
/// Non-numeric values are counted but contribute zero to the sum.
fn agg_mean<'a>(values: impl Iterator<Item = &'a [Value]>) -> AggResult {
    let mut count = 0usize;
    let mut int_sum = 0i128;
    let mut has_float = false;
    let mut float_sum = 0.0f64;
    for tuple in values {
        count += 1;
        if let Some(val) = tuple.first() {
            if let Some(n) = val.as_i64() {
                int_sum += i128::from(n);
                float_sum += n as f64;
            } else if let Some(f) = val.as_f64() {
                has_float = true;
                float_sum += f;
            }
        }
    }

    if count == 0 {
        return vec![];
    }

    if has_float {
        vec![vec![Value::F64(crate::eval::value::OrderedFloat(
            float_sum / count as f64,
        ))]]
    } else if int_sum % count as i128 == 0 {
        vec![vec![Value::I64((int_sum / count as i128) as i64)]]
    } else {
        vec![vec![Value::F64(crate::eval::value::OrderedFloat(
            float_sum / count as f64,
        ))]]
    }
}

/// `not()` - negation aggregator. Returns `()` if no matching tuples.
fn agg_not<'a>(mut values: impl Iterator<Item = &'a [Value]>) -> AggResult {
    if values.next().is_none() {
        vec![vec![Value::Unit]]
    } else {
        vec![]
    }
}
