#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
MACOS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CNIME_DIR="$(cd "$MACOS_DIR/../.." && pwd)"

LOCK_TSV="$CNIME_DIR/config/macos-runtime.lock.tsv"
BUILD_ASSETS_JSON="$CNIME_DIR/config/build-assets.lock.json"
OUT_ROOT="${CNIME_MACOS_ASSETS_DIR:-$MACOS_DIR/build/assets}"
ENGINE_OUT="$OUT_ROOT/Engine"
ORT_OUT="$OUT_ROOT/Frameworks"
LICENSES_OUT="$OUT_ROOT/Licenses"

mkdir -p "$ENGINE_OUT" "$ORT_OUT" "$LICENSES_OUT"

# 1. Fetch & verify ONNX Runtime 1.24.4 macOS (osx-arm64) dylib + licenses
read -r COMP VER ARCH URL PKG_SHA DYLIB_REL DYLIB_SHA DYLIB_BYTES LIC_REL LIC_SHA NOTICES_REL NOTICES_SHA _REST < <(
    awk -F'\t' 'NR==2 {print $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13}' "$LOCK_TSV"
)

TAR_PATH="$OUT_ROOT/${COMP}-${VER}-${ARCH}.tgz"
if [ ! -f "$ORT_OUT/libonnxruntime.${VER}.dylib" ] \
    || [ "$(shasum -a 256 "$ORT_OUT/libonnxruntime.${VER}.dylib" | awk '{print toupper($1)}')" != "$(echo "$DYLIB_SHA" | tr '[:lower:]' '[:upper:]')" ] \
    || [ ! -L "$ORT_OUT/libonnxruntime.dylib" ] \
    || [ ! -f "$LICENSES_OUT/ONNXRUNTIME-LICENSE.txt" ] \
    || [ ! -f "$LICENSES_OUT/ONNXRUNTIME-ThirdPartyNotices.txt" ]; then
    echo "Fetching $COMP $VER ($ARCH)..."
    curl -fsSL --retry 4 --retry-delay 3 --retry-all-errors -o "$TAR_PATH.tmp" "$URL"
    ACTUAL_PKG="$(shasum -a 256 "$TAR_PATH.tmp" | awk '{print toupper($1)}')"
    if [ "$ACTUAL_PKG" != "$(echo "$PKG_SHA" | tr '[:lower:]' '[:upper:]')" ]; then
        rm -f "$TAR_PATH.tmp"
        echo "ERROR: $TAR_PATH SHA-256 mismatch: expected=$PKG_SHA actual=$ACTUAL_PKG" >&2
        exit 1
    fi
    mv "$TAR_PATH.tmp" "$TAR_PATH"

    STAGE="$OUT_ROOT/.stage-ort"
    rm -rf "$STAGE"
    mkdir -p "$STAGE"
    tar -xzf "$TAR_PATH" -C "$STAGE"

    ACTUAL_DYLIB="$(shasum -a 256 "$STAGE/$DYLIB_REL" | awk '{print toupper($1)}')"
    ACTUAL_BYTES="$(wc -c < "$STAGE/$DYLIB_REL" | tr -d ' ')"
    if [ "$ACTUAL_DYLIB" != "$(echo "$DYLIB_SHA" | tr '[:lower:]' '[:upper:]')" ] || [ "$ACTUAL_BYTES" != "$DYLIB_BYTES" ]; then
        rm -rf "$STAGE"
        echo "ERROR: libonnxruntime dylib checksum/size mismatch" >&2
        exit 1
    fi

    ACTUAL_LIC="$(shasum -a 256 "$STAGE/$LIC_REL" | awk '{print toupper($1)}')"
    ACTUAL_NOTICES="$(shasum -a 256 "$STAGE/$NOTICES_REL" | awk '{print toupper($1)}')"
    if [ "$ACTUAL_LIC" != "$(echo "$LIC_SHA" | tr '[:lower:]' '[:upper:]')" ] || [ "$ACTUAL_NOTICES" != "$(echo "$NOTICES_SHA" | tr '[:lower:]' '[:upper:]')" ]; then
        rm -rf "$STAGE"
        echo "ERROR: ORT license/notices SHA-256 mismatch" >&2
        exit 1
    fi

    cp -f "$STAGE/$DYLIB_REL" "$ORT_OUT/libonnxruntime.${VER}.dylib"
    ln -sf "libonnxruntime.${VER}.dylib" "$ORT_OUT/libonnxruntime.dylib"
    rm -rf "$ORT_OUT/Licenses"
    cp -f "$STAGE/$LIC_REL" "$LICENSES_OUT/ONNXRUNTIME-LICENSE.txt"
    cp -f "$STAGE/$NOTICES_REL" "$LICENSES_OUT/ONNXRUNTIME-ThirdPartyNotices.txt"
    rm -rf "$STAGE" "$TAR_PATH"
fi

# 2. Fetch & verify dictionary + language model assets from build-assets.lock.json
python3 - "$BUILD_ASSETS_JSON" "$ENGINE_OUT" "$OUT_ROOT" <<'PY'
import hashlib, json, os, shutil, subprocess, sys

lock_path, engine_out, out_root = sys.argv[1], sys.argv[2], sys.argv[3]
with open(lock_path, "r", encoding="utf-8") as f:
    lock = json.load(f)

def sha256_upper(path):
    h = hashlib.sha256()
    with open(path, "rb") as fp:
        while chunk := fp.read(1024 * 1024):
            h.update(chunk)
    return h.hexdigest().upper()

all_ok = True
for item in lock["files"]:
    target = os.path.join(engine_out, item["path"])
    if not os.path.isfile(target) or os.path.getsize(target) != item["bytes"] or sha256_upper(target) != item["sha256"].upper():
        all_ok = False
        break

if not all_ok:
    archive_path = os.path.join(out_root, lock["archive_name"])
    tmp_path = archive_path + ".tmp"
    downloaded = False
    for url in lock["urls"]:
        print(f"Fetching build assets {lock['bundle_id']} from {url}...")
        try:
            subprocess.check_call(["curl", "-fsSL", "--retry", "4", "--retry-delay", "3", "--retry-all-errors", "-o", tmp_path, url])
            downloaded = True
            break
        except subprocess.CalledProcessError:
            if os.path.exists(tmp_path):
                os.remove(tmp_path)
    if not downloaded:
        raise SystemExit("ERROR: failed to download build-assets archive from all mirrors")
    if os.path.getsize(tmp_path) != lock["archive_bytes"] or sha256_upper(tmp_path) != lock["archive_sha256"].upper():
        os.remove(tmp_path)
        raise SystemExit("ERROR: build-assets archive size or SHA-256 mismatch")
    os.replace(tmp_path, archive_path)

    stage = os.path.join(out_root, ".stage-assets")
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage, exist_ok=True)
    sevenz = shutil.which("7zz") or shutil.which("7z")
    unar = shutil.which("unar")
    if sevenz:
        subprocess.check_call([sevenz, "x", "-y", f"-o{stage}", archive_path], stdout=subprocess.DEVNULL)
    elif unar:
        subprocess.check_call([unar, "-f", "-o", stage, archive_path], stdout=subprocess.DEVNULL)
    else:
        raise SystemExit("ERROR: 7zz/7z or unar is required to unpack build-assets (.7z). Install via `brew install sevenzip`.")

    stage_real = os.path.realpath(stage)
    for item in lock["files"]:
        rel = item["path"]
        src = os.path.realpath(os.path.join(stage_real, rel))
        if not src.startswith(stage_real + os.sep) or not os.path.isfile(src):
            raise SystemExit(f"ERROR: invalid or missing asset in archive: {rel}")
        if os.path.getsize(src) != item["bytes"] or sha256_upper(src) != item["sha256"].upper():
            raise SystemExit(f"ERROR: asset mismatch: {rel}")
        dst = os.path.join(engine_out, rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copy2(src, dst)
    shutil.rmtree(stage, ignore_errors=True)
    os.remove(archive_path)

gen_file = os.path.join(engine_out, "engine-generation.id")
with open(gen_file, "w", encoding="utf-8") as gf:
    gf.write(lock["archive_sha256"].lower())
print("Engine assets verified:", engine_out)
PY
