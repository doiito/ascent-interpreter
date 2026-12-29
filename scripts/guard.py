"""Verify source policy, requirements traceability, and actual test coverage."""
from pathlib import Path
import re
import sys
import tomllib


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def inventory():
    targets = {}
    for line in Path("scripts/targets.tsv").read_text().splitlines():
        suite, full, minimal = line.split()
        require(suite not in targets and int(full) >= int(minimal) >= 0 and int(full) > 0,
                f"invalid inventory for {suite}")
        targets[suite] = (int(full), int(minimal))
    require(targets.keys() == {p.stem for p in Path("tests").glob("*.rs")}, "update scripts/targets.tsv")
    return targets


def check_reference_versions(cargo, lock):
    refs = {"ascent": "0.8.1", "ascent_base": "0.8.1", "ascent_macro": "0.8.1",
            "dynasm": "5.1.0", "dynasmrt": "5.1.0"}
    require(cargo["dev-dependencies"]["ascent"] == "=" + refs["ascent"]
            and cargo["dependencies"]["dynasmrt"]["version"] == "=" + refs["dynasmrt"],
            "review reference versions and update compatibility evidence")
    for name, version in refs.items():
        versions = [pkg["version"] for pkg in lock["package"] if pkg["name"] == name]
        require(versions == [version], f"unexpected lockfile versions for {name}: {versions}")


def check_fuzz_lock(package, harness, lock):
    dependency = harness["dependencies"].get(package["name"])
    require(isinstance(dependency, dict) and dependency.get("path") == "..",
            "the parser harness must use the interpreter in this checkout")
    binaries = {(entry["name"], entry["path"]) for entry in harness.get("bin", [])}
    require(binaries == {(name, f"fuzz_targets/{name}.rs") for name in ("fuzz_parser", "fuzz_pipeline")},
            "review the parser harness entry points")
    local = [entry for entry in lock["package"] if "source" not in entry]
    roots = [entry for entry in local if entry["name"] == package["name"]]
    tools = [entry for entry in local if entry["name"] == "ascent-fuzz"]
    require(len(roots) == len(tools) == 1 and roots[0]["version"] == package["version"]
            and package["name"] in tools[0].get("dependencies", []),
            "refresh fuzz/Cargo.lock for the current interpreter package")


def matrix_evidence(targets, matrix=None):
    scripts = {"gates": "test_gates.py", "release": "test_release.py"}
    if matrix is None:
        matrix = Path("docs/requirements/ascent-compatibility.md").read_text()
    require("Ascent 0.8.1" in matrix, "missing compatibility version")
    requirements = {}
    for line in Path("docs/requirements/requirements.md").read_text().splitlines():
        if line.startswith("| F"):
            key, positive, negative, suite = [s.strip() for s in line.strip("|").split("|")]
            require(key not in requirements and re.fullmatch(r"F\d+-\d+(?:-\d+)?", key)
                    and positive and negative and (suite in targets or suite in scripts), f"invalid requirement {key}")
            requirements[key] = suite
    expected = {f"F{feature:02}-{n:02}" for feature, count in enumerate((5, 3, 3, 12), 1)
                for n in range(1, count + 1)}
    expected.update({"F05-01", "F05-02", "F05-06", "F05-07", "F06-01", "F06-02", "F06-03"})
    expected.update({"F05-03", "F05-04", "F07-01", "F07-02", "F07-03", "F07-04", "F07-05"})
    expected.update({"F08-01", "F08-02", "F08-03", "F08-04", "F08-05", "F08-06"})
    expected.update({"F09-01", "F09-02", "F09-03", "F09-04", "F09-05", "F09-06"})
    expected.update({"F10-01", "F10-02", "F10-03", "F10-04", "F10-05"})
    expected.add("F11-01")
    expected.update(f"F12-{n:02}" for n in range(1, 10))
    expected.update(f"F13-{n:02}" for n in range(1, 5))
    expected.update(f"F14-{n:02}" for n in range(1, 7))
    expected.update(f"F15-{n:02}" for n in range(1, 5))
    expected.add("F05-05")
    expected.update(f"F05-05-{n:02}" for n in range(1, 9))
    require(requirements.keys() == expected, "incomplete requirements coverage")
    tracked = {key for key in expected if not key.startswith(("F01-", "F02-", "F03-"))}
    covered, evidence = set(), set()
    for line in matrix.splitlines():
        if not line.startswith("| F"):
            continue
        fields = [s.strip() for s in line.strip("|").split("|")]
        require(len(fields) == 5 and all(fields), f"incomplete matrix row: {line}")
        key, capability, status, test, _ = fields
        require(key in tracked and key not in covered
                and status in {"已验证", "部分"}, f"invalid compatibility row: {key}")
        suite = requirements[key]
        source = Path("scripts/tests", scripts[suite]) if suite in scripts else Path(f"tests/{suite}.rs")
        prefix = "    def" if suite in scripts else "fn"
        require(re.fullmatch(r"\w+", test) and re.search(rf"(?m)^{prefix} {test}\(", source.read_text())
                and (suite, test) not in evidence, f"invalid test evidence: {key} {suite}/{test}")
        covered.add(key)
        evidence.add((suite, test))
    require(covered == tracked, "missing compatibility row")
    require(("internal", "native_iteration_timeout_stops_even_initial_advance") in evidence,
            "missing native timeout coverage")
    evidence.update({("optimization", "cleared_recent_indices_are_empty"),
                     ("optimization", "native_rebuild_precedes_static_side_reuse")})
    evidence.update(("review", name) for name in (
        "tagged_and_nested_inputs_respect_the_schema", "updates_cannot_reinterpret_retained_data",
        "checked_mode_never_runs_a_cached_wrapping_entry", "checked_conditions_aggregates_and_short_circuit",
        "bounded_generators_and_multiple_heads_discard_partial_results", "byte_limit_charges_nested_values_and_lattice_replacements",
        "bounded_incremental_evaluation_refunds_rebuilt_relations", "budgets_precede_native_and_parallel_writes"))
    evidence.update(("cli", name) for name in ("review_errors_do_not_print_partial_program_results",
                                             "repl_restores_last_accepted_program_after_limit_error"))
    evidence.add(("cli", "explicit_extensions_control_cli_and_repl"))
    evidence.update(("internal", name) for name in (
        "lattice_replacements_keep_bucket_order", "materialization_indexes_deferred_rows_once"))
    evidence.update(("extensions", name) for name in (
        "macros_expand_early_and_preserve_expression_precedence",
        "macros_reject_captures_invalid_calls_and_recursion", "expansion_bounds_apply_before_disjunction_desugaring",
        "dependencies_repeated_writes_and_negation_are_barriers", "layer_limits_and_native_priority_prevent_dispatch",
        "oversized_parallel_batch_replays_without_partial_output"))
    evidence.add(("cli", "segment_controls_preserve_outputs_and_diagnostics"))
    evidence.add(("incremental", "recursive_rebuild_keeps_surviving_and_replaced_source_seeds"))
    evidence.update(("segments", name) for name in (
        "oversized_single_entry_splits_once_and_reuses_the_smaller_layout",
        "many_versions_evict_only_the_replaced_segment", "shared_segments_respect_table_identity_and_order",
        "active_batches_survive_concurrent_cache_pressure"))
    return evidence


def check_readme_inventory(targets, readme):
    counts = [sum(values[i] for values in targets.values()) for i in (0, 1)]
    counts.append(sum(targets[s][0] for s in ASAN_SUITES))
    recorded = re.findall(r"(\d+) full-feature, (\d+) interpreter-only and (\d+) ASan integration tests", readme)
    require(recorded == [tuple(map(str, counts))], f"README test inventory must match the gates: {counts}")


def check_unsafe_policy(source):
    require("#![deny(unsafe_code)]" in source, "missing crate unsafe policy")
    require("#![deny(clippy::undocumented_unsafe_blocks)]" in source, "missing unsafe documentation gate")


def check_source_size(path, text):
    require(len(text.splitlines()) < 3000, f"{path} exceeds the size limit")


def check_sources(targets):
    exceptions = {"src/eval/" + path + ".rs" for path in (
        "jit/arm64_emit", "jit/asm_codegen", "jit/packed_helpers", "jit/storage",
        "jit/x64", "engine_stage4", "jit_index", "specialized")}
    for root in ("src", "tests", "benches", "fuzz/fuzz_targets"):
        for path in Path(root).rglob("*.rs"):
            text = path.read_text()
            check_source_size(path, text)
            if root == "tests":
                require(not re.search(r"#\s*\[\s*ignore\b", text), f"ignored test in {path}")
            else:
                require(not re.search(r"#\s*\[\s*(?:test\b|cfg[^\]]*\btest\b)", text),
                        f"move tests in {path} to tests/")
            if re.search(r"allow\s*\([^)]*\bunsafe_code\b", text):
                require(str(path) in exceptions, f"unreviewed unsafe exception in {path}")
    check_unsafe_policy(Path("src/lib.rs").read_text())
    check_readme_inventory(targets, Path("README.md").read_text())
    for module in ("plan", "segments", "portable"):
        require("#![forbid(unsafe_code)]" in Path(f"src/eval/jit/{module}.rs").read_text(), f"unsafe {module}")
    cargo = tomllib.loads(Path("Cargo.toml").read_text())
    rust = tomllib.loads(Path("rust-toolchain.toml").read_text())
    require(cargo["package"]["rust-version"] == rust["toolchain"]["channel"] == "1.98.1"
            and cargo["package"]["edition"] == "2024" and cargo["workspace"]["resolver"] == "3",
            "toolchain and workspace policy diverged")
    check_reference_versions(cargo, tomllib.loads(Path("Cargo.lock").read_text()))
    check_fuzz_lock(cargo["package"], tomllib.loads(Path("fuzz/Cargo.toml").read_text()),
                    tomllib.loads(Path("fuzz/Cargo.lock").read_text()))
    matrix_evidence(targets)


def check_output(targets, log, minimal, evidence=()):
    passed = set()
    actual = {}
    current = None
    for line in Path(log).read_text().splitlines():
        match = re.search(r"Running tests/([^/ ]+)\.rs ", line)
        if match:
            current = match[1]
        if current and (test := re.fullmatch(r"test (\w+) \.\.\. ok", line)):
            passed.add((current, test[1]))
        if line.startswith("test result:"):
            summary = re.match(r"test result: ok\. (\d+) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;", line)
            require(summary, f"failure or skipped tests in {log}: {line}")
            if current:
                require(current not in actual, f"duplicate suite {current}")
                actual[current] = int(summary[1])
                current = None
    expected = {name: counts[int(minimal)] for name, counts in targets.items()}
    require(actual == expected, f"invalid test inventory in {log}: {actual.items() ^ expected.items()}")
    required = {(suite, test) for suite, test in evidence if expected.get(suite, 0)}
    if minimal:
        # Only native-only evidence is excluded in mixed suites.
        required.discard(("optimization", "one_buffer_per_executed_stratum"))
        required.discard(("optimization", "native_rebuild_precedes_static_side_reuse"))
        required.discard(("optimization", "parallel_fallback_after_jit_declines_matches_native_output"))
        required.discard(("internal", "native_iteration_timeout_stops_even_initial_advance"))
    missing = required - passed
    require(not missing, f"missing passing compatibility evidence: {missing}")
    print(f"Verified {sum(actual.values())} integration tests in {len(actual)} suites")


FEATURE_SUITES = {
    "F04": {"ascent_v081", "ascent_compat", "comparison", "macro_parity",
            "syntax_parity", "engine", "internal", "cli"},
    "F05": {"runtime", "cli", "optimization", "segments", "incremental", "production"},
    "F07": {"cli", "optimization", "jit", "production", "incremental"},
    "F08": {"cli", "optimization", "runtime", "production", "incremental", "internal"},
    "F10": {"cli", "optimization", "incremental", "production"},
    "F13": {"extensions", "cli", "review", "optimization", "incremental"},
    "F14": {"internal", "optimization", "incremental", "jit", "production", "extensions"},
    "F15": {"internal", "optimization", "incremental", "jit", "production", "extensions", "cli"},
    "F12": {"review", "cli", "fuzz_pipeline", "unit_ast", "unit_desugar", "unit_ir",
            "engine", "internal", "runtime", "incremental", "optimization", "jit", "production"},
}
ASAN_SUITES = {"segments", "extensions", "review", "internal", "jit", "production", "ascent_v081", "runtime", "optimization"}


if __name__ == "__main__":
    suites = inventory()
    modes = {"full": None, "minimal": None, "asan": ASAN_SUITES}
    for scope, selected in FEATURE_SUITES.items():
        for config in ("full", "minimal"):
            modes[f"{scope}-{config}"] = selected
    if len(sys.argv) == 1:
        check_sources(suites)
    elif len(sys.argv) == 3 and sys.argv[1] in modes:
        evidence = matrix_evidence(suites)
        if selected := modes[sys.argv[1]]:
            suites = {name: suites[name] for name in selected}
        check_output(suites, sys.argv[2], sys.argv[1].endswith("minimal"), evidence)
    else:
        raise SystemExit(f"usage: guard.py [{'|'.join(modes)} LOG]")
