#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
MACOS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CNIME_DIR="$(cd "$MACOS_DIR/../.." && pwd)"

PROFILE="${1:-release}"
if [ "$PROFILE" = "debug" ]; then
    CARGO_ARGS=()
    TARGET_SUB="debug"
else
    CARGO_ARGS=(--release)
    TARGET_SUB="release"
fi

BUILD_DIR="$MACOS_DIR/build"
GENERATED_DIR="$MACOS_DIR/Sources/CnimeMacosFfi"
C_GEN_DIR="$MACOS_DIR/Sources/CnimeMacosFfiC"
mkdir -p "$BUILD_DIR" "$GENERATED_DIR" "$C_GEN_DIR/include"

export MACOSX_DEPLOYMENT_TARGET="14.0"
# Keep UniFFI metadata symbols readable in release dylib while preserving Windows strip="symbols" in Cargo.toml
export CARGO_PROFILE_RELEASE_STRIP="debuginfo"
# Never strip host-side proc-macro dylibs: on newer macOS/Xcode (seen on macOS 27.2 / Xcode 27.2)
# dyld rejects stripped ones ("mis-aligned LINKEDIT string pool") and rustc then reports
# E0463 "can't find crate for `serde_derive`". They are build-time only, never shipped.
export CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_STRIP="none"

if [ "${CNIME_MACOS_UNIVERSAL:-1}" = "1" ]; then
    TARGETS=("aarch64-apple-darwin" "x86_64-apple-darwin")
else
    HOST_ARCH="$(uname -m)"
    if [ "$HOST_ARCH" = "x86_64" ]; then
        TARGETS=("x86_64-apple-darwin")
    else
        TARGETS=("aarch64-apple-darwin")
    fi
fi

TARGET_ARGS=()
for target in "${TARGETS[@]}"; do
    rustup target add "$target" >/dev/null 2>&1 || true
    TARGET_ARGS+=(--target "$target")
done
# One invocation lets cargo compile both architectures in parallel.
echo "Building ime-macos-ffi for ${TARGETS[*]} ($TARGET_SUB)..."
cargo build --manifest-path "$CNIME_DIR/Cargo.toml" -p ime-macos-ffi ${CARGO_ARGS[@]+"${CARGO_ARGS[@]}"} "${TARGET_ARGS[@]}"

if [ "${#TARGETS[@]}" -eq 2 ]; then
    lipo -create \
        "$CNIME_DIR/target/aarch64-apple-darwin/$TARGET_SUB/libcnime_macos_ffi.a" \
        "$CNIME_DIR/target/x86_64-apple-darwin/$TARGET_SUB/libcnime_macos_ffi.a" \
        -output "$BUILD_DIR/libcnime_macos_ffi.a"
    PRIMARY_DYLIB="$CNIME_DIR/target/aarch64-apple-darwin/$TARGET_SUB/libcnime_macos_ffi.dylib"
else
    cp -f "$CNIME_DIR/target/${TARGETS[0]}/$TARGET_SUB/libcnime_macos_ffi.a" "$BUILD_DIR/libcnime_macos_ffi.a"
    PRIMARY_DYLIB="$CNIME_DIR/target/${TARGETS[0]}/$TARGET_SUB/libcnime_macos_ffi.dylib"
fi

BINDGEN_OUT="$BUILD_DIR/uniffi-generated"
rm -rf "$BINDGEN_OUT"
mkdir -p "$BINDGEN_OUT"

echo "Generating Swift bindings via uniffi-bindgen..."
(
    cd "$CNIME_DIR"
    cargo run -p ime-macos-ffi --features bindgen --bin uniffi-bindgen -- \
        --library "$PRIMARY_DYLIB" \
        --out-dir "$BINDGEN_OUT"
)

cp -f "$BINDGEN_OUT/CnimeMacosFfi.swift" "$GENERATED_DIR/CnimeMacosFfi.swift"
cp -f "$BINDGEN_OUT/CnimeMacosFfiFFI.h" "$C_GEN_DIR/include/CnimeMacosFfiFFI.h"
cp -f "$BINDGEN_OUT/CnimeMacosFfiFFI.modulemap" "$C_GEN_DIR/include/module.modulemap"
printf '/* SwiftPM anchor so CnimeMacosFfiC compiles cleanly as a C header target */\n' > "$C_GEN_DIR/shim.c"

echo "Static archive ready: $BUILD_DIR/libcnime_macos_ffi.a"
