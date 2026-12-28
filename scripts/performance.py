"""Measure release builds with Criterion and reject missing or regressed samples."""
import argparse
import json
import math
import os
from pathlib import Path
import platform
import subprocess
import time

CASES = {"transitive_closure": 100, "triangle_detection": 20}
MODES = ("interp_run_only", "jit_run_only", "jit_hot", "ascent_macro")
WORKLOADS = {case: (size, MODES) for case, size in CASES.items()}
WORKLOADS["plan_reuse"] = (64, ("full", "incremental"))
SAMPLES = 20
MAX_RATIO = 1.15


def cpu_model():
    fields = ("model name", "CPU implementer", "CPU part")
    return sorted({line.strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
                   if line.startswith(fields)})


def validate_samples(data):
    for name in ("iters", "times"):
        samples = data[name]
        if len(samples) != SAMPLES or any(not math.isfinite(x) or x <= 0 for x in samples):
            raise ValueError(f"invalid sample set: {name}")


def check(report, baseline=None):
    if baseline is not None and not report["cpu"]:
        raise ValueError("a CPU identifier is required to compare baselines")
    if baseline is not None and any(baseline[k] != report[k] for k in ("arch", "cpu", "schema")):
        raise ValueError("baseline requires matching hardware and benchmark schema")
    for case, (size, modes) in WORKLOADS.items():
        prefix = f"{case}/{size}"
        samples = report["median_ns"][prefix]
        for mode in modes:
            value = samples[mode]
            if not math.isfinite(value) or value <= 0:
                raise ValueError(f"invalid median for {prefix}/{mode}")
            if baseline is not None and mode != "ascent_macro":
                ref = baseline["median_ns"][prefix][mode]
                if not math.isfinite(ref) or ref <= 0 or value > ref * MAX_RATIO:
                    raise ValueError(f"{prefix}/{mode} exceeds the 15% regression budget or has an invalid baseline")
        if "jit_hot" in modes and samples["jit_hot"] >= samples["interp_run_only"]:
            raise ValueError(f"{prefix} hot JIT must outperform the interpreter")


def measure():
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    report = {"schema": 2, "arch": platform.machine(), "cpu": cpu_model(), "median_ns": {}}
    patterns = [f"{case}/({'|'.join(modes)})/{size}" for case, (size, modes) in WORKLOADS.items()]
    start = time.time_ns()
    subprocess.run(["cargo", "bench", "--locked", "--offline", "--profile", "release",
                    "--all-features", "--bench", "interpreter", "--", "^(" + "|".join(patterns) + ")$",
                    "--sample-size", str(SAMPLES), "--warm-up-time", "1", "--measurement-time", "2",
                    "--nresamples", "5000", "--noplot"], check=True, timeout=1200)
    for case, (size, modes) in WORKLOADS.items():
        samples = report["median_ns"][f"{case}/{size}"] = {}
        for mode in modes:
            folder = target / "criterion" / case / mode / str(size) / "new"
            estimates, raw = folder / "estimates.json", folder / "sample.json"
            if min(estimates.stat().st_mtime_ns, raw.stat().st_mtime_ns) < start:
                raise ValueError(f"stale results in {folder}")
            data = json.loads(raw.read_text())
            validate_samples(data)
            samples[mode] = json.loads(estimates.read_text())["median"]["point_estimate"]
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--output", default=Path("target/performance.json"), type=Path)
    args = parser.parse_args()
    if args.baseline and args.baseline.resolve() == args.output.resolve():
        parser.error("baseline must be distinct from the output file")
    baseline = json.loads(args.baseline.read_text()) if args.baseline else None
    current = measure()
    print(json.dumps(current, indent=2))
    try:
        check(current, baseline)
    except ValueError:
        failed = args.output.with_name(f"{args.output.stem}-failed-{time.time_ns()}.json")
        failed.write_text(json.dumps(current, indent=2) + "\n")
        raise
    args.output.write_text(json.dumps(current, indent=2) + "\n")
