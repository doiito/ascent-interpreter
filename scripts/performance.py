"""Measure release builds with Criterion and reject missing or regressed samples."""
import argparse
import json
import math
import os
from pathlib import Path
import platform
import resource
import statistics
import subprocess
import time
import tempfile

CASES = {"transitive_closure": 100, "triangle_detection": 20}
MODES = ("interp_run_only", "jit_run_only", "jit_hot", "ascent_macro")
WORKLOADS = {case: (size, MODES) for case, size in CASES.items()}
WORKLOADS["plan_reuse"] = (64, ("full", "incremental"))
SAMPLES = 20
MAX_RATIO = 1.15
MAX_RELATIVE_MAD = 0.10
MAX_CORE_BUSY = 0.10
STABLE_TIMING = {"samples": SAMPLES, "warm_up_seconds": 2, "measurement_seconds": 5}
QUICK_TIMING = {"samples": SAMPLES, "warm_up_seconds": 1, "measurement_seconds": 2}


def write_report(path, report):
    """Replace a complete JSON document without truncating a reader's file."""
    with tempfile.TemporaryDirectory(dir=path.parent) as directory:
        pending = Path(directory) / "report.tmp"
        pending.write_text(json.dumps(report, indent=2) + "\n")
        pending.replace(path)


def cpu_model():
    fields = ("model name", "CPU implementer", "CPU part")
    return sorted({line.strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
                   if line.startswith(fields)})


def core_threads(cpu):
    topology = Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings")
    mask = int(topology.read_text().strip().replace(",", ""), 16)
    if mask <= 0 or not mask & (1 << cpu):
        raise ValueError("missing CPU in topology")
    return [i for i in range(mask.bit_length()) if mask & (1 << i)]


def cpu_ticks():
    # Exclude guest fields already accounted for in user and nice ticks.
    return {int(row[0][3:]): tuple(map(int, row[1:9]))
            for row in map(str.split, Path("/proc/stat").read_text().splitlines())
            if row and row[0].startswith("cpu") and row[0][3:].isdigit()}


def busy_fraction(before, after):
    if len(before) != 8 or len(after) != 8:
        raise ValueError("incomplete CPU accounting")
    delta = [b - a for a, b in zip(before, after, strict=True)]
    if min(delta) < 0 or not sum(delta):
        raise ValueError("invalid CPU accounting interval")
    return (sum(delta) - delta[3]) / sum(delta)


def check_quiet(samples):
    if not samples or any(len(points) != 4 or any(not 0 <= value <= MAX_CORE_BUSY for value in points)
                          for points in samples.values()):
        raise ValueError("missing or busy physical core, do not use this host for release sampling")


def sample_load(threads):
    before = cpu_ticks()
    samples = {thread: [] for thread in threads}
    for _ in range(4):
        time.sleep(2)
        after = cpu_ticks()
        for thread in threads:
            try:
                value = busy_fraction(before.get(thread, ()), after.get(thread, ()))
            except ValueError:
                # Keep the missing interval evident and fail this core closed.
                continue
            samples[thread].append(value)
        before = after
    return samples


def topology(allowed):
    groups = {}
    for cpu in sorted(allowed):
        try:
            groups[cpu] = core_threads(cpu)
        except (ValueError, OSError):
            groups[cpu] = []
    return groups


def eligible_cpus(groups, samples):
    eligible = []
    for cpu, threads in groups.items():
        if cpu not in threads:
            continue
        try:
            check_quiet({t: samples.get(t, []) for t in threads})
        except ValueError:
            continue
        eligible.append(cpu)
    return sorted(eligible)


def scan_cores():
    groups = topology(os.sched_getaffinity(0))
    samples = sample_load({thread for group in groups.values() for thread in group})
    current = topology(os.sched_getaffinity(0))
    unchanged = {cpu: group for cpu, group in groups.items() if current.get(cpu) == group}
    eligible = eligible_cpus(unchanged, samples)
    result = {"cpu": cpu_model(), "start": groups, "end": current,
              "busy_fractions": samples, "eligible_cpus": eligible}
    folder = Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "measurements" / str(time.time_ns())
    folder.mkdir(parents=True)
    output = folder / "cores.json"
    write_report(output, result)
    print(f"Core scan in {output}")
    print(f"Eligible logical CPUs: {eligible}")
    return bool(eligible)


def check_host(cpu, root):
    threads = core_threads(cpu)
    samples = sample_load(threads)
    write_report(root / "preflight.json", samples)
    print(f"Core busy fractions: {samples}", flush=True)
    check_quiet(samples)
    if threads != core_threads(cpu) or cpu not in os.sched_getaffinity(0):
        raise ValueError("CPU topology or affinity changed during preflight")
    return samples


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


def distribution(data):
    """Normalize the sample times before measuring jitter across iterations."""
    validate_samples(data)
    values = sorted(t / n for t, n in zip(data["times"], data["iters"], strict=True))
    center = statistics.median(values)
    if not all(math.isfinite(x) and x > 0 for x in values):
        raise ValueError("invalid normalized time")
    mad = statistics.median(abs(x - center) for x in values)
    return {"relative_mad": mad / center, "p95_ns": values[math.ceil(0.95 * SAMPLES) - 1]}


def require_stable(report):
    if len(report.get("affinity", [])) != 1:
        raise ValueError("stable measurement requires one pinned logical CPU")
    if report.get("timing") != STABLE_TIMING:
        raise ValueError("stable measurement requires matching sample count and timing")
    for case, (size, modes) in WORKLOADS.items():
        for mode in modes:
            name = f"{case}/{mode}/{size}"
            sample = report.get("spread", {}).get(name, {})
            p95 = sample.get("p95_ns", math.nan)
            if not math.isfinite(p95) or p95 <= 0:
                raise ValueError(f"{name} missing or invalid p95")
            mad = sample.get("relative_mad", math.inf)
            if not 0 <= mad <= MAX_RELATIVE_MAD:
                raise ValueError(f"{name} missing or unstable samples (relative MAD {mad:.1%})")


def check_stability(current, baseline=None):
    require_stable(current)
    if baseline is not None:
        require_stable(baseline)
        if baseline["affinity"] != current["affinity"]:
            raise ValueError("stable comparison requires the same logical CPU")


def candidate_binary():
    command = ["cargo", "bench", "--locked", "--offline", "--profile", "release",
               "--all-features", "--bench", "interpreter", "--no-run", "--message-format=json"]
    result = subprocess.run(command, check=True, text=True, stdout=subprocess.PIPE, timeout=1200)
    artifacts = [json.loads(line) for line in result.stdout.splitlines()]
    binaries = [Path(row["executable"]) for row in artifacts if row.get("executable")
                and row["target"]["name"] == "interpreter" and "bench" in row["target"]["kind"]]
    if len(binaries) != 1:
        raise ValueError("missing or ambiguous release benchmark")
    return binaries[0]


def measure(reference=None, cpu=None, timing=QUICK_TIMING, quiet=False):
    candidate = candidate_binary()
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    root = target.resolve() / "measurements" / str(time.time_ns())
    root.mkdir(parents=True)
    print(f"Raw results in {root}", flush=True)
    binaries = {}
    if reference:
        if not reference.is_file() or candidate.samefile(reference):
            raise ValueError("provide a separate trusted benchmark executable")
        binaries["reference"] = reference.resolve()
    binaries["candidate"] = candidate
    affinity = sorted(os.sched_getaffinity(0)) if cpu is None else [cpu]
    preflight = check_host(affinity[0], root) if quiet else None
    reports = {name: {"schema": 2, "arch": platform.machine(), "cpu": cpu_model(),
                      "affinity": affinity, "timing": timing, "scheduler": {}, "preflight": preflight,
                      "median_ns": {}, "spread": {}} for name in binaries}
    patterns = [(case, size, mode) for case, (size, modes) in WORKLOADS.items() for mode in modes]
    for case, size, mode in patterns:
        path = f"{case}/{mode}/{size}"
        for name, binary in binaries.items():
            home = root / name
            start = time.time_ns()
            command = [str(binary), "--bench", f"^{path}$", "--sample-size", str(SAMPLES),
                       "--warm-up-time", str(timing["warm_up_seconds"]),
                       "--measurement-time", str(timing["measurement_seconds"]), "--nresamples", "5000", "--noplot"]
            if cpu is not None:
                command = ["taskset", "-c", str(cpu), *command]
            before = resource.getrusage(resource.RUSAGE_CHILDREN)
            wall = time.monotonic()
            subprocess.run(command, check=True, timeout=1200, env=dict(os.environ, CRITERION_HOME=str(home)))
            elapsed = time.monotonic() - wall
            after = resource.getrusage(resource.RUSAGE_CHILDREN)
            folder = home / path / "new"
            estimates, raw = folder / "estimates.json", folder / "sample.json"
            if min(estimates.stat().st_mtime_ns, raw.stat().st_mtime_ns) < start:
                raise ValueError(f"stale results in {folder}")
            report = reports[name]
            report["scheduler"][path] = {
                "wall_seconds": elapsed,
                "cpu_seconds": after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime,
                "involuntary_switches": after.ru_nivcsw - before.ru_nivcsw,
            }
            report["spread"][path] = distribution(json.loads(raw.read_text()))
            samples = report["median_ns"].setdefault(f"{case}/{size}", {})
            samples[mode] = json.loads(estimates.read_text())["median"]["point_estimate"]
            write_report(root / f"{name}.json", report)
    return reports["candidate"], reports.get("reference")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    comparison = parser.add_mutually_exclusive_group()
    comparison.add_argument("--baseline", type=Path)
    comparison.add_argument("--reference-binary", type=Path, help="trusted prior Criterion executable for paired measurements")
    parser.add_argument("--cpu", type=int, help="pin measurements to one Linux logical CPU")
    parser.add_argument("--require-stable", action="store_true")
    parser.add_argument("--require-quiet", action="store_true",
                        help="require an idle physical core before stable release measurements")
    parser.add_argument("--scan-cores", action="store_true",
                        help="report idle cores in one eight-second observation without benchmarking")
    parser.add_argument("--output", default=Path("target/performance.json"), type=Path)
    args = parser.parse_args()
    if args.scan_cores:
        if args.cpu is not None or args.baseline or args.reference_binary or args.require_stable or args.require_quiet:
            parser.error("--scan-cores is a standalone observation")
        raise SystemExit(0 if scan_cores() else 1)
    if args.baseline and args.baseline.resolve() == args.output.resolve():
        parser.error("baseline must be distinct from the output file")
    if args.cpu is not None and args.cpu not in os.sched_getaffinity(0):
        parser.error("requested CPU is unavailable")
    if args.require_stable and args.cpu is None and len(os.sched_getaffinity(0)) != 1:
        parser.error("--require-stable needs --cpu or an already pinned process")
    if args.require_quiet and not args.require_stable:
        parser.error("--require-quiet requires --require-stable")
    baseline = json.loads(args.baseline.read_text()) if args.baseline else None
    if args.require_quiet and baseline is not None:
        check_quiet(baseline.get("preflight"))
        cpu = args.cpu if args.cpu is not None else next(iter(os.sched_getaffinity(0)))
        if set(baseline["preflight"]) != set(map(str, core_threads(cpu))):
            raise ValueError("baseline physical core topology mismatch")
    current, paired = measure(args.reference_binary, args.cpu,
                              STABLE_TIMING if args.require_stable else QUICK_TIMING, args.require_quiet)
    if paired is not None:
        baseline = paired
    print(json.dumps(current, indent=2))
    try:
        check(current, baseline)
        if args.require_stable:
            check_stability(current, baseline)
    except ValueError:
        failed = args.output.with_name(f"{args.output.stem}-failed-{time.time_ns()}.json")
        write_report(failed, current)
        raise
    write_report(args.output, current)
