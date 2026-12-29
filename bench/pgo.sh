#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-2-Clause
# Build an independent, host-only PGO archive. Keep training and test sets separate.
set -euo pipefail
if (( $# == 0 )); then
    echo "Usage: bash bench/pgo.sh training-video1.ivf [training-video2.ivf ...]" >&2
    exit 2
fi
for input in "$@"; do test -s "$input" || { echo "Missing input: $input" >&2; exit 1; }; done
root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/target/pgo"
mkdir -p "$out"
host=$(rustc -vV | sed -n 's/^host: //p')
profdata=$(rustc --print sysroot)/lib/rustlib/$host/bin/llvm-profdata
if [[ ! -x $profdata ]]; then
    echo "Install the matching tools with rustup component add llvm-tools-preview" >&2
    exit 1
fi
run=$(mktemp -d "$out/training.XXXXXXXX")
flags=()
if [[ ${PGO_NATIVE:-0} == 1 ]]; then
    # Use identical Rust code generation for training and profile use.
    flags+=(-Ctarget-cpu=native)
fi
compile() {
    cargo rustc --manifest-path "$root/Cargo.toml" --target-dir "$out" \
        --locked --release --lib --crate-type staticlib -- "${flags[@]}" "$@"
}
compile -Cprofile-generate="$out"
"${CC:-cc}" -std=c11 -O3 -I"$root/src/include" "$root/bench/driver.c" \
    -Wl,-u,__llvm_profile_runtime "$out/release/librav1d.a" -pthread -ldl -lm -o "$run/driver"
for video in "$@"; do
    LLVM_PROFILE_FILE="$run/%p-%m.profraw" "$run/driver" "$video" 1 1
done
"$profdata" merge -o "$run/merged.profdata" "$run"/*.profraw
compile -Cprofile-use="$run/merged.profdata"
echo "Trained archive: $out/release/librav1d.a"
