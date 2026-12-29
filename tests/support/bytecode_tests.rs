use super::bytecode::*;
use super::compiled::{CBinOp, CExpr, CUnOp};
use super::engine::Bindings;
use crate::eval::value::Value;

use crate::eval::engine::VarInterner;

fn make_bindings(interner: &VarInterner, vars: &[(&str, Value)]) -> Bindings {
    let mut bindings = Bindings::new(vars.len());
    for (name, val) in vars {
        let id = interner.intern(name);
        bindings.insert(id, val.clone());
    }
    bindings
}

#[test]
fn test_simple_addition() {
    // x + 1
    let interner = VarInterner::default();
    let x = interner.intern("x");
    let expr = CExpr::Binary(
        CBinOp::Add,
        Box::new(CExpr::Var(x)),
        Box::new(CExpr::Literal(Value::I32(1))),
    );
    let bc = try_compile_to_bytecode(&expr).unwrap();
    let bindings = make_bindings(&interner, &[("x", Value::I32(10))]);
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::I32(11))
    );
}

#[test]
fn test_nested_arithmetic() {
    // (x + 1) * (y - 2)
    let interner = VarInterner::default();
    let x = interner.intern("x");
    let y = interner.intern("y");
    let expr = CExpr::Binary(
        CBinOp::Mul,
        Box::new(CExpr::Binary(
            CBinOp::Add,
            Box::new(CExpr::Var(x)),
            Box::new(CExpr::Literal(Value::I32(1))),
        )),
        Box::new(CExpr::Binary(
            CBinOp::Sub,
            Box::new(CExpr::Var(y)),
            Box::new(CExpr::Literal(Value::I32(2))),
        )),
    );
    let bc = try_compile_to_bytecode(&expr).unwrap();
    let bindings = make_bindings(&interner, &[("x", Value::I32(5)), ("y", Value::I32(10))]);
    // (5 + 1) * (10 - 2) = 6 * 8 = 48
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::I32(48))
    );
}

#[test]
fn test_short_circuit_and() {
    // x > 0 && y > 0
    let interner = VarInterner::default();
    let x = interner.intern("x");
    let y = interner.intern("y");
    let expr = CExpr::Binary(
        CBinOp::And,
        Box::new(CExpr::VarBinLit(CBinOp::Gt, x, Value::I32(0))),
        Box::new(CExpr::VarBinLit(CBinOp::Gt, y, Value::I32(0))),
    );
    let bc = try_compile_to_bytecode(&expr).unwrap();

    // Both true
    let bindings = make_bindings(&interner, &[("x", Value::I32(5)), ("y", Value::I32(3))]);
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::Bool(true))
    );

    // Left false (short-circuit)
    let bindings = make_bindings(&interner, &[("x", Value::I32(-1)), ("y", Value::I32(3))]);
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::Bool(false))
    );

    // Right false
    let bindings = make_bindings(&interner, &[("x", Value::I32(5)), ("y", Value::I32(-1))]);
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::Bool(false))
    );
}

#[test]
fn test_short_circuit_or() {
    // x > 0 || y > 0
    let interner = VarInterner::default();
    let x = interner.intern("x");
    let y = interner.intern("y");
    let expr = CExpr::Binary(
        CBinOp::Or,
        Box::new(CExpr::VarBinLit(CBinOp::Gt, x, Value::I32(0))),
        Box::new(CExpr::VarBinLit(CBinOp::Gt, y, Value::I32(0))),
    );
    let bc = try_compile_to_bytecode(&expr).unwrap();

    // Left true (short-circuit)
    let bindings = make_bindings(&interner, &[("x", Value::I32(5)), ("y", Value::I32(-1))]);
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::Bool(true))
    );

    // Right true
    let bindings = make_bindings(&interner, &[("x", Value::I32(-1)), ("y", Value::I32(3))]);
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::Bool(true))
    );

    // Both false
    let bindings = make_bindings(&interner, &[("x", Value::I32(-1)), ("y", Value::I32(-1))]);
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::Bool(false))
    );
}

#[test]
fn test_unary_neg() {
    // -(x + 1)
    let interner = VarInterner::default();
    let x = interner.intern("x");
    let expr = CExpr::Unary(
        CUnOp::Neg,
        Box::new(CExpr::Binary(
            CBinOp::Add,
            Box::new(CExpr::Var(x)),
            Box::new(CExpr::Literal(Value::I32(1))),
        )),
    );
    let bc = try_compile_to_bytecode(&expr).unwrap();
    let bindings = make_bindings(&interner, &[("x", Value::I32(5))]);
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::I32(-6))
    );
}

#[test]
fn test_not_compiled_for_simple_expr() {
    // Literal, Var, VarBinVar should NOT be bytecoded
    let interner = VarInterner::default();
    let x = interner.intern("x");

    assert!(try_compile_to_bytecode(&CExpr::Literal(Value::I32(42))).is_none());
    assert!(try_compile_to_bytecode(&CExpr::Var(x)).is_none());
    assert!(try_compile_to_bytecode(&CExpr::VarBinVar(CBinOp::Add, x, x)).is_none());
}

#[test]
fn test_constant_dedup() {
    // x + 1 > 1 — the constant 1 should be stored once
    let interner = VarInterner::default();
    let x = interner.intern("x");
    let expr = CExpr::Binary(
        CBinOp::Gt,
        Box::new(CExpr::VarBinLit(CBinOp::Add, x, Value::I32(1))),
        Box::new(CExpr::Literal(Value::I32(1))),
    );
    let bc = try_compile_to_bytecode(&expr).unwrap();
    assert_eq!(bc.constants.len(), 1); // only one constant: 1
}

#[test]
fn test_chained_and() {
    // x > 0 && x < 10 && y > 0
    let interner = VarInterner::default();
    let x = interner.intern("x");
    let y = interner.intern("y");
    let expr = CExpr::Binary(
        CBinOp::And,
        Box::new(CExpr::Binary(
            CBinOp::And,
            Box::new(CExpr::VarBinLit(CBinOp::Gt, x, Value::I32(0))),
            Box::new(CExpr::VarBinLit(CBinOp::Lt, x, Value::I32(10))),
        )),
        Box::new(CExpr::VarBinLit(CBinOp::Gt, y, Value::I32(0))),
    );
    let bc = try_compile_to_bytecode(&expr).unwrap();

    let bindings = make_bindings(&interner, &[("x", Value::I32(5)), ("y", Value::I32(3))]);
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::Bool(true))
    );

    // x out of range
    let bindings = make_bindings(&interner, &[("x", Value::I32(15)), ("y", Value::I32(3))]);
    assert_eq!(
        eval_bytecode(&bc, &bindings, false).unwrap(),
        Some(Value::Bool(false))
    );
}

#[test]
fn test_unsupported_falls_back() {
    // Call expression — should return None
    let expr = CExpr::Call("foo".to_string(), vec![CExpr::Literal(Value::I32(1))]);
    assert!(try_compile_to_bytecode(&expr).is_none());

    // Binary with a Call child — should return None
    let interner = VarInterner::default();
    let x = interner.intern("x");
    let expr = CExpr::Binary(
        CBinOp::Add,
        Box::new(CExpr::Var(x)),
        Box::new(CExpr::Call("foo".to_string(), vec![])),
    );
    assert!(try_compile_to_bytecode(&expr).is_none());
}
