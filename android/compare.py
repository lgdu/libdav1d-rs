#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Check YUV and time two single-threaded decoders on an Android ARM64 device."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import statistics
import subprocess
import sys

PROGRAMS = {"aosp": "decode-aosp", "rust": "decode-ivf"}
FILES = [*PROGRAMS.values(), "libdav1d.so", "librav1d.so"]
METRICS = ("wall_ns", "cpu_ns", "peak_kib")


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def shell(command):
    # shell v2 keeps the driver's JSON on stderr separate from sha256sum.
    result = subprocess.run(["adb", "shell", "-T", command], text=True, capture_output=True)
    if result.returncode:
        raise SystemExit(f"{command} failed: {result.stderr.strip()}")
    return result.stdout.strip(), result.stderr.strip()


def measure(directory, cpu, runs):
    prefix = f"cd {directory} && LD_LIBRARY_PATH=. "
    if cpu is not None:
        prefix += f"taskset {1 << cpu:x} "

    def decode(name, raw=False):
        cmd = prefix + f"./{PROGRAMS[name]} input.ivf 1 1"
        if raw:
            cmd = "set -o pipefail && " + cmd + " --raw | sha256sum"
        output, log = shell(cmd)
        info = json.loads(log.splitlines()[-1])
        if info["frame_delay"] != 1 or info["frames"] < 1:
            raise SystemExit(f"Unexpected decoder output: {info}")
        if raw:
            if not re.fullmatch(r"[0-9a-f]{64}\s+-", output):
                raise SystemExit(f"Unexpected sha256sum output: {output}")
            return info["frames"], output.split()[0]
        return info

    frames, digest = decode("aosp", True)
    if decode("rust", True) != (frames, digest):
        raise SystemExit("Frame count or YUV mismatch")
    trials = {name: [] for name in PROGRAMS}
    for i in range(runs):
        order = reversed(PROGRAMS) if i % 2 else PROGRAMS
        for name in order:
            info = decode(name)
            if info["frames"] != frames:
                raise SystemExit(f"{name}: frame count changed")
            trials[name].append(info)
    median = {k: {m: statistics.median(t[m] for t in group) for m in METRICS}
              for k, group in trials.items()}
    savings = {m: 100 * (1 - median["rust"][m] / median["aosp"][m]) for m in METRICS}
    return {"frames": frames, "yuv_sha256": digest, "cpu": cpu, "threads": 1,
            "max_frame_delay": 1, "median": median, "reduction_pct": savings,
            "passed": savings["wall_ns"] >= 50 and savings["peak_kib"] >= 30,
            "runs": trials}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=Path)
    parser.add_argument("--cpu", type=int, help="logical core number for taskset")
    parser.add_argument("--runs", type=int, default=10)
    parser.add_argument("--bin", type=Path, default=Path("target/android/arm64-v8a"))
    args = parser.parse_args()
    if args.runs < 1 or (args.cpu is not None and not 0 <= args.cpu < 64):
        parser.error("expected --runs >= 1 and --cpu in 0..63")
    binaries = [args.bin / name for name in FILES]
    for f in [args.input, *binaries]:
        if not f.is_file():
            parser.error(f"missing file: {f}")
    inputs = {"input_sha256": sha256(args.input),
              "binary_sha256": {f.name: sha256(f) for f in binaries}}
    model = shell("getprop ro.product.model")[0]
    directory = shell("mktemp -d /data/local/tmp/rav1d.XXXXXXXX")[0]
    if not re.fullmatch(r"/data/local/tmp/rav1d\.[a-zA-Z0-9]{8}", directory):
        raise SystemExit(f"Unexpected temporary directory: {directory}")
    try:
        subprocess.run(["adb", "push", *binaries, directory + "/"], check=True, stdout=sys.stderr)
        subprocess.run(["adb", "push", args.input, directory + "/input.ivf"],
                       check=True, stdout=sys.stderr)
        shell(f"cd {directory} && chmod 700 decode-ivf decode-aosp")
        result = measure(directory, args.cpu, args.runs)
        print(json.dumps({"device": model, "file": args.input.name,
                          **inputs, **result}, indent=2))
    finally:
        shell(f"cd {directory} && rm -f {' '.join(FILES)} input.ivf && cd .. && rmdir {directory}")


if __name__ == "__main__":
    main()
