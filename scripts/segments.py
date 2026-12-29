"""Check F05-05 cache behavior and compare the default policy against single entries."""
import argparse
import csv
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import time

import performance


CASES = ("cold", "edit", "hot")
MODES = {32: (0, 1), 128: (0, 1, 4), 512: (0, 1, 4)}
SAMPLES = 100


def summarize(rows):
    remaining = {(size, workers, case, sample)
                 for size, modes in MODES.items() for workers in modes
                 for case in CASES for sample in range(SAMPLES)}
    times = {}
    for row in rows:
        size, workers, case, sample = key = (int(row["rules"]), int(row["workers"]),
                                             row["case"], int(row["sample"]))
        if key not in remaining:
            raise ValueError(f"duplicate or unexpected sample {key}")
        remaining.remove(key)
        count = size // 32 if size >= 128 and workers else 0
        new = {"cold": count, "edit": int(count > 0), "hot": 0}[case]
        expected = (count - new, new, min(workers, new), count + int(count > 0 and case != "cold"))
        observed = tuple(int(row[k]) for k in ("hits", "compiled", "parallel", "entries"))
        emitted, reused = int(row["emitted_bytes"]), int(row["reused_bytes"])
        if (observed != expected or emitted < 0 or reused < 0 or
                (emitted > 0) != (case != "hot") or (reused > 0) != (count > new)):
            raise ValueError(f"inconsistent cache statistics {key}")
        for metric in ("elapsed_ns", "prepare_ns", "setup_ns", "execute_ns"):
            ns = int(row[metric])
            if ns <= 0:
                raise ValueError(f"invalid time {key} {metric}")
            times.setdefault(f"{size}/{workers}/{case}/{metric}", []).append(ns)
    if remaining:
        raise ValueError(f"missing {len(remaining)} samples")
    result = {}
    for key, values in times.items():
        center = median(values)
        result[key] = {"median_ns": center, "relative_mad": median(abs(t - center) for t in values) / center}
    return result


def regressions(result):
    failures = []
    for size, field, budget in [(32, "hot/elapsed_ns", 1.03), (128, "hot/elapsed_ns", 1.05),
                                (512, "hot/elapsed_ns", 1.05), (128, "edit/prepare_ns", 0.5)]:
        control, candidate = [result[f"{size}/{mode}/{field}"] for mode in (0, 1)]
        if max(control["relative_mad"], candidate["relative_mad"]) > 0.10:
            failures.append(f"{size}/{field} relative MAD exceeds 10%")
        if candidate["median_ns"] > control["median_ns"] * budget:
            failures.append(f"{size}/{field} exceeds {budget:.2f} times the single-entry control")
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--production-cpu", type=int)
    args = parser.parse_args()
    root = Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "measurements" / str(time.time_ns())
    root.mkdir(parents=True)
    print(f"Segment samples in {root}", flush=True)
    build = subprocess.check_output(["cargo", "bench", "--locked", "--offline", "--bench",
                                     "segments", "--no-run", "--message-format=json"], text=True)
    binaries = [row["executable"] for row in map(json.loads, build.splitlines()) if row.get("executable")
                and row["target"]["name"] == "segments" and "bench" in row["target"]["kind"]]
    if len(binaries) != 1:
        raise ValueError("missing or ambiguous segment benchmark")
    cpu = args.production_cpu
    if cpu is not None:
        performance.check_host(cpu, root)
        os.sched_setaffinity(0, {cpu})
    path = root / "segments.csv"
    with path.open("x") as stream:
        subprocess.run(binaries, stdout=stream, check=True)
    with path.open() as stream:
        result = summarize(csv.DictReader(stream))
    failures = regressions(result)
    performance.write_report(root / "segments.json", {"cpu": cpu, "times": result, "observations": failures})
    print("Verified 2400 segment benchmark samples")
    for message in failures:
        print(message)
    if failures and cpu is not None:
        raise SystemExit("Segment performance gate failed")


if __name__ == "__main__":
    main()
