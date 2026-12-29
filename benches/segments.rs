//! F05-05. Compare whole-stratum and segmented admission on identical updates.
#[path = "../tests/support/ring.rs"]
mod ring;
use ascent_interpreter::eval::{Engine, SegmentConfig, SharedJitCompiler, Value};
use ascent_interpreter::ir::Program;
use std::time::Instant;

fn program(size: usize, cutoff: i32) -> Program {
    let source = ring::ring(size, true).replace("x < 5", &format!("x < {cutoff}"));
    Program::from_ast(syn::parse_str(&source).unwrap()).unwrap()
}

fn main() {
    println!(
        "rules,workers,case,sample,elapsed_ns,prepare_ns,setup_ns,execute_ns,emitted_bytes,reused_bytes,entries,hits,compiled,parallel"
    );
    for size in [32, 128, 512] {
        let original = program(size, 9);
        let edited = program(size, 10);
        let modes: &[usize] = if size == 32 { &[0, 1] } else { &[0, 1, 4] };
        for sample in 0..100 {
            for i in 0..modes.len() {
                let workers = modes[(i + sample) % modes.len()];
                let compiler = if workers == 0 {
                    SharedJitCompiler::with_cache_limit(256)
                } else {
                    SharedJitCompiler::with_segments(SegmentConfig {
                        workers,
                        ..Default::default()
                    })
                    .unwrap()
                };
                for (case, program) in [("cold", &original), ("edit", &edited), ("hot", &edited)] {
                    let mut engine = Engine::new(program.clone());
                    engine.set_jit_compiler(compiler.clone());
                    engine.set_profiling(true);
                    engine.insert("r1", vec![Value::I32(8)]).unwrap();
                    let start = Instant::now();
                    engine.run().unwrap();
                    let elapsed = start.elapsed().as_nanos();
                    engine.materialize();
                    let stats = engine.jit_stats();
                    let s = stats.segments;
                    assert_eq!(stats.compiled_strata, 1);
                    assert!(stats.fallback_strata.is_empty());
                    assert_eq!(stats.cache_hits, usize::from(case == "hot"));
                    if workers != 0 && size >= 128 {
                        assert_eq!(s.strata, 1);
                        let changed = match case {
                            "cold" => size / 32,
                            "edit" => 1,
                            _ => 0,
                        };
                        assert_eq!((s.compiled, s.hits), (changed, size / 32 - changed));
                        assert_eq!(s.peak_workers, workers.min(changed));
                    } else {
                        assert_eq!(s.strata, 0);
                    }
                    for n in 0..size {
                        assert!(
                            engine
                                .relation(&format!("r{n}"))
                                .unwrap()
                                .contains(&[Value::I32(8)])
                        );
                    }
                    let t = stats.timings.unwrap();
                    println!(
                        "{size},{workers},{case},{sample},{elapsed},{},{},{},{},{},{},{},{},{}",
                        t.prepare.as_nanos(),
                        t.setup.as_nanos(),
                        t.execute.as_nanos(),
                        stats.emitted_code_bytes,
                        s.reused_bytes,
                        s.resident_entries,
                        s.hits,
                        s.compiled,
                        s.peak_workers
                    );
                }
            }
        }
    }
}
