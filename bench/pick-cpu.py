#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-2-Clause
"""Select an allowed Linux vCPU by independent load before a benchmark."""
import argparse
import hashlib
import json
import os
import sys
import time

from run import steal_ticks


def sample(cpu, duration):
    os.sched_setaffinity(0, {cpu})
    block = bytes(1 << 16)
    ticks = steal_ticks()
    if ticks is None:
        raise SystemExit("cannot read the steal counter from /proc/stat")
    start = time.monotonic()
    n = 0
    while time.monotonic() - start < duration:
        hashlib.sha256(block).digest()
        n += 1
    dt = time.monotonic() - start
    stolen = (steal_ticks() - ticks) / os.sysconf("SC_CLK_TCK")
    return {"cpu": cpu, "elapsed_s": dt, "steal_s": stolen, "blocks": n}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--seconds", type=float, default=1.0, help="per CPU per round")
    args = parser.parse_args()
    if args.rounds < 1 or not 0.1 <= args.seconds <= 60:
        parser.error("expected positive rounds and 0.1 to 60 seconds")
    cpus = sorted(os.sched_getaffinity(0))
    trials = [sample(c, args.seconds) for i in range(args.rounds)
              for c in (cpus if i % 2 == 0 else reversed(cpus))]
    ratios = {}
    for c in cpus:
        group = [t for t in trials if t["cpu"] == c]
        ratios[c] = sum(t["steal_s"] for t in group) / sum(t["elapsed_s"] for t in group)
    best = min(cpus, key=ratios.get)
    print(json.dumps({"samples": trials, "steal_fraction": ratios, "selected": best},
                     indent=2), file=sys.stderr)
    print(best)
