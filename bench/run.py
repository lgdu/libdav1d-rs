#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Validate YUV output before measuring both implementations via the same C API."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import statistics
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "target" / "bench"
CASES = [
    ("640x360", "yuv420p", 120),
    ("1280x720", "yuv420p10le", 90),
    ("1920x1080", "yuv420p", 60),
]


def generate():
    OUT.mkdir(parents=True, exist_ok=True)
    samples = []
    for size, fmt, frames in CASES:
        path = OUT / f"{size}-{fmt}.ivf"
        print(f"Generating {path.name} ({frames} frames)", flush=True)
        with tempfile.TemporaryDirectory(dir=OUT) as folder:
            temp = Path(folder) / path.name
            subprocess.run([
                "ffmpeg", "-v", "error", "-nostdin", "-f", "lavfi", "-i",
                f"testsrc2=size={size}:rate=30", "-frames:v", str(frames),
                "-pix_fmt", fmt, "-c:v", "libaom-av1", "-threads", "4",
                "-cpu-used", "8", "-g", "32", "-row-mt", "1", "-crf", "32",
                "-b:v", "0", "-f", "ivf", temp,
            ], check=True)
            temp.replace(path)
        samples.append((path, frames))
    return samples


def build(args):
    OUT.mkdir(parents=True, exist_ok=True)
    cc = [os.environ.get("CC", "cc"), "-std=c11", "-O3", "-Wall", "-Wextra"]
    if args.resolution_timing:
        cc.append("-DRESOLUTION_TIMING")
    if args.include:
        cc.extend(["-I", args.include])
    cc.append(ROOT / "bench" / "driver.c")
    libs = {"ref": args.ref_lib or "-l:libdav1d.so.7", "rust": args.rust_lib, **args.extra}
    for name, lib in libs.items():
        subprocess.run([*cc, "-o", OUT / name, lib, "-pthread", "-ldl", "-lm"], check=True)


def steal_ticks():
    # Linux counts time for which a runnable vCPU had to wait for its host.
    # This coarse counter belongs to the CPU, not to an individual process.
    try:
        cpus = os.sched_getaffinity(0)
    except (AttributeError, OSError):
        return None
    if len(cpus) != 1:
        return None
    prefix = f"cpu{next(iter(cpus))} "
    try:
        with open("/proc/stat") as counters:
            for line in counters:
                if line.startswith(prefix):
                    return int(line.split()[8])
    except (OSError, ValueError, IndexError):
        pass
    return None


def decode(name, path, settings, expected, timeout, output=None):
    cmd = [OUT / name, path, *map(str, settings)]
    if output is not None:
        cmd.append("--raw")
    before = steal_ticks()
    try:
        result = subprocess.run(cmd, stdout=output, stderr=subprocess.PIPE, text=True,
                                timeout=timeout)
    except subprocess.TimeoutExpired:
        raise SystemExit(f"{name} timed out after {timeout}s on {path}") from None
    after = steal_ticks()
    if result.returncode:
        raise SystemExit(f"{name} failed ({result.returncode}) on {path}: {result.stderr}")
    info = json.loads(result.stderr.splitlines()[-1])
    if before is not None and after is not None and after >= before:
        info["cpu_steal_ns"] = (after - before) * 1_000_000_000 // os.sysconf("SC_CLK_TCK")
    if expected is not None and expected != info["frames"]:
        raise SystemExit(f"{name} decoded {info['frames']} frames, expected {expected} on {path}")
    return info


def verify(path, settings, expected, timeout):
    # The raw runs also warm up the filesystem cache. Keep them out of timings.
    with tempfile.TemporaryFile(dir=OUT) as ref, tempfile.TemporaryFile(dir=OUT) as rust:
        count = decode("ref", path, settings["ref"], expected, timeout, ref)["frames"]
        for name in settings:
            if name == "ref":
                continue
            rust.seek(0)
            rust.truncate()
            decode(name, path, settings[name], count, timeout, rust)
            ref.seek(0)
            rust.seek(0)
            digest = hashlib.sha256()
            while True:
                data = ref.read(1 << 20)
                if data != rust.read(1 << 20):
                    raise SystemExit(f"{name} YUV mismatch in {path} near offset {ref.tell()-len(data)}")
                if not data:
                    break
                digest.update(data)
        return count, digest.hexdigest()


def sha256(path):
    with path.open("rb") as f:
        source = hashlib.sha256()
        for block in iter(lambda: f.read(1 << 20), b""):
            source.update(block)
    return source.hexdigest()


def measure(path, expected, settings, runs, timeout):
    frames, yuv_hash = verify(path, settings, expected, timeout)
    print(f"{path.name}: {frames} frames, YUV identical", flush=True)
    sample = {"file": path.name, "input_sha256": sha256(path), "frames": frames,
              "yuv_sha256": yuv_hash}
    if not runs:
        return sample

    results = {name: [] for name in settings}
    names = list(settings)
    for i in range(runs):
        # Rotate launch order so each build takes a turn running first.
        k = i % len(names)
        for name in names[k:] + names[:k]:
            results[name].append(decode(name, path, settings[name], frames, timeout))
    metrics = {"wall_ns": 50, "peak_kib": 30}
    sample["runs"] = results
    if "resolution_changes" in results["ref"][0]:
        changes = results["ref"][0]["resolution_changes"]
        for group in results.values():
            for run in group:
                if (run["resolution_changes"] != changes or changes >= frames
                        or run["first_ns"] + run["change_ns"] + run["steady_ns"] > run["wall_ns"]):
                    raise SystemExit(f"Inconsistent resolution timing for {path}")
        print(f"  {changes} size changes, {frames - 1 - changes} unchanged, 1 first frame")
        for name, group in results.items():
            times = [statistics.median(r[key] for r in group) / 1e6
                     for key in ("first_ns", "change_ns", "steady_ns")]
            print(f"  {name:8} first {times[0]:7.3f} ms  changes {times[1]:7.3f} ms"
                  f"  unchanged {times[2]:7.3f} ms")
    medians = sample["median"] = {
        name: {m: statistics.median(run[m] for run in data) for m in (*metrics, "cpu_ns")}
        for name, data in results.items()
    }
    reduction = sample["reduction_pct"] = {
        m: 100 * (medians["ref"][m] - medians["rust"][m]) / medians["ref"][m]
        for m in metrics
    }
    sample["passed"] = all(reduction[m] >= goal for m, goal in metrics.items())
    for name, m in medians.items():
        print(f"  {name:8} wall {m['wall_ns']/1e6:8.3f} ms  cpu {m['cpu_ns']/1e6:8.3f} ms"
              f"  {m['peak_kib']:8g} KiB")
    print(f"  reductions: time {reduction['wall_ns']:+.2f}%  RSS {reduction['peak_kib']:+.2f}%"
          f"  {'PASS' if sample['passed'] else 'MISS'}", flush=True)
    return sample


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("inputs", type=Path, nargs="*", help="AV1 IVF files")
    p.add_argument("--generate", action="store_true", help="overwrite and run the standard cases")
    p.add_argument("--generate-only", action="store_true")
    p.add_argument("--build-only", action="store_true", help="compile the two C drivers only")
    p.add_argument("--skip-build", action="store_true", help="reuse existing driver executables")
    p.add_argument("--resolution-timing", action="store_true",
                   help="instrument output intervals by size changes (one thread, delay 1)")
    p.add_argument("--include", type=Path, help="directory containing dav1d/dav1d.h")
    p.add_argument("--ref-lib", type=Path, help="reference archive instead of libdav1d.so.7")
    p.add_argument("--ref-label", help="reference configuration to record in JSON")
    p.add_argument("--rust-lib", type=Path, default=ROOT / "target/release/librav1d.a")
    p.add_argument("--extra", action="append", default=[], metavar="NAME=ARCHIVE",
                   help="also verify and time an archive with reference settings (repeatable)")
    p.add_argument("--threads", type=int, default=1, help="decoder threads (default 1)")
    p.add_argument("--delay", type=int, default=1, help="maximum frame delay (default 1)")
    p.add_argument("--cpu", type=int, help="pin harness and both drivers to this logical CPU")
    p.add_argument("--timeout", type=int, default=300, help="seconds per decode (default 300)")
    p.add_argument("--rust-threads", type=int, help="override --threads for the Rust build")
    p.add_argument("--rust-delay", type=int, help="override --delay for the Rust build")
    p.add_argument("--runs", type=int, default=5, help="measured runs per implementation")
    p.add_argument("--check-only", action="store_true", help="only compare frame counts and YUV")
    p.add_argument("--enforce", action="store_true", help="exit 1 if either target missed on any case")
    p.add_argument("--json", type=Path, default=OUT / "results.json")
    args = p.parse_args()
    if args.resolution_timing and (args.skip_build or args.check_only or
                                   args.threads != 1 or args.delay != 1 or
                                   args.rust_threads not in (None, 1) or args.rust_delay not in (None, 1)):
        p.error("--resolution-timing needs a fresh timed build with one thread and delay 1")
    extra = {}
    for pair in args.extra:
        name, sep, archive = pair.partition("=")
        if (not sep or not re.fullmatch(r"[a-zA-Z0-9_-]+", name)
                or name in ("ref", "rust") or name in extra or not Path(archive).is_file()):
            p.error(f"expected a unique NAME=ARCHIVE for --extra, got {pair!r}")
        extra[name] = Path(archive)
    args.extra = extra
    if args.timeout <= 0:
        p.error("--timeout must be positive")
    if args.cpu is not None:
        try:
            allowed = os.sched_getaffinity(0)
            if args.cpu not in allowed:
                p.error(f"CPU {args.cpu} unavailable, allowed CPUs: {sorted(allowed)}")
            # All driver subprocesses inherit this mask, including verification.
            os.sched_setaffinity(0, {args.cpu})
            if os.sched_getaffinity(0) != {args.cpu}:
                p.error(f"failed to pin CPU {args.cpu}")
        except (AttributeError, OSError) as e:
            p.error(f"cannot set CPU affinity: {e}")
    if args.runs < 1 or (args.check_only and args.enforce):
        p.error("performance checks require at least one run")
    if args.inputs and (args.generate or args.generate_only):
        p.error("choose generated cases or IVF paths")
    if args.generate_only:
        generate()
        return
    if args.skip_build and args.extra:
        p.error("--extra requires rebuilding the drivers")
    if args.skip_build and args.build_only:
        p.error("choose either --skip-build or --build-only")
    if not args.skip_build:
        build(args)
    if args.build_only:
        return
    if args.generate:
        cases = generate()
    elif args.inputs:
        for path in args.inputs:
            if not path.is_file():
                p.error(f"expected a regular IVF file: {path}")
        cases = [(path, None) for path in args.inputs]
    else:
        cases = [(OUT / f"{size}-{fmt}.ivf", count) for size, fmt, count in CASES]
        if any(not path.is_file() for path, _ in cases):
            p.error("first use --generate or pass IVF paths")
    settings = {
        "ref": (args.threads, args.delay),
        "rust": (args.threads if args.rust_threads is None else args.rust_threads,
                 args.delay if args.rust_delay is None else args.rust_delay),
    }
    settings.update({name: settings["ref"] for name in args.extra})
    label = args.ref_label or (str(args.ref_lib) if args.ref_lib else "libdav1d.so.7")
    if args.skip_build and not args.ref_label:
        label = "prebuilt"
    print(f"Reference: {label}. (threads, delay): {settings}", flush=True)
    runs = 0 if args.check_only else args.runs
    report = {
        "reference": label,
        "system": platform.platform(),
        "cpu_affinity": sorted(os.sched_getaffinity(0)),
        "driver_sha256": {name: sha256(OUT / name) for name in settings},
        "settings": {k: {"threads": t, "max_frame_delay": d} for k, (t, d) in settings.items()},
        "samples": [measure(path, count, settings, runs, args.timeout) for path, count in cases],
    }
    if runs:
        report["passed"] = all(sample["passed"] for sample in report["samples"])
    args.json.parent.mkdir(parents=True, exist_ok=True)
    args.json.write_text(json.dumps(report, indent=2) + "\n")
    if args.enforce and not report["passed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
