# Embedding ascent-interpreter as a Rust Library

This guide shows how to use `ascent-interpreter` as a library to parse, evaluate, and query Datalog programs from Rust code.

## 1. Setup

Add the crate to your `Cargo.toml`:

```toml
[dependencies]
ascent-interpreter = { git = "https://github.com/doiito/ascent-interpreter" }
syn = "2"
```

For local development, use a path dependency instead:

```toml
[dependencies]
ascent-interpreter = { path = "../ascent-interpreter" }
syn = "2"
```

The `jit-asm` feature is on by default. To disable it (interpreter-only, no platform restriction):

```toml
ascent-interpreter = { path = "...", default-features = false }
```

## 2. Basic Usage

The full flow is: parse the source into an AST, lower to IR, create an engine, insert facts, run to fixpoint, and query results.

```rust
use ascent_interpreter::eval::{Engine, value::Value};
use ascent_interpreter::ir::Program;
use ascent_interpreter::syntax::AscentProgram;

fn main() {
    // 1. Parse the Datalog source
    let source = r#"
        relation edge(i32, i32);
        relation path(i32, i32);

        path(x, y) <-- edge(x, y);
        path(x, z) <-- edge(x, y), path(y, z);
    "#;
    let ast: AscentProgram = syn::parse_str(source).unwrap();

    // 2. Lower AST to IR
    let program = Program::from_ast(ast).unwrap();

    // 3. Create the evaluation engine
    let mut engine = Engine::new(program);

    // 4. Insert ground facts
    engine.insert("edge", vec![Value::I32(1), Value::I32(2)]).unwrap();
    engine.insert("edge", vec![Value::I32(2), Value::I32(3)]).unwrap();
    engine.insert("edge", vec![Value::I32(3), Value::I32(4)]).unwrap();

    // 5. Run to fixpoint (semi-naive evaluation)
    engine.run().unwrap();
    engine.materialize();

    // 6. Query results
    let path = engine.relation("path").unwrap();
    println!("path has {} tuples:", path.len());
    for tuple in path.iter() {
        println!("  ({}, {})", tuple[0], tuple[1]);
    }
}
```

Output:

```
path has 6 tuples:
  (1, 2)
  (1, 3)
  (1, 4)
  (2, 3)
  (2, 4)
  (3, 4)
```

## 3. Working with Values

The `Value` enum represents all runtime values. Create values with constructors, read them back with accessor methods.

### Creating values

```rust
use ascent_interpreter::eval::value::Value;

// Primitive types
let i = Value::I32(42);
let b = Value::Bool(true);
let c = Value::Char('x');
let u = Value::U64(1000);

// Strings (interned automatically)
let s = Value::string("hello");

// Unit
let unit = Value::Unit;
```

### Reading values from results

```rust
let path = engine.relation("path").unwrap();

for tuple in path.iter() {
    // Each tuple is a &[Value] slice
    let from = tuple[0].as_i32().unwrap();
    let to = tuple[1].as_i32().unwrap();
    println!("{from} -> {to}");
}
```

### Checking relation contents

```rust
// Number of tuples
let count = engine.relation("path").unwrap().len();

// Check if a specific tuple exists
let exists = engine.relation("path").unwrap().contains(
    &[Value::I32(1), Value::I32(3)]
);
```

### Display

`Value` implements `Display`, so you can print values directly:

```rust
for tuple in engine.relation("path").unwrap().iter() {
    println!("({}, {})", tuple[0], tuple[1]);
}
```

## 4. Incremental Evaluation

After an initial `run()`, you can add new facts and re-evaluate only the affected strata using `run_incremental()`.

```rust
use ascent_interpreter::eval::{Engine, Value};
use ascent_interpreter::ir::Program;
use ascent_interpreter::syntax::AscentProgram;

let source = r#"
    relation edge(i32, i32);
    relation path(i32, i32);
    path(x, y) <-- edge(x, y);
    path(x, z) <-- edge(x, y), path(y, z);
"#;
let ast: AscentProgram = syn::parse_str(source).unwrap();
let program = Program::from_ast(ast).unwrap();
let mut engine = Engine::new(program);
engine.set_profiling(true);

// Initial facts and evaluation
engine.insert("edge", vec![Value::I32(1), Value::I32(2)]).unwrap();
engine.insert("edge", vec![Value::I32(2), Value::I32(3)]).unwrap();
engine.run().unwrap();
engine.materialize();
assert_eq!(engine.relation("path").unwrap().len(), 3);

// Add a new edge and re-evaluate incrementally
engine.insert("edge", vec![Value::I32(3), Value::I32(4)]).unwrap();

let rederived = engine.run_incremental(&["edge"], &[]).unwrap();
assert!(rederived.contains("path"));
assert!(!engine.execution_profile().unwrap().reused_dependencies);
engine.materialize();
assert_eq!(engine.relation("path").unwrap().len(), 6);
```

### Source tagging and retraction

You can tag facts with a source ID so you can retract them later:

```rust
// Create a source tag
let src = engine.intern_source("file_a.rs");

// Insert facts tagged with a source
engine.insert_with_source("edge", vec![Value::I32(10), Value::I32(20)], src).unwrap();
engine.insert_with_source("edge", vec![Value::I32(20), Value::I32(30)], src).unwrap();
engine.run().unwrap();

// Later: retract all facts from that source
let removed = engine.retract_source(src);
println!("removed {removed} tuples");

// Re-derive without those facts
engine.run_incremental(&[], &["edge"]).unwrap();
assert!(engine.execution_profile().unwrap().reused_dependencies);
engine.materialize();
assert_eq!(engine.relation("path").unwrap().len(), 6);
```

### Parallel join controls

Call `engine.set_join_workers(n)?` with a limit from 1 to 32. Eligible binary i32 equijoins use read-only slices of full packed inputs and copy recent or generic pairs into temporary buffers. Each worker visits a disjoint range of the ordered probe stream. A large neighbor list may span several workers. The engine joins all workers and commits results in input order. The default limit is one.

All workers and delta variants of the current rule evaluation share the same limit of 262,144 accepted candidates before deduplication. On overflow the engine drops these buffers and evaluates the rule generically. Use `engine.join_stats()` after a run to check `packed_views`, `parallel_evaluations`, `peak_workers` and `capacity_fallbacks`. For a single parallel pass, compare `peak_partition_slots` with `parallel_slots` divided by the worker count. The total accumulates across passes while the peak describes a single partition. Use `engine.set_compact_joins(false)` to disable the optimization. See the [design and limits](../requirements/optimization.md).

With profiling enabled, `engine.jit_stats().timings` reports elapsed time in preparation, setup and execution for JIT-enabled builds. The number of new executable buffers is available as `emitted_buffers` even when profiling is disabled.

### Scheduling independent strata

`engine.set_layer_workers(n)?` allows 1 to 32 workers. The default is one. A full interpreted evaluation can run adjacent, non-recursive, single-rule joins with two i32 inputs in parallel. At least one input must contain 1,024 rows. Shared inputs are read-only. The entire batch has at most 1,048,576 input rows counted per use and 262,144 output candidates. Exceeding the output cap discards all private buffers and returns to ordinary scheduling. Worker failures return `JoinWorker`. A timeout before commit discards the batch.

Join workers never run inside layer workers. JIT-enabled engines, incremental runs, disabled compact joins and relation budgets bypass cross-stratum dispatch. The last run's `join_stats()` includes `layer_batches`, `parallel_strata`, `peak_layer_workers` and `layer_capacity_fallbacks`. A batch borrows each input once. Joins on the same right relation and column share an immutable index. `adjacency_builds` and `adjacency_reuses` include work discarded on capacity fallback. `snapshot_reuses` counts repeated access to a batch input or a recursive left snapshot. `pruned_probes` counts rows or fragments skipped before individual neighbor comparisons in completed joins. Parallel rule timings include waiting for a shared index, overlap and exclude ordered commit time. Measure `run()` to compare end-to-end costs.

### Incremental updates and recursive joins

Report added inputs with `engine.run_incremental(&["edge"], &[])?` and removed inputs with `engine.run_incremental(&[], &["edge"])?`. Include all changed inputs that feed a common branch. The engine preserves new rows across multiple writers of the same output. An unrelated input can wait for its own batch. Use separate relations for external input and derived rows.

With profiling enabled, `engine.execution_profile().unwrap().reused_dependencies` distinguishes the initial dependency index build from subsequent incremental uses. In a single recursive join rule, `engine.join_stats()` reports `adjacency_builds`, `adjacency_reuses` and `snapshot_reuses`. The cached side must be read-only in the current layer. The cache expires when that layer returns. If a compact join falls back after advancing recent rows, `restored_indices` counts the generic indices restored before evaluation. See the [incremental design](../requirements/incremental-optimization.md).

## 5. Custom Types

Register custom Rust types with the engine so they can appear as values in relations.

Your type must implement `Clone + Eq + Hash + Ord + Debug + Display + Send + Sync`.

```rust
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Point {
    x: i32,
    y: i32,
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Point({}, {})", self.x, self.y)
    }
}

// Register the type with a constructor and destructor
engine.register_type(
    "Point",
    // Constructor: build a Point from Value arguments
    |args| {
        let x = args.get(0)?.as_i32()?;
        let y = args.get(1)?.as_i32()?;
        Some(Value::custom(Point { x, y }))
    },
    // Destructor: extract fields from a Point value
    |val| {
        let p = Engine::downcast_custom::<Point>(val)?;
        Some(vec![Value::I32(p.x), Value::I32(p.y)])
    },
);
```

Once registered, the type can be used in Datalog source:

```text
relation points(Point);
points(Point(1, 2));
points(Point(3, 4));
```

## 6. JIT Compilation

The JIT compiler generates x86-64 or AArch64 machine code for eligible strata.

::: warning Platform support
On x86-64 and AArch64, call `enable_jit()` before `run()` and inspect `jit_stats()` for compiled strata and fallback reasons. On other targets, the interpreter is available without the JIT API.
:::

### Feature flags

`jit-asm` is the default feature. To opt out:

```toml
ascent-interpreter = { path = "...", default-features = false }
```

To explicitly enable (no-op if already default, useful in transitive dependencies):

```toml
ascent-interpreter = { path = "...", features = ["jit-asm"] }
```

`jit-asm` implies `jit` and `specialized`.

### Enabling JIT at runtime

```rust
let mut engine = Engine::new(program);

// Enable JIT — returns Err if initialization fails
engine.enable_jit()?;

// Insert facts and run as normal
engine.insert("edge", vec![Value::I32(1), Value::I32(2)])?;
engine.run()?;
engine.materialize();
```

Rules that the JIT cannot compile fall back to the interpreter automatically. No code changes are needed beyond calling `enable_jit()`.

### Sharing JIT state across engines

If you create multiple engines for the same program (e.g., for different datasets), you can share the compiled JIT code to avoid recompilation:

```rust
let mut engine1 = Engine::new(program.clone());
engine1.enable_jit()?;
engine1.run()?;

// Extract the shared JIT handle
let jit_handle = engine1.share_jit_compiler().unwrap();

// Inject into a second engine — no recompilation needed
let mut engine2 = Engine::new(program);
engine2.set_jit_compiler(jit_handle);
engine2.insert("edge", vec![Value::I32(10), Value::I32(20)])?;
engine2.run()?;
engine2.materialize();
```

`enable_jit()` uses two independent caches. Up to 256 whole-stratum entries serve small strata. From 128 rules, the default compiler groups up to 32 rules per segment. Entries that exceed 512 KiB can also split. Up to 256 segments share 16 MiB of executable buffer capacity. Only idle segments can be evicted. Temporary buffers, data and other caches use additional memory.

```rust
use ascent_interpreter::eval::{SegmentConfig, SharedJitCompiler};

let shared = SharedJitCompiler::with_segments(SegmentConfig {
    min_rules: 64,
    rules_per_segment: 16,
    max_entries: 128,
    max_code_bytes: 8 * 1024 * 1024,
    workers: 2,
}).unwrap();
engine.set_jit_compiler(shared.clone());
engine.run()?;
let stats = engine.jit_stats().segments;
println!("{} cached segments, {} new", stats.hits, stats.compiled);
```

The threshold must be positive. Width is 1–256, entry count is 0–4,096 and compilation workers are 1–32. Zero entries or zero bytes rejects every segmented batch. The default worker count is one. A single miss runs on the caller. A shared compiler serializes cache changes and can compile multiple misses in parallel. Executing engines keep their own frames. Reuse the handle across program revisions to benefit from partial hits. Changing earlier rules can change later offsets and invalidate later segments.

`SharedJitCompiler::with_cache_limit(n)` restores single entries for all strata. Once full, this cache serves hits and sends new shapes to the interpreter. Drop all handles and engines to release the compiler.

`jit_stats()` reports the latest run of this engine. `compiled_strata` counts strata that executed generated code, including `cache_hits`. The compiler can be shared across threads. Each worker creates its own engine.

## 7. Error Handling

### Parsing errors

`syn::parse_str` returns a `syn::Error` on malformed input:

```rust
let result = syn::parse_str::<AscentProgram>("not valid datalog !!!");
match result {
    Ok(ast) => { /* proceed */ }
    Err(e) => eprintln!("parse error: {e}"),
}
```

### Rule macros

Use `Program::from_ast_with_macros(ast)` to accept [bounded local templates](../reference/syntax.md#program-local-macros). Registered fragments participate in the same namespace. Both lowering functions consume the AST. Clone it if you need both. `MacroParamKind::Ident` and `MacroParamKind::Expr` correspond to their written names. Inspect the option returned by `HeadItemNode::clause()` before reading a parsed head.

### Lowering errors

`Program::from_ast` returns `Result<Program, String>`. Errors include undefined relations, arity mismatches, and stratification failures:

```rust
let ast: AscentProgram = syn::parse_str(source).unwrap();
match Program::from_ast(ast) {
    Ok(program) => { /* proceed */ }
    Err(msg) => eprintln!("lowering error: {msg}"),
}
```

### JIT initialization errors

`enable_jit()` returns `Result<(), EvalError>`.

```rust
if let Err(e) = engine.enable_jit() {
    eprintln!("JIT unavailable: {e}, falling back to interpreter");
    // engine still works — just runs interpreted
}
```

### Insert errors

`insert()` returns `Result<bool, EvalError>`. It returns `Ok(false)` if the tuple was a duplicate (already present). Handle the following errors before retrying a write.

- A column mismatch returns `ColumnTypeMismatch` with a zero-based column index. Match the declared integer width and register custom types before writing.
- Configured budgets can reject the next distinct row or an opaque payload.
- **Arity mismatch**: the tuple length does not match the relation's declared arity.
- **Unknown relation**: the relation name was not declared in the program.

```rust
use ascent_interpreter::eval::error::EvalError;

// Err — relation "foo" was never declared
let result = engine.insert("foo", vec![Value::I32(1)]);
assert!(matches!(result, Err(EvalError::UnknownRelation(_))));

// Err — edge is arity 2 but we gave 3 values
let result = engine.insert("edge", vec![Value::I32(1), Value::I32(2), Value::I32(3)]);
assert!(matches!(result, Err(EvalError::ArityMismatch { .. })));
```

### Arithmetic, schemas and relation limits

```rust
engine.set_checked_arithmetic(true);
engine.set_relation_limits(Some(100_000), Some(64 * 1024 * 1024))?;
engine.update_program(new_program)?;
engine.run()?;
```

Existing relations retain their schema. Handle `SchemaChange` by creating a fresh engine. Checked evaluation catches integer addition, subtraction, multiplication, signed minimum negation and absolute value, signed minimum division and remainder by -1, implicit integer narrowing and legacy summation overflow. Explicit casts keep their existing meaning. Both checked arithmetic and budgets bypass native entries, even on cache hits.

The two optional limits cover committed rows and distinct pending output across relations. Logical bytes include tuple headers, value slots, nested values and each occurrence of a string. Use row limits alone for opaque host objects. Allocator overhead, indices, intern tables and host callbacks require separate process controls. The engine rejects limits below current use. A failing rule loses its pending batch. Rebuild from input to discard any earlier writes. With a budget, `relation_mut` returns `None` and compact joins are disabled. Calling `set_relation_limits(None, None)?` restores normal routing. Standalone `Relation` instances bypass engine checks.

### Iteration limit

By default, evaluation stops after 10,000 fixpoint iterations (to guard against non-terminating programs). You can adjust this:

```rust
engine.set_max_iterations(100_000);
```

Exceeding the per-stratum bound returns `EvalError::IterationLimitExceeded`. For a separate elapsed-time budget use `engine.set_timeout(Some(std::time::Duration::from_secs(5)))`. Each full or incremental call starts a fresh timer. Expiration at a checkpoint returns `EvalError::Timeout`. A large join or host callback can exceed the budget. Discard partial results and restore the engine from its input facts after an error.

### Registered sources

Use `SourceRegistry::register("graph::paths", body)` to register declarations and rules, then call `registry.parse("include_source!(graph::paths);")`. Paths are resolved only in that registry. Duplicate names, missing fragments, nested includes and conflicting relation declarations are errors. See the [compatibility matrix](../requirements/ascent-compatibility.md) for the tested subset.

## Inspecting full column indices

After `engine.materialize()`, use `engine.relation("path").unwrap().indexed_columns()` to inspect a declared relation. Iteration and membership queries leave unused columns unindexed. A first `lookup` on a valid column can scan the whole relation and allocate a map. Repeated lookups reuse it. Retraction that renumbers rows discards the maps. The count excludes native and recent indices, as well as the membership table. A lattice maintains its value column even before the first query. Include index memory in the host's memory limit.
