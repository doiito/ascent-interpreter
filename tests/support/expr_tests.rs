#[cfg(feature = "method-registry")]
use super::engine::TypeRegistry;
use super::engine::{Bindings, VarInterner};
use super::expr::*;
use crate::eval::error::EvalError;
use crate::eval::value::Value;

fn eval(input: &str) -> Value {
    let interner = VarInterner::default();
    let expr: syn::Expr = syn::parse_str(input).unwrap();
    eval_expr(&expr, &Bindings::default(), &interner)
        .unwrap()
        .unwrap()
}

#[test]
fn test_literals() {
    assert_eq!(eval("42"), Value::I32(42));
    assert_eq!(eval("42i64"), Value::I64(42));
    assert_eq!(eval("true"), Value::Bool(true));
    assert_eq!(eval("false"), Value::Bool(false));
    assert_eq!(eval("'a'"), Value::Char('a'));
}

#[test]
fn test_arithmetic() {
    assert_eq!(eval("1 + 2"), Value::I32(3));
    assert_eq!(eval("10 - 3"), Value::I32(7));
    assert_eq!(eval("4 * 5"), Value::I32(20));
    assert_eq!(eval("10 / 3"), Value::I32(3));
    assert_eq!(eval("10 % 3"), Value::I32(1));
}

#[test]
fn test_comparison() {
    assert_eq!(eval("1 == 1"), Value::Bool(true));
    assert_eq!(eval("1 != 2"), Value::Bool(true));
    assert_eq!(eval("1 < 2"), Value::Bool(true));
    assert_eq!(eval("2 > 1"), Value::Bool(true));
    assert_eq!(eval("1 <= 1"), Value::Bool(true));
    assert_eq!(eval("1 >= 2"), Value::Bool(false));
}

#[test]
fn test_logical() {
    assert_eq!(eval("true && false"), Value::Bool(false));
    assert_eq!(eval("true || false"), Value::Bool(true));
    assert_eq!(eval("!true"), Value::Bool(false));
}

#[test]
fn test_variables() {
    let interner = VarInterner::default();
    let mut bindings = Bindings::default();
    bindings.insert(interner.intern("x"), Value::I32(10));
    bindings.insert(interner.intern("y"), Value::I32(20));

    let expr_add: syn::Expr = syn::parse_str("x + y").unwrap();
    assert_eq!(
        eval_expr(&expr_add, &bindings, &interner).unwrap().unwrap(),
        Value::I32(30)
    );
    let expr_mul: syn::Expr = syn::parse_str("x * 2").unwrap();
    assert_eq!(
        eval_expr(&expr_mul, &bindings, &interner).unwrap().unwrap(),
        Value::I32(20)
    );
    let expr_lt: syn::Expr = syn::parse_str("x < y").unwrap();
    assert_eq!(
        eval_expr(&expr_lt, &bindings, &interner).unwrap().unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn test_unary() {
    assert_eq!(eval("-5"), Value::I32(-5));
    assert_eq!(eval("!false"), Value::Bool(true));
}

#[test]
fn test_range() {
    let range = eval("0..10");
    let values = expand_range(&range).unwrap();
    assert_eq!(values.len(), 10);
    assert_eq!(values[0], Value::I32(0));
    assert_eq!(values[9], Value::I32(9));
}

#[test]
fn test_range_inclusive() {
    let range = eval("0..=9");
    let values = expand_range(&range).unwrap();
    assert_eq!(values.len(), 10);
    assert_eq!(values[9], Value::I32(9));
}

#[test]
fn test_tuple() {
    assert_eq!(
        eval("(1, 2, 3)"),
        Value::tuple(vec![Value::I32(1), Value::I32(2), Value::I32(3)])
    );
}

#[test]
fn test_nested_expr() {
    assert_eq!(eval("(1 + 2) * 3"), Value::I32(9));
    assert_eq!(eval("10 % 3 == 1"), Value::Bool(true));
}

#[test]
fn test_cast() {
    assert_eq!(eval("42i64 as i32"), Value::I32(42));
}

/// A genuinely unsupported expression shape (a `match` expression) now
/// surfaces as `EvalError::UnsupportedExpression` instead of silently
/// evaluating to `None`.
#[test]
fn test_unsupported_expression_shape_errors() {
    let interner = VarInterner::default();
    let expr: syn::Expr = syn::parse_str("match 1 { _ => 2 }").unwrap();
    let result = eval_expr(&expr, &Bindings::default(), &interner);
    assert!(matches!(result, Err(EvalError::UnsupportedExpression(_))));
}

#[cfg(feature = "method-registry")]
#[test]
fn test_custom_registered_method_tree_walking() {
    use crate::eval::engine::MethodReceiverKind;

    let interner = VarInterner::default();
    let mut registry = TypeRegistry::new();
    registry.register_method(
        MethodReceiverKind::Named("i32".to_string()),
        "double",
        |recv, _args| recv.as_i32().map(|v| Value::I32(v * 2)),
    );

    let expr: syn::Expr = syn::parse_str("21.double()").unwrap();
    let result = eval_expr_with_registry(&expr, &Bindings::default(), &registry, &interner)
        .unwrap()
        .unwrap();
    assert_eq!(result, Value::I32(42));
}
