//! Internal contracts for private bytecode, storage and index modules.
#![allow(dead_code)]
#[path = "support/eval.rs"]
mod eval;
#[path = "../src/ir.rs"]
mod ir;
#[cfg(target_pointer_width = "64")]
#[path = "support/rel_index.rs"]
mod rel_index;
#[allow(unused_imports)]
#[path = "../src/syntax/mod.rs"]
mod syntax;

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn native_iteration_timeout_stops_even_initial_advance() {
    for initializing in [true, false] {
        let timer = eval::engine::RunTimer::start(Some(std::time::Duration::ZERO));
        let mut rounds = eval::jit::Iterations::new(100, initializing, timer);
        assert!(!rounds.advance(true));
        assert!(matches!(
            rounds.check(),
            Err(eval::error::EvalError::Timeout { .. })
        ));
    }
}

fn check_closure(inner_only: bool) {
    use eval::value::Value::I32;
    let step = if inner_only {
        "path(x,z) <-- edge(x,y),path(y,z);"
    } else {
        "path(x,z) <-- path(x,y),path(y,z);"
    };
    let src =
        format!("relation edge(i32,i32); relation path(i32,i32); path(x,y) <-- edge(x,y); {step}");
    let mut e =
        eval::engine::Engine::new(ir::Program::from_ast(syn::parse_str(&src).unwrap()).unwrap());
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    e.enable_jit().unwrap();
    for x in 0..64 {
        e.insert("edge", vec![I32(x), I32(x + 1)]).unwrap();
    }
    for (round, n) in [64, 65, 65].into_iter().enumerate() {
        if round == 1 {
            e.insert("edge", vec![I32(64), I32(65)]).unwrap();
        }
        e.run().unwrap();
        e.materialize();
        let path = e.relation("path").unwrap();
        assert_eq!(path.len(), (n * (n + 1) / 2) as usize);
        for x in 0..n {
            assert!(path.contains(&[I32(x), I32(n)]));
        }
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        {
            let stats = e.jit_stats();
            assert_eq!(stats.compiled_strata, 2);
            assert!(stats.fallback_strata.is_empty());
            assert_eq!(stats.cache_hits, if round == 0 { 0 } else { 2 });
        }
        #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
        {
            let eval::relation::Relation::Packed(p) = path else {
                panic!("expected packed path")
            };
            assert_eq!(
                p.jit_full_indexed_count,
                if inner_only {
                    [64, 2081, 2145][round]
                } else {
                    path.len()
                }
            );
        }
    }
}

#[test]
fn linear_inner_probes_rejoin_the_full_index() {
    check_closure(true);
}

#[test]
fn self_join_variants_keep_complete_indices() {
    check_closure(false);
}

#[test]
fn collisions_and_growth_preserve_unique_rows() {
    let mut relation =
        eval::relation::Relation::new_auto(2, false, &[Some("i32".into()), Some("i32".into())]);
    use eval::value::Value::I32;
    for i in 0..2048 {
        assert!(relation.insert(vec![I32(i), I32(7)]));
        assert!(!relation.insert(vec![I32(i), I32(7)]));
    }
    assert_eq!(relation.len(), 2048);
    #[cfg(feature = "specialized")]
    {
        let mut table = eval::jit_index::JitDedupTable::new(2);
        #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
        table.reserve(1);
        for i in 0..2048 {
            assert!(table.insert_if_new(17, &[i, 7]));
            let cap = table.handle.cap;
            assert!(cap > i + 1, "open addressing requires a vacant slot");
            assert!(!table.insert_if_new(17, &[i, 7]));
            assert_eq!(table.handle.cap, cap);
        }
        for i in 0..2048 {
            assert!(table.probe(17, &[i, 7]));
            assert!(!table.probe(17, &[i, 8]));
        }
        table.clear();
        assert!(!table.probe(17, &[0, 7]));
        assert!(table.insert_if_new(17, &[0, 7]));
    }
}

#[test]
fn scan_only_columns_build_on_first_lookup() {
    use eval::relation::{Relation, SourceId};
    use eval::value::Value::I32;
    for mut rows in [
        Relation::new(2),
        Relation::new_auto(2, false, &[Some("i32".into()), Some("i32".into())]),
    ] {
        assert!(rows.insert_with_source(vec![I32(1), I32(2)], SourceId(1)));
        assert!(rows.insert(vec![I32(2), I32(3)]));
        assert!(rows.insert(vec![I32(1), I32(4)]));
        assert!(rows.contains(&[I32(1), I32(2)]));
        assert_eq!(rows.iter().count(), 3);
        assert!(rows.lookup(2, &I32(1)).is_empty());
        assert_eq!(rows.indexed_columns(), 0);
        assert_eq!(rows.lookup(0, &I32(1)), [0, 2]);
        assert_eq!(rows.indexed_columns(), 1);
        let original = rows.clone();
        assert!(!rows.insert(vec![I32(1), I32(4)]));
        assert!(rows.insert(vec![I32(1), I32(3)]));
        assert_eq!(rows.lookup(0, &I32(1)), [0, 2, 3]);
        assert_eq!(original.lookup(0, &I32(1)), [0, 2]);
        assert_eq!(rows.retract_source(SourceId(2)), 0);
        assert_eq!(rows.indexed_columns(), 1);
        assert_eq!(rows.lookup(1, &I32(3)), [1, 3]);
        assert_eq!(rows.indexed_columns(), 2);
        assert_eq!(rows.retract_source(SourceId(1)), 1);
        assert_eq!(rows.indexed_columns(), 0);
        assert_eq!(rows.lookup(0, &I32(1)), [1, 2]);
        rows.clear();
        assert_eq!(rows.indexed_columns(), 0);
        assert!(rows.insert(vec![I32(1), I32(3)]));
        assert_eq!(rows.lookup(0, &I32(1)), [0]);
    }
    assert!(Relation::new(0).lookup(0, &I32(1)).is_empty());
}

#[test]
fn lattice_replacements_keep_bucket_order() {
    use eval::relation::Relation;
    use eval::value::Value::I32;
    let mut rows = Relation::with_lattice(2, true);
    for (x, y) in [(1, 2), (2, 3), (1, 3)] {
        assert!(rows.insert(vec![I32(x), I32(y)]));
    }
    assert_eq!(rows.indexed_columns(), 1);
    assert_eq!(rows.lookup(1, &I32(3)), [1, 0]);
    assert!(rows.lookup(1, &I32(2)).is_empty());
    assert_eq!(rows.lookup(0, &I32(1)), [0]);
}

#[test]
fn recursive_wide_rows_survive_packed_growth() {
    use eval::value::Value::I32;
    let src = "relation edge(i32,i32); relation paths(i32,i32,i32);
        paths(x,z,k) <-- edge(x,y),paths(y,z,k);";
    let mut e =
        eval::engine::Engine::new(ir::Program::from_ast(syn::parse_str(src).unwrap()).unwrap());
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    e.enable_jit().unwrap();
    for x in 0..16 {
        e.insert("edge", vec![I32(x), I32(x + 1)]).unwrap();
    }
    for k in 0..127 {
        e.insert("paths", vec![I32(16), I32(k + 9), I32(k)])
            .unwrap();
    }
    e.run().unwrap();
    e.materialize();
    let paths = e.relation("paths").unwrap();
    assert_eq!(paths.len(), 17 * 127);
    for x in 0..=16 {
        for k in 0..127 {
            assert!(paths.contains(&[I32(x), I32(k + 9), I32(k)]));
        }
    }
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    assert_eq!(e.jit_stats().compiled_strata, 1);
}

#[test]
fn materialization_indexes_deferred_rows_once() {
    use eval::relation::Relation;
    use eval::value::Value::I32;
    let mut rows = Relation::new_auto(2, false, &[Some("i32".into()), Some("i32".into())]);
    assert!(rows.insert(vec![I32(1), I32(2)]));
    #[cfg(feature = "specialized")]
    {
        let Relation::Packed(packed) = &mut rows else {
            panic!("expected packed rows")
        };
        assert!(packed.insert_packed_raw(&[1, 3]));
        assert_eq!(packed.lookup(0, &I32(1)), [0]);
        let generic = packed.clone().into_generic();
        assert_eq!(generic.lookup(0, &I32(1)), [0, 1]);
        packed.ensure_interp_synced();
        packed.ensure_interp_synced();
    }
    #[cfg(not(feature = "specialized"))]
    assert!(rows.insert(vec![I32(1), I32(3)]));
    assert_eq!(rows.lookup(0, &I32(1)), [0, 1]);
    assert_eq!(rows.lookup(1, &I32(3)), [1]);
}

#[test]
fn read_only_inputs_have_no_native_delta_projection() {
    use eval::value::Value::I32;
    let src = "relation edge(i32,i32); relation tri(i32,i32,i32);
        tri(x,y,z) <-- edge(x,y), edge(y,z), edge(x,z), if x < y, if y < z;";
    #[cfg(feature = "jit-asm")]
    let shared = eval::engine::SharedJitCompiler::with_cache_limit(4);
    for pass in 0..2 {
        let mut base =
            eval::engine::Engine::new(ir::Program::from_ast(syn::parse_str(src).unwrap()).unwrap());
        #[cfg(feature = "jit-asm")]
        base.set_jit_compiler(shared.clone());
        for (x, y) in [(1, 2), (2, 3), (1, 3)] {
            base.insert("edge", vec![I32(x), I32(y)]).unwrap();
        }
        #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
        {
            let mut input = base.relation("edge").unwrap().clone();
            assert!(input.advance());
            let eval::relation::Relation::Packed(p) = &mut input else {
                panic!("expected packed storage")
            };
            p.jit_is_edb = true;
            let native = p.build_native_projection();
            assert_eq!(native.total.len, 3);
            assert_eq!(native.recent.len, 0);
            let cached = p.build_native_projection_with_total(native.total);
            assert_eq!(cached.recent.len, 0);
            p.jit_is_edb = false;
            assert_eq!(p.build_native_projection().recent.len, 3);
        }
        let mut e = base;
        e.run().unwrap();
        e.materialize();
        let result = e.relation("tri").unwrap();
        assert_eq!(result.len(), 1);
        assert!(result.contains(&[I32(1), I32(2), I32(3)]));
        #[cfg(feature = "jit-asm")]
        {
            assert_eq!(e.jit_stats().compiled_strata, 1);
            assert_eq!(e.jit_stats().cache_hits, pass);
        }
        #[cfg(not(feature = "jit-asm"))]
        assert_eq!(e.join_stats().evaluations, 1, "pass {pass}");
    }
}
