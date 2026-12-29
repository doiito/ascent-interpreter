//! CLI for the Ascent Datalog interpreter.
//!
//! Usage:
//!   ascent-interpreter              Start interactive REPL
//!   ascent-interpreter <file>       Run a program from a file

use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::{env, fs};

use ascent_interpreter::eval::value::Value;
use ascent_interpreter::eval::{Engine, Relation};
use ascent_interpreter::ir::Program;
use ascent_interpreter::syntax::AscentProgram;

const USAGE: &str = "Usage: ascent-interpreter [options] [--] [file]

With no file, start an interactive REPL.
  --jit                 Enable native compilation for eligible strata
  --jit-stats           Enable JIT and print execution statistics to stderr
  --jit-workers N       Compile independent segments with 1 to 32 workers
  --jit-segment-rules N Segment strata of N or more rules into groups of at most N (1 to 256)
  --no-segments         Use the original whole-stratum JIT
  --profile             Print per-stratum and interpreted rule timings to stderr
  --layer-workers N     Run independent interpreted joins across strata (1 to 32)
  --join-workers N      Use 1 to 32 workers for eligible interpreted joins (default 1)
  --no-compact-joins    Use the generic interpreter for binary joins
  --expand-macros       Expand bounded program-local rule templates
  --checked-arithmetic  Return an error on integer overflow (default wraps)
  --max-rows N          Limit total live relation rows
  --max-bytes N         Limit logical tuple payload bytes across all relations
  --timeout-ms N        Cooperative per-run time limit in milliseconds
  --max-iterations N    Limit fixpoint iterations per stratum (default 10000)
  -h, --help            Show this help";

#[derive(Default)]
struct Options {
    jit: bool,
    stats: bool,
    jit_workers: Option<usize>,
    segment_rules: Option<usize>,
    no_segments: bool,
    profile: bool,
    workers: Option<usize>,
    layer_workers: Option<usize>,
    generic_joins: bool,
    checked_arithmetic: bool,
    expand_macros: bool,
    max_rows: Option<usize>,
    max_bytes: Option<usize>,
    limit: Option<usize>,
    timeout: Option<std::time::Duration>,
}

impl Options {
    fn lower(&self, ast: AscentProgram) -> Result<Program, String> {
        if self.expand_macros {
            Program::from_ast_with_macros(ast)
        } else {
            Program::from_ast(ast)
        }
    }

    fn run(&self, engine: &mut Engine) -> Result<(), ascent_interpreter::eval::EvalError> {
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        // A REPL session updates the existing engine. Preserve its cache
        // when the command line selects a custom compiler configuration.
        if self.jit && engine.share_jit_compiler().is_none() {
            use ascent_interpreter::eval::{EvalError, SegmentConfig, SharedJitCompiler};
            if self.no_segments {
                engine.set_jit_compiler(SharedJitCompiler::with_cache_limit(256));
            } else if self.jit_workers.is_some() || self.segment_rules.is_some() {
                let mut config = SegmentConfig {
                    workers: self.jit_workers.unwrap_or(1),
                    ..Default::default()
                };
                if let Some(n) = self.segment_rules {
                    config.min_rules = n;
                    config.rules_per_segment = n;
                }
                engine.set_jit_compiler(
                    SharedJitCompiler::with_segments(config).map_err(EvalError::Jit)?,
                );
            } else {
                engine.enable_jit()?;
            }
        }
        if let Some(limit) = self.limit {
            engine.set_max_iterations(limit);
        }
        engine.set_relation_limits(self.max_rows, self.max_bytes)?;
        engine.set_timeout(self.timeout);
        engine.set_checked_arithmetic(self.checked_arithmetic);
        engine.set_layer_workers(self.layer_workers.unwrap_or(1))?;
        engine.set_join_workers(self.workers.unwrap_or(1))?;
        engine.set_compact_joins(!self.generic_joins);
        engine.set_profiling(self.profile);
        let result = engine.run();
        engine.materialize();
        if let Some(profile) = engine.execution_profile() {
            eprintln!(
                "profile strata={} reused_plan={}",
                profile.strata.len(),
                profile.reused_plan
            );
            let joins = engine.join_stats();
            eprintln!(
                "  layer_batches={} parallel_strata={} peak_layer_workers={} layer_capacity_fallbacks={}",
                joins.layer_batches,
                joins.parallel_strata,
                joins.peak_layer_workers,
                joins.layer_capacity_fallbacks
            );
            eprintln!(
                "  compact_joins={} parallel_joins={} peak_workers={} sparse_indices={} capacity_fallbacks={}",
                joins.evaluations,
                joins.parallel_evaluations,
                joins.peak_workers,
                joins.sparse_indices,
                joins.capacity_fallbacks
            );
            eprintln!(
                "  adjacency_builds={} adjacency_reuses={} snapshot_reuses={} restored_indices={}",
                joins.adjacency_builds,
                joins.adjacency_reuses,
                joins.snapshot_reuses,
                joins.restored_indices
            );
            eprintln!(
                "  packed_views={} parallel_slots={} peak_partition_slots={} pruned_probes={}",
                joins.packed_views,
                joins.parallel_slots,
                joins.peak_partition_slots,
                joins.pruned_probes
            );
            for layer in &profile.strata {
                eprintln!(
                    "  stratum={} path={:?} elapsed_ns={} failed={}",
                    layer.stratum,
                    layer.path,
                    layer.elapsed.as_nanos(),
                    layer.failed
                );
                for rule in &layer.rules {
                    if let Some(timing) = &rule.timing {
                        eprintln!(
                            "    rule={} attempts={} elapsed_ns={}",
                            rule.rule_index,
                            timing.attempts,
                            timing.elapsed.as_nanos()
                        );
                    } else {
                        eprintln!("    rule={} fused", rule.rule_index);
                    }
                }
            }
        }
        if self.stats {
            self.report(engine);
        }
        result
    }

    fn report(&self, engine: &Engine) {
        if !self.jit {
            eprintln!("JIT disabled. Start with --jit to enable it.");
            return;
        }
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        {
            let stats = engine.jit_stats();
            eprintln!(
                "JIT {} compiled={} cache_hits={} fallback={}",
                env::consts::ARCH,
                stats.compiled_strata,
                stats.cache_hits,
                stats.fallback_strata.len()
            );
            if let Some(times) = stats.timings {
                eprintln!(
                    "  emitted_buffers={} emitted_code_bytes={} prepare_ns={} setup_ns={} execute_ns={}",
                    stats.emitted_buffers,
                    stats.emitted_code_bytes,
                    times.prepare.as_nanos(),
                    times.setup.as_nanos(),
                    times.execute.as_nanos()
                );
            }
            let s = stats.segments;
            if s.strata + s.rejected > 0 {
                eprintln!(
                    "  segmented_strata={} segment_hits={} segments_compiled={} segment_evictions={} segment_rejections={} segment_splits={} compile_workers={}",
                    s.strata, s.hits, s.compiled, s.evictions, s.rejected, s.splits, s.peak_workers
                );
                eprintln!(
                    "  segment_cache_entries={} segment_cache_bytes={} reused_code_bytes={}",
                    s.resident_entries, s.resident_bytes, s.reused_bytes
                );
            }
            for (index, reason) in stats.fallback_strata {
                eprintln!("  stratum {index}: {reason}");
            }
        }
        #[cfg(not(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )))]
        let _ = engine;
    }
}

fn usage_error(message: &str) -> ! {
    eprintln!("error: {message}\n{USAGE}");
    std::process::exit(2)
}

fn main() {
    let mut args = env::args().skip(1);
    let mut opts = Options::default();
    let mut path = None;
    let mut positional = false;
    while let Some(arg) = args.next() {
        if !positional {
            match arg.as_str() {
                "-h" | "--help" => {
                    println!("{USAGE}");
                    return;
                }
                "--" => {
                    positional = true;
                    continue;
                }
                "--jit" | "--jit-stats" => {
                    opts.jit = true;
                    opts.stats |= arg == "--jit-stats";
                    continue;
                }
                "--no-segments" => {
                    opts.jit = true;
                    opts.no_segments = true;
                    continue;
                }
                "--jit-workers" | "--jit-segment-rules" => {
                    let max = if arg == "--jit-workers" { 32 } else { 256 };
                    let Some(n) = args
                        .next()
                        .and_then(|s| s.parse::<usize>().ok())
                        .filter(|v| (1..=max).contains(v))
                    else {
                        usage_error(&format!("{arg} requires a value from 1 to {max}"));
                    };
                    opts.jit = true;
                    if arg == "--jit-workers" {
                        opts.jit_workers = Some(n);
                    } else {
                        opts.segment_rules = Some(n);
                    }
                    continue;
                }
                "--profile" => {
                    opts.profile = true;
                    continue;
                }
                "--no-compact-joins" => {
                    opts.generic_joins = true;
                    continue;
                }
                "--join-workers" | "--layer-workers" => {
                    let Some(count @ 1..=32) = args.next().and_then(|n| n.parse().ok()) else {
                        usage_error(&format!("{arg} requires a value from 1 to 32"));
                    };
                    if cfg!(target_family = "wasm") && count > 1 {
                        usage_error("WASI requires a single worker");
                    }
                    if arg == "--layer-workers" {
                        opts.layer_workers = Some(count);
                    } else {
                        opts.workers = Some(count);
                    }
                    continue;
                }
                "--expand-macros" => {
                    opts.expand_macros = true;
                    continue;
                }
                "--checked-arithmetic" => {
                    opts.checked_arithmetic = true;
                    continue;
                }
                "--timeout-ms" => {
                    let Some(ms) = args.next().and_then(|n| n.parse().ok()) else {
                        usage_error("--timeout-ms requires a nonnegative integer");
                    };
                    opts.timeout = Some(std::time::Duration::from_millis(ms));
                    continue;
                }
                "--max-rows" | "--max-bytes" | "--max-iterations" => {
                    let Some(limit) = args.next().and_then(|n| n.parse().ok()) else {
                        usage_error(&format!("{arg} requires a nonnegative integer"));
                    };
                    match arg.as_str() {
                        "--max-rows" => opts.max_rows = Some(limit),
                        "--max-bytes" => opts.max_bytes = Some(limit),
                        _ => opts.limit = Some(limit),
                    }
                    continue;
                }
                flag if flag.starts_with('-') => usage_error(&format!("unknown option {flag}")),
                _ => {}
            }
        }
        if path.replace(arg).is_some() {
            usage_error("only one file may be specified");
        }
    }
    if opts.no_segments && (opts.jit_workers.is_some() || opts.segment_rules.is_some()) {
        usage_error("--no-segments conflicts with segment options");
    }
    if opts.jit
        && !cfg!(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))
    {
        usage_error("JIT unavailable in this build or on this architecture");
    }
    match path {
        Some(path) => run_file(&path, &opts),
        None => repl(&opts),
    }
}

fn run_file(path: &str, opts: &Options) {
    let source = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading {path}: {e}");
            std::process::exit(1);
        }
    };

    match eval_source(&source, opts) {
        Ok(mut engine) => dump_all(&mut engine),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

fn eval_source(
    source: &str,
    opts: &Options,
) -> Result<Engine, ascent_interpreter::eval::EvalError> {
    let ast: AscentProgram = syn::parse_str(source)
        .map_err(|e| ascent_interpreter::eval::EvalError::Parse(e.to_string()))?;
    let program = opts
        .lower(ast)
        .map_err(ascent_interpreter::eval::EvalError::Lowering)?;
    let mut engine = Engine::new(program);
    opts.run(&mut engine)?;
    Ok(engine)
}

fn try_parse_program(source: &str, opts: &Options) -> Result<Program, String> {
    let ast: AscentProgram = syn::parse_str(source).map_err(|e| e.to_string())?;
    opts.lower(ast)
}

fn repl(opts: &Options) {
    println!("Ascent Datalog Interpreter");
    println!("Type :help for commands, :quit to exit.\n");

    let stdin = io::stdin();
    let mut source = String::new();
    let mut line_buf = String::new();
    let mut prev_counts: HashMap<String, usize> = HashMap::new();
    let mut engine: Option<Engine> = None;

    loop {
        if line_buf.is_empty() {
            eprint!(">> ");
        } else {
            eprint!(".. ");
        }
        io::stderr().flush().ok();

        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => {
                eprintln!();
                break;
            }
            Err(e) => {
                eprintln!("read error: {e}");
                break;
            }
            Ok(_) => {}
        }

        let trimmed = line.trim();

        // Empty line in multi-line mode cancels input
        if trimmed.is_empty() {
            if !line_buf.is_empty() {
                line_buf.clear();
                eprintln!("(cancelled)");
            }
            continue;
        }

        // REPL commands (only at start of new input)
        if line_buf.is_empty() && trimmed.starts_with(':') {
            let (cmd, arg) = trimmed
                .split_once(' ')
                .map_or((trimmed, ""), |(a, b)| (a, b.trim()));

            match cmd {
                ":help" | ":h" => print_help(),
                ":jit" => match &engine {
                    Some(eng) => opts.report(eng),
                    None => eprintln!("(no program)"),
                },
                ":quit" | ":exit" => break,
                ":clear" => {
                    source.clear();
                    prev_counts.clear();
                    engine = None;
                    eprintln!("(cleared)");
                }
                ":source" | ":src" => {
                    if source.is_empty() {
                        eprintln!("(empty)");
                    } else {
                        println!("{source}");
                    }
                }
                ":dump" | ":d" => {
                    if let Some(eng) = &mut engine {
                        dump_all(eng);
                    } else {
                        eprintln!("(no program)");
                    }
                }
                ":query" | ":q" => {
                    if arg.is_empty() {
                        eprintln!("usage: :query <relation> or :query rel(pattern, ...)");
                    } else if let Some(eng) = &mut engine {
                        query_relation(eng, arg);
                    } else {
                        eprintln!("(no program)");
                    }
                }
                ":count" => {
                    if arg.is_empty() {
                        eprintln!("usage: :count <relation>");
                    } else if let Some(eng) = &mut engine {
                        match eng.relation(arg) {
                            Some(rel) => eprintln!("  {arg}: {}", rel.len()),
                            None => eprintln!("  unknown relation: {arg}"),
                        }
                    } else {
                        eprintln!("(no program)");
                    }
                }
                ":undo" => {
                    if source.is_empty() {
                        eprintln!("(nothing to undo)");
                    } else if let Some(pos) = source.rfind('\n') {
                        let removed = source[pos + 1..].trim().to_string();
                        source.truncate(pos);
                        // Verify the remaining source still parses
                        if !source.trim().is_empty() {
                            match try_parse_program(&source, opts) {
                                Ok(prog) => {
                                    // Destructive: rebuild from scratch
                                    let mut eng = Engine::new(prog);
                                    if let Err(e) = opts.run(&mut eng) {
                                        eprintln!("evaluation error: {e}");
                                    }
                                    engine = Some(eng);
                                    prev_counts.clear();
                                    eprintln!("(removed: {removed})");
                                }
                                Err(e) => {
                                    // Restore if it breaks
                                    source.push('\n');
                                    source.push_str(&removed);
                                    eprintln!("undo failed (would break program): {e}");
                                }
                            }
                        } else {
                            engine = None;
                            prev_counts.clear();
                            eprintln!("(removed: {removed})");
                        }
                    } else {
                        let removed = source.trim().to_string();
                        source.clear();
                        engine = None;
                        prev_counts.clear();
                        eprintln!("(removed: {removed})");
                    }
                }
                ":retract" => {
                    if arg.is_empty() {
                        eprintln!("usage: :retract fact(args);");
                    } else if source.is_empty() {
                        eprintln!("(no program)");
                    } else {
                        let needle = arg.trim().trim_end_matches(';');
                        let mut found = false;
                        let lines: Vec<&str> = source.lines().collect();
                        let mut new_source = String::new();
                        for line in &lines {
                            let trimmed_line = line.trim().trim_end_matches(';');
                            if !found && trimmed_line == needle {
                                found = true;
                                continue;
                            }
                            if !new_source.is_empty() {
                                new_source.push('\n');
                            }
                            new_source.push_str(line);
                        }
                        if found {
                            source = new_source;
                            // Destructive: rebuild from scratch
                            if source.trim().is_empty() {
                                engine = None;
                            } else {
                                match try_parse_program(&source, opts) {
                                    Ok(prog) => {
                                        let mut eng = Engine::new(prog);
                                        if let Err(e) = opts.run(&mut eng) {
                                            eprintln!("evaluation error: {e}");
                                        }
                                        engine = Some(eng);
                                    }
                                    Err(e) => {
                                        eprintln!("parse error after retraction: {e}");
                                    }
                                }
                            }
                            prev_counts.clear();
                            eprintln!("(retracted: {needle})");
                        } else {
                            eprintln!("(not found: {needle})");
                        }
                    }
                }
                ":relations" | ":rels" => {
                    if let Some(eng) = &mut engine {
                        list_relations(eng);
                    } else {
                        eprintln!("(no relations)");
                    }
                }
                _ => eprintln!("unknown command: {cmd} (type :help for commands)"),
            }
            continue;
        }

        // Accumulate multi-line input
        line_buf.push_str(&line);

        // Wait for semicolon to indicate statement end
        if !trimmed.ends_with(';') {
            continue;
        }

        // Try adding to source
        let candidate = if source.is_empty() {
            line_buf.trim().to_string()
        } else {
            format!("{}\n{}", source, line_buf.trim())
        };
        line_buf.clear();

        match try_parse_program(&candidate, opts) {
            Ok(program) => {
                let run_result = match engine.as_mut() {
                    Some(eng) => eng.update_program(program).and_then(|()| opts.run(eng)),
                    None => {
                        let mut eng = Engine::new(program);
                        let r = opts.run(&mut eng);
                        engine = Some(eng);
                        r
                    }
                };
                if let Err(e) = run_result {
                    eprintln!("evaluation error: {e}");
                    // A failed run may have committed earlier rules. Rebuild
                    // only the accepted source before serving another query.
                    engine = if source.is_empty() {
                        None
                    } else {
                        match eval_source(&source, opts) {
                            Ok(restored) => Some(restored),
                            Err(err) => {
                                eprintln!("cannot restore previous program: {err}");
                                None
                            }
                        }
                    };
                    continue;
                }
                source = candidate;
                show_changes(engine.as_mut().unwrap(), &mut prev_counts);
            }
            Err(e) => eprintln!("error: {e}"),
        }
    }
}

fn print_help() {
    eprintln!("Commands:");
    eprintln!("  :help             Show this help");
    eprintln!("  :jit              Show JIT statistics for the latest run");
    eprintln!("  :relations        List all relations and their sizes");
    eprintln!("  :query <rel>      Show all tuples in a relation");
    eprintln!("  :query rel(1, _)  Filter tuples by pattern (_, int, \"str\", bool)");
    eprintln!("  :count <rel>      Show number of tuples in a relation");
    eprintln!("  :dump             Show all non-empty relations");
    eprintln!("  :undo             Remove the last statement");
    eprintln!("  :retract fact     Remove a specific fact from the program");
    eprintln!("  :source           Show accumulated program source");
    eprintln!("  :clear            Clear program and start over");
    eprintln!("  :quit             Exit the REPL");
    eprintln!();
    eprintln!("Enter Ascent statements (relations, rules, facts) ending with ';'.");
    eprintln!("Multi-line input continues until ';'. Empty line cancels.");
}

fn show_changes(engine: &mut Engine, prev_counts: &mut HashMap<String, usize>) {
    let mut any_change = false;
    let mut names: Vec<String> = engine.program().relations.keys().cloned().collect();
    names.sort();

    for name in &names {
        let count = engine.relation(name).map_or(0, Relation::len);
        let prev = prev_counts.get(name.as_str()).copied().unwrap_or(0);
        prev_counts.insert(name.clone(), count);

        if count != prev {
            let delta = count as i64 - prev as i64;
            let sign = if delta > 0 { "+" } else { "" };
            eprintln!(
                "  {name}: {count} tuple{} ({sign}{delta})",
                if count == 1 { "" } else { "s" }
            );
            any_change = true;
        }
    }

    if !any_change {
        eprintln!("  (ok)");
    }
}

fn list_relations(engine: &mut Engine) {
    let mut names: Vec<String> = engine.program().relations.keys().cloned().collect();
    names.sort();

    for name in &names {
        let count = engine.relation(name).map_or(0, Relation::len);
        println!(
            "  {name}: {count} tuple{}",
            if count == 1 { "" } else { "s" }
        );
    }
}

fn query_relation(engine: &mut Engine, input: &str) {
    let (name, pattern) = parse_query(input);

    match engine.relation(name) {
        Some(rel) if rel.is_empty() => eprintln!("  (empty)"),
        Some(rel) => {
            if let Some(ref pats) = pattern {
                print_filtered(name, rel, pats);
            } else {
                print_tuples(name, rel);
            }
        }
        None => eprintln!("  unknown relation: {name}"),
    }
}

/// Parse a query like `path` or `path(1, _)` into (name, optional patterns).
fn parse_query(input: &str) -> (&str, Option<Vec<QueryPat>>) {
    if let Some(paren) = input.find('(') {
        let name = input[..paren].trim();
        let rest = input[paren + 1..].trim();
        let rest = rest.strip_suffix(')').unwrap_or(rest);
        let pats = rest.split(',').map(|s| parse_query_pat(s.trim())).collect();
        (name, Some(pats))
    } else {
        (input.trim(), None)
    }
}

#[derive(Debug)]
enum QueryPat {
    Wild,
    Int(i32),
    Str(String),
    Bool(bool),
}

fn parse_query_pat(s: &str) -> QueryPat {
    if s == "_" {
        return QueryPat::Wild;
    }
    if s == "true" {
        return QueryPat::Bool(true);
    }
    if s == "false" {
        return QueryPat::Bool(false);
    }
    if let Ok(n) = s.parse::<i32>() {
        return QueryPat::Int(n);
    }
    // Strip quotes for string literals
    if let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return QueryPat::Str(inner.to_string());
    }
    QueryPat::Str(s.to_string())
}

fn matches_pattern(value: &Value, pat: &QueryPat) -> bool {
    match pat {
        QueryPat::Wild => true,
        QueryPat::Int(n) => value.as_i64().is_some_and(|v| v == *n as i64),
        QueryPat::Str(s) => *value == Value::string(s.as_str()),
        QueryPat::Bool(b) => matches!(value, Value::Bool(vb) if vb == b),
    }
}

fn print_filtered(name: &str, rel: &Relation, pats: &[QueryPat]) {
    let mut tuples: Vec<&[Value]> = rel
        .iter()
        .filter(|tuple| {
            tuple.len() >= pats.len()
                && tuple
                    .iter()
                    .zip(pats.iter())
                    .all(|(v, p)| matches_pattern(v, p))
        })
        .collect();
    tuples.sort_by(|a, b| cmp_tuples(a, b));

    if tuples.is_empty() {
        eprintln!("  (no matches)");
        return;
    }

    println!(
        "{name} ({} match{}):",
        tuples.len(),
        if tuples.len() == 1 { "" } else { "es" }
    );
    for tuple in tuples {
        print!("  (");
        for (i, val) in tuple.iter().enumerate() {
            if i > 0 {
                print!(", ");
            }
            print!("{val:?}");
        }
        println!(")");
    }
}

fn dump_all(engine: &mut Engine) {
    let mut names: Vec<String> = engine.program().relations.keys().cloned().collect();
    names.sort();

    let mut first = true;
    for name in &names {
        if let Some(rel) = engine.relation(name)
            && !rel.is_empty()
        {
            if !first {
                println!();
            }
            print_tuples(name, rel);
            first = false;
        }
    }
}

fn print_tuples(name: &str, rel: &Relation) {
    println!(
        "{name} ({} tuple{}):",
        rel.len(),
        if rel.len() == 1 { "" } else { "s" }
    );

    let mut tuples: Vec<&[Value]> = rel.iter().collect();
    tuples.sort_by(|a, b| cmp_tuples(a, b));

    for tuple in tuples {
        print!("  (");
        for (i, val) in tuple.iter().enumerate() {
            if i > 0 {
                print!(", ");
            }
            print!("{val:?}");
        }
        println!(")");
    }
}

fn cmp_tuples(a: &[Value], b: &[Value]) -> Ordering {
    for (va, vb) in a.iter().zip(b.iter()) {
        if let Some(ord) = va.try_cmp(vb)
            && ord != Ordering::Equal
        {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}
