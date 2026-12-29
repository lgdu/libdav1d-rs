#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-2-Clause
# Build the ARM64 C reference from AOSP's Android.bp sources and config.
set -euo pipefail
cd "$(dirname "$0")/.."
: "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to your Android NDK installation}"
case "$(uname -s)" in
    Linux) host=linux-x86_64 ;;
    Darwin) host=darwin-x86_64 ;;
    *) echo 'Use Linux or macOS to cross-compile' >&2; exit 1 ;;
esac
bin="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$host/bin"
cc="$bin/aarch64-linux-android${ANDROID_API:-29}-clang"
src=target/aosp-src
rev=0069f16ab4233244b3a55eccb45fe6b7d3fad312
if [[ ! -d "$src/.git" || "$(git -C "$src" rev-parse HEAD)" != "$rev" ||
      -n "$(git -C "$src" status --porcelain)" ]]; then
    echo "Expected a clean $src at $rev. See bench/build-aosp.sh." >&2
    exit 1
fi

dir="${CARGO_TARGET_DIR:-target}/android/arm64-v8a"
obj="${CARGO_TARGET_DIR:-target}/aosp-android-arm64"
mkdir -p "$dir" "$obj"
flags=(-O3 -DNDEBUG -fPIC -ffast-math -D_FILE_OFFSET_BITS=64 -D_ISOC99_SOURCE
       -I"$src" -I"$src/include" -I"$src/config/arm64" -I"$src/src" -I"$src/src/arm")
objects=()
compile_unit() {
    local output="$obj/$1.o" source="$2"
    shift 2
    "$cc" "${flags[@]}" "$@" -c "$source" -o "$output"
    objects+=("$output")
}

for file in "$src"/src/*.c; do
    name=$(basename "$file" .c)
    if [[ $name == *_tmpl ]]; then
        for depth in 8 16; do
            compile_unit "$name-$depth" "$file" -std=c99 -DBITDEPTH="$depth"
        done
    else
        compile_unit "$name" "$file" -std=c99
    fi
done
compile_unit arm-cpu "$src/src/arm/cpu.c" -std=c99
# Only the runtime-dispatched kernels need optional ISA extensions.
for file in "$src"/src/arm/64/*.S; do
    name=$(basename "$file" .S)
    case "$name" in
        *_tmpl|util) continue ;; # included by other .S files
        mc_dotprod) compile_unit "arm-$name" "$file" -march=armv8.2-a+dotprod+i8mm ;;
        mc16_sve) compile_unit "arm-$name" "$file" -march=armv8.2-a+sve2 ;;
        *) compile_unit "arm-$name" "$file" ;;
    esac
done
"$cc" -shared -Wl,-z,max-page-size=16384 -Wl,-soname,libdav1d.so \
    -Wl,--gc-sections,--no-undefined,--version-script=android/exports.map \
    "${objects[@]}" -ldl -llog -lm -o "$dir/libdav1d.so"
"$cc" -O3 -I"$src/include" bench/driver.c -L"$dir" -ldav1d -o "$dir/decode-aosp"
"$bin/llvm-readelf" -d "$dir/decode-aosp" | grep -F '[libdav1d.so]'
cp "$src/COPYING" "$dir/COPYING-dav1d"
