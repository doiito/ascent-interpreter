//! Raw data for F13 independent strata and the F05-05 single-entry baseline.
#[path = "../tests/support/ring.rs"]
mod ring;
use ascent_interpreter::eval::{Engine, SharedJitCompiler, Value};
use ascent_interpreter::ir::Program;
use std::time::Instant;

fn lower(src: &str) -> Program {
    Program::from_ast(syn::parse_str(src).unwrap()).unwrap()
}

fn layers(program: &Program, workers: usize, fanout: i32) -> u128 {
    let mut e = Engine::new(program.clone());
    e.set_layer_workers(workers).unwrap();
    for x in 0..8192 {
        e.insert("a", vec![Value::I32(x), Value::I32(x % 256)])
            .unwrap();
    }
    for y in 0..256 {
        for z in 0..fanout {
            e.insert("b", vec![Value::I32(y), Value::I32(z)]).unwrap();
        }
    }
    let start = Instant::now();
    e.run().unwrap();
    let elapsed = start.elapsed();
    e.materialize();
    assert_eq!(
        e.join_stats().peak_layer_workers,
        if workers == 1 { 0 } else { workers }
    );
    assert_eq!(e.join_stats().layer_capacity_fallbacks, 0);
    let builds = 4 / workers;
    assert_eq!(e.join_stats().adjacency_builds, builds);
    assert_eq!(e.join_stats().adjacency_reuses, 4 - builds);
    assert_eq!(e.join_stats().pruned_probes, 4 * (8193 - fanout as u64));
    for name in ["c", "d", "f", "g"] {
        let result = e.relation(name).unwrap();
        assert_eq!(result.len(), (fanout * (fanout - 1) / 2) as usize);
        assert!(result.contains(&[Value::I32(0), Value::I32(fanout - 1)]));
    }
    elapsed.as_nanos()
}

fn main() {
    println!("case,size,mode,sample,elapsed_ns,prepare_ns,setup_ns,execute_ns,bytes");
    for size in [8, 32, 128] {
        let program = lower(&ring::ring(size, false));
        for sample in 0..100 {
            let compiler = SharedJitCompiler::with_cache_limit(1);
            for mode in ["cold", "warm"] {
                let mut e = Engine::new(program.clone());
                e.set_jit_compiler(compiler.clone());
                e.set_profiling(true);
                e.insert("r1", vec![Value::I32(8)]).unwrap();
                let start = Instant::now();
                e.run().unwrap();
                let elapsed = start.elapsed().as_nanos();
                e.materialize();
                for i in 0..size {
                    assert!(
                        e.relation(&format!("r{i}"))
                            .unwrap()
                            .contains(&[Value::I32(8)])
                    );
                }
                let stats = e.jit_stats();
                assert_eq!(stats.compiled_strata, 1);
                assert_eq!(stats.cache_hits, usize::from(mode == "warm"));
                assert_eq!(stats.emitted_code_bytes > 0, mode == "cold");
                let times = stats.timings.unwrap();
                println!(
                    "ring,{size},{mode},{sample},{elapsed},{},{},{},{}",
                    times.prepare.as_nanos(),
                    times.setup.as_nanos(),
                    times.execute.as_nanos(),
                    stats.emitted_code_bytes
                );
            }
        }
    }

    let p = lower(
        "relation a(i32,i32); relation b(i32,i32);
        relation c(i32,i32); relation d(i32,i32); relation f(i32,i32); relation g(i32,i32);
        c(x,z) <-- a(x,y), b(y,z) if x < z;
        d(x,z) <-- a(x,y), b(y,z) if x < z;
        f(x,z) <-- a(x,y), b(y,z) if x < z;
        g(x,z) <-- a(x,y), b(y,z) if x < z;",
    );
    let modes = [1, 2, 4];
    for fanout in [16, 128] {
        for workers in modes {
            let start = Instant::now();
            while start.elapsed().as_secs() < 1 {
                layers(&p, workers, fanout);
            }
        }
        for sample in 0..20 {
            for i in 0..modes.len() {
                let workers = modes[(sample + i) % modes.len()];
                let ns = layers(&p, workers, fanout);
                println!("layers,{fanout},{workers},{sample},{ns},,,,");
            }
        }
    }
}
