#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-2-Clause
# Host builds from the same source, with and without hand-written SIMD kernels.
set -euo pipefail
cd "$(dirname "$0")/.."
rev=0069f16ab4233244b3a55eccb45fe6b7d3fad312
src=target/aosp-src
if [[ ! -e $src ]]; then
    git init -q "$src"
    git -C "$src" fetch --depth=1 https://android.googlesource.com/platform/external/libdav1d "$rev"
    git -C "$src" checkout -q --detach FETCH_HEAD
fi
if [[ "$(git -C "$src" rev-parse HEAD)" != "$rev" || -n "$(git -C "$src" status --porcelain)" ]]; then
    echo "Expected a clean $src at $rev" >&2
    exit 1
fi
for mode in scalar asm; do
    asm=false
    if [[ $mode == asm ]]; then asm=true; fi
    build="target/aosp-$mode"
    meson setup "$build" "$src" --buildtype=release --default-library=static \
        -Denable_asm="$asm" -Denable_tools=false -Denable_tests=false -Dlogging=false
    meson compile -C "$build" -j "${JOBS:-4}"
done
