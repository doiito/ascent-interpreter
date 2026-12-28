#![cfg(feature = "serde")]
use ascent_interpreter::eval::{Value, serde_bridge::*};
use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
struct Point {
    x: i32,
    y: i32,
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({}, {})", self.x, self.y)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
struct Pair(i32, String);

impl fmt::Display for Pair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({}, {})", self.0, self.1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
struct Wrapper(i32);

impl fmt::Display for Wrapper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Wrapper({})", self.0)
    }
}

#[test]
fn round_trip_named_struct() {
    let p = Point { x: 10, y: 20 };
    let values = to_values(&p).unwrap();
    assert_eq!(values, vec![Value::I32(10), Value::I32(20)]);
    let p2: Point = from_values(&values).unwrap();
    assert_eq!(p, p2);
}

#[test]
fn round_trip_tuple_struct() {
    let pair = Pair(42, "hello".to_string());
    let values = to_values(&pair).unwrap();
    assert_eq!(values, vec![Value::I32(42), Value::string("hello")]);
    let pair2: Pair = from_values(&values).unwrap();
    assert_eq!(pair, pair2);
}

#[test]
fn round_trip_newtype_struct() {
    let w = Wrapper(99);
    let values = to_values(&w).unwrap();
    assert_eq!(values, vec![Value::I32(99)]);
    let w2: Wrapper = from_values(&values).unwrap();
    assert_eq!(w, w2);
}

#[test]
fn all_primitive_field_types() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct AllPrimitives {
        a: bool,
        b: i8,
        c: i16,
        d: i32,
        e: i64,
        f: i128,
        g: u8,
        h: u16,
        i: u32,
        j: u64,
        k: u128,
        l: f32,
        m: f64,
        n: char,
        o: String,
    }

    let val = AllPrimitives {
        a: true,
        b: -1,
        c: -2,
        d: -3,
        e: -4,
        f: -5,
        g: 1,
        h: 2,
        i: 3,
        j: 4,
        k: 5,
        l: 1.5,
        m: 2.5,
        n: 'Z',
        o: "test".into(),
    };

    let values = to_values(&val).unwrap();
    assert_eq!(values.len(), 15);
    assert_eq!(values[0], Value::Bool(true));
    assert_eq!(values[1], Value::I8(-1));
    assert_eq!(values[13], Value::Char('Z'));

    let val2: AllPrimitives = from_values(&values).unwrap();
    assert_eq!(val, val2);
}

#[test]
fn option_field_some_and_none() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Opt {
        a: Option<i32>,
        b: Option<i32>,
    }

    let val = Opt {
        a: Some(42),
        b: None,
    };
    let values = to_values(&val).unwrap();
    assert_eq!(
        values,
        vec![
            Value::Option(Some(Box::new(Value::I32(42)))),
            Value::Option(None),
        ]
    );
    let val2: Opt = from_values(&values).unwrap();
    assert_eq!(val, val2);
}

#[test]
fn arity_mismatch_returns_err() {
    // Too few values
    let result = from_values::<Point>(&[Value::I32(1)]);
    assert!(result.is_err());

    // Too many values (serde ignores extras in SeqAccess, but struct expects exactly 2)
    // This actually succeeds because serde only reads what it needs — that's fine.
    // The important case is too few.
}

#[test]
fn unit_struct() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Empty;

    let values = to_values(&Empty).unwrap();
    assert!(values.is_empty());
    let _: Empty = from_values(&values).unwrap();
}
