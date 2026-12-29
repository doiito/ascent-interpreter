//! F05-05. Compare executed code, invalidation and all-or-nothing admission.
#![cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use ascent_interpreter::eval::{Engine, EvalError, SegmentConfig, SharedJitCompiler, Value};
use ascent_interpreter::ir::Program;
use std::time::Duration;
#[path = "support/ring.rs"]
mod ring;

fn engine(source: &str, compiler: &SharedJitCompiler) -> Engine {
    let mut e = Engine::new(Program::from_ast(syn::parse_str(source).unwrap()).unwrap());
    e.set_jit_compiler(compiler.clone());
    e
}

fn config(width: usize) -> SegmentConfig {
    SegmentConfig {
        min_rules: 1,
        rules_per_segment: width,
        ..SegmentConfig::default()
    }
}

fn run_ring(size: usize, cutoff: i32, compiler: &SharedJitCompiler) -> Engine {
    let src = ring::ring(size, true).replace("x < 5", &format!("x < {cutoff}"));
    let mut e = engine(&src, compiler);
    e.insert("r1", vec![Value::I32(8)]).unwrap();
    e.run().unwrap();
    e.materialize();
    for i in 0..size {
        let r = e.relation(&format!("r{i}")).unwrap();
        let expected = i != 0 || cutoff > 8;
        assert_eq!(r.len(), usize::from(expected));
        assert_eq!(r.contains(&[Value::I32(8)]), expected);
    }
    e
}

#[test]
fn large_ring_runs_as_one_segmented_stratum() {
    let compiler = SharedJitCompiler::with_segments(Default::default()).unwrap();
    let e = run_ring(2048, 9, &compiler);
    let s = e.jit_stats();
    assert_eq!(
        (s.compiled_strata, s.segments.strata, s.emitted_buffers),
        (1, 1, 64)
    );
    assert_eq!(s.segments.compiled, 64);
    assert!(s.emitted_code_bytes > 512 * 1024);
    assert!(s.segments.resident_bytes >= s.emitted_code_bytes);
    assert!(s.fallback_strata.is_empty());
}

#[test]
fn code_size_and_invalid_config_fail_closed() {
    for cfg in [
        SegmentConfig {
            workers: 0,
            ..config(1)
        },
        SegmentConfig {
            workers: 33,
            ..config(1)
        },
        SegmentConfig {
            max_entries: 4097,
            ..config(1)
        },
        SegmentConfig {
            min_rules: 0,
            ..config(1)
        },
        config(0),
        config(257),
    ] {
        assert!(SharedJitCompiler::with_segments(cfg).is_err());
    }
    for cfg in [
        SegmentConfig {
            max_entries: 0,
            ..config(4)
        },
        SegmentConfig {
            max_entries: 3,
            ..config(4)
        },
        SegmentConfig {
            max_code_bytes: 1,
            ..config(4)
        },
        SegmentConfig {
            max_code_bytes: 0,
            workers: 3,
            ..config(4)
        },
    ] {
        let c = SharedJitCompiler::with_segments(cfg).unwrap();
        let s = run_ring(16, 9, &c).jit_stats();
        assert_eq!(
            (
                s.compiled_strata,
                s.emitted_buffers,
                s.segments.resident_entries
            ),
            (0, 0, 0)
        );
        assert_eq!(s.segments.rejected, 1);
        assert!(s.fallback_strata[0].1.contains("limit"));
    }
}

#[test]
fn one_round_barrier_controls_limits_and_empty_batches() {
    let c = SharedJitCompiler::with_segments(config(2)).unwrap();
    let src = ring::ring(12, false);
    let mut empty = engine(&src, &c);
    empty.set_max_iterations(0);
    empty.run().unwrap();
    assert_eq!(empty.jit_stats().segments.strata, 1);
    let mut e = engine(&src, &c);
    e.insert("r1", vec![Value::I32(8)]).unwrap();
    e.set_max_iterations(1);
    assert!(matches!(
        e.run(),
        Err(EvalError::IterationLimitExceeded { limit: 1 })
    ));
    assert_eq!(e.jit_stats().segments.strata, 1);
    let mut cancelled = engine(&src, &c);
    cancelled.set_timeout(Some(Duration::ZERO));
    assert!(matches!(cancelled.run(), Err(EvalError::Timeout { .. })));
    assert_eq!(run_ring(12, 9, &c).jit_stats().compiled_strata, 1);
}

#[test]
fn one_edit_reuses_unchanged_machine_code() {
    let c = SharedJitCompiler::with_segments(config(32)).unwrap();
    let first = run_ring(128, 9, &c).jit_stats();
    assert_eq!(first.segments.compiled, 4);
    let modified = run_ring(128, 5, &c).jit_stats();
    assert_eq!(
        (
            modified.cache_hits,
            modified.segments.hits,
            modified.segments.compiled
        ),
        (0, 3, 1)
    );
    assert_eq!(modified.emitted_buffers, 1);
    assert!(modified.emitted_code_bytes < first.emitted_code_bytes / 2);
    assert!(modified.segments.reused_bytes > first.emitted_code_bytes / 2);
    let hot = run_ring(128, 9, &c).jit_stats();
    assert_eq!(
        (hot.cache_hits, hot.segments.hits, hot.emitted_code_bytes),
        (1, 4, 0)
    );
    assert_eq!(hot.segments.reused_bytes, first.emitted_code_bytes);
}

#[test]
fn segment_offsets_cover_recursive_inner_scans_and_multiple_heads() {
    let src = "relation edge(i32,i32); relation a(i32,i32); relation b(i32,i32);
        relation log(i32,i32);
        {a(x,z),log(x,z)} <-- edge(x,y),b(y,z);
        b(x,y) <-- a(x,y);";
    let c = SharedJitCompiler::with_segments(SegmentConfig {
        workers: 2,
        ..config(1)
    })
    .unwrap();
    let mut e = engine(src, &c);
    let tag = e.intern_source("end");
    for x in 0..12 {
        e.insert("edge", vec![Value::I32(x), Value::I32(x + 1)])
            .unwrap();
    }
    for z in [19, 23] {
        e.insert_with_source("b", vec![Value::I32(12), Value::I32(z)], tag)
            .unwrap();
        if z == 19 {
            e.run().unwrap();
        } else {
            e.run_incremental(&[], &["b"]).unwrap();
        }
        e.materialize();
        assert_eq!(e.jit_stats().segments.strata, 1);
        assert_eq!(e.jit_stats().segments.hits, if z == 19 { 0 } else { 2 });
        for name in ["a", "log"] {
            let rows = e.relation(name).unwrap();
            assert_eq!(rows.len(), 12, "relation {name} endpoint {z}");
            for x in 0..12 {
                assert!(rows.contains(&[Value::I32(x), Value::I32(z)]));
            }
        }
        assert_eq!(e.retract_source(tag), 1);
    }
}

#[test]
fn eviction_preserves_hot_entries_and_rejected_batches() {
    let c = SharedJitCompiler::with_segments(SegmentConfig {
        max_entries: 4,
        ..config(4)
    })
    .unwrap();
    let initial = run_ring(16, 9, &c).jit_stats();
    let s = run_ring(16, 5, &c).jit_stats();
    assert_eq!(
        (
            s.segments.evictions,
            s.segments.hits,
            s.segments.resident_entries
        ),
        (1, 3, 4)
    );
    assert_eq!(run_ring(20, 5, &c).jit_stats().segments.rejected, 1);
    assert_eq!(run_ring(16, 5, &c).jit_stats().cache_hits, 1);
    let bounded = SharedJitCompiler::with_segments(SegmentConfig {
        max_entries: 16,
        max_code_bytes: initial.segments.resident_bytes,
        ..config(4)
    })
    .unwrap();
    let initial = run_ring(16, 9, &bounded).jit_stats();
    assert_eq!(initial.segments.compiled, 4);
    let denied = run_ring(32, 9, &bounded).jit_stats();
    assert_eq!(
        (
            denied.segments.rejected,
            denied.segments.evictions,
            denied.emitted_buffers
        ),
        (1, 0, 0)
    );
    assert_eq!(run_ring(16, 9, &bounded).jit_stats().cache_hits, 1);
    let changed = run_ring(16, 5, &bounded).jit_stats();
    assert_eq!(changed.segments.evictions, 1);
    assert_eq!(
        changed.segments.resident_bytes,
        initial.segments.resident_bytes
    );
}

#[test]
fn small_layers_keep_original_entry_and_explicit_rollback() {
    let c = SharedJitCompiler::with_segments(SegmentConfig::default()).unwrap();
    let s = run_ring(32, 9, &c).jit_stats();
    assert_eq!((s.segments.strata, s.emitted_buffers), (0, 1));
    let legacy = SharedJitCompiler::with_cache_limit(1);
    let s = run_ring(128, 9, &legacy).jit_stats();
    assert_eq!((s.segments.strata, s.emitted_buffers), (0, 1));
    assert_eq!(run_ring(128, 5, &legacy).jit_stats().compiled_strata, 0);
}

#[test]
fn parallel_compilation_is_bounded_and_shared() {
    let c = SharedJitCompiler::with_segments(SegmentConfig {
        workers: 3,
        ..config(4)
    })
    .unwrap();
    let cold = run_ring(32, 9, &c).jit_stats();
    assert_eq!((cold.segments.peak_workers, cold.segments.compiled), (3, 8));
    let changed = run_ring(32, 5, &c).jit_stats();
    assert_eq!(
        (changed.segments.peak_workers, changed.segments.hits),
        (1, 7)
    );
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let s = run_ring(32, 9, &c).jit_stats();
                assert_eq!(
                    (s.segments.peak_workers, s.segments.hits, s.cache_hits),
                    (0, 8, 1)
                );
            });
        }
    });
}

#[test]
fn segment_profiles_reset_and_checked_runs_bypass_code() {
    let c = SharedJitCompiler::with_segments(config(4)).unwrap();
    let mut e = run_ring(12, 9, &c);
    e.set_profiling(true);
    e.run().unwrap();
    assert_eq!(
        (e.jit_stats().segments.strata, e.jit_stats().segments.hits),
        (1, 3)
    );
    assert!(e.jit_stats().timings.is_some());
    e.set_checked_arithmetic(true);
    e.run().unwrap();
    let s = e.jit_stats();
    assert_eq!(
        (s.segments.strata, s.segments.hits, s.segments.compiled),
        (0, 0, 0)
    );
    assert!(s.fallback_strata[0].1.contains("checked"));
}

#[test]
fn oversized_single_entry_splits_once_and_reuses_the_smaller_layout() {
    let src = ring::ring(96, false).replace("(x);", &format!("(x){};", ", if x < 20".repeat(240)));
    let c = SharedJitCompiler::with_segments(SegmentConfig {
        rules_per_segment: 96,
        ..Default::default()
    })
    .unwrap();
    let mut e = engine(&src, &c);
    e.insert("r1", vec![Value::I32(8)]).unwrap();
    e.run().unwrap();
    e.materialize();
    assert!(e.relation("r0").unwrap().contains(&[Value::I32(8)]));
    let cold = e.jit_stats();
    assert!(cold.segments.splits >= 2, "{cold:?}");
    assert!(cold.segments.compiled > 1);
    assert!(cold.fallback_strata.is_empty());
    e.run().unwrap();
    let hot = e.jit_stats();
    assert_eq!(
        (hot.cache_hits, hot.segments.splits, hot.emitted_buffers),
        (1, 0, 0)
    );
    assert_eq!(hot.segments.hits, cold.segments.compiled);
}

#[test]
fn many_versions_evict_only_the_replaced_segment() {
    let c = SharedJitCompiler::with_segments(SegmentConfig {
        max_entries: 4,
        ..config(4)
    })
    .unwrap();
    for version in 0..257 {
        let s = run_ring(16, 5 + version, &c).jit_stats();
        assert_eq!((s.compiled_strata, s.segments.resident_entries), (1, 4));
        if version != 0 {
            assert_eq!(
                (s.segments.hits, s.segments.compiled, s.segments.evictions),
                (3, 1, 1)
            );
        }
    }
}

#[test]
fn shared_segments_respect_table_identity_and_order() {
    let c = SharedJitCompiler::with_segments(config(1)).unwrap();
    let src = "relation edge(String,String); relation sorted(String,String);
        sorted(a,b) <-- edge(a,b), if a < b;";
    let mut first = engine(src, &c);
    let mut second = engine(src, &c);
    for (e, order, hits) in [(&mut first, ["z", "a"], 0), (&mut second, ["a", "z"], 1)] {
        for [a, b] in [order, [order[1], order[0]]] {
            e.insert("edge", vec![Value::string(a), Value::string(b)])
                .unwrap();
        }
        e.run().unwrap();
        e.materialize();
        let sorted = e.relation("sorted").unwrap();
        assert_eq!(sorted.len(), 1);
        assert!(sorted.contains(&[Value::string("a"), Value::string("z")]));
        // All engines use the process-wide string table.
        assert_eq!(e.jit_stats().segments.hits, hits);
        assert_eq!(e.jit_stats().segments.compiled, 1 - hits);
    }
    // Custom column types have distinct tables despite identical rule text.
    for name in ["FirstToken", "SecondToken"] {
        let mut e = engine(
            &format!("relation edge({name}); relation sorted({name}); sorted(a) <-- edge(a);"),
            &c,
        );
        e.register_type(
            name,
            |_| None,
            |v| Some(vec![Value::I32(*v.downcast_custom::<i32>()?)]),
        );
        e.insert("edge", vec![Value::custom(3i32)]).unwrap();
        e.run().unwrap();
        e.materialize();
        assert!(
            e.relation("sorted")
                .unwrap()
                .contains(&[Value::custom(3i32)])
        );
        assert_eq!(e.jit_stats().segments.compiled, 1);
    }
    first.run().unwrap();
    assert_eq!(first.jit_stats().segments.hits, 1);
}

#[test]
fn active_batches_survive_concurrent_cache_pressure() {
    let c = SharedJitCompiler::with_segments(SegmentConfig {
        max_entries: 4,
        ..config(4)
    })
    .unwrap();
    let barrier = &std::sync::Barrier::new(4);
    std::thread::scope(|workers| {
        for i in 0..4 {
            let c = &c;
            workers.spawn(move || {
                for round in 0..8 {
                    if round == 0 {
                        barrier.wait();
                    }
                    let s = run_ring(16, 5 + 4 * round + i, c).jit_stats();
                    assert_eq!(s.compiled_strata + s.segments.rejected, 1);
                    assert_eq!(s.segments.resident_entries, 4);
                    if s.segments.rejected != 0 {
                        assert!(s.fallback_strata[0].1.contains("pinned"));
                    }
                }
            });
        }
    });
}
