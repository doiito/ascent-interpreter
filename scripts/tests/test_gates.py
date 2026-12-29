import copy
import json
from unittest.mock import patch
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import guard
import performance
import segments
import wasi


class GateTests(unittest.TestCase):
    def setUp(self):
        self.base = {"arch": "x86_64", "cpu": ["test"], "schema": 2, "median_ns": {
            f"{case}/{size}": dict(interp_run_only=100, jit_hot=30, jit_run_only=60, ascent_macro=20)
            for case, size in performance.CASES.items()}}
        self.base["median_ns"]["plan_reuse/64"] = dict(full=20, incremental=10)
        self.now = copy.deepcopy(self.base)
        self.samples = next(iter(self.now["median_ns"].values()))

    def test_segment_samples_and_production_limits(self):
        rows = []
        for size, modes in segments.MODES.items():
            for workers in modes:
                n = size // 32 if size >= 128 and workers else 0
                for case in segments.CASES:
                    changed = n if case == "cold" else int(case == "edit" and n > 0)
                    for sample in range(100):
                        rows.append(dict(rules=size, workers=workers, case=case, sample=sample,
                                         emitted_bytes=0 if case == "hot" else 100,
                                         reused_bytes=100 if n > changed else 0, hits=n - changed,
                                         compiled=changed, parallel=min(workers, changed),
                                         entries=n + int(n > 0 and case != "cold"), elapsed_ns=200,
                                         prepare_ns=50 if case == "edit" and n else 100,
                                         setup_ns=20, execute_ns=30))
        report = segments.summarize(rows)
        self.assertFalse(segments.regressions(report))
        report["128/1/edit/prepare_ns"]["median_ns"] = 51
        report["32/1/hot/elapsed_ns"]["median_ns"] = 207
        report["512/0/hot/elapsed_ns"]["relative_mad"] = 0.11
        self.assertEqual(len(segments.regressions(report)), 3)
        for broken in (rows[:-1], rows + rows[-1:], rows[:-1] + [dict(rows[-1], hits=0)]):
            with self.assertRaises(ValueError):
                segments.summarize(broken)

    def test_atomic_performance_reports(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "candidate.json"
            performance.write_report(path, self.base)
            self.now["sample"] = 2
            with path.open() as existing_reader:
                performance.write_report(path, self.now)
                self.assertEqual(json.load(existing_reader), self.base)
            self.assertEqual(json.loads(path.read_text()), self.now)
            with patch.object(Path, "replace", side_effect=OSError("write failed")), self.assertRaises(OSError):
                performance.write_report(path, self.base)
            self.assertEqual(json.loads(path.read_text()), self.now)
            self.assertEqual(list(path.parent.iterdir()), [path])

    def test_valid(self):
        performance.check(self.now, self.base)

    def test_regression(self):
        self.samples["jit_hot"] = 35
        with self.assertRaises(ValueError):
            performance.check(self.now, self.base)

    def test_plan_regression(self):
        self.now["median_ns"]["plan_reuse/64"]["incremental"] = 12
        with self.assertRaises(ValueError):
            performance.check(self.now, self.base)

    def test_missing_emulator(self):
        for runner in ("", "/nonexistent/qemu-aarch64", "/bin/true"):
            result = subprocess.run(["bash", "scripts/test-arm64-qemu.sh"],
                                    env={"ASCENT_ARM64_RUNNER": runner}, capture_output=True)
            self.assertNotEqual(result.returncode, 0)

    def test_invalid_or_slow(self):
        for value in (float("nan"), float("inf"), 0, 100):
            self.samples["jit_hot"] = value
            with self.assertRaises(ValueError):
                performance.check(self.now)

    def test_wrong_machine(self):
        self.now["arch"] = "aarch64"
        with self.assertRaises(ValueError):
            performance.check(self.now, self.base)

    def test_missing_or_filtered_suite(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "check.log"
            for text in ("", "Running tests/jit.rs (test)\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out;"):
                path.write_text(text)
                with self.assertRaises(SystemExit):
                    guard.check_output({"jit": (1, 0)}, path, False)

    def test_matrix_rejects_stale_evidence_and_missing_segment(self):
        text = Path("docs/requirements/ascent-compatibility.md").read_text()
        for broken in (text.replace("included_source_matches_macro", "missing_test"),
                       text.replace("F05-06", "F05-01"),
                       text.replace("F05-05-07", "F05-05-09"),
                       text.replace("F04-09", "F04-08")):
            with self.assertRaises(SystemExit):
                guard.matrix_evidence(guard.inventory(), broken)

    def test_passing_count_alone_does_not_prove_coverage(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "tests.log"
            path.write_text("Running tests/engine.rs (test)\ntest unrelated ... ok\n"
                            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;")
            with self.assertRaises(SystemExit):
                guard.check_output({"engine": (1, 1)}, path, False, {("engine", "expected")})

    def test_wasi_gate_checks_status_and_both_streams(self):
        result = subprocess.CompletedProcess([], 1, "", "integer overflow")
        wasi.verify(result, 1, "", "overflow")
        for status, output, diagnostic in [(0, "", "overflow"), (1, "data", "overflow"),
                                            (1, "", "missing"), (1, "", "")]:
            with self.assertRaises(SystemExit):
                wasi.verify(result, status, output, diagnostic)
        ci = Path(".github/workflows/ci.yml").read_text()
        self.assertIn("scripts/check-wasi.sh", ci)
        self.assertIn("name: wasm32-wasip1", ci)
        self.assertIn("--no-default-features", Path("scripts/check-wasi.sh").read_text())

    def test_wasi_inventory_rejects_extras_and_missing_licenses(self):
        with tempfile.TemporaryDirectory() as name:
            directory = Path(name)
            (directory / "examples").mkdir()
            for file in ["BUILD.json", "ascent-interpreter.wasm", "run-wasi.mjs", "README.md",
                         "LICENSE-APACHE", "examples/paths.dl", "examples/macros.dl"]:
                (directory / file).touch()
            with self.assertRaises(SystemExit):
                wasi.inventory(directory)
            (directory / "LICENSE-MIT").touch()
            self.assertEqual(len(wasi.inventory(directory)), 8)
            (directory / "stale").touch()
            with self.assertRaises(SystemExit):
                wasi.inventory(directory)

    def test_documented_unsafe_policy(self):
        source = Path("src/lib.rs").read_text()
        guard.check_unsafe_policy(source)
        with self.assertRaises(SystemExit):
            guard.check_unsafe_policy(source.replace("deny(clippy::undocumented_unsafe_blocks)", "allow(unsafe_code)"))

    def test_source_size_boundary(self):
        guard.check_source_size("unit.rs", "line\n" * 2999)
        with self.assertRaises(SystemExit):
            guard.check_source_size("unit.rs", "line\n" * 3000)

    def test_readme_counts_follow_inventory(self):
        targets = guard.inventory()
        readme = Path("README.md").read_text()
        guard.check_readme_inventory(targets, readme)
        for name in ("review", "cli"):
            for index in (0, 1):
                changed = copy.deepcopy(targets)
                values = list(changed[name])
                values[index] += 1
                changed[name] = values
                with self.assertRaises(SystemExit):
                    guard.check_readme_inventory(changed, readme)
        with self.assertRaises(SystemExit):
            guard.check_readme_inventory(targets, readme.replace("ASan integration tests", "checks"))

    def test_fuzz_lock_tracks_interpreter(self):
        package = dict(name="ascent-interpreter", version="1.0.0")
        harness = dict(name="ascent-fuzz", dependencies=[package["name"]])
        manifest = dict(dependencies={package["name"]: dict(path="..")},
                        bin=[dict(name=name, path=f"fuzz_targets/{name}.rs")
                             for name in ("fuzz_parser", "fuzz_pipeline")])
        lock = dict(package=[package, harness])
        guard.check_fuzz_lock(package, manifest, lock)
        for bad in (dict(manifest, bin=[]), dict(manifest, dependencies={package["name"]: dict(path="../other")})):
            with self.assertRaises(SystemExit):
                guard.check_fuzz_lock(package, bad, lock)
        for rows in ([harness], [package, package, harness],
                     [dict(package, version="0.9.0"), harness],
                     [package, dict(harness, dependencies=["retired-package"])],
                     [dict(package, source="registry"), harness]):
            with self.assertRaises(SystemExit):
                guard.check_fuzz_lock(package, manifest, dict(package=rows))

    def test_reference_drift(self):
        import tomllib
        cargo = tomllib.loads(Path("Cargo.toml").read_text())
        lock = tomllib.loads(Path("Cargo.lock").read_text())
        for pkg in lock["package"]:
            if pkg["name"] == "ascent_macro":
                pkg["version"] = "0.8.0"
        with self.assertRaises(SystemExit):
            guard.check_reference_versions(cargo, lock)

    def test_sample_count_and_validity(self):
        data = {"times": [1] * performance.SAMPLES, "iters": [1] * performance.SAMPLES}
        performance.validate_samples(data)
        for invalid in ([], [0] * performance.SAMPLES, [float("nan")] * performance.SAMPLES):
            with self.assertRaises(ValueError):
                performance.validate_samples(dict(data, times=invalid))

    def test_native_evidence_is_mandatory_only_with_jit(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "tests.log"
            path.write_text("Running tests/internal.rs (test)\ntest unrelated ... ok\n"
                            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;")
            evidence = {("internal", "native_iteration_timeout_stops_even_initial_advance")}
            guard.check_output({"internal": (1, 1)}, path, True, evidence)
            with self.assertRaises(SystemExit):
                guard.check_output({"internal": (1, 1)}, path, False, evidence)

    def test_noisy_core_is_rejected_before_sampling(self):
        zero = (0,) * 8
        quiet = performance.busy_fraction(zero, (6, 0, 4, 90, 0, 0, 0, 0))
        self.assertEqual(quiet, 0.10)
        performance.check_quiet({0: [quiet] * 4, 1: [0] * 4})
        for bad in [None, {}, {1: [0]}, {0: [0] * 4, 1: [0, 0.11, 0, 0]}]:
            with self.assertRaises(ValueError):
                performance.check_quiet(bad)
        for bad in [zero, (), (1, 0, 0, 0, -1, 0, 0, 1)]:
            with self.assertRaises(ValueError):
                performance.busy_fraction(zero, bad)

    def test_physical_cores_include_busy_siblings(self):
        groups = {0: [0, 1], 2: [2], 3: [], 4: [4, 5]}
        samples = {0: [0] * 4, 1: [0, 0, 0, 0.11], 2: [0.1] * 4, 4: [0] * 4}
        self.assertEqual(performance.eligible_cpus(groups, samples), [2])
        samples[1] = [0] * 4
        samples[2] = [0] * 3
        self.assertEqual(performance.eligible_cpus(groups, samples), [0])
        self.assertEqual(performance.eligible_cpus(groups, {}), [])

    def test_unstable_distribution(self):
        counts = list(range(1, performance.SAMPLES + 1))
        stable = performance.distribution({"times": [n * 5 for n in counts], "iters": counts})
        self.assertEqual(stable, {"p95_ns": 5.0, "relative_mad": 0.0})
        report = {"affinity": [4], "timing": performance.STABLE_TIMING, "spread": {
            f"{case}/{mode}/{size}": stable
            for case, (size, modes) in performance.WORKLOADS.items() for mode in modes}}
        performance.check_stability(report, copy.deepcopy(report))
        for invalid in [dict(report, timing=performance.QUICK_TIMING),
                        dict(report, affinity=[3]), dict(report, spread={})]:
            with self.assertRaises(ValueError):
                performance.check_stability(report, invalid)
        for bad_p95 in [float("nan"), 0, -1]:
            bad = copy.deepcopy(report)
            bad["spread"]["plan_reuse/full/64"]["p95_ns"] = bad_p95
            with self.assertRaises(ValueError):
                performance.check_stability(bad, report)
        report["spread"]["plan_reuse/full/64"] = performance.distribution({
            "times": [n * (10 if n % 2 else 20) for n in counts], "iters": counts})
        with self.assertRaises(ValueError):
            performance.require_stable(report)
        with self.assertRaises(ValueError):
            performance.require_stable({"affinity": [4], "spread": {}})
        with self.assertRaises(ValueError):
            performance.require_stable({"affinity": [1, 2]})
