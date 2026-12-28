#![cfg(feature = "specialized")]
use super::relation::SourceId;
use super::specialized::*;
use crate::eval::value::{Tuple, Value};

#[test]
fn test_packed_type_roundtrip() {
    let types = [
        (PackedType::I32, Value::I32(42), 42u32),
        (PackedType::I32, Value::I32(-1), u32::MAX),
        (PackedType::U32, Value::U32(100), 100),
        (PackedType::Bool, Value::Bool(true), 1),
        (PackedType::Bool, Value::Bool(false), 0),
    ];
    for (ty, val, expected_raw) in &types {
        let packed = ty.pack(val).unwrap();
        assert_eq!(packed, *expected_raw);
        let unpacked = ty.unpack(packed);
        assert_eq!(&unpacked, val);
    }
}

#[test]
fn test_packed_string_roundtrip() {
    let val = Value::string("hello");
    let pt = PackedType::from_type_name("String").unwrap();
    let packed = pt.pack(&val).unwrap();
    let unpacked = pt.unpack(packed);
    assert_eq!(unpacked, val);
    assert_eq!(format!("{unpacked}"), "hello");
}

/// Helper: unwrap insert result (panics on type mismatch, fine for tests).
fn insert(rel: &mut PackedStorage, tuple: Tuple) -> bool {
    rel.insert(tuple).unwrap()
}

/// Helper: unwrap insert_with_source result.
fn insert_src(rel: &mut PackedStorage, tuple: Tuple, source: SourceId) -> bool {
    rel.try_insert_with_source(tuple, source).unwrap()
}

#[test]
fn test_packed_storage_insert_dedup() {
    let mut rel = PackedStorage::new(vec![PackedType::I32, PackedType::I32]);
    let t1 = vec![Value::I32(1), Value::I32(2)];
    let t2 = vec![Value::I32(3), Value::I32(4)];

    assert!(insert(&mut rel, t1.clone()));
    assert!(!insert(&mut rel, t1.clone())); // duplicate
    assert!(insert(&mut rel, t2.clone()));
    assert_eq!(rel.len(), 2);
    assert!(rel.contains(&t1));
    assert!(rel.contains(&t2));
    assert!(!rel.contains(&[Value::I32(5), Value::I32(6)]));
}

#[test]
fn test_packed_storage_index_lookup() {
    let mut rel = PackedStorage::new(vec![PackedType::I32, PackedType::I32]);
    insert(&mut rel, vec![Value::I32(1), Value::I32(10)]);
    insert(&mut rel, vec![Value::I32(1), Value::I32(20)]);
    insert(&mut rel, vec![Value::I32(2), Value::I32(30)]);

    assert_eq!(rel.lookup(0, &Value::I32(1)).len(), 2);
    assert_eq!(rel.lookup(0, &Value::I32(2)).len(), 1);
    assert_eq!(rel.lookup(1, &Value::I32(10)).len(), 1);
    assert_eq!(rel.lookup(0, &Value::I32(99)).len(), 0);
}

#[test]
fn test_packed_storage_delta_advance() {
    let mut rel = PackedStorage::new(vec![PackedType::I32]);
    insert(&mut rel, vec![Value::I32(1)]);
    insert(&mut rel, vec![Value::I32(2)]);

    assert!(rel.has_delta());
    assert!(rel.advance());
    assert!(!rel.has_delta());
    assert_eq!(rel.recent.len(), 2);

    // Recent lookup works
    assert_eq!(rel.lookup_recent(0, &Value::I32(1)).len(), 1);
    assert_eq!(rel.lookup_recent(0, &Value::I32(2)).len(), 1);

    insert(&mut rel, vec![Value::I32(3)]);
    assert!(rel.advance());
    assert_eq!(rel.recent.len(), 1);
    assert_eq!(rel.len(), 3);
}

#[test]
fn test_packed_storage_retract() {
    let src_a = SourceId(1);
    let src_b = SourceId(2);
    let mut rel = PackedStorage::new(vec![PackedType::I32, PackedType::I32]);
    insert_src(&mut rel, vec![Value::I32(1), Value::I32(2)], src_a);
    insert_src(&mut rel, vec![Value::I32(3), Value::I32(4)], src_b);
    insert_src(&mut rel, vec![Value::I32(5), Value::I32(6)], src_a);
    assert_eq!(rel.len(), 3);

    assert_eq!(rel.retract_source(src_a), 2);
    assert_eq!(rel.len(), 1);
    assert!(rel.contains(&[Value::I32(3), Value::I32(4)]));
    assert!(!rel.contains(&[Value::I32(1), Value::I32(2)]));
}

#[test]
fn test_packed_storage_iter() {
    let mut rel = PackedStorage::new(vec![PackedType::I32, PackedType::I32]);
    insert(&mut rel, vec![Value::I32(1), Value::I32(2)]);
    insert(&mut rel, vec![Value::I32(3), Value::I32(4)]);

    let tuples: Vec<&[Value]> = rel.iter().collect();
    assert_eq!(tuples.len(), 2);
    assert_eq!(tuples[0], &[Value::I32(1), Value::I32(2)]);
    assert_eq!(tuples[1], &[Value::I32(3), Value::I32(4)]);
}

#[test]
fn test_packed_negative_i32() {
    let mut rel = PackedStorage::new(vec![PackedType::I32]);
    insert(&mut rel, vec![Value::I32(-1)]);
    insert(&mut rel, vec![Value::I32(-100)]);
    insert(&mut rel, vec![Value::I32(0)]);

    assert_eq!(rel.len(), 3);
    assert!(rel.contains(&[Value::I32(-1)]));
    assert!(rel.contains(&[Value::I32(-100)]));
    assert!(rel.contains(&[Value::I32(0)]));

    // Verify round-trip through iter
    let vals: Vec<i32> = rel
        .iter()
        .map(|t| {
            if let Value::I32(n) = t[0] {
                n
            } else {
                panic!()
            }
        })
        .collect();
    assert!(vals.contains(&-1));
    assert!(vals.contains(&-100));
    assert!(vals.contains(&0));
}

#[test]
fn test_try_packed_col_types() {
    assert!(try_packed_col_types(&[]).is_none());
    assert!(try_packed_col_types(&[Some("i32".into()), Some("i32".into())]).is_some());
    assert!(try_packed_col_types(&[Some("i32".into()), Some("String".into())]).is_some());
    assert!(try_packed_col_types(&[Some("i32".into()), None]).is_none());
    assert!(try_packed_col_types(&[Some("i32".into()), Some("f64".into())]).is_none());
}
