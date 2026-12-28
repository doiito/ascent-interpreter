import copy
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import guard
import performance


class GateTests(unittest.TestCase):
    def setUp(self):
        self.base = {"arch": "x86_64", "cpu": ["test"], "schema": 2, "median_ns": {
            f"{case}/{size}": dict(interp_run_only=100, jit_hot=30, jit_run_only=60, ascent_macro=20)
            for case, size in performance.CASES.items()}}
        self.base["median_ns"]["plan_reuse/64"] = dict(full=20, incremental=10)
        self.now = copy.deepcopy(self.base)
        self.samples = next(iter(self.now["median_ns"].values()))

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

    def test_matrix_rejects_stale_evidence_and_missing_candidate(self):
        text = Path("docs/requirements/ascent-compatibility.md").read_text()
        for broken in (text.replace("included_source_matches_macro", "missing_test"),
                       text.replace("F05-06", "F05-01"),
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
