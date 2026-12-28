//! Fresh-engine join timings with fixed inputs, ordered validation and raw samples.
use ascent_interpreter::eval::{Engine, Value};
use ascent_interpreter::ir::Program;
use std::time::{Duration, Instant};

const LEFT: i32 = 8192;
const KEYS: i32 = 256;
const FANOUT: i32 = 128;

fn run(program: &Program, workers: usize) -> Duration {
    let mut e = Engine::new(program.clone());
    e.set_compact_joins(workers != 0);
    e.set_join_workers(workers.max(1)).unwrap();
    for x in 0..LEFT {
        e.insert("a", vec![Value::I32(x), Value::I32(x % KEYS)])
            .unwrap();
        e.insert("c", vec![Value::I32(x), Value::I32(x % FANOUT)])
            .unwrap();
    }
    for y in 0..KEYS {
        for z in 0..FANOUT {
            e.insert("b", vec![Value::I32(y), Value::I32(z)]).unwrap();
        }
    }
    let start = Instant::now();
    e.run().unwrap();
    let elapsed = start.elapsed();
    assert_eq!(e.join_stats().peak_workers, workers);
    e.materialize();
    let out = e.relation("out").unwrap();
    assert_eq!(out.len(), LEFT as usize);
    for (row, x) in out.iter().zip(0..LEFT) {
        assert_eq!(row, [Value::I32(x), Value::I32(x % FANOUT)]);
    }
    elapsed
}

// All matches fall in the first quarter of the left input. Projecting
// the left columns keeps output validation independent of worker count.
fn skewed(program: &Program, workers: usize) -> (Duration, usize, usize) {
    let mut e = Engine::new(program.clone());
    e.set_compact_joins(workers != 0);
    e.set_join_workers(workers.max(1)).unwrap();
    for x in 0..4096 {
        let key = if x < 1024 { i32::MIN } else { i32::MAX };
        e.insert("a", vec![Value::I32(x), Value::I32(key)]).unwrap();
    }
    for z in -64..64 {
        e.insert("b", vec![Value::I32(i32::MIN), Value::I32(z)])
            .unwrap();
    }
    let start = Instant::now();
    e.run().unwrap();
    let elapsed = start.elapsed();
    e.materialize();
    let out = e.relation("out").unwrap();
    assert_eq!(out.len(), 1024);
    for (row, x) in out.iter().zip(0..1024) {
        assert_eq!(row, [Value::I32(x), Value::I32(i32::MIN)]);
    }
    let stats = e.join_stats();
    (elapsed, stats.peak_workers, stats.capacity_fallbacks)
}

fn main() {
    if std::env::args().any(|arg| arg == "--skew") {
        let source = "relation a(i32,i32); relation b(i32,i32);
                      relation out(i32,i32); out(x,y) <-- a(x,y), b(y,z);";
        let program = Program::from_ast(syn::parse_str(source).unwrap()).unwrap();
        let modes = [0, 1, 2, 4];
        for workers in modes {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(1) {
                skewed(&program, workers);
            }
        }
        println!("sample,workers,elapsed_ns,actual_workers,fallbacks");
        for sample in 0..20 {
            for index in 0..modes.len() {
                let workers = modes[(sample + index) % modes.len()];
                let (time, used, rejected) = skewed(&program, workers);
                println!("{sample},{workers},{},{used},{rejected}", time.as_nanos());
            }
        }
        return;
    }
    let source = "relation a(i32,i32); relation b(i32,i32);
                  relation c(i32,i32); relation out(i32,i32);
                  out(x,z) <-- a(x,y), b(y,z), c(x,z);";
    let program = Program::from_ast(syn::parse_str(source).unwrap()).unwrap();
    let modes = [0, 1, 2, 4];
    for workers in modes {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            run(&program, workers);
        }
    }
    println!("sample,workers,elapsed_ns");
    for sample in 0..20 {
        for index in 0..modes.len() {
            let workers = modes[(sample + index) % modes.len()];
            let ns = run(&program, workers).as_nanos();
            println!("{sample},{workers},{ns}");
        }
    }
}
