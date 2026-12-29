#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-2-Clause
# Build the C ABI for Android, keeping both the static and shared libraries.
set -euo pipefail
cd "$(dirname "$0")/.."
: "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to your Android NDK installation}"
case "$(uname -s)" in
    Linux) host=linux-x86_64 ;;
    Darwin) host=darwin-x86_64 ;;
    *) echo 'Use Linux or macOS to cross-compile' >&2; exit 1 ;;
esac
toolchain="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$host/bin"
api="${ANDROID_API:-29}"
if (( $# == 0 )); then set -- arm64-v8a x86_64; fi
out="${CARGO_TARGET_DIR:-target}"
for abi in "$@"; do
    case "$abi" in
        arm64-v8a) target=aarch64-linux-android ;;
        x86_64) target=x86_64-linux-android ;;
        *) echo "Unsupported ABI: $abi" >&2; exit 1 ;;
    esac
    cc="$toolchain/$target$api-clang"
    name=${target//-/_}
    upper=$(echo "$name" | tr '[:lower:]' '[:upper:]')
    env "CC_$name=$cc" "AR_$name=$toolchain/llvm-ar" \
        "CARGO_TARGET_${upper}_LINKER=$cc" \
        cargo build --locked --release --lib --target "$target"
    dir="$out/android/$abi"
    mkdir -p "$dir"
    cp "$out/$target/release/librav1d.a" "$dir/"
    # Hide the internal lookup tables. ARM and x86 SIMD kernels address
    # them via local PC-relative relocations, so they must not be preemptible.
    "$cc" -shared -Wl,-z,max-page-size=16384 -Wl,-soname,librav1d.so \
        -Wl,--gc-sections,--no-undefined,--version-script=android/exports.map \
        -Wl,--whole-archive "$dir/librav1d.a" -Wl,--no-whole-archive \
        -ldl -llog -lm -o "$dir/librav1d.so"
    # Check every symbol used by the public example against the bundled headers.
    "$cc" -O3 -Isrc/include bench/driver.c -L"$dir" -lrav1d -o "$dir/decode-ivf"
    "$toolchain/llvm-readelf" -d "$dir/librav1d.so" | grep -E 'NEEDED|SONAME'
done
mkdir -p "$out/android/include/dav1d"
cp src/include/dav1d/*.h "$out/android/include/dav1d/"
cp COPYING NOTICE.md THANKS.md "$out/android/"
