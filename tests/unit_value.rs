use ascent_interpreter::eval::value::*;
use std::{
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
};

use std::collections::hash_map::DefaultHasher;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Point {
    x: i32,
    y: i32,
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({}, {})", self.x, self.y)
    }
}

#[cfg(feature = "field-access")]
#[test]
fn test_tuple_try_cmp() {
    use std::cmp::Ordering;

    // Equal tuples.
    let a = Value::tuple(vec![Value::I32(1), Value::I32(2)]);
    let b = Value::tuple(vec![Value::I32(1), Value::I32(2)]);
    assert_eq!(a.try_cmp(&b), Some(Ordering::Equal));

    // Differ at the first index: that pairwise result decides it.
    let a = Value::tuple(vec![Value::I32(1), Value::I32(9)]);
    let b = Value::tuple(vec![Value::I32(2), Value::I32(0)]);
    assert_eq!(a.try_cmp(&b), Some(Ordering::Less));

    // Differ at the second index (first index equal): lexicographic.
    let a = Value::tuple(vec![Value::I32(1), Value::I32(2)]);
    let b = Value::tuple(vec![Value::I32(1), Value::I32(3)]);
    assert_eq!(a.try_cmp(&b), Some(Ordering::Less));
    assert_eq!(b.try_cmp(&a), Some(Ordering::Greater));

    // Incomparable element (mismatched Custom concrete types) short-circuits
    // to None, even though a later element would otherwise decide it.
    let a = Value::tuple(vec![Value::custom(Point { x: 1, y: 2 }), Value::I32(1)]);
    let b = Value::tuple(vec![Value::custom(42i64), Value::I32(0)]);
    assert_eq!(a.try_cmp(&b), None);

    // Shared prefix, differing lengths: shorter tuple is Less.
    let short = Value::tuple(vec![Value::I32(1)]);
    let long = Value::tuple(vec![Value::I32(1), Value::I32(2)]);
    assert_eq!(short.try_cmp(&long), Some(Ordering::Less));
    assert_eq!(long.try_cmp(&short), Some(Ordering::Greater));

    // lattice_join (max) falls out of try_cmp automatically for tuples.
    let a = Value::tuple(vec![Value::I32(1), Value::I32(5)]);
    let b = Value::tuple(vec![Value::I32(1), Value::I32(9)]);
    assert_eq!(a.lattice_join(&b), Some(b));
}

#[test]
fn test_custom_clone() {
    let v = Value::custom(Point { x: 1, y: 2 });
    let v2 = v.clone();
    assert_eq!(v, v2);
}

#[test]
fn test_custom_eq() {
    let a = Value::custom(Point { x: 1, y: 2 });
    let b = Value::custom(Point { x: 1, y: 2 });
    let c = Value::custom(Point { x: 3, y: 4 });
    assert_eq!(a, b);
    assert_ne!(a, c);
}

#[test]
fn test_custom_eq_different_types() {
    // Different concrete types are never equal
    let a = Value::custom(Point { x: 1, y: 2 });
    let b = Value::custom(42i64);
    assert_ne!(a, b);
}

#[test]
fn test_custom_hash() {
    let a = Value::custom(Point { x: 1, y: 2 });
    let b = Value::custom(Point { x: 1, y: 2 });
    let hash_a = {
        let mut h = DefaultHasher::new();
        a.hash(&mut h);
        h.finish()
    };
    let hash_b = {
        let mut h = DefaultHasher::new();
        b.hash(&mut h);
        h.finish()
    };
    assert_eq!(hash_a, hash_b);
}

#[test]
fn test_custom_debug() {
    let v = Value::custom(Point { x: 1, y: 2 });
    let dbg = format!("{v:?}");
    assert!(dbg.contains("Point"));
    assert!(dbg.contains("1"));
    assert!(dbg.contains("2"));
}

#[test]
fn test_custom_display() {
    let v = Value::custom(Point { x: 1, y: 2 });
    let disp = format!("{v}");
    assert_eq!(disp, "(1, 2)");
}

#[test]
fn test_custom_cmp() {
    let a = Value::custom(Point { x: 1, y: 2 });
    let b = Value::custom(Point { x: 3, y: 4 });
    assert_eq!(a.try_cmp(&b), Some(Ordering::Less));
}

#[test]
fn test_custom_no_arithmetic() {
    let a = Value::custom(Point { x: 1, y: 2 });
    let b = Value::custom(Point { x: 3, y: 4 });
    assert!(a.add(&b).is_none());
    assert!(a.neg().is_none());
    assert!(a.not().is_none());
    assert!(a.abs().is_none());
}

#[test]
fn test_custom_truthy() {
    let v = Value::custom(Point { x: 0, y: 0 });
    assert!(v.is_truthy());
}

#[test]
fn test_custom_cast_to_none() {
    let v = Value::custom(Point { x: 1, y: 2 });
    assert!(v.cast_to("i32").is_none());
}

#[test]
fn test_custom_lattice_join() {
    let a = Value::custom(Point { x: 1, y: 2 });
    let b = Value::custom(Point { x: 3, y: 4 });
    // lattice_join uses try_cmp → max
    let joined = a.lattice_join(&b).unwrap();
    assert_eq!(joined, Value::custom(Point { x: 3, y: 4 }));
}

#[test]
fn test_custom_downcast() {
    let v = Value::custom(Point { x: 1, y: 2 });
    if let Value::Custom(inner) = &v {
        let point = inner.as_any().downcast_ref::<Point>().unwrap();
        assert_eq!(point.x, 1);
        assert_eq!(point.y, 2);
    } else {
        panic!("expected Custom");
    }
}
