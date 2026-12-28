# ascent-interpreter

Parse and evaluate [Ascent](https://github.com/s-arash/ascent) Datalog rules at runtime. Load a graph, compute a fixed point, change the inputs and inspect the results from Rust or the command line.

[doiito/ascent-interpreter](https://github.com/doiito/ascent-interpreter) is maintained independently from its origin, [pterror/ascent-interpreter](https://github.com/pterror/ascent-interpreter). This repository owns its roadmap, tests and releases. The shared history and licensing remain intact. The reference for language comparisons is [Ascent 0.8.1](https://docs.rs/ascent/0.8.1/ascent/).

**Release status.** This is a development candidate. The latest local run passed 432 full-feature and 297 interpreter-only integration tests on native x86-64 and on ARM64 under QEMU, plus 148 x86-64 sanitizer tests with leak detection enabled. Some graph benchmarks exceeded the 15% regression budget on a shared host. See the [recorded measurements](docs/requirements/history.md) before deploying.

## Quick start

Use Rust 1.98.1. The default build includes the native compiler. Evaluation starts in interpreter mode unless the caller enables the JIT.

```bash
cargo build --release --locked
target/release/ascent-interpreter --jit-stats --profile examples/paths.dl
target/release/ascent-interpreter --jit --timeout-ms 5000 --max-iterations 10000
cargo run --locked --no-default-features -- examples/paths.dl
```

The example computes six reachable pairs from three edges, including `(1, 4)`. File mode prints relations to stdout. The optional execution report goes to stderr. Exit status 1 indicates a read or evaluation error. Status 2 indicates invalid options or an unavailable JIT build.

```datalog
relation edge(i32, i32);
relation path(i32, i32);
edge(1, 2);
edge(2, 3);
edge(3, 4);
path(x, y) <-- edge(x, y);
path(x, z) <-- path(x, y), edge(y, z);
```

## Changes in this fork

- **Linux x86-64 and AArch64 JIT.** Shared validation and caching, architecture-specific machine code with dynasmrt 5.1.0, sorted intersections, indexed joins and fully bound anti-joins up to eight columns. AArch64 batches output before committing a round. x86-64 retains native projections and AVX2 paths. Invalid integer divisions and shifts skip the affected result. Short-circuiting is preserved.
- **Predictable fallback.** Unsupported strata run in the interpreter. Use `--jit-stats`, REPL `:jit` or `Engine::jit_stats()` to see the most recent execution, cache hits and rejection reasons. The executed count includes cache hits. Input facts do not inflate rejection counts.
- **Bounded code reuse.** Independent engines can share a compiler. The default ceiling is 256 cache entries. Once full, it serves existing entries and declines new ones. The x86-64 backend now embeds the tuple set descriptor directly in each relation, eliminating a per-build allocation leak. This cache limit controls entry count only. Tuple storage, indices, compiler metadata and transient results still require a host memory budget.
- **Incremental maintenance.** Retractions invalidate stale indices and recompute affected recursive and aggregate results, including relations produced by several rules. Use `run_incremental` with the changed input names and retracted input names.
- **Source reuse and aggregation.** Register named snippets in memory with `SourceRegistry`. Use a literal percentile with `agg p = (percentile(50.0))(x) in data(x)`. Groups use zero-based rank `floor(n * p / 100)` for `0 <= p < 100`. Empty groups produce no row. Repeated variables in aggregate inputs require equal values. Unknown aggregators and unbound aggregate inputs fail before rules write any facts. Empty positive inputs short-circuit interpreted joins without skipping negation or empty-group counts.
- **Reusable evaluation plans.** Full and incremental calls on a long-lived engine borrow the same compiled rules and dependency sets. Updating the program or registering an aggregate invalidates the plan. On x86-64 the planner records all input relations once, including negated and aggregate inputs.
- **Runtime profiling.** Pass `--profile` with or without `--jit`. The report shows plan reuse, elapsed time, failures and the actual execution path per stratum. Interpreted rules include attempt counts and timings. Fused native loops report one time for the whole stratum.
- **Opt-in aggregate semantics.** Select typed numeric results or register a trusted host aggregate using the Rust API. Indexed group scans use the smallest matching bucket. Invalid method calls in filters propagate errors instead of silently matching extra rows.
- **Execution controls.** Configure the iteration limit per stratum and an optional elapsed-time limit per run. The timer is cooperative. Large joins, compilation and host callbacks can run past the deadline. Discard partial results on failure and reconstruct from input facts.

The interpreter also supports stratified negation, disjunction, generators, lattices with `Dual`, registered custom types and optional Serde integration. See the [compatibility matrix](docs/requirements/ascent-compatibility.md) for exact coverage, aggregate type differences and deferred work. Parallel evaluation, arbitrary Rust expressions, arbitrary host macros and BYODS storage are outside the current contract.

## Embed in Rust

```rust
use ascent_interpreter::eval::{Engine, SharedJitCompiler, Value};
use ascent_interpreter::ir::Program;
use ascent_interpreter::syntax::SourceRegistry;
use std::time::Duration;

let mut sources = SourceRegistry::default();
sources.register("graph::paths", "
    relation edge(i32, i32);
    relation path(i32, i32);
    path(x, y) <-- edge(x, y);
    path(x, z) <-- path(x, y), edge(y, z);
").unwrap();
let ast = sources.parse("include_source!(graph::paths);").unwrap();
let mut engine = Engine::new(Program::from_ast(ast).unwrap());
let compiler = SharedJitCompiler::with_cache_limit(128);
engine.set_jit_compiler(compiler.clone());
engine.set_timeout(Some(Duration::from_secs(5)));
engine.insert("edge", vec![Value::I32(1), Value::I32(2)]).unwrap();
engine.insert("edge", vec![Value::I32(2), Value::I32(3)]).unwrap();
engine.run().unwrap();
engine.materialize();
assert_eq!(engine.relation("path").unwrap().len(), 3);
assert!(engine.jit_stats().jit_engaged());
```

This example uses the default features on x86-64 or AArch64. Use `engine.enable_jit()` for a private compiler. For interpreter-only builds, omit the compiler import, compiler setup and stats assertion. Source paths are explicit in-memory identifiers. The CLI does not load modules or read files through `include_source!`.

## Aggregate policies and profiling

`Engine::new` keeps the original aggregation rules. To opt in to the tested Ascent subset, choose `AggregateMode::Ascent` at construction. Counts are `usize`, means are `f64` and checked integer sums return a typed zero for an empty group. A mean over an empty group produces no row. Integer overflow returns an error. The supported mean inputs are `i8` through `i32`, `u8` through `u32`, `f32` and `f64`.

```rust
use ascent_interpreter::eval::{AggregateMode, Engine, Value};
use ascent_interpreter::ir::Program;

let ast = syn::parse_str("
    relation data(i32);
    relation biggest(i32);
    relation size(usize);
    data(2), data(7);
    biggest(m) <-- agg m = host_max(x) in data(x);
    size(n) <-- agg n = count() in data(_);
").unwrap();
let mut engine = Engine::with_aggregate_mode(Program::from_ast(ast).unwrap(), AggregateMode::Ascent);
engine.register_aggregator("host_max", "i32", "i32", |rows| {
    Ok(rows.iter().filter_map(Value::as_i32).max().map(Value::I32))
}).unwrap();
engine.set_profiling(true);
engine.run().unwrap();
assert!(!engine.execution_profile().unwrap().strata.is_empty());
engine.materialize();
assert!(engine.relation("biggest").unwrap().contains(&[Value::I32(7)]));
assert!(engine.relation("size").unwrap().contains(&[Value::Usize(2)]));
```

Each registration belongs to one engine. The callback receives a slice of scalar values for a group and returns zero or one result. Budget memory for the largest group. Use deterministic, order-independent functions and return `EvalError` on failure. Typed and custom aggregation use the interpreter for that stratum. Eligible downstream strata can still run native code. Profiling defaults to off and retains only the latest run.

## Interactive use

Enter statements ending in `;`. Run `:help` to list all commands.

| Command | Action |
| --- | --- |
| `:relations`, `:count path`, `:dump` | Inspect relation sizes or contents |
| `:query path(1, _)` | Select rows by pattern |
| `:undo`, `:retract edge(1, 2);` | Undo a statement or remove a fact |
| `:jit`, `:source` | Inspect the latest execution or accumulated rules |
| `:clear`, `:quit` | Reset the session or exit |

## Build and verify

The pinned development gates use Rust 1.98.1, edition 2024, resolver 3, GCC and G++ 14.2.0 and two build jobs. Python 3.11+ runs the inventory, traceability and benchmark checks. Set `ASCENT_GCC_BIN` if the native compilers are outside PATH.

```bash
cargo fetch --locked
scripts/check.sh local
scripts/check.sh feature F04
scripts/check.sh feature F05
scripts/check.sh verified
scripts/check.sh perf
```

For musl cross-checks, install the `aarch64-unknown-linux-musl` Rust target and set `ASCENT_ARM64_PREFIX` to the GCC 14.2.0 tool prefix ending in `aarch64-linux-musl`. The ARM64 functional gate runs both the JIT and interpreter suites under QEMU on an x86-64 host. It requires an emulator. Use `scripts/check-arm64-cross.sh` with no runner for compilation and linting only.

```bash
export ASCENT_ARM64_RUNNER="$(command -v qemu-aarch64-static)"
scripts/check.sh feature F06
```

The performance gate covers transitive closure and triangle detection in interpreted, cold JIT, shared JIT and Ascent macro modes. Two more cases measure repeated full and incremental evaluation of a 64-rule program. Hot JIT must beat interpretation on both graph workloads. A reviewed, same-machine baseline adds a 15% regression budget. Emulation only supplies functional evidence. Release approval requires native testing on both architectures, leak diagnostics and a reviewed baseline. See the [runtime design](docs/requirements/runtime-design.md), [measurements and limits](docs/requirements/history.md), [release checks](docs/requirements/release.md), [requirements](docs/requirements/requirements.md), [the dual-architecture design](proposal/双架构JIT优化方案.md) and the [changelog](CHANGELOG.md).

## License

MIT OR Apache-2.0
