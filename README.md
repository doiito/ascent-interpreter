# ascent-interpreter

Parse and evaluate [Ascent](https://github.com/s-arash/ascent) Datalog rules at runtime. Load a graph, compute a fixed point, change the inputs and inspect the results from Rust or the command line.

[doiito/ascent-interpreter](https://github.com/doiito/ascent-interpreter) is maintained independently from its origin, [pterror/ascent-interpreter](https://github.com/pterror/ascent-interpreter). This repository owns its roadmap, tests and releases. The shared history and licensing remain intact. The reference for language comparisons is [Ascent 0.8.1](https://docs.rs/ascent/0.8.1/ascent/).

**Release status.** This is a development candidate. The [current inventory](scripts/targets.tsv) requires 509 full-feature, 357 interpreter-only and 219 ASan integration tests. The two functional inventories run on native x86-64 and ARM64 under QEMU. The sanitizer suite runs on x86-64 with leak detection. [Validation history](docs/requirements/history.md#f05-05) records the shared-host measurements and their limits. **Production qualification is pending.** The [production gate](docs/requirements/release.md) requires dedicated hardware, a reviewed schema 2 baseline and a matching idle CPU. ARM64 validation here covers QEMU functionality only.

[Read the online documentation](https://doiito.github.io/ascent-interpreter/) or browse the [local overview](docs/index.md), [CLI guide](docs/guide/getting-started.md), [Rust embedding guide](docs/guide/embedding.md) and [execution architecture](docs/reference/architecture.md).

## Linux release downloads

Every successful [CI run](https://github.com/doiito/ascent-interpreter/actions/workflows/ci.yml) for a push to `master`, a pull request targeting `master` or a manual build automatically produces **release-assets**. Open the run summary and select **Download release-assets** or find it under **Artifacts**. The ZIP contains both Linux archives and `SHA256SUMS`. Extract the ZIP, then run `sha256sum --check SHA256SUMS` in the extracted directory. Use the run commit and `BUILD.json` to identify the exact build.

To download a specific CI build with GitHub CLI, replace `RUN_ID` with its numeric run ID.

```bash
gh run download RUN_ID --repo doiito/ascent-interpreter --name release-assets --dir dist
(cd dist && sha256sum --check SHA256SUMS)
```

CI artifacts expire according to the repository retention policy. Branch builds and pull requests do not create public releases.

### Tagged releases

Choose a version on [GitHub Releases](https://github.com/doiito/ascent-interpreter/releases). Download `SHA256SUMS` and the matching `.tar.gz` to an empty directory. Use `x86_64-unknown-linux-gnu` for x86-64 Linux with glibc or `aarch64-unknown-linux-musl` for ARM64 Linux. Each archive contains the CLI, its build record, README, changelog, both license texts and graph and macro examples.

```bash
sha256sum --check --ignore-missing SHA256SUMS &&
  tar -xzf ascent-interpreter-*.tar.gz &&
  cd ascent-interpreter-*/ &&
  ./ascent-interpreter --jit-stats --profile examples/paths.dl
```

Expect six reachable pairs and two compiled strata with zero fallbacks. The checksum covers the compressed file. Compare the commit in `BUILD.json` with the release tag.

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

## Input checks and execution limits

Write values of the declared type. For example, an `i32` column accepts `Value::I32(7)` and rejects a string or an `i64`. Register custom types under their declared names. Handle the result of `engine.update_program(new_program)?` when changing rules. Changing an existing relation's schema requires a new engine. AST consumers should handle `None` from `HeadItemNode::clause()`. Default lowering rejects unresolved rule macros, including calls inside disjunctions and multi-head rules.

```bash
cargo run --release --locked --offline -- --checked-arithmetic --max-rows 9 --max-bytes 4096 examples/paths.dl
```

The graph has three edges and six paths. A row limit of eight fails. In Rust use `engine.set_checked_arithmetic(true)` and `engine.set_relation_limits(Some(9), Some(4096))?`. Integer arithmetic wraps by default. Checked evaluation reports overflow and preserves explicit cast semantics. Both controls bypass native code. Relation budgets also disable compact joins and mutable relation access.

Budgets count unique rows and logical payloads across the engine, including pending rule output. Opaque custom values support row limits only. Use process limits for total memory and CPU. A failed rule discards its buffered output. Rebuild from input after errors because earlier rules can already have committed. See the [embedding guide](docs/guide/embedding.md) and [review record](docs/requirements/review.md).

## Reuse rules with local macros

```text
macro step($x: ident, $y: ident) { edge($x, $y) }
macro emit($x: expr, $y: expr) { two_hop($x, $y), mirror($y, $x) }
emit!(x, z) <-- step!(x, y), step!(y, z);
```

Run `cargo run --release --locked --offline -- --expand-macros examples/macros.dl` to get two forward pairs and their mirrors. In Rust use `Program::from_ast_with_macros(ast)`. Calls can nest in heads, bodies and disjunctions. Pass each variable explicitly. Recursive calls, undeclared parameters, implicit captures and oversized expansions are errors. See the [syntax reference](docs/reference/syntax.md) for bounds.

## WebAssembly command

Download the **wasm32-wasip1** artifact from the same CI run as the Linux packages. Extract it and use Node.js 22 or 24 from that directory.

```bash
sha256sum --check SHA256SUMS
node run-wasi.mjs ascent-interpreter.wasm --max-rows 9 examples/paths.dl
node run-wasi.mjs ascent-interpreter.wasm --expand-macros examples/macros.dl
```

This WASI Preview 1 build runs the single-threaded interpreter. Native JIT and multiple workers are unavailable. The runner gives the module access to the input file's parent directory. Use trusted modules and a dedicated input directory. See [Node's WASI security guidance](https://nodejs.org/api/wasi.html#security). Browser bindings and tag-based publication of this module are outside this release.

## Changes in this fork

- **Linux x86-64 and AArch64 JIT.** Shared validation and caching, architecture-specific machine code with dynasmrt 5.1.0, sorted intersections, indexed joins and fully bound anti-joins up to eight columns. AArch64 batches output before committing a round. x86-64 retains native projections and AVX2 paths. Invalid integer divisions and shifts skip the affected result. Short-circuiting is preserved.
- **Segmented JIT on x86-64 and ARM64.** Both backends use the entire stratum's writes to classify recursive inputs. Large strata can reuse unchanged code segments after a rule edit. All segments advance together once per round. Small strata try a single entry first.
- **On-demand column indices.** Scans and membership tests avoid building full interpreter column maps. The first lookup builds the requested column. Later writes maintain it. `Relation::indexed_columns()` reports the count, excluding recent rows, deduplication and JIT indices. Lattice value columns stay indexed to preserve replacement order.
- **Recursive JIT joins.** On x86-64, a linear recursive inner probe can defer full-index updates until its next full pass. A self-join keeps both delta directions. Packed scans protect the outer cursor from variable writes and reload wide-row addresses after possible growth.
- **Compact and parallel joins.** Eligible interpreted joins over binary i32 relations use contiguous neighbor lists. Workers divide the estimated probe work and can share a single high-degree key while preserving serial result order. Full packed inputs are borrowed directly. The default is one worker.
- **Predictable fallback.** Unsupported strata run in the interpreter. Use `--jit-stats`, REPL `:jit` or `Engine::jit_stats()` to see the most recent execution, cache hits and rejection reasons. The executed count includes cache hits. Input facts do not inflate rejection counts.
- **Bounded code reuse.** Independent engines can share a compiler. The whole-stratum cache accepts 256 entries by default and declines new entries when full. A separate segment cache can evict idle code and defaults to 256 entries and 16 MiB of executable capacity. The x86-64 backend now embeds the tuple set descriptor directly in each relation, eliminating a per-build allocation leak. Tuple storage, indices, compiler metadata and transient results still require a host memory budget.
- **Sparse updates.** The first incremental batch builds a reverse dependency index. Later batches visit affected layers in dependency order. Additions from sibling producers reach all readers. Rebuilding one branch preserves staged inputs in independent branches.
- **Recursive joins.** A single recursive rule can reuse the read-only input across iterations. Recent-column lookups are cleared with the corresponding rows and rebuilt before a generic fallback.
- **Incremental maintenance.** Retractions invalidate stale indices and recompute affected recursive and aggregate results, including relations produced by several rules. Use `run_incremental` with the changed input names and retracted input names.
- **Source reuse and aggregation.** Register named snippets in memory with `SourceRegistry`. Use a literal percentile with `agg p = (percentile(50.0))(x) in data(x)`. Groups use zero-based rank `floor(n * p / 100)` for `0 <= p < 100`. Empty groups produce no row. Repeated variables in aggregate inputs require equal values. Unknown aggregators and unbound aggregate inputs fail before rules write any facts. Empty positive inputs short-circuit interpreted joins without skipping negation or empty-group counts.
- **Reusable evaluation plans.** Full and incremental calls on a long-lived engine borrow the same compiled rules and dependency sets. Updating the program or registering an aggregate invalidates the plan. On x86-64 the planner records all input relations once, including negated and aggregate inputs.
- **Runtime profiling.** Pass `--profile` with or without `--jit`. The report shows plan reuse, elapsed time, failures and the actual execution path per stratum. Interpreted rules include attempt counts and timings. Fused native loops report one time for the whole stratum.
- **Opt-in aggregate semantics.** Select typed numeric results or register a trusted host aggregate using the Rust API. Indexed group scans use the smallest matching bucket. Invalid method calls in filters propagate errors instead of silently matching extra rows.
- **Execution controls.** Configure the iteration limit per stratum and an optional elapsed-time limit per run. The timer is cooperative. Large joins, compilation and host callbacks can run past the deadline. Discard partial results on failure and reconstruct from input facts.

The interpreter also supports stratified negation, disjunction, generators, lattices with `Dual`, registered custom types and optional Serde integration. See the [compatibility matrix](docs/requirements/ascent-compatibility.md) for exact coverage, aggregate type differences and deferred work. General-purpose parallel execution of arbitrary strata, arbitrary Rust expressions, arbitrary host macros and external BYODS storage are outside the current contract.

### Segmented JIT measurements

On a shared x86-64 host, 100 samples per case compared the default compiler with the whole-stratum compiler in the same binary. A single constant edit reused three of four segments at 128 rules and 15 of 16 at 512 rules.

| Recursive rules | Median preparation after edit, whole → default | Median warm evaluation, whole → default |
| --- | --- | --- |
| 128 | 354.60 → 89.25 µs | 1,269.40 → 186.25 µs |
| 512 | 1,894.75 → 230.25 µs | 726.25 → 734.20 µs |

The 128-rule evaluation also benefits from a different scan strategy. Four compilation workers increased cold latency on both workloads, so parallel compilation is opt-in. A 32-rule control retained one entry and took 0.88% longer on warm runs. The [full results](docs/requirements/history.md#f05-05) include dispersion and the initial regression. Both architectures executed 3,072 recursive rules in 96 segments with zero fallback. ARM64 results cover functionality under QEMU.

**The full performance comparison failed.** Against [4082cb8](https://github.com/doiito/ascent-interpreter/commit/4082cb8ea93f2d1379ceecda967f29887238e040), interpreted closure was 44.07% slower in the initial run. Reversing execution order produced mixed results (+11.74% on CPU 15 and −13.10% on CPU 18). The reference varied by more than 17% on both CPUs. The [repeat measurements](docs/requirements/history.md#闭包解释复核) leave the original failure open for dedicated-host testing.

### Earlier F14 JIT and interpreter measurements

A diagnostic run against [47c9519](https://github.com/doiito/ascent-interpreter/commit/47c95193a7be957b80993065cd1e63ef70fbe1b6) used the same logical CPU and 20 samples per case. Times include fresh engine creation and input loading. Negative changes mean lower median times.

| Workload | Interpreter | Cold JIT | Hot JIT |
| --- | ---: | ---: | ---: |
| 100-node closure | 472.06 µs (+4.78%) | 274.44 µs (−27.17%) | 219.08 µs (−20.42%) |
| 20-node triangle detection | 73.19 µs (−28.63%) | 103.08 µs (+4.02%) | 45.43 µs (−15.96%) |

**The stability gate failed.** Cold triangle relative median absolute deviation was 12.63% for the reference and 12.96% for the candidate, above the 10% limit. No physical core passed the idle check. The [validation record](docs/requirements/history.md#f14-性能证据) covers the full comparison, stage timings and earlier failures.

### Independent join measurements

For four independent filtered joins with 8,192 left rows and 128 neighbors per key, a separate 20-sample run measured a median of 8.085 ms with one worker and 5.029 ms with four. Relative median absolute deviations were 2.6% and 11.5%. Parallel dispatch remains opt-in.

### Allocator experiment

We kept the release allocator unchanged. In a separate x86-64 experiment with four workers, mimalloc reduced median evaluation time on musl by 22.66% for uniform joins and 24.96% for large independent joins. Compared with the current GNU build using its system allocator, the musl + mimalloc build took longer across all four workloads when input loading, validation and teardown were included. For the large independent joins, median peak resident memory rose from 13.6 to 62.7 MiB. See the [four-build comparison](docs/requirements/history.md#分配器试验) for all 4,480 samples summarized by workload, variability and the limits of this shared-host experiment. The library leaves allocator selection to the embedding application.

### Skewed join measurements

In a synthetic case, the first 1,024 of 4,096 left rows produced all 131,072 candidate pairs. The previous four-worker configuration fell back in all 20 runs. The revised partitioner completed all 20 without fallback. Median evaluation time fell from 17.185 to 1.192 ms. On the uniform workload the four-worker median moved from 2.222 to 2.107 ms. The skewed single-worker median rose by 1.4%. These shared-host results describe the tested workloads. See the [method and samples](docs/requirements/history.md#倾斜与均匀负载) for the full comparison.

### Earlier paired measurements

In a paired x86-64 Release comparison with [0fb3de2](https://github.com/doiito/ascent-interpreter/commit/0fb3de20ee8ae8686cda812a787beb7e5314f70b), the longer sampling window for [the previous candidate](https://github.com/doiito/ascent-interpreter/commit/03a8daa1e22f47c02867dce191d5294537642013) produced these medians. Each graph case includes a fresh engine and fact insertion. Hot runs reuse compiled code.

| Workload | Earlier cold JIT | Previous candidate cold JIT | Earlier hot JIT | Previous candidate hot JIT |
| --- | ---: | ---: | ---: | ---: |
| 100-node closure | 497.86 µs | 383.79 µs | 364.32 µs | 333.80 µs |
| 20-node triangle detection | 122.19 µs | 83.76 µs | 72.96 µs | 52.35 µs |

All four JIT cases stayed within the 10% variability limit in this comparison. Closure interpretation and incremental plan reuse exceeded it in the candidate. A separate synthetic join with 1,048,576 probes and 8,192 results took 7.192 ms with one compact worker and 3.885 ms with four. The single-worker sample had high variability. These numbers describe a shared host and synthetic inputs. See the [full results and failed checks](docs/requirements/history.md) for the limits of this comparison.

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

## Parallel evaluation across strata

Use `--layer-workers 4 --profile` or `engine.set_layer_workers(4)?` for multiple independent joins. Full runs can execute adjacent non-recursive strata concurrently. Each needs one eligible two-input i32 join and at least one input of 1,024 rows or more. Shared reads are allowed. Dependencies, repeated outputs, negation, aggregates and recursive rules form barriers. Workers build private results. The engine joins all workers before committing in stratum order.

The default is one worker. Counts range from 1 to 32. Cross-stratum and within-join workers never nest. JIT-enabled engines, relation budgets and incremental calls stay on their usual paths. A batch fits at most 1,048,576 input rows and 262,144 candidate rows before deduplication. On candidate overflow all private output is discarded and the engine resumes ordinary scheduling. Check `parallel_strata`, `peak_layer_workers` and `layer_capacity_fallbacks` before attributing a speedup to this feature.

Each batch shares a read-only view per input and one adjacency index per right relation and key column. Four eligible strata using the same right key in a single batch build one index and reuse it three times. Check `adjacency_builds`, `adjacency_reuses` and `snapshot_reuses` with `--profile`. The views expire before the next batch. Output buffers remain private to each worker.

Try the [shared input example](examples/shared.dl) from the source tree or an extracted Linux package.

```bash
./ascent-interpreter --profile --layer-workers 4 examples/shared.dl > shared.out
```

Use `target/release/ascent-interpreter` when building from source. The profile shows `parallel_strata=4`, `adjacency_builds=1 adjacency_reuses=3 snapshot_reuses=6` and `pruned_probes=4084`. The file contains all relations, including the six pairs in `less`.

`cargo bench --locked --offline --bench scaling` measures four independent joins and the single-entry baseline for 8, 32 and 128 recursive rules.

### Reusing JIT code after a rule edit

With `--jit` or `Engine::enable_jit()`, eligible strata of 128 or more rules use segments of up to 32 complete rules. A smaller stratum can also split if its single entry exceeds 512 KiB. A segment that exceeds this limit is retried at a smaller width. If any segment cannot be admitted, the entire stratum runs in the interpreter. Execution errors still propagate.

Try the controls on the small paths example by forcing a width of one. Both commands produce the same six reachable pairs.

```bash
target/release/ascent-interpreter --jit-stats --profile --jit-segment-rules 1 --jit-workers 2 examples/paths.dl
target/release/ascent-interpreter --jit-stats --no-segments examples/paths.dl
```

`--jit-segment-rules N` sets both the threshold and maximum width to N (1–256). `--jit-workers N` allows 1–32 workers to compile missing segments. The default is one. Workers never execute the rules. `--no-segments` restores the original whole-stratum compiler and conflicts with the two tuning flags. All three options enable JIT.

Keep a shared compiler across runs to reuse code. The default segment cache evicts idle entries at 256 segments or 16 MiB of executable buffer capacity. Its limits exclude the separate 256-entry whole-stratum cache, temporary assembly buffers, indices and relation data.

```rust
use ascent_interpreter::eval::{SegmentConfig, SharedJitCompiler};

let compiler = SharedJitCompiler::with_segments(SegmentConfig {
    workers: 2,
    max_code_bytes: 8 * 1024 * 1024,
    ..Default::default()
}).unwrap();
// Call engine.set_jit_compiler(compiler.clone()) on each engine.
```

`--jit-stats` reports segment hits, compilations, splits, evictions, rejections, peak compilation workers and resident capacity. With `--profile`, `emitted_code_bytes` counts newly admitted instructions. A fully cached stratum emits zero bytes. A partial hit reuses instructions without counting as a whole-stratum hit.

Run `cargo bench --locked --offline --bench segments` to compare cold, single-edit and warm runs over 100 samples per case. In its CSV, worker count 0 selects the whole-stratum control. `python3 -B scripts/segments.py` builds the same benchmark, checks all 2,400 samples and saves the raw CSV and a JSON summary under `target/measurements`. The 128-rule test reuses three of four segments after changing a single constant. See the [cache design](docs/requirements/extension-design.md) and [validation record](docs/requirements/history.md#f05-05).

On the [shared-host measurements](docs/requirements/history.md#跨层与大层), four-worker evaluation of the two filtered workloads took 56% and 47% less time than the previous revision with four workers. One worker was fastest on both optimized workloads. Start with the default and measure your own data. The first 64-stratum full rerun exceeded the regression limit. Four follow-up comparisons did not reproduce it. Production qualification remains pending.

## Choosing a join path

With JIT enabled, eligible strata run as machine code first. In the interpreter, rules such as `path(x,z) <-- edge(x,y), edge(y,z);` can use a compact adjacency index. The two inputs must be binary i32 relations sharing one variable. The rule may add a fully bound membership test and signed less-than conditions. When a comparison cannot hold for any right-hand value, the engine skips the probe. `pruned_probes` counts these skipped left rows or row fragments. A single head projects two or three variables. Other shapes use the generic evaluator.

```bash
target/release/ascent-interpreter --profile --join-workers 4 examples/paths.dl
target/release/ascent-interpreter --profile --no-compact-joins examples/paths.dl
```

Use `engine.set_join_workers(4).unwrap()` to request up to four workers or `engine.set_compact_joins(false)` to compare against generic evaluation. The range is 1 to 32. Small joins stay serial, including this example. The worker limit grows by one for each 1,024 left rows. Inspect `engine.join_stats()` for the actual worker count, packed views and capacity fallbacks. Concurrent engines each have their own limit.

On `examples/paths.dl`, the default interpreter reports `packed_views=2` and `adjacency_builds=1 adjacency_reuses=2` and returns six reachable pairs. With the JIT enabled, two strata run native code. The x86-64 native path skips recent-row copies and indices for inputs that the current stratum only reads. Repeated probes of the same column can reuse the reserved-key check during validation. See the [F15 design and limits](docs/requirements/optimization.md#f15). For a long-lived engine, enable profiling and inspect `execution_profile().unwrap().reused_dependencies` after incremental evaluation.

A recursive layer can keep one full read-only left snapshot or right adjacency index. It discards that data when the layer returns. See the [incremental design](docs/requirements/incremental-optimization.md) for lifetime and invalidation rules. Sparse keys use a map of group numbers. Each input is limited to 1,048,576 rows on this path. All partitions and delta passes of a rule evaluation share a limit of 262,144 candidates after filtering and before deduplication. A hot key can use the remaining budget. Exceeding the limit discards all pending candidates and reruns the rule through the generic path.

`--profile` reports `packed_views` for direct reads of full packed inputs. A probe slot covers one neighbor or one left row with no matching neighbors. `parallel_slots` counts the total work assigned in completed parallel passes, and `peak_partition_slots` reports the largest single assignment. These are work counts. Measure elapsed time separately, especially when filters remove most pairs.

Use `--profile --jit-stats` to see the number of new executable buffers and three timing totals. Preparation covers validation, cache lookup, lock waits and compilation. Setup includes the first indices and runtime context. Execution includes callbacks and later index maintenance. The Rust equivalents are `engine.jit_stats().emitted_buffers` and `engine.jit_stats().timings`.

## Interactive use

Enter statements ending in `;`. Run `:help` to list all commands.

| Command | Action |
| --- | --- |
| `:relations`, `:count path`, `:dump` | Inspect relation sizes or contents |
| `:query path(1, _)` | Select rows by pattern |
| `:undo`, `:retract edge(1, 2);` | Undo a statement or remove a fact |
| `:jit`, `:source` | Inspect the latest execution or accumulated rules |
| `:clear`, `:quit` | Reset the session or exit |

## Publishing a version

Run [Release](https://github.com/doiito/ascent-interpreter/actions/workflows/release.yml) manually on the intended branch to test CI and download the `release-assets` artifact without publishing. For a local rehearsal with the cross compiler and QEMU configured, run `scripts/check.sh feature F09`.

1. Update the package version in `Cargo.toml`, refresh `Cargo.lock` and `fuzz/Cargo.lock`, finalize the changelog and commit the reviewed changes.
2. After the rehearsal passes, push an annotated tag named `v` followed by the exact package version. The workflow runs CI again and creates a GitHub Release with both archives and `SHA256SUMS`. A version such as `v1.2.3-rc.1` is marked as a prerelease.
3. If you publish a mutable release through GitHub first, the workflow can add missing files. It never replaces existing assets. Prefer the tag path for immutable releases.

See the [release runbook](docs/requirements/release-automation.md) for commands and recovery. This workflow distributes CLI binaries on GitHub. It does not publish a crate or approve a production deployment.

## Build and verify

See [AGENTS.md](AGENTS.md) for the code map, contributor workflow and JIT review checklist. Each checkout keeps its own build outputs.

The pinned development gates use Rust 1.98.1, edition 2024, resolver 3, GCC and G++ 14.2.0 and two build jobs. Python 3.11+ runs the inventory, traceability and benchmark checks. Set `ASCENT_GCC_BIN` if the native compilers are outside PATH.

```bash
cargo fetch --locked
scripts/check.sh local
scripts/check.sh feature F04
scripts/check.sh feature F05
scripts/check.sh feature F07
scripts/check.sh feature F08
scripts/check.sh feature F10
scripts/check.sh feature F12
rustup target add wasm32-wasip1
scripts/check.sh feature F13
scripts/check.sh feature F14
scripts/check.sh feature F15
scripts/check.sh verified
scripts/check.sh perf
```

F13 requires Node.js with WASI Preview 1 support. It runs the packaged module on success and failure paths. The parser test harnesses have their own lockfile. Run `cargo fetch --locked --manifest-path fuzz/Cargo.toml` once, then `scripts/check.sh feature F11` to verify the local dependency and compile-check both entry points offline.

For musl cross-checks, install the `aarch64-unknown-linux-musl` Rust target and set `ASCENT_ARM64_PREFIX` to the GCC 14.2.0 tool prefix ending in `aarch64-linux-musl`. The ARM64 functional gate runs both the JIT and interpreter suites under QEMU on an x86-64 host. It requires an emulator. Use `scripts/check-arm64-cross.sh` with no runner for compilation and linting only.

```bash
export ASCENT_ARM64_RUNNER="$(command -v qemu-aarch64-static)"
scripts/check.sh feature F06
```

Use `scripts/check.sh perf --scan-cores` for an eight-second observation of all available physical cores and their hardware threads. It saves a report and returns a nonzero status when no core qualifies. It never launches a benchmark.

For phase and join measurements, run these benchmarks separately on an idle native host. The first emits paired cold and warm samples. In both join experiments, worker count zero denotes the generic path. The `--skew` case puts every match in the first quarter of the left input and reports completed workers and capacity fallbacks. Supply a trusted earlier Criterion executable for a paired comparison, and select an available logical CPU.

```bash
source scripts/env.sh
cargo bench --locked --offline --profile release --all-features --bench stages
cargo bench --locked --offline --profile release --all-features --bench joins
cargo bench --locked --offline --profile release --all-features --bench joins -- --skew
scripts/check.sh perf --reference-binary "$PRIOR_BENCH" --cpu "$ASCENT_PERF_CPU" --require-stable
```

The performance gate covers transitive closure and triangle detection in interpreted, cold JIT, shared JIT and Ascent macro modes. Two more cases measure repeated full and incremental evaluation of a 64-rule program. Hot JIT must beat interpretation on both graph workloads. A reviewed, same-machine baseline adds a 15% regression budget. For a release baseline, add `--require-quiet` to check the selected core and its hardware threads for competing load before measurement. The production gate requires this check and verifies that both reports use the same pinned CPU and sampling settings, with relative median absolute deviation at most 10% on every workload. Raw samples are retained under `target/measurements`. See the [optimization design](docs/requirements/optimization.md) for limits and methodology. Emulation only supplies functional evidence. Production approval requires native testing on both architectures, leak diagnostics and a reviewed baseline. See the [runtime design](docs/requirements/runtime-design.md), [measurements and limits](docs/requirements/history.md), [release checks](docs/requirements/release.md), [requirements](docs/requirements/requirements.md), [the dual-architecture design](proposal/双架构JIT优化方案.md) and the [changelog](CHANGELOG.md).

## License

[MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE)
