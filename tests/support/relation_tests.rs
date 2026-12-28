use super::relation::*;

use crate::eval::value::Value;

#[test]
fn test_insert_and_contains() {
    let mut rel = RelationStorage::new(2);
    let tuple = vec![Value::I32(1), Value::I32(2)];

    assert!(rel.insert(tuple.clone()));
    assert!(!rel.insert(tuple.clone())); // duplicate
    assert!(rel.contains(&tuple));
    assert_eq!(rel.len(), 1);
}

#[test]
fn test_delta_and_advance() {
    let mut rel = RelationStorage::new(1);

    rel.insert(vec![Value::I32(1)]);
    rel.insert(vec![Value::I32(2)]);

    assert!(rel.has_delta());
    assert_eq!(rel.delta.len(), 2);
    assert_eq!(rel.recent.len(), 0);

    rel.advance();

    assert!(!rel.has_delta());
    assert_eq!(rel.delta.len(), 0);
    assert_eq!(rel.recent.len(), 2);

    // Insert more
    rel.insert(vec![Value::I32(3)]);
    rel.advance();

    assert_eq!(rel.recent.len(), 1);
    assert_eq!(rel.len(), 3);
}

#[test]
fn test_lattice_insert_merge() {
    let mut rel = RelationStorage::with_lattice(2, true);

    // First insert: key=1, lattice=10
    assert!(rel.insert(vec![Value::I32(1), Value::I32(10)]));
    assert_eq!(rel.len(), 1);

    // Same key, smaller value: no change (join = max for i32)
    assert!(!rel.insert(vec![Value::I32(1), Value::I32(5)]));
    assert_eq!(rel.len(), 1);

    // Same key, larger value: merge takes max
    assert!(rel.insert(vec![Value::I32(1), Value::I32(20)]));
    assert_eq!(rel.len(), 1);
    assert!(rel.contains(&[Value::I32(1), Value::I32(20)]));

    // Different key: new tuple
    assert!(rel.insert(vec![Value::I32(2), Value::I32(15)]));
    assert_eq!(rel.len(), 2);
}

#[test]
fn test_lattice_dual_merge() {
    let mut rel = RelationStorage::with_lattice(2, true);

    // Dual join = min of inner values
    rel.insert(vec![Value::I32(1), Value::Dual(Box::new(Value::I32(10)))]);
    assert_eq!(rel.len(), 1);

    // Smaller inner value wins for Dual
    assert!(rel.insert(vec![Value::I32(1), Value::Dual(Box::new(Value::I32(5)))]));
    assert!(rel.contains(&[Value::I32(1), Value::Dual(Box::new(Value::I32(5)))]));

    // Larger inner value: no change
    assert!(!rel.insert(vec![Value::I32(1), Value::Dual(Box::new(Value::I32(20)))]));
    assert!(rel.contains(&[Value::I32(1), Value::Dual(Box::new(Value::I32(5)))]));
}

#[test]
fn test_dedup_with_mixed_types() {
    let mut rel = RelationStorage::new(2);

    // Pure i32 inserts
    assert!(rel.insert(vec![Value::I32(1), Value::I32(2)]));
    assert!(!rel.insert(vec![Value::I32(1), Value::I32(2)])); // duplicate
    assert_eq!(rel.len(), 1);

    // Contains works
    assert!(rel.contains(&[Value::I32(1), Value::I32(2)]));
    assert!(!rel.contains(&[Value::I32(3), Value::I32(4)]));

    // Mixed types work seamlessly
    assert!(rel.insert(vec![Value::I32(5), Value::string("hello")]));
    assert_eq!(rel.len(), 2);

    // Dedup still works for both
    assert!(!rel.insert(vec![Value::I32(1), Value::I32(2)]));
    assert!(!rel.insert(vec![Value::I32(5), Value::string("hello")]));
    assert_eq!(rel.len(), 2);

    // Contains works for both
    assert!(rel.contains(&[Value::I32(1), Value::I32(2)]));
    assert!(rel.contains(&[Value::I32(5), Value::string("hello")]));
}

#[test]
fn test_index_lookup() {
    let mut rel = RelationStorage::new(2);
    rel.insert(vec![Value::I32(1), Value::I32(10)]);
    rel.insert(vec![Value::I32(1), Value::I32(20)]);
    rel.insert(vec![Value::I32(2), Value::I32(30)]);

    // Lookup col 0 = 1 → should return 2 tuple indices
    let matches = rel.lookup(0, &Value::I32(1));
    assert_eq!(matches.len(), 2);

    // Lookup col 0 = 2 → should return 1 tuple index
    let matches = rel.lookup(0, &Value::I32(2));
    assert_eq!(matches.len(), 1);

    // Lookup col 1 = 10 → should return 1 tuple index
    let matches = rel.lookup(1, &Value::I32(10));
    assert_eq!(matches.len(), 1);

    // Lookup col 0 = 99 → should return 0
    let matches = rel.lookup(0, &Value::I32(99));
    assert_eq!(matches.len(), 0);
}

#[test]
fn test_zero_arity() {
    let mut rel = RelationStorage::new(0);
    assert!(rel.insert(vec![]));
    assert!(!rel.insert(vec![])); // duplicate
    assert_eq!(rel.len(), 1);
    assert!(rel.contains(&[]));
}

#[test]
fn test_relation_new_auto_generic() {
    // Lattice → always generic
    let rel = Relation::new_auto(2, true, &[Some("i32".into()), Some("i32".into())]);
    assert!(!rel.is_packed());
}

#[test]
fn test_relation_new_auto_unknown_types() {
    // Unknown column type → generic
    let rel = Relation::new_auto(2, false, &[Some("i32".into()), None]);
    assert!(!rel.is_packed());
}

#[cfg(feature = "specialized")]
#[test]
fn test_relation_new_auto_packed() {
    let rel = Relation::new_auto(2, false, &[Some("i32".into()), Some("i32".into())]);
    assert!(rel.is_packed());
}

#[cfg(feature = "specialized")]
#[test]
fn test_relation_packed_downgrade() {
    // Create packed relation, insert non-packable value → downgrades to generic
    let mut rel = Relation::new_auto(2, false, &[Some("i32".into()), Some("i32".into())]);
    assert!(rel.is_packed());

    // Normal packed insert
    assert!(rel.insert(vec![Value::I32(1), Value::I32(2)]));
    assert!(rel.is_packed());

    // Insert non-packable value → triggers downgrade
    assert!(rel.insert(vec![Value::I32(3), Value::string("oops")]));
    assert!(!rel.is_packed());

    // All data preserved after downgrade
    assert_eq!(rel.len(), 2);
    assert!(rel.contains(&[Value::I32(1), Value::I32(2)]));
    assert!(rel.contains(&[Value::I32(3), Value::string("oops")]));
}

#[cfg(feature = "specialized")]
#[test]
fn test_relation_packed_via_enum() {
    // Verify the Relation enum delegates correctly to packed storage
    let mut rel = Relation::new_auto(2, false, &[Some("i32".into()), Some("i32".into())]);
    assert!(rel.is_packed());

    rel.insert(vec![Value::I32(1), Value::I32(10)]);
    rel.insert(vec![Value::I32(1), Value::I32(20)]);
    rel.insert(vec![Value::I32(2), Value::I32(30)]);
    assert_eq!(rel.len(), 3);

    // Index lookup through enum
    assert_eq!(rel.lookup(0, &Value::I32(1)).len(), 2);
    assert_eq!(rel.lookup(0, &Value::I32(2)).len(), 1);

    // Delta/advance through enum
    assert!(rel.has_delta());
    assert!(rel.advance());
    assert!(!rel.has_delta());
    assert_eq!(rel.lookup_recent(0, &Value::I32(1)).len(), 2);

    // Iter through enum
    let count = rel.iter_full().count();
    assert_eq!(count, 3);
}
