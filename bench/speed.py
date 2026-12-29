#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Compare single-thread elapsed times from run.py or android/compare.py."""

import argparse
import json
import random
from statistics import median


def reduction(pairs):
    # Same workload as the report: sum the per-file medians on each side.
    reference = sum(median(a) for a, _ in pairs)
    candidate = sum(median(b) for _, b in pairs)
    return 100 * (1 - candidate / reference)


def resample(a, b, rng):
    # Each round includes both executables. Resample whole rounds together.
    indices = rng.choices(range(len(a)), k=len(a))
    return [a[i] for i in indices], [b[i] for i in indices]


def pool(reports, reference, candidate):
    """Pool complete paired runs only when both executables and inputs match."""
    first = reports[0]
    names = (reference, candidate)
    keys = ("file", "frames", "input_sha256", "yuv_sha256")
    samples = [{**{key: item[key] for key in keys}, "runs": {k: [] for k in names}}
               for item in first["samples"]]
    for report in reports:
        if (len(report["samples"]) != len(samples)
                or report["system"] != first["system"]
                or report["cpu_affinity"] != first["cpu_affinity"]):
            raise ValueError("different host, CPU affinity or sample count")
        for k in names:
            if (report["driver_sha256"][k] != first["driver_sha256"][k]
                    or report["settings"][k] != first["settings"][k]):
                raise ValueError(f"different driver or settings for {k}")
        for dest, item in zip(samples, report["samples"]):
            groups = item["runs"]
            if (any(dest[key] != item[key] for key in keys)
                    or len(groups[reference]) != len(groups[candidate])
                    or not groups[reference]):
                raise ValueError(f"different or incomplete sample: {dest['file']}")
            for k in names:
                dest["runs"][k].extend(groups[k])
    return {"samples": samples, "settings": {k: first["settings"][k] for k in names}}


def android_suite(reports):
    """Combine distinct videos from matching ARM64 compare.py runs."""
    first = reports[0]
    keys = ("device", "cpu", "binary_sha256", "threads", "max_frame_delay")
    files = {"decode-aosp", "decode-ivf", "libdav1d.so", "librav1d.so"}
    if set(first.get("binary_sha256", {})) != files:
        raise ValueError("need Android binary hashes from the current compare.py")
    seen = set()
    samples = []
    for item in reports:
        if any(item[k] != first[k] for k in keys):
            raise ValueError("different Android models, CPUs, binaries or settings")
        if item["input_sha256"] in seen:
            raise ValueError("repeated Android input")
        seen.add(item["input_sha256"])
        samples.append({**item, "runs": {"ref": item["runs"]["aosp"],
                                         "rust": item["runs"]["rust"]}})
    settings = {k: first[k] for k in ("threads", "max_frame_delay")}
    return {"settings": {"ref": settings, "rust": settings}, "samples": samples}


def summarize(report, reference, candidate, iterations=5000):
    pairs = []
    results = []
    for name in (reference, candidate):
        if report["settings"][name] != {"threads": 1, "max_frame_delay": 1}:
            raise ValueError(f"{name} must use one thread and one frame of delay")
    for sample in report["samples"]:
        runs = [sample["runs"][k] for k in (reference, candidate)]
        if len(runs[0]) != len(runs[1]) or len(runs[0]) < 2:
            raise ValueError("need at least two complete rounds per file")
        if sample["frames"] < 1 or not sample["yuv_sha256"] or any(
            r["frames"] != sample["frames"] or r["frame_delay"] != 1 or r["wall_ns"] <= 0
            for group in runs for r in group
        ):
            raise ValueError(f"inconsistent results for {sample['file']}")
        a, b = ([r["wall_ns"] for r in group] for group in runs)
        pairs.append((a, b))
        results.append({"file": sample["file"], "rounds": len(a),
                        "reference_ms": median(a) / 1e6, "candidate_ms": median(b) / 1e6,
                        "reduction_pct": reduction([(a, b)]),
                        "wins": sum(x > y for x, y in zip(a, b))})
    if not pairs:
        raise ValueError("no samples")
    rng = random.Random(1)
    estimates = sorted(reduction([resample(a, b, rng) for a, b in pairs])
                       for _ in range(iterations))
    lo, hi = estimates[iterations // 40], estimates[-1 - iterations // 40]
    return {"reference": reference, "candidate": candidate, "files": results,
            "reference_ms": sum(median(a) for a, _ in pairs) / 1e6,
            "candidate_ms": sum(median(b) for _, b in pairs) / 1e6,
            "reduction_pct": reduction(pairs), "bootstrap_95_pct": [lo, hi],
            "faster_on_suite": lo > 0}


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("report", nargs="+", type=argparse.FileType())
    p.add_argument("--android", action="store_true",
                   help="compare one or more distinct videos from android/compare.py")
    p.add_argument("--append", action="append", type=argparse.FileType(), default=[],
                   help="pool paired rounds with matching settings, binaries and inputs")
    p.add_argument("--reference", default="ref")
    p.add_argument("--candidate", default="rust")
    p.add_argument("--enforce", action="store_true", help="require a positive lower bound")
    args = p.parse_args()
    if args.android:
        if args.append or (args.reference, args.candidate) != ("ref", "rust"):
            p.error("--android compares AOSP and Rust with one report per video")
        report = android_suite(list(map(json.load, args.report)))
    else:
        if len(args.report) != 1:
            p.error("use --append for repeated runs or --android for Android inputs")
        report = json.load(args.report[0])
    if args.append:
        report = pool([report, *map(json.load, args.append)], args.reference, args.candidate)
    result = summarize(report, args.reference, args.candidate)
    print(json.dumps(result, indent=2))
    if args.enforce and not result["faster_on_suite"]:
        raise SystemExit(1)
