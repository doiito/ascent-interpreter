# Changelog

## [Unreleased]

### Added

- Segmented JIT for x86-64 and AArch64 with a shared round barrier, adaptive splitting, partial cache hits, capacity limits, idle eviction and optional parallel compilation.
- `SegmentConfig`, `SharedJitCompiler::with_segments`, segment statistics, `--jit-segment-rules`, `--jit-workers`, `--no-segments` and a benchmark for single-rule updates.

- Linux packages include `examples/shared.dl` and check parallel output and index reuse against the generic interpreter.
- `Relation::indexed_columns()` and regression checks for deferred materialization, lattice ordering and packed recursive joins.

- A single-threaded WASI Preview 1 command module with a Node runner, CI artifact and end-to-end checks.
- Opt-in local rule macros with explicit parameters, bounded expansion and CLI, REPL and library support.
- Opt-in evaluation across independent join strata, ordered commits, shared candidate bounds and scheduling counters.
- Emitted code byte counts and a benchmark for large recursive strata and independent joins.

- Optional checked arithmetic and engine-wide row and logical byte limits for CLI and Rust callers.
- Both license texts in each Linux package and automatic checks against the test inventory.

- Automatic `release-assets` packages and a download link in each successful CI run, including pushes to master, pull requests and manual builds.
- GitHub Release builds for Linux x86-64 (GNU) and ARM64 (musl), with a manual rehearsal, per-archive JIT checks and SHA-256 verification.
- Tag and lockfile validation, automatic prerelease detection and safe retries for existing releases.

- A lazy incremental dependency index and counters for recursive join reuse and fallback.
- A standalone physical core load check with archived samples for each hardware thread.

- Bounded parallel i32 joins with stable output order, compact adjacency storage and capacity fallback.
- JIT buffer counts and phase timings, plus separate join and cold-start benchmarks.
- Paired release comparisons, per-sample dispersion checks and retained raw Criterion reports.

- Opt-in Ascent numeric aggregates and per-engine scalar aggregate callbacks.
- Per-run execution profiles in Rust and via `--profile`, including plan reuse and actual JIT paths.
- Full and incremental plan reuse benchmarks and an ARM64 QEMU functional gate.

- Linux AArch64 stratum JIT with indexed scans, sorted intersections and batched output.
- Per-run JIT statistics, a shared compiler entry limit, CLI and REPL diagnostics, cooperative timeouts and iteration controls.
- Registered in-memory source fragments and grouped percentile aggregation with tests against Ascent 0.8.1.
- Native and cross-target acceptance gates, differential tests, concurrent cache stress and performance comparisons.

### Changed

- Independent strata share batch-local input snapshots and keyed adjacency indices. Signed comparison bounds skip impossible neighbor scans, reported by `pruned_probes`.
- The x86-64 JIT omits recent projections for read-only inputs and reuses repeated reserved-key checks within validation.

- Full interpreter column maps build on demand. Packed inserts reuse vacant deduplication slots until a resize.
- Both JIT backends classify recursive inputs once per cold compilation. The x86-64 packed path skips unused full-index updates in linear right recursion.

- Engine writes validate declared column types. `update_program` returns a result and rejects schema changes. `HeadItemNode::clause` returns an option.
- Split rule traversal and x86-64 probes into dedicated modules. Require local safety explanations for low-level operations.

- Balance parallel joins by neighbor count, split large groups in order and share the candidate budget across partitions and delta passes.
- Read full packed i32 pairs directly and commit private result buffers in order. Inspect `packed_views`, `parallel_slots` and `peak_partition_slots` with `--profile`.

- Consolidated contributor guidance in `AGENTS.md`. Removed superseded planning notes, the old development shell, the auto-staging hook and worktree scripts that shared build outputs.

- Emit one x86-64 entry per stratum, prepare indices on demand and prune read-only delta variants on both architectures.
- Skip redundant input replay in the interpreter and pack up to eight input columns on the stack.

- Reuse immutable execution plans, precompute x86-64 sink dependencies and stream typed sum and mean over indexed groups.

- Independent development in doiito/ascent-interpreter. Pinned Rust 1.98.1 and dynasmrt 5.1.0.
- Unknown aggregators, unbound aggregate inputs and malformed percentile parameters now fail during engine compilation.

### Fixed

- Keep surviving explicitly tagged input seeds when a recursive output is rebuilt after retraction.

- Prevented a non-terminating x86-64 packed recursive self-join by reserving the outer position register during recent scans.
- Reloaded wide recursive tuple addresses after potential storage growth and synchronized deferred rows before packed-to-generic conversion.

- Parse `ident` and `expr` macro parameters into their corresponding AST variants.

- Reject unresolved macros during lowering, including nested body calls and mixed heads. Restore the last accepted REPL input after a failed edit.

- Publish performance reports atomically so a reader never observes a truncated JSON update.

- Updated the standalone parser harness lockfile after the single-crate migration. CI now checks both entry points against the current local interpreter.

- Preserve all producers’ additions when several rules write the same relation.
- Keep pending inputs in independent branches during a partial rebuild, including on AArch64.
- Clear stale recent-column lookups and restore deferred indices on generic fallback.

- Removed a leaking 24-byte allocation per x86-64 JIT tuple set. Added repeated engine teardown coverage to the leak gate.

- Propagated aggregate filter errors and preserved wildcard, repeated-variable and empty-group semantics.

- Corrected cache identity, wide anti-joins, checked x86-64 arithmetic, unsigned merge ordering, short-circuit evaluation and aggregate binding.
- Preserved deduplication state during growth and copying. Rebuild affected results and indices after retraction.
- Avoided overflow when averaging large signed 64-bit integer inputs.

## [0.2.1-alpha.1] - 2026-04-26

### Fixed

- **JIT: packed tuple arity mismatch** — `packed_try_insert` was called with the wrong
  arity when a `JitCompiler` was shared across engines running structurally different
  programs (e.g. `run_rules_batch` in normalize). The JIT function cache used a bare
  stratum index as its key, allowing a function compiled for program A's stratum N (with
  head arity=2) to be reused for program B's stratum N (where `rule_ctxs[0]` pointed to
  an arity=5 relation). The fix includes a structural fingerprint (rule count, head
  relation names, head arities) in the cache key so functions are never reused across
  programs with different stratum shapes.

- **JIT: non-deterministic intra-SCC rule ordering** — `compute_rule_sccs` used
  `FxHashMap` to build the dependency graph, causing the rule order within each SCC to
  vary across `Engine` instances for the same program. Each SCC's rule indices are now
  sorted before use, ensuring the JIT-compiled rule_i encoding matches every engine's
  runtime `rule_ctxs` layout.

## [0.2.1] - 2026-04-26

### Fixed

- Fix race condition in `StringTable::intern()` — two separate `RwLock`s for `to_id` and `to_val` allowed a TOCTOU window between computing a new ID and inserting it; replaced with a single `Mutex<StringTableInner>`.

## [0.2.0] - 2026-04-26

### Added

- Bounded parallel i32 joins with stable output order, compact adjacency storage and capacity fallback.
- JIT buffer counts and phase timings, plus separate join and cold-start benchmarks.
- Paired release comparisons, per-sample dispersion checks and retained raw Criterion reports.

- **x86-64 ASM JIT backend** (`jit-asm` feature, default) — compiles Datalog rule bodies to native x86-64 machine code via `dynasm`. Covers arithmetic, comparisons, aggregation (count/sum/min/max), negation/anti-join, and multi-stratum programs. Cranelift removed as a dependency.
- **Stratum-level JIT** — the entire semi-naive fixpoint loop for a stratum compiles to a single native function; per-rule `call_indirect` dispatch replaced by true inlining (Stages 1–4).
- **`PackedStorage`** (`specialized` feature, implied by `jit-asm`) — flat `u32` buffer layout for relations whose columns are all representable as 32-bit values (`i32`, `u32`, `bool`, `String`, arbitrary interned types). Eliminates `Value` enum allocation in the JIT hot path.
- **String interning** — `String` values are interned at insert time to a thread-local table; equality and hashing are integer compares; cloning is `Copy`.
- **`PackedType::Interned`** — extends `PackedStorage` to interned `String` values via the thread-local `StringTable`, eliminating boxing on the JIT hot path for the string column type. (correction, 2026-09-14: the original wording here claimed this extended to "arbitrary `Hash + Eq` types registered via `TypeRegistry`" and that custom Rust types participate in JIT evaluation. That was never implemented — `HashInternTable` exists in `src/eval/specialized.rs` as an `InternTable` impl but has no call sites, `PackedType::from_type_name` does not route custom type names to it, and `Engine::register_type` only wires constructors/destructors into `TypeRegistry` for the generic `Value::Custom` path, never into `PackedType`/`PackedStorage`.)
- **Bytecode expression compiler** — `CExpr` trees compile to a flat bytecode (LOAD_VAR, LOAD_CONST, ADD, CMP_EQ, …) evaluated by a tight dispatch loop; replaces tree-walk evaluation.
- **Incremental evaluation** — `Engine` persists relation state across `run()` calls. Facts are tagged with a `SourceId`; bulk retract/re-assert by source is O(delta). Strata invalidation reruns only affected strata on change; non-monotone strata (negation/aggregation) are cleared and re-derived.
- **Lattice support** — `Dual<T>` value type with merge-by-key semantics; `?pattern` prefix for lattice value matching in clause heads.
- **Custom types (BYOD)** — `DynValue` trait + `Value::Custom` variant; `TypeRegistry` on `Engine` for registering constructors/destructors. Optional `serde` feature for automatic registration.
- **SCC-based stratification** — full dependency-graph stratification via `petgraph`; replaces the earlier 2-stratum (base → aggregation) heuristic.
- **`EvalError` public type** — typed errors from `Engine::run()` and `Engine::insert()` instead of `Box<dyn Error>`.
- **REPL commands**: `:retract`, `:undo`, `:query rel(pat, …)` with wildcard and literal filters.

### Performance (x86-64, triangle query n=20)

| Path | Wall time | vs `ascent_macro` |
|---|---|---|
| Interpreter | ~1.5 ms | ~30× |
| JIT (eval only) | ~59 µs | ~1.3× |
| JIT (total incl. setup) | ~110 µs | ~2.1× |

### Changed

- Emit one x86-64 entry per stratum, prepare indices on demand and prune read-only delta variants on both architectures.
- Skip redundant input replay in the interpreter and pack up to eight input columns on the stack.

- Sub-crates (`ascent-syntax`, `ascent-ir`, `ascent-eval`) merged into the root crate as modules; only `ascent-interpreter` is published.
- `Engine::relation()` now takes `&self` (was `&mut self`).
- `TypeRegistry::get` renamed to `TypeRegistry::constructor`.
- `IfLetClause` / `LetClause` `.exp` field renamed to `.expr`.

### Fixed

- **Thread-safety of `StringTable`** — replaced `thread_local! { Rc<StringTable> }` with a global `OnceLock<Arc<StringTable>>` and `RwLock<>` internals. `Value::Interned` now carries `Arc<dyn InternTable>` instead of `Rc<dyn InternTable>`, making values `Send + Sync`. Fixes panic "invalid intern id N: StringTable contains M entries" when interned values created on one tokio worker thread are resolved on another. `HashInternTable` likewise upgraded from `RefCell` to `RwLock`.
- Multi-rule stratum SIGSEGV in native JIT when EDB relations are shared across rules.
- Ordering comparisons on interned columns now use a `jit_cmp_interned` trampoline (raw u32 ID comparison gave wrong results for `Lt`/`Le`/`Gt`/`Ge`).
- Fully-bound existence check paths now emit `clause.conditions` (previously dropped conditions merged by `optimize_body` Phase 2, silently breaking `if a < b` guards).
- Arithmetic panics on overflow/underflow replaced with wrapping semantics.
- Unsuffixed integer literals coerce to the declared column type.

## [0.1.5] - 2026-03-26

Patch: gate `Debug` impl and JIT helper functions behind `target_arch = "x86_64"`.

## [0.1.4] - 2026-03-25

Patch: gate x86-64 JIT code behind `#[cfg(target_arch = "x86_64")]`; emit `jit_cmp_interned` trampoline for ordering comparisons on interned columns; fix skipped `clause.conditions` in fully-bound fast paths.

## [0.1.3] - 2026-03-21

Patch: fix multi-rule stratum SIGSEGV; merge-intersection optimization for sorted EDB scans.

## [0.1.2] - 2026-03-19

Patch: fix default features; polish API surface; add library embedding guide.
