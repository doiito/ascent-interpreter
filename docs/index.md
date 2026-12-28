---
layout: home
hero:
  name: Ascent Interpreter
  text: Interactive Datalog
  tagline: An interpreter and REPL for Ascent Datalog programs.
  actions:
    - theme: brand
      text: Getting Started
      link: /guide/getting-started
    - theme: alt
      text: Syntax Reference
      link: /reference/syntax

features:
  - title: Interactive REPL
    details: Add facts and rules incrementally, query relations, undo and retract — all from an interactive session.
  - title: Lattice Support
    details: First-class lattice relations with Dual type and join semantics for shortest-path and optimization problems.
  - title: Custom Types
    details: Register your own types with manual constructors or automatic serde-based registration.
  - title: Runtime language support
    details: Use aggregation, negation, disjunction, pattern matching and generators with an optional x86-64 or AArch64 JIT.
  - title: Compact joins
    details: Reuse read-only input across recursive join rounds and opt into ordered parallel evaluation.
  - title: Execution diagnostics
    details: Inspect JIT cache hits, compilation and setup times, worker counts and fallback reasons.
---

This independent fork is a development candidate. Native x86-64 and ARM64 under QEMU passed the functional checks. Shared-host measurements remain diagnostic. The parallel join path now splits high-degree keys and shares the candidate budget across workers. Every successful [CI run](https://github.com/doiito/ascent-interpreter/actions/workflows/ci.yml) provides a `release-assets` download with both Linux archives and their checksums. Use the [release guide](./requirements/release-automation.md) to rehearse a build or verify a download. Read the [validation history](./requirements/history.md) and [release checks](./requirements/release.md) before deploying.

See the [Ascent compatibility matrix](./requirements/ascent-compatibility.md) for tested language features and the [optimization design](./requirements/optimization.md) for resource limits. The [incremental design](./requirements/incremental-optimization.md) covers shared outputs and independent updates.

Start with the [CLI guide](./guide/getting-started.md), [Rust embedding guide](./guide/embedding.md) or [execution architecture](./reference/architecture.md).

## Quick Example

The bundled `examples/paths.dl` computes transitive closure over a graph.

```
relation edge(i32, i32);
relation path(i32, i32);

edge(1, 2);
edge(2, 3);
edge(3, 4);

path(x, y) <-- edge(x, y);
path(x, z) <-- path(x, y), edge(y, z);
```

Run the example in both execution modes.

```bash
cargo build --locked --release
target/release/ascent-interpreter --jit-stats --profile examples/paths.dl
target/release/ascent-interpreter --join-workers 4 --profile examples/paths.dl
```

The first command after the build reports two JIT strata. The second requests up to four workers. This small input uses one. Diagnostics go to stderr. Both runs print the same reachable pairs on stdout.

```text
path (6 tuples):
  (1, 2)
  (1, 3)
  (1, 4)
  (2, 3)
  (2, 4)
  (3, 4)
```

Start the executable without a file to explore the same rules in the REPL.

```
$ target/release/ascent-interpreter
>> relation edge(i32, i32);
>> edge(1, 2); edge(2, 3); edge(3, 4);
>> relation path(i32, i32);
>> path(x, y) <-- edge(x, y);
>> path(x, z) <-- path(x, y), edge(y, z);
>> :query path(1, _)
path (3 matches):
  (1, 2)
  (1, 3)
  (1, 4)
```
