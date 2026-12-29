//! Cold compilation, cross-stratum transitions and bounded binary joins.
use ascent_interpreter::eval::{Engine, Value};
use ascent_interpreter::ir::Program;

fn engine(src: &str) -> Engine {
    Engine::new(Program::from_ast(syn::parse_str(src).unwrap()).unwrap())
}

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn one_buffer_per_executed_stratum() {
    let mut e = engine(
        "relation edge(i32,i32); relation path(i32,i32);
        path(x,y) <-- edge(x,y); path(x,z) <-- edge(x,y),path(y,z);",
    );
    e.enable_jit().unwrap();
    e.set_profiling(true);
    for x in 0..16 {
        e.insert("edge", vec![Value::I32(x), Value::I32(x + 1)])
            .unwrap();
    }
    for warm in [false, true] {
        e.run().unwrap();
        e.materialize();
        assert_eq!(e.relation("path").unwrap().len(), 136);
        let s = e.jit_stats();
        assert_eq!(s.compiled_strata, 2);
        assert_eq!(s.cache_hits, if warm { 2 } else { 0 });
        assert_eq!(s.emitted_buffers, if warm { 0 } else { 2 });
        assert!(s.timings.is_some());
    }
    e.set_profiling(false);
    e.run().unwrap();
    assert!(e.jit_stats().timings.is_none());
}

#[test]
fn projection_then_inner_probe_survives_retraction() {
    let mut e = engine(
        "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
        b(x,y) <-- a(x,y); c(x,z) <-- a(x,y), b(y,z);",
    );
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    e.enable_jit().unwrap();
    let tag = e.intern_source("batch");
    e.insert("a", vec![Value::I32(1), Value::I32(2)]).unwrap();
    for z in [3, 4, 5] {
        e.insert_with_source("a", vec![Value::I32(2), Value::I32(z)], tag)
            .unwrap();
        if z == 3 {
            e.run().unwrap();
        } else {
            e.run_incremental(&[], &["a"]).unwrap();
        }
        e.materialize();
        let rows = e.relation("c").unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows.contains(&[Value::I32(1), Value::I32(z)]));
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        assert_eq!(e.jit_stats().compiled_strata, 2);
        assert_eq!(e.retract_source(tag), 1);
    }
}

const JOIN: &str = "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
    c(x,z) <-- a(x,y), b(y,z);";

fn pairs(e: &Engine) -> Vec<Vec<Value>> {
    e.relation("c")
        .unwrap()
        .iter()
        .map(|r| r.to_vec())
        .collect()
}

#[test]
fn parallel_join_preserves_order_and_limits() {
    let mut expected = Vec::new();
    for n in [0, 1, 2, 4] {
        let mut e = engine(JOIN);
        e.set_compact_joins(n != 0);
        if n > 0 {
            e.set_join_workers(n).unwrap();
        }
        for i in 0..4096 {
            e.insert("a", vec![Value::I32(i), Value::I32(i % 64)])
                .unwrap();
        }
        for i in 0..128 {
            e.insert("b", vec![Value::I32(i % 64), Value::I32(i)])
                .unwrap();
        }
        e.run().unwrap();
        e.materialize();
        assert_eq!(e.join_stats().peak_workers, n);
        assert_eq!(e.join_stats().parallel_evaluations, usize::from(n > 1));
        assert_eq!(e.relation("c").unwrap().len(), 8192);
        if n == 0 {
            expected = pairs(&e);
        } else {
            assert_eq!(pairs(&e), expected);
        }
    }
}

#[test]
fn sparse_keys_reverse_columns_and_retractions() {
    let mut e = engine(
        "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
        c(z,x) <-- a(y,x),b(z,y);",
    );
    let tag = e.intern_source("left");
    for key in [i32::MIN, -1, i32::MAX] {
        e.insert_with_source("a", vec![Value::I32(key), Value::I32(key)], tag)
            .unwrap();
        e.insert("b", vec![Value::I32(5), Value::I32(key)]).unwrap();
    }
    e.run().unwrap();
    e.materialize();
    assert_eq!(e.join_stats().sparse_indices, 1);
    assert_eq!(pairs(&e).len(), 3);
    assert_eq!(e.retract_source(tag), 3);
    e.run_incremental(&[], &["a"]).unwrap();
    e.materialize();
    assert!(pairs(&e).is_empty());
    e.insert("a", vec![Value::I32(-1), Value::I32(41)]).unwrap();
    e.run_incremental(&["a"], &[]).unwrap();
    e.materialize();
    assert_eq!(pairs(&e), vec![vec![Value::I32(5), Value::I32(41)]]);
}

#[test]
fn worker_configuration_timeout_and_generic_fallback() {
    use ascent_interpreter::eval::EvalError;
    let mut e = engine(
        "relation a(i32,i32);relation b(i32,i32);relation c(i32,i32);
         a(1,2); b(2,3); c(x,z+1) <-- a(x,y),b(y,z);",
    );
    for n in [0, 33, usize::MAX] {
        assert!(matches!(
            e.set_join_workers(n),
            Err(EvalError::JoinWorker(_))
        ));
    }
    e.set_join_workers(4).unwrap();
    e.set_timeout(Some(std::time::Duration::ZERO));
    assert!(matches!(e.run(), Err(EvalError::Timeout { .. })));
    assert_eq!(e.join_stats().evaluations, 0);
    e.set_timeout(None);
    e.run().unwrap();
    e.materialize();
    assert_eq!(e.join_stats().evaluations, 0);
    assert_eq!(pairs(&e), vec![vec![Value::I32(1), Value::I32(4)]]);
}

#[test]
fn compact_membership_matches_generic_with_signed_conditions() {
    let src = "relation a(i32,i32); relation c(i32,i32,i32);
        c(x,y,z) <-- a(x,y),a(y,z),a(x,z),if x<y,if y<z;";
    let mut outputs = Vec::new();
    for compact in [false, true] {
        let mut e = engine(src);
        e.set_compact_joins(compact);
        for i in -8..8 {
            for j in -8..8 {
                if (i * 9 + j) % 5 != 0 {
                    e.insert("a", vec![Value::I32(i), Value::I32(j)]).unwrap();
                }
            }
        }
        e.run().unwrap();
        e.materialize();
        assert_eq!(e.join_stats().evaluations > 0, compact);
        outputs.push(pairs(&e));
    }
    assert!(!outputs[0].is_empty());
    assert_eq!(outputs[0], outputs[1]);
}

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn machine_code_has_priority_and_capacity_rejection_uses_compact_join() {
    use ascent_interpreter::eval::SharedJitCompiler;
    for capacity in [0, 1] {
        let mut e = engine(JOIN);
        e.set_jit_compiler(SharedJitCompiler::with_cache_limit(capacity));
        e.insert("a", vec![Value::I32(1), Value::I32(2)]).unwrap();
        e.insert("b", vec![Value::I32(2), Value::I32(3)]).unwrap();
        e.run().unwrap();
        e.materialize();
        assert_eq!(pairs(&e), vec![vec![Value::I32(1), Value::I32(3)]]);
        assert_eq!(e.jit_stats().compiled_strata, capacity);
        assert_eq!(e.join_stats().evaluations, 1 - capacity);
    }
}

#[test]
fn output_budget_falls_back_before_inserting_candidates() {
    let mut e = engine(
        "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
        c(x,y) <-- a(x,y),b(y,z);",
    );
    for i in 0..513 {
        e.insert("a", vec![Value::I32(i), Value::I32(1)]).unwrap();
        e.insert("b", vec![Value::I32(1), Value::I32(i)]).unwrap();
    }
    e.run().unwrap();
    e.materialize();
    assert_eq!(e.join_stats().capacity_fallbacks, 1);
    assert_eq!(e.join_stats().evaluations, 0);
    assert_eq!(e.relation("c").unwrap().len(), 513);
}

#[test]
fn recursive_join_and_repeated_input_deltas_match_generic() {
    let src = "relation a(i32,i32); relation c(i32,i32);
        c(x,y) <-- a(x,y); c(x,z) <-- c(x,y),c(y,z);";
    let mut outputs = Vec::new();
    for compact in [false, true] {
        let mut e = engine(src);
        e.set_compact_joins(compact);
        for i in 0..24 {
            e.insert("a", vec![Value::I32(i), Value::I32(i + 1)])
                .unwrap();
        }
        e.run().unwrap();
        e.insert("a", vec![Value::I32(24), Value::I32(0)]).unwrap();
        e.run_incremental(&["a"], &[]).unwrap();
        e.materialize();
        assert_eq!(e.relation("c").unwrap().len(), 625);
        outputs.push(pairs(&e));
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn mutually_recursive_heads_drive_each_other() {
    let mut e = engine(
        "relation seed(i32); relation a(i32); relation b(i32);
         a(x) <-- seed(x);
         b(x+1) <-- a(x), if x < 8;
         a(x+1) <-- b(x), if x < 8;",
    );
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    e.enable_jit().unwrap();
    e.insert("seed", vec![Value::I32(0)]).unwrap();
    e.run().unwrap();
    e.materialize();
    for (name, start, len) in [("a", 0, 5), ("b", 1, 4)] {
        let rows = e.relation(name).unwrap();
        assert_eq!(rows.len(), len);
        for value in (start..=8).step_by(2) {
            assert!(rows.contains(&[Value::I32(value)]));
        }
    }
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    assert_eq!(e.jit_stats().compiled_strata, 2);
}

#[test]
fn cleared_recent_indices_are_empty() {
    use ascent_interpreter::eval::Relation;
    let mut rel = Relation::new_auto(2, false, &[Some("i32".into()), Some("i32".into())]);
    rel.insert(vec![Value::I32(5), Value::I32(6)]);
    assert!(rel.advance());
    assert_eq!(rel.lookup_recent(0, &Value::I32(5)), &[0]);
    rel.clear_recent();
    assert!(rel.lookup_recent(0, &Value::I32(5)).is_empty());
    assert!(rel.recent_indices().is_empty());
    assert_eq!(rel.lookup(0, &Value::I32(5)), &[0]);
    rel.insert(vec![Value::I32(5), Value::I32(7)]);
    assert!(rel.advance_peek());
    assert_eq!(rel.lookup_recent(0, &Value::I32(5)), &[1]);
    rel.clear_recent();
    assert!(rel.lookup_recent(1, &Value::I32(7)).is_empty());
    assert!(rel.has_delta());
}

#[test]
fn sparse_schedule_reuses_dependencies_and_revisits_shared_writers() {
    let source = "relation a(i32); relation b(i32); relation c(i32);
          relation both(i32); relation downstream(i32); relation untouched(i32);
          both(x) <-- a(x); both(x) <-- b(x);
          downstream(x) <-- both(x); untouched(x) <-- c(x);";
    let mut e = engine(source);
    e.set_profiling(true);
    let tag = e.intern_source("remove");
    e.insert_with_source("a", vec![Value::I32(1)], tag).unwrap();
    e.insert("b", vec![Value::I32(2)]).unwrap();
    e.insert("c", vec![Value::I32(3)]).unwrap();
    e.run().unwrap();
    assert_eq!(e.retract_source(tag), 1);
    e.insert("b", vec![Value::I32(4)]).unwrap();
    let changed = e.run_incremental(&["b", "b"], &["a"]).unwrap();
    assert_eq!(changed.len(), 2);
    assert!(changed.contains("both") && changed.contains("downstream"));
    let profile = e.execution_profile().unwrap();
    assert!(!profile.reused_dependencies);
    assert_eq!(profile.strata.len(), 3);
    e.materialize();
    assert!(e.relation("untouched").unwrap().contains(&[Value::I32(3)]));
    let out = e.relation("downstream").unwrap();
    assert_eq!(out.len(), 2);
    for i in [2, 4] {
        assert!(out.contains(&[Value::I32(i)]));
    }
    e.insert("a", vec![Value::I32(6)]).unwrap();
    e.run_incremental(&["a"], &[]).unwrap();
    assert!(e.execution_profile().unwrap().reused_dependencies);
    assert_eq!(e.execution_profile().unwrap().strata.len(), 2);
    e.materialize();
    assert_eq!(e.relation("downstream").unwrap().len(), 3);
    e.update_program(
        Program::from_ast(
            syn::parse_str("relation a(i32); relation fresh(i32); fresh(x) <-- a(x);").unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    e.insert("a", vec![Value::I32(9)]).unwrap();
    e.run_incremental(&["a"], &[]).unwrap();
    assert!(!e.execution_profile().unwrap().reused_dependencies);
    e.materialize();
    assert!(e.relation("fresh").unwrap().contains(&[Value::I32(9)]));
}

#[test]
fn recursive_static_side_reuse_is_scoped_to_one_layer() {
    for (rule, right) in [
        ("c(x,z) <-- c(x,y),a(y,z);", true),
        ("c(x,z) <-- a(x,y),c(y,z);", false),
    ] {
        let src = format!(
            "relation a(i32,i32); relation c(i32,i32);
             c(x,y) <-- a(x,y); {rule}"
        );
        let mut outputs = vec![];
        for compact in [false, true] {
            let mut e = engine(&src);
            e.set_compact_joins(compact);
            let tag = e.intern_source("bridge");
            for x in 0..32 {
                if x == 16 {
                    e.insert_with_source("a", vec![Value::I32(x), Value::I32(x + 1)], tag)
                        .unwrap();
                } else {
                    e.insert("a", vec![Value::I32(x), Value::I32(x + 1)])
                        .unwrap();
                }
            }
            e.run().unwrap();
            e.materialize();
            assert_eq!(pairs(&e).len(), 528);
            outputs.push(pairs(&e));
            let stats = e.join_stats();
            // 31 productive passes and a final pass with no new rows.
            assert_eq!(stats.evaluations, if compact { 32 } else { 0 });
            if compact && right {
                assert_eq!(stats.adjacency_builds, 1);
                assert_eq!(stats.adjacency_reuses, 31);
                assert_eq!(stats.snapshot_reuses, 0);
            } else if compact {
                assert_eq!(stats.snapshot_reuses, 31);
                assert_eq!(stats.adjacency_reuses, 0);
            } else {
                assert_eq!(stats.evaluations, 0);
            }
            assert_eq!(e.retract_source(tag), 1);
            e.run_incremental(&[], &["a"]).unwrap();
            e.materialize();
            assert_eq!(e.relation("c").unwrap().len(), 256);
            assert!(
                !e.relation("c")
                    .unwrap()
                    .contains(&[Value::I32(0), Value::I32(32)])
            );
            e.insert("a", vec![Value::I32(16), Value::I32(17)]).unwrap();
            e.run_incremental(&["a"], &[]).unwrap();
            e.materialize();
            assert_eq!(e.relation("c").unwrap().len(), 528);
            assert!(
                e.relation("c")
                    .unwrap()
                    .contains(&[Value::I32(0), Value::I32(32)])
            );
        }
        assert_eq!(outputs[0], outputs[1]);
    }
}

#[test]
fn capacity_fallback_restores_recent_column_before_generic_probe() {
    let mut e = engine(
        "relation a(i32,i32); relation c(i32,i32);
        c(y,y) <-- a(x,y), c(y,z);",
    );
    for i in 0..513 {
        e.insert("a", vec![Value::I32(i), Value::I32(0)]).unwrap();
    }
    e.run().unwrap();
    for i in 1..=513 {
        e.insert("c", vec![Value::I32(0), Value::I32(i)]).unwrap();
    }
    e.run_incremental(&["c"], &[]).unwrap();
    e.materialize();
    assert_eq!(e.join_stats().capacity_fallbacks, 1);
    assert_eq!(e.join_stats().restored_indices, 1);
    assert_eq!(e.relation("c").unwrap().len(), 514);
    assert!(
        e.relation("c")
            .unwrap()
            .contains(&[Value::I32(0), Value::I32(0)])
    );
}

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn native_rebuild_precedes_static_side_reuse() {
    use ascent_interpreter::eval::SharedJitCompiler;
    for limit in [0, 2] {
        let mut e = engine(
            "relation a(i32,i32); relation c(i32,i32);
            c(x,y) <-- a(x,y); c(x,z) <-- c(x,y),a(y,z);",
        );
        e.set_jit_compiler(SharedJitCompiler::with_cache_limit(limit));
        let tag = e.intern_source("edge");
        for x in 0..8 {
            e.insert("a", vec![Value::I32(x), Value::I32(x + 1)])
                .unwrap();
        }
        e.insert_with_source("a", vec![Value::I32(8), Value::I32(9)], tag)
            .unwrap();
        e.run().unwrap();
        e.materialize();
        assert_eq!(e.relation("c").unwrap().len(), 45);
        assert_eq!(e.jit_stats().compiled_strata, limit);
        assert_eq!(e.join_stats().adjacency_reuses > 0, limit == 0);
        assert_eq!(e.retract_source(tag), 1);
        e.run_incremental(&[], &["a"]).unwrap();
        e.materialize();
        assert_eq!(e.relation("c").unwrap().len(), 36);
        assert_eq!(e.jit_stats().compiled_strata, limit);
        assert_eq!(e.jit_stats().cache_hits, limit);
        assert_eq!(e.join_stats().adjacency_reuses > 0, limit == 0);
    }
}

#[test]
fn additions_from_sibling_writers_reach_all_consumers() {
    let source = "relation a(i32); relation b(i32); relation combined(i32);
        relation out(i32); relation copy(i32);
        combined(x) <-- a(x); combined(x) <-- b(x);
        out(x) <-- combined(x); copy(x) <-- combined(x);";
    let mut e = Engine::new(Program::from_ast(syn::parse_str(source).unwrap()).unwrap());
    e.run().unwrap();
    for (a, b) in [(1, 2), (3, 4), (5, 5), (5, 6)] {
        for (name, value) in [("a", a), ("b", b)] {
            e.insert(name, vec![Value::I32(value)]).unwrap();
        }
        e.run_incremental(&["a", "b"], &[]).unwrap();
        e.materialize();
        for name in ["combined", "out", "copy"] {
            let result = e.relation(name).unwrap();
            assert_eq!(result.len(), b as usize, "{name}");
            assert!(!result.has_delta(), "stale delta in {name}");
            for value in 1..=b {
                assert!(result.contains(&[Value::I32(value)]));
            }
        }
    }
}

#[test]
fn rebuilding_one_branch_preserves_unreported_input_in_another() {
    let source = "relation a(i32); relation b(i32); relation left(i32); relation right(i32);
        left(x) <-- a(x); right(x) <-- b(x);";
    for native in [false, true] {
        let mut e = engine(source);
        if native {
            #[cfg(all(
                feature = "jit-asm",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            e.enable_jit().unwrap();
            #[cfg(not(all(
                feature = "jit-asm",
                any(target_arch = "x86_64", target_arch = "aarch64")
            )))]
            continue;
        }
        let source = e.intern_source("old");
        e.insert_with_source("a", vec![Value::I32(1)], source)
            .unwrap();
        e.run().unwrap();
        assert_eq!(e.retract_source(source), 1);
        e.insert("b", vec![Value::I32(2)]).unwrap();
        e.run_incremental(&[], &["a"]).unwrap();
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        if native {
            assert_eq!(e.jit_stats().compiled_strata, 1);
            assert_eq!(e.jit_stats().cache_hits, 1);
        }
        e.materialize();
        assert!(e.relation("left").unwrap().is_empty());
        assert!(e.relation("right").unwrap().is_empty());
        assert!(e.relation("b").unwrap().has_delta());
        e.run_incremental(&["b"], &[]).unwrap();
        e.materialize();
        assert!(e.relation("right").unwrap().contains(&[Value::I32(2)]));
    }
}

#[test]
fn hot_key_uses_the_whole_join_budget() {
    let mut e = engine(
        "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
        c(x,y) <-- a(x,y), b(y,z);",
    );
    e.set_join_workers(4).unwrap();
    for x in 0..4096 {
        let key = if x < 1024 { i32::MIN } else { i32::MAX };
        e.insert("a", vec![Value::I32(x), Value::I32(key)]).unwrap();
    }
    for z in -64..64 {
        e.insert("b", vec![Value::I32(i32::MIN), Value::I32(z)])
            .unwrap();
    }
    e.run().unwrap();
    e.materialize();
    assert_eq!(
        pairs(&e),
        (0..1024)
            .map(|x| vec![Value::I32(x), Value::I32(i32::MIN)])
            .collect::<Vec<_>>()
    );
    assert_eq!(e.join_stats().capacity_fallbacks, 0);
    assert_eq!(e.join_stats().peak_workers, 4);
    assert_eq!(e.join_stats().parallel_slots, 1024 * 128 + 3072);
    assert_eq!(e.join_stats().peak_partition_slots, (1024 * 128 + 3072) / 4);
}

#[test]
fn filtered_join_shares_the_exact_candidate_limit() {
    for threshold in [2048, 2049] {
        let mut e = engine(
            "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
            c(x,y) <-- a(x,y), b(y,z), if x < y;",
        );
        e.set_join_workers(3).unwrap();
        for x in 0..4096 {
            e.insert("a", vec![Value::I32(x), Value::I32(threshold)])
                .unwrap();
        }
        for z in 0..128 {
            e.insert("b", vec![Value::I32(threshold), Value::I32(z)])
                .unwrap();
        }
        e.run().unwrap();
        e.materialize();
        assert_eq!(
            pairs(&e),
            (0..threshold)
                .map(|x| vec![Value::I32(x), Value::I32(threshold)])
                .collect::<Vec<_>>()
        );
        let reject = threshold > 2048;
        assert_eq!(e.join_stats().capacity_fallbacks, usize::from(reject));
        assert_eq!(e.join_stats().parallel_evaluations, usize::from(!reject));
    }
}

#[test]
fn several_workers_can_split_one_neighbor_list_in_order() {
    let mut e = engine(JOIN);
    e.set_join_workers(4).unwrap();
    for x in 0..4096 {
        let y = if x == 13 { i32::MIN } else { 42 };
        e.insert("a", vec![Value::I32(x), Value::I32(y)]).unwrap();
    }
    for z in -8192..8193 {
        e.insert("b", vec![Value::I32(i32::MIN), Value::I32(z)])
            .unwrap();
    }
    // Include an absent sparse key and split at three nonzero offsets.
    e.insert("b", vec![Value::I32(i32::MAX), Value::I32(33)])
        .unwrap();
    e.run().unwrap();
    e.materialize();
    let stats = e.join_stats();
    assert_eq!(stats.peak_workers, 4);
    assert_eq!(stats.parallel_slots, 16385 + 4095);
    assert_eq!(stats.peak_partition_slots, 5120);
    assert_eq!(stats.sparse_indices, 1);
    assert_eq!(stats.capacity_fallbacks, 0);
    let out = e.relation("c").unwrap();
    assert_eq!(out.len(), 16385);
    for (row, z) in out.iter().zip(-8192..8193) {
        assert_eq!(row, [Value::I32(13), Value::I32(z)]);
    }
}

#[test]
fn packed_views_preserve_signed_membership_and_retractions() {
    let mut e = engine(
        "relation a(i32,i32); relation b(i32,i32);
        relation m(i32,i32); relation c(i32,i32);
        c(x,z) <-- a(x,y), b(y,z), m(x,z), if x < z;",
    );
    let source = e.intern_source("membership");
    e.insert("a", vec![Value::I32(i32::MIN), Value::I32(-1)])
        .unwrap();
    for z in [i32::MIN, -2, 0, i32::MAX] {
        e.insert("b", vec![Value::I32(-1), Value::I32(z)]).unwrap();
        e.insert_with_source("m", vec![Value::I32(i32::MIN), Value::I32(z)], source)
            .unwrap();
    }
    e.run().unwrap();
    e.materialize();
    assert_eq!(
        pairs(&e),
        [-2, 0, i32::MAX].map(|z| vec![Value::I32(i32::MIN), Value::I32(z)])
    );
    assert_eq!(
        e.join_stats().packed_views,
        if cfg!(feature = "specialized") { 3 } else { 0 }
    );
    assert_eq!(e.retract_source(source), 4);
    e.run_incremental(&[], &["m"]).unwrap();
    e.materialize();
    assert!(pairs(&e).is_empty());
    e.insert("m", vec![Value::I32(i32::MIN), Value::I32(0)])
        .unwrap();
    e.run_incremental(&["m"], &[]).unwrap();
    e.materialize();
    assert_eq!(pairs(&e), vec![vec![Value::I32(i32::MIN), Value::I32(0)]]);
    assert_eq!(
        e.join_stats().packed_views,
        if cfg!(feature = "specialized") { 2 } else { 0 }
    );
}

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn parallel_fallback_after_jit_declines_matches_native_output() {
    use ascent_interpreter::eval::SharedJitCompiler;
    for (key, limit) in [(-2, 0), (-2, 1), (-1, 1)] {
        let mut e = engine(JOIN);
        e.set_join_workers(3).unwrap();
        e.set_jit_compiler(SharedJitCompiler::with_cache_limit(limit));
        for x in 0..3072 {
            e.insert("a", vec![Value::I32(x), Value::I32(key)]).unwrap();
        }
        e.insert("b", vec![Value::I32(key), Value::I32(i32::MIN)])
            .unwrap();
        e.run().unwrap();
        e.materialize();
        let reserved = cfg!(target_arch = "x86_64") && key == -1;
        let fallback = limit == 0 || reserved;
        assert_eq!(e.jit_stats().compiled_strata, usize::from(!fallback));
        assert_eq!(e.jit_stats().fallback_strata.len(), usize::from(fallback));
        if fallback {
            let reason = if reserved {
                "reserved empty key"
            } else {
                "cache limit"
            };
            assert!(e.jit_stats().fallback_strata[0].1.contains(reason));
        }
        assert_eq!(e.join_stats().peak_workers, if fallback { 3 } else { 0 });
        assert_eq!(e.join_stats().packed_views, if fallback { 2 } else { 0 });
        let out = e.relation("c").unwrap();
        assert_eq!(out.len(), 3072);
        for x in 0..3072 {
            assert!(out.contains(&[Value::I32(x), Value::I32(i32::MIN)]));
        }
    }
}

#[test]
fn repeated_probe_validation_distinguishes_columns_and_new_rows() {
    let mut e = engine(
        "relation a(i32,i32); relation b(i32,i32); relation c(i32,i32);
         c(x,t) <-- a(x,y), b(y,z), b(t,z);",
    );
    #[cfg(feature = "jit-asm")]
    e.enable_jit().unwrap();
    e.insert("a", vec![Value::I32(1), Value::I32(2)]).unwrap();
    for (key, value) in [(2, 3), (4, -1)] {
        e.insert("b", vec![Value::I32(key), Value::I32(value)])
            .unwrap();
        e.run().unwrap();
        e.materialize();
        assert_eq!(e.relation("c").unwrap().len(), 1);
        assert!(
            e.relation("c")
                .unwrap()
                .contains(&[Value::I32(1), Value::I32(2)])
        );
        #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
        if value == -1 {
            assert_eq!(e.jit_stats().compiled_strata, 0);
            assert!(
                e.jit_stats().fallback_strata[0]
                    .1
                    .contains("reserved empty key")
            );
        } else {
            assert_eq!(e.jit_stats().compiled_strata, 1);
        }
        #[cfg(all(feature = "jit-asm", target_arch = "aarch64"))]
        assert_eq!(e.jit_stats().compiled_strata, 1);
    }
}
