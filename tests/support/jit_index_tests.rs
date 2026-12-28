#![cfg(feature = "specialized")]
use super::jit_index::*;

/// Walk a linked-list chain starting at `head` in `values`, collecting tuple indices.
fn walk_chain(values: *const u32, head: u32) -> Vec<u32> {
    let mut result = Vec::new();
    let mut cur = head;
    while cur != SENTINEL {
        let tuple_idx = unsafe { *values.add(cur as usize * 2) };
        let next = unsafe { *values.add(cur as usize * 2 + 1) };
        result.push(tuple_idx);
        cur = next;
    }
    result
}

#[test]
fn test_build_and_probe() {
    let pairs = vec![(1u32, 0u32), (2u32, 1u32), (1u32, 2u32), (3u32, 3u32)];
    let idx = JitHashIndex::build(&pairs);

    // Probe key=1 manually
    let cap = (idx.mask as usize) + 1;
    let hash = knuth_hash(1);
    let mut slot = hash & (idx.mask as usize);
    loop {
        let entry = unsafe { &*idx.entries_ptr.add(slot) };
        if entry.key == EMPTY_KEY {
            panic!("key 1 not found");
        }
        if entry.key == 1 {
            let mut found = walk_chain(idx.values_ptr, entry.head);
            found.sort();
            assert_eq!(found, [0, 2]);
            break;
        }
        slot = (slot + 1) & (cap - 1);
    }
}

#[test]
fn test_empty() {
    let idx = JitHashIndex::empty();
    let entry = unsafe { &*idx.entries_ptr };
    assert_eq!(entry.key, EMPTY_KEY);
}

#[test]
fn test_insert_incremental() {
    let mut idx = JitHashIndex::empty();
    idx.insert(1, 0);
    idx.insert(2, 1);
    idx.insert(1, 2);
    idx.insert(3, 3);

    let cap = (idx.mask as usize) + 1;
    let hash = knuth_hash(1);
    let mut slot = hash & (idx.mask as usize);
    loop {
        let entry = unsafe { &*idx.entries_ptr.add(slot) };
        if entry.key == EMPTY_KEY {
            panic!("key 1 not found after incremental insert");
        }
        if entry.key == 1 {
            let mut found = walk_chain(idx.values_ptr, entry.head);
            found.sort();
            assert_eq!(found, [0, 2]);
            break;
        }
        slot = (slot + 1) & (cap - 1);
    }
}

#[test]
fn test_clear_for_rebuild() {
    let mut idx = JitHashIndex::build(&[(1, 0), (2, 1)]);
    idx.clear_for_rebuild();
    assert_eq!(idx.len, 0);
    assert_eq!(idx.values.len(), 0);
    // All entries should be empty.
    for e in &idx.entries {
        assert_eq!(e.key, EMPTY_KEY);
        assert_eq!(e.head, SENTINEL);
    }
}

#[test]
fn test_overflow_key() {
    // EMPTY_KEY = 0xFFFFFFFF = i32 value -1 should be stored in overflow slot.
    let pairs = vec![(EMPTY_KEY, 7u32), (1u32, 0u32), (EMPTY_KEY, 8u32)];
    let idx = JitHashIndex::build(&pairs);
    let cap = (idx.mask as usize) + 1;
    let ovf = unsafe { &*idx.entries_ptr.add(cap) };
    assert_eq!(ovf.key, EMPTY_KEY);
    let mut found = walk_chain(idx.values_ptr, ovf.head);
    found.sort();
    assert_eq!(found, [7, 8]);
}

#[test]
fn test_build_matches_incremental() {
    let pairs: Vec<(u32, u32)> = vec![(5, 0), (3, 1), (5, 2), (7, 3), (3, 4)];

    let built = JitHashIndex::build(&pairs);
    let mut incremental = JitHashIndex::empty();
    for &(k, v) in &pairs {
        incremental.insert(k, v);
    }

    // Both should have same unique key count.
    assert_eq!(built.len, incremental.len);

    // For each unique key, the sets of tuple indices should match.
    let unique_keys: std::collections::BTreeSet<u32> = pairs.iter().map(|&(k, _)| k).collect();
    for key in unique_keys {
        let find_in = |idx: &JitHashIndex| {
            let cap = (idx.mask as usize) + 1;
            let hash = knuth_hash(key);
            let mut slot = hash & (idx.mask as usize);
            loop {
                let entry = unsafe { &*idx.entries_ptr.add(slot) };
                if entry.key == EMPTY_KEY {
                    return vec![];
                }
                if entry.key == key {
                    return walk_chain(idx.values_ptr, entry.head);
                }
                slot = (slot + 1) & (cap - 1);
            }
        };
        let mut b = find_in(&built);
        let mut i = find_in(&incremental);
        b.sort();
        i.sort();
        assert_eq!(b, i, "mismatch for key {key}");
    }
}

#[test]
fn test_rehash_on_insert() {
    // Insert enough unique keys to trigger rehash.
    let mut idx = JitHashIndex::empty();
    for i in 0..32u32 {
        idx.insert(i, i * 10);
    }
    // All 32 keys must be findable.
    for i in 0..32u32 {
        let cap = (idx.mask as usize) + 1;
        let hash = knuth_hash(i);
        let mut slot = hash & (idx.mask as usize);
        let found = loop {
            let entry = unsafe { &*idx.entries_ptr.add(slot) };
            if entry.key == EMPTY_KEY {
                break false;
            }
            if entry.key == i {
                let chain = walk_chain(idx.values_ptr, entry.head);
                break chain.contains(&(i * 10));
            }
            slot = (slot + 1) & (cap - 1);
        };
        assert!(found, "key {i} not found after rehash");
    }
}

#[test]
fn dedup_preserves_membership_on_copy_and_reserve() {
    let mut table = JitDedupTable::new(2);
    for x in 0..40 {
        let tuple = [x, !x];
        assert!(table.insert_if_new(jit_dedup_hash(&tuple), &tuple));
    }
    let mut copy = table.clone();
    assert_ne!(copy.handle.entries, table.handle.entries);
    table.clear();
    #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
    copy.reserve(1024);
    for x in 0..40 {
        let tuple = [x, !x];
        let hash = jit_dedup_hash(&tuple);
        assert!(copy.probe(hash, &tuple));
        assert!(!copy.insert_if_new(hash, &tuple));
        assert!(!table.probe(hash, &tuple));
    }
}
