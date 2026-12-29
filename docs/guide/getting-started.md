# Getting Started

## Running Programs

Default builds include the JIT. Pass `--jit` to run eligible strata as native code. Use `--jit-stats` to enable it and print diagnostics to stderr. Add `--profile` to report plan reuse, execution paths and per-stratum timings. It also works in interpreter-only builds.

**REPL mode** — start an interactive session:

```bash
cargo run -- --jit
```

**File mode** — run a `.dl` program and print all non-empty relations:

```bash
cargo run -- --jit-stats examples/paths.dl
cargo run -- --jit-stats --jit-segment-rules 1 --jit-workers 2 examples/paths.dl
cargo run -- --jit-stats --no-segments examples/paths.dl
```

**Interpreter-only** (disable JIT):

```bash
cargo run --no-default-features -- path/to/program.dl
```

Use `--timeout-ms N` for a cooperative per-run time budget and `--max-iterations N` for a per-stratum iteration limit. Both accept nonnegative integers. A zero timeout stops before evaluation.

The second JIT statistics command forces two small strata into one segment each. Look for `segmented_strata=2` and `segments_compiled=2`. Only one miss per stratum needs compiling, so `compile_workers=1` even with a limit of two. `--no-segments` restores whole-stratum compilation. Normal JIT splits from 128 rules, with at most 32 rules per segment. See the [embedding guide](embedding.md) for cache limits and reuse.

Use `--join-workers 4 --profile` to request up to four workers for eligible interpreted binary integer joins. The default is one. The profile reports actual worker use, direct reads of packed input pairs and the estimated probe work in the busiest partition. Small inputs stay serial. Use `--no-compact-joins` to test generic interpretation. Machine code still has priority if you enable the JIT. Combine `--jit-stats --profile` to inspect emitted buffers and preparation, setup and execution times.

Run `target/release/ascent-interpreter --profile --join-workers 4 examples/paths.dl` after a release build. The three-edge input uses one worker. The fixed edge index is built once and reused twice. The CLI reports `adjacency_builds=1 adjacency_reuses=2` on stderr.

**Help**

```bash
cargo run -- -h
```

## Guarding an evaluation

```bash
ascent-interpreter --checked-arithmetic --max-rows 9 --max-bytes 4096 examples/paths.dl
```

Three edges and six paths fit. Lowering the row limit to eight fails with a diagnostic on stderr. These optional limits apply across relations. The byte limit covers logical payloads only. Checked integer overflow stops evaluation. These options select interpreted execution. A failed REPL addition restores the last accepted source.

## WASI and optional runtime features

Install the Rust target with `rustup target add wasm32-wasip1`. With Node 22 or 24, run the following from the checkout root.

```bash
scripts/check.sh feature F13
scripts/check.sh feature F14
scripts/check.sh feature F05
scripts/check.sh feature F15
node target/wasi/run-wasi.mjs target/wasi/ascent-interpreter.wasm --expand-macros examples/macros.dl
```

The runner maps the directory containing the last argument to `/input`. Use a dedicated input directory and run trusted modules only. WASI runs one interpreter thread. On Linux, use `ascent-interpreter --expand-macros examples/macros.dl` or start the REPL with the same flag. Use `--layer-workers 4 --profile` on independent joins and inspect `parallel_strata` for actual use. The same profile reports `adjacency_reuses` for shared indices and `pruned_probes` for comparisons that rule out an entire probe.

From the extracted Linux package, run `./ascent-interpreter --profile --layer-workers 4 examples/shared.dl > shared.out`. The four joins share one index. Expect `adjacency_builds=1 adjacency_reuses=3` and `pruned_probes=4084` on stderr. Compare the file with the output of `./ascent-interpreter --no-compact-joins examples/shared.dl` to check relation order and values.

## REPL Commands

| Command | Alias | Description |
|---------|-------|-------------|
| `:jit` | | Show execution statistics from the latest evaluation |
| `:help` | `:h` | Show help |
| `:quit` | `:exit` | Exit the REPL |
| `:dump` | `:d` | Print all non-empty relations |
| `:query <rel>(pattern)` | `:q` | Query a relation with optional pattern filters |
| `:count <rel>` | | Show number of tuples in a relation |
| `:relations` | `:rels` | List all relations and their tuple counts |
| `:source` | `:src` | Print the accumulated program source |
| `:undo` | | Remove the last statement |
| `:retract fact(args);` | | Remove a specific fact |
| `:clear` | | Reset the program and all relations |

## Adding Facts and Rules

Enter Ascent statements directly at the `>>` prompt. Statements are accumulated and re-evaluated after each input.

```
>> relation edge(i32, i32);
>> edge(1, 2); edge(2, 3);
>> relation path(i32, i32);
>> path(x, y) <-- edge(x, y);
>> path(x, z) <-- edge(x, y), path(y, z);
```

Multi-line input is supported — if a line doesn't end with `;`, the REPL waits for more input.

## Querying Relations

Use `:query` (or `:q`) to filter relation contents. The two-edge input above produces two matches.

```
>> :query path(1, _)
path (2 matches):
  (1, 2)
  (1, 3)
```

### Query Pattern Syntax

| Pattern | Matches |
|---------|---------|
| `_` | Any value (wildcard) |
| `42` | Exact integer |
| `"hello"` | Exact string |
| `true` / `false` | Exact boolean |

Bare identifiers (without quotes) are treated as string matches.

```
>> :query edge(_, 3)       # second column = 3
>> :query node("alice")    # string match
```

## Incremental Updates

The REPL supports incremental evaluation. You can modify the program and re-evaluate without starting over.

**Undo** the last statement:

```
>> edge(99, 100);
>> :undo
```

**Retract** a specific fact:

```
>> :retract edge(1, 2);
```

After undo or retract, derived relations are recomputed from the remaining facts and rules.

## Output Conventions

- Prompts and status messages go to **stderr**
- Relation data goes to **stdout**

This means you can pipe output to files or other programs:

```bash
cargo run -- program.dl > output.txt
cargo run -- program.dl | grep "path"
```
