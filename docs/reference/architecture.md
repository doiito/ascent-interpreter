# Architecture

This page describes how the interpreter is organized and how data flows from source text to evaluated results.

## Module Structure

The codebase is a single Rust crate with modules (previously separate sub-crates, merged into the root crate):

| Module | Purpose |
|--------|---------|
| `syntax` | Parser (syn-based) and desugaring passes |
| `ir` | Intermediate representation, lowered from AST |
| `eval` | Semi-naive evaluation engine with expression evaluator |
| `eval::jit` | x86-64 and AArch64 asm JIT compiler (behind the `jit-asm` feature) |
| `main` | CLI binary (REPL and file execution) |

### Feature Flags

| Feature | Description |
|---------|-------------|
| `jit-asm` | x86-64 and AArch64 asm JIT compiler via `dynasmrt` (implies `jit` and `specialized`). **Default.** |
| `specialized` | Packed u32 storage for arity-specialized relations |
| `jit` | Low-level JIT plumbing (not useful on its own) |
| `serde` | Serde-based custom type registration |

The `jit-asm` feature exposes `enable_jit()` on x86-64 and AArch64. Other architectures use the interpreter.

### Dependencies

```mermaid
graph LR
    main --> syntax
    main --> ir
    main --> eval
    ir --> syntax
    eval --> ir
    eval --> syntax
```

## Data Flow

```mermaid
flowchart LR
    Source["Source text"] --> Parse
    Parse --> AST["AST"]
    AST --> Desugar
    Desugar --> DAST["Desugared AST"]
    DAST --> Lower
    Lower --> IR["IR"]
    IR --> Evaluate
    Evaluate --> Results
```

Each phase is described below.

## Parsing

The parser reuses [syn](https://docs.rs/syn) to parse Ascent syntax directly from a string:

```rust
syn::parse_str::<AscentProgram>(input)
```

This works without a proc-macro context because the grammar is defined with `derive-syn-parse` and manual `syn::Parse` implementations.

**Key AST types:**

| Type | Description |
|------|-------------|
| `AscentProgram` | Top-level program: relations, rules, macros |
| `RelationNode` | Relation or lattice declaration |
| `RuleNode` | Rule: `head <-- body;` |
| `BodyItemNode` | Body clause variant (Clause, Generator, Agg, Negation, Disjunction, Cond) |
| `HeadItemNode` | Head clause variant |

## Desugaring

Four passes transform the AST into a simpler form before lowering. They run in this order:

### 1. Disjunctions

Expands `(a | b)` syntax into multiple rules:

```
// Before
path(x, z) <-- edge(x, y), (edge(y, z) | path(y, z));

// After
path(x, z) <-- edge(x, y), edge(y, z);
path(x, z) <-- edge(x, y), path(y, z);
```

### 2. Pattern Arguments

Converts structured patterns in clause arguments to explicit `if let` conditions:

```
// Before
foo(Some(x)) <-- bar(Some(x));

// After
foo(Some(x)) <-- bar(__tmp0), if let Some(x) = __tmp0;
```

### 3. Wildcards

Replaces `_` with fresh variable names so each wildcard is independent:

```
// Before
path(x, _) <-- edge(x, _);

// After
path(x, __wild0) <-- edge(x, __wild1);
```

### 4. Repeated Variables

Converts repeated variable occurrences in the same clause into equality checks:

```
// Before
self_loop(x) <-- edge(x, x);

// After
self_loop(x) <-- edge(x, __x0), if x == __x0;
```

A `GenSym` helper generates unique identifiers across all passes.

## Lowering

`Program::from_ast()` converts the desugared AST into the IR. Desugaring is called automatically if it hasn't been applied yet.

**What changes during lowering:**

- AST node types (`RuleNode`, `BodyItemNode`, ...) become IR types (`Rule`, `BodyItem`, ...)
- Negation (`!rel(x)`) is lowered to an `Aggregation` with the `not` aggregator
- Clause arguments are classified as `Var(String)` or `Expr(syn::Expr)`

**What stays the same:**

- Relation metadata (types, lattice flag, attributes) passes through unchanged.

**Key IR types:**

| Type | Description |
|------|-------------|
| `Program` | Relations (HashMap) and rules (Vec) |
| `Relation` | Name, column types, is_lattice, attributes |
| `Rule` | Head clauses and body items |
| `BodyItem` | Clause, Generator, Condition, or Aggregation |
| `Clause` | Relation lookup with typed args and conditions |
| `Aggregation` | Aggregator call with bound/result vars |
| `IrExpr` | IR-native expression tree (replaces `syn::Expr` in the public API) |

Expressions are lowered from `syn::Expr` into `IrExpr` during lowering, providing a stable public type that does not expose the `syn` AST. Common forms (literals, variables, binary ops, calls) are lowered to native nodes; less common forms fall back to an `IrExpr::Raw` token-string that is re-parsed at eval time.

## Evaluation

The `Engine` runs an IR `Program` to fixpoint using semi-naive evaluation with SCC-based stratification.

### Stratification

Rules are grouped into strata using strongly connected components (via [petgraph](https://docs.rs/petgraph)):

1. Build a dependency graph: an edge from rule A to rule B exists when A produces a relation that B consumes
2. Compute the condensation DAG (collapses each SCC into a single node)
3. Topologically sort the condensation

Each SCC is evaluated to fixpoint before moving to dependent strata. This ensures that aggregation and negation only see complete relations.

### Semi-Naive Loop

Within each stratum, the engine runs a semi-naive fixpoint loop:

1. **Initial pass** — evaluate all rules using the full relation contents
2. **Advance** — move newly derived tuples from *delta* to *recent*
3. **Fixpoint loop** — re-evaluate rules, but for each body clause combination, at least one clause must use *recent* data (not the full relation). Stop when no new tuples are derived.

This avoids redundant re-derivation of existing tuples.

### Relation Storage

A `Relation` uses a flat buffer of generic values or packed words. A separate table checks tuple membership. Row numbers in `delta` and `recent` identify changes between rounds.

Each full interpreter column starts with an empty `OnceLock`, except the value column of a lattice. A lookup initializes its map from the synchronized rows in insertion order. Later writes update initialized maps. Retraction that changes row positions invalidates all maps. A lattice updates its value bucket on every winning replacement, preserving the order of those writes. A packed JIT append joins the interpreter view during materialization.

### Lattice Semantics

Lattice relations use merge-by-key instead of set deduplication. The key is all columns except the last; the last column is the lattice value. When a duplicate key is inserted, the value is merged via `lattice_join` (max for regular values, min for `Dual` values).

## Expression Evaluation

Expressions (`IrExpr`) are evaluated by a tree-walking interpreter at runtime. Common forms are handled directly; `IrExpr::Raw` strings are re-parsed via `syn` on first use.

**Supported expression forms:**

| Form | Examples |
|------|----------|
| Literals | `42`, `3.14`, `true`, `"hello"`, `'a'` |
| Variables | bound names from clauses and generators |
| Binary ops | `+`, `-`, `*`, `/`, `%`, `==`, `!=`, `<`, `>`, `<=`, `>=`, `&&`, `\|\|`, bit ops |
| Unary ops | `-x`, `!x` |
| Ranges | `1..10`, `1..=10` |
| Tuples | `(a, b, c)` |
| Function calls | `Some(x)`, `Dual(x)`, custom type constructors |
| Method calls | `.clone()`, `.abs()`, `.eq()` |
| Casts | `x as i32` |
| If expressions | `if cond { a } else { b }` |

Integer literals without a suffix default to `i32`, matching Rust convention.

## Key Design Decisions

- **IR-native expression type.** Expressions are lowered from `syn::Expr` to `IrExpr` during IR lowering. The public API does not expose `syn` types. Common forms are represented natively; unusual forms fall back to an opaque token string.

- **Negation lowered to aggregation.** `!rel(x)` becomes `agg () = not() in rel(x)` during IR lowering, so the evaluator only needs one code path for both aggregation and negation.

- **Per-column hash indices.** A first lookup scans the synchronized rows once. Further lookups have expected constant key search time plus the cost of visiting the matches.

- **SCC-based stratification.** Rules are grouped into strongly connected components and topologically sorted. Each component runs to fixpoint before dependent components begin, ensuring aggregation and negation see complete inputs.

- **Full re-evaluation on retract/undo.** The REPL accumulates source statements. On `:retract` or `:undo`, the engine discards all derived data and re-evaluates from scratch. This keeps the implementation simple at the cost of performance on large programs.

## JIT Compilation

The `jit-asm` feature enables a native x86-64 and AArch64 JIT compiler that generates machine code for eligible stratum functions using [dynasmrt](https://docs.rs/dynasmrt).

### Architecture

The JIT operates at the **stratum** level. For each stratum that passes eligibility checks, the compiler emits a native function via a custom asm backend (Stage 4). Rules that the JIT cannot handle fall back to the interpreter transparently.

Key components:

| Component | Role |
|-----------|------|
| `eval::jit::asm_codegen` | x86-64 code emitter via dynasmrt |
| `eval::jit::storage` | `JitRelData` — packed tuple storage with incremental indices |
| `eval::jit::plan` | Packed eligibility, expression lowering, cache identity and merge detection |
| `eval::jit::arm64` | AAPCS64 frame, packed index lookups and per-round output buffers |
| `eval::jit::arm64::emit` | AArch64 code emitter via dynasmrt |
| `eval::jit::layout` | Compile-time size and alignment checks |
| `eval::jit::packed_helpers` | Runtime callbacks from generated code back into Rust |

### What the JIT compiles

The asm backend handles:
- Multi-clause rules with up to four positive clauses
- Conditions and head expressions
- Arithmetic operators: `+`, `-`, `*`, `/`, `%`, bit ops, `Div`, `Rem`, `BitAnd`, `BitOr`, `BitXor`, `Shl`, `Shr`, boolean literals
- Aggregation: `count`, `sum`, `min`, `max`
- Negation with up to eight bound columns

Both backends guard signed division, remainder and shift counts. Short-circuit conditions skip unused operands. Arithmetic that fails a checked operation skips that result. Unsupported types and shapes are rejected before native execution.

The shared planner validates column types, expression types, bindings, interned tables and rule structure. Per-engine statistics track execution and rejection reasons for the latest run.

### Segment admission and execution

For a large strongly connected component, the planner computes recursive inputs across all rules, then divides the ordered rules into contiguous groups. Segments share global rule, scan and output offsets. Every pass visits all segments in order and advances the stratum once. A timeout or iteration failure propagates to the caller. There is no replay after execution starts.

Within a compiler, segment identity includes the execution path, frame offsets, recursive inputs, typed rule signature, column types and comparison tables. Preceding facts can change the stratum number without changing an entry. The runtime rechecks the current stratum before reusing a frame. Code generation workers receive only validated data and use private assemblers. The compiler checks the complete batch before evicting idle entries in least-recently-used order. Running calls hold strong references. On x86-64 a single extra pooled packed frame holds weak identities for the ordered code segments. The engine checks these and rebinds the frame before reuse. Eviction can release code while that frame is idle.

The default whole-stratum cache holds 256 entries. Segments have their own limits of 256 entries and 16 MiB of executable buffer capacity. Compilation or admission failure selects interpretation for that stratum. [Configuration and rollback](../guide/embedding.md) describe both caches.

On AArch64, x19 holds the invocation, x20 addresses the bindings, x21 through x24 hold scan cursors, and x25 and x26 track the output batch. The emitter publishes each complete record into a 256-word buffer. Flushing deduplicates staged tuples. The round boundary commits rows to packed storage after input cursors expire. x86-64 has direct projections and an AVX2 filtering path on supported CPUs.

### Incremental evaluation

Monotone additions use delta propagation. Retractions, negation and aggregates can invalidate prior outputs. The engine finds all writers of the affected relations, clears stale outputs, invalidates packed indices and rescans affected strata. Rebuilds retain surviving inputs with named source tags. Keep anonymous input facts in separate relations because they cannot be distinguished from derived rows.

The engine retains one immutable plan of compiled rules, read/write sets and dependencies. A program update or new aggregate registration invalidates the plan. Rule bindings, timers and relation data remain local to the current execution or engine. Enable `Engine::set_profiling(true)` to inspect the most recent run with `execution_profile()`. Fused JIT loops report one elapsed time per stratum.

### Performance

Run `scripts/check.sh perf` for transitive closure and triangle detection. The report compares pre-parsed interpretation, cold JIT, shared JIT and the Ascent macro on the same host. Two additional tests measure full and incremental reruns of a 64-rule program on an existing engine. Use [release checks](../requirements/release.md) for baseline comparison and acceptance criteria.

### Cold compilation and interpreted joins

The x86-64 backend selects one frame layout for all entries of a stratum. A recursive inner probe, negation or aggregate selects the packed entry. Large segmented strata without joins use packed scans so later rules can consume earlier insertions in the same pass. Smaller eligible projections use the native entry. Packed scans populate only the probed columns. A projection can acquire indices later when its relation becomes an inner input. Both emitters classify recursive inputs from the union of all heads. A single head needs only a name comparison. Larger strata use a temporary set of relation names.

On x86-64, a single rule with one head and two positive clauses can defer updates to a full inner index when only the inner clause is recursive and binds a new variable. Each later variant reads recent rows. Before the next full scan, the engine indexes any deferred tail. Self-joins also use an outer delta variant and keep their full indices current. A packed recent scan reserves both the row index pointer and its position. Wide recursive probes reload the tuple base before each access because a head insertion can move the buffer.

When the JIT declines a stratum, the interpreter can evaluate eligible binary i32 joins over immutable snapshots. A compact adjacency index groups neighbors by key, using direct offsets for dense ranges and a key map for sparse ones. Full packed binary i32 inputs are borrowed as pairs of words and converted back to signed integers before comparisons. Workers never receive an engine or a mutable relation. For parallel scans, cumulative neighbor counts in blocks of 256 rows locate partition boundaries, even within one row. Unmatched left rows each count as one slot.

The candidate budget applies across the whole rule evaluation. A pass that fits uses no shared counter. If its unfiltered size exceeds the remaining budget, a filter or membership test can still make it fit. In that case an atomic counter limits accepted candidates. With no filter, the exact size can reject the pass before any workers start. The calling thread consumes the private buffers in input order after all passes have succeeded. Capacity rejection discards uncommitted candidates before generic evaluation. The generic evaluator remains available for all other shapes.

### Dependency propagation

The first nonempty incremental batch builds a reverse index of readers and writers for each relation. Retractions and nonmonotone inputs invalidate consumers. Clearing a shared output also schedules its other producers. The engine processes the affected layers in topological order and republishes each output's complete new range after every writer. A full rescan of one branch preserves pending inputs in independent branches.

For single-rule recursive joins the engine can retain the full left snapshot or the right adjacency index across iterations within the layer. Recent rows always have a separate view. The generic evaluator builds any deferred recent-column index before a fallback probe. The AArch64 callback advances each written relation once, after all staged writes have committed.

## Execution boundaries

Local templates expand in `src/syntax/expand.rs` before the common lowering pipeline. The engine validates rule arities once per plan. Checked arithmetic and relation budgets reject native execution before a cache lookup. Logical row and byte controls live in `src/eval/limits.rs`. WASI Preview 1 uses the same interpreter with a single worker.

During full interpreted runs, `src/eval/binary_join/layers.rs` can group adjacent independent non-recursive join strata. The planner uses each SCC's entire read and write sets. It stops at the first barrier. Each batch borrows or gathers a relation once. A `OnceLock` per right relation and key column lets the first reader build an immutable adjacency index. Other readers observe the same index or construction error. Distinct keys can build concurrently. Signed minima and maxima on the value column rule out impossible comparisons before scanning. Workers share the deadline and candidate counter and keep their own output rows. The caller joins all tasks and commits completed work in the original order. See [embedding controls](../guide/embedding.md#scheduling-independent-strata).

JIT counters distinguish emitted buffers and the number of bytes finalized in those buffers. This excludes page slack and runtime contexts. Each accepted SCC still runs through one entry. A future segmented cache would need a shared iteration barrier and atomic admission across segments.
