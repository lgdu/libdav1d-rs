#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Stream decoded YUV from the prebuilt benchmark drivers and compare digests."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

from run import OUT


def digest(driver, path, threads, delay):
    cmd = [OUT / driver, path, str(threads), str(delay), "--raw"]
    with tempfile.TemporaryFile() as errors, subprocess.Popen(
        cmd, stdout=subprocess.PIPE, stderr=errors
    ) as process:
        hasher = hashlib.sha256()
        for chunk in iter(lambda: process.stdout.read(256 * 1024), b""):
            hasher.update(chunk)
        status = process.wait()
        errors.seek(0)
        log = errors.read().decode(errors="replace")
        if status:
            raise RuntimeError(f"{driver} exit {status} on {path}: {log[-500:]}")
        return json.loads(log.splitlines()[-1])["frames"], hasher.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path, help="rav1d/tests/dav1d-test-data")
    parser.add_argument("--threads", type=int, default=1)
    parser.add_argument("--delay", type=int, default=1)
    args = parser.parse_args()
    paths = sorted(p for p in args.root.rglob("*.ivf") if "oss-fuzz" not in p.parts)
    if not paths:
        parser.error("no IVF vectors found")
    failures = 0
    frames = 0
    for index, path in enumerate(paths, 1):
        try:
            ref = digest("ref", path, args.threads, args.delay)
            rust = digest("rust", path, args.threads, args.delay)
            if ref != rust:
                raise RuntimeError(f"Mismatch for {path}: {ref} vs {rust}")
            frames += ref[0]
        except RuntimeError as exc:
            failures += 1
            print(exc, flush=True)
        if index % 100 == 0:
            print(f"{index}/{len(paths)}", flush=True)
    print(f"{len(paths)-failures}/{len(paths)} streams matched, {frames} frames")
    if failures:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
