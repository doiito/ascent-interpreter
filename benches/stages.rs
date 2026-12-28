//! Phase breakdown for cold and warm engines. Write raw samples to stdout.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn main() {
    use ascent_interpreter::eval::{Engine, SharedJitCompiler, Value};
    use ascent_interpreter::ir::Program;
    println!("case,temperature,sample,buffers,prepare_ns,setup_ns,execute_ns");
    for (name, source, expected, layers) in [
        (
            "closure",
            "relation edge(i32,i32); relation path(i32,i32);
         path(x,y) <-- edge(x,y); path(x,z) <-- edge(x,y),path(y,z);",
            4950,
            2,
        ),
        (
            "triangle",
            "relation edge(i32,i32); relation path(i32,i32,i32);
         path(a,b,c) <-- edge(a,b),edge(b,c),edge(a,c), if a < b, if b < c;",
            1140,
            1,
        ),
    ] {
        let program = Program::from_ast(syn::parse_str(source).unwrap()).unwrap();
        for sample in 0..100 {
            let shared = SharedJitCompiler::with_cache_limit(8);
            for warm in [false, true] {
                let mut engine = Engine::new(program.clone());
                engine.set_jit_compiler(shared.clone());
                engine.set_profiling(true);
                for a in 1..if layers == 2 { 100 } else { 20 } {
                    for b in a + 1..=if layers == 2 { a + 1 } else { 20 } {
                        engine
                            .insert("edge", vec![Value::I32(a), Value::I32(b)])
                            .unwrap();
                    }
                }
                engine.run().unwrap();
                let stats = engine.jit_stats();
                assert_eq!(stats.compiled_strata, layers);
                assert_eq!(stats.cache_hits, if warm { layers } else { 0 });
                let times = stats.timings.unwrap();
                engine.materialize();
                assert_eq!(engine.relation("path").unwrap().len(), expected);
                println!(
                    "{name},{},{sample},{},{},{},{}",
                    if warm { "warm" } else { "cold" },
                    stats.emitted_buffers,
                    times.prepare.as_nanos(),
                    times.setup.as_nanos(),
                    times.execute.as_nanos()
                );
            }
        }
    }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn main() {}
