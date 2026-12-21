#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
MACOS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CNIME_DIR="$(cd "$MACOS_DIR/../.." && pwd)"
DIST_DIR="$MACOS_DIR/build/dist"
APP_BUNDLE="$DIST_DIR/MaNongIme.app"
SETTINGS_BUNDLE="$APP_BUNDLE/Contents/Helpers/MaNongImeSettings.app"

"$SCRIPT_DIR/fetch-macos-assets.sh"
"$SCRIPT_DIR/build-rust-macos.sh" "${1:-release}"

ARCH_ARGS=()
if [ "${CNIME_MACOS_UNIVERSAL:-1}" = "1" ]; then
    ARCH_ARGS=(--arch arm64 --arch x86_64)
fi

CONFIGURATION="${1:-release}"
swift build --package-path "$MACOS_DIR" -c "$CONFIGURATION" ${ARCH_ARGS[@]+"${ARCH_ARGS[@]}"}
BIN_DIR="$(swift build --package-path "$MACOS_DIR" -c "$CONFIGURATION" ${ARCH_ARGS[@]+"${ARCH_ARGS[@]}"} --show-bin-path)"

rm -rf "$APP_BUNDLE"
mkdir -p \
    "$APP_BUNDLE/Contents/MacOS" \
    "$APP_BUNDLE/Contents/Frameworks" \
    "$APP_BUNDLE/Contents/Resources/Engine" \
    "$APP_BUNDLE/Contents/Resources/Licenses" \
    "$APP_BUNDLE/Contents/Helpers" \
    "$SETTINGS_BUNDLE/Contents/MacOS" \
    "$SETTINGS_BUNDLE/Contents/Resources"

cp -f "$BIN_DIR/MaNongImeApp" "$APP_BUNDLE/Contents/MacOS/MaNongIme"
cp -f "$MACOS_DIR/Resources/Info.plist" "$APP_BUNDLE/Contents/Info.plist"
cp -f "$MACOS_DIR/Resources/MaNongIme.icns" "$APP_BUNDLE/Contents/Resources/MaNongIme.icns"
cp -f "$MACOS_DIR/Resources/MaNongImeMenu.pdf" "$APP_BUNDLE/Contents/Resources/MaNongImeMenu.pdf"
cp -R "$MACOS_DIR/build/assets/Engine/." "$APP_BUNDLE/Contents/Resources/Engine/"
if [ -f "$CNIME_DIR/assets/lexicon/cnime-classics.bin" ] && [ ! -f "$APP_BUNDLE/Contents/Resources/Engine/model-runtime/cnime-classics.bin" ]; then
    mkdir -p "$APP_BUNDLE/Contents/Resources/Engine/model-runtime"
    cp -f "$CNIME_DIR/assets/lexicon/cnime-classics.bin" "$APP_BUNDLE/Contents/Resources/Engine/model-runtime/cnime-classics.bin"
fi
if [ -f "$CNIME_DIR/assets/lexicon/cnime-spoken-collocations.bin" ] && [ ! -f "$APP_BUNDLE/Contents/Resources/Engine/model-runtime/cnime-spoken-collocations.bin" ]; then
    mkdir -p "$APP_BUNDLE/Contents/Resources/Engine/model-runtime"
    cp -f "$CNIME_DIR/assets/lexicon/cnime-spoken-collocations.bin" "$APP_BUNDLE/Contents/Resources/Engine/model-runtime/cnime-spoken-collocations.bin"
fi
cp -R "$MACOS_DIR/build/assets/Licenses/." "$APP_BUNDLE/Contents/Resources/Licenses/"
cp -R "$MACOS_DIR/build/assets/Frameworks/." "$APP_BUNDLE/Contents/Frameworks/"

cp -f "$BIN_DIR/MaNongImeSettings" "$SETTINGS_BUNDLE/Contents/MacOS/MaNongImeSettings"
cp -f "$MACOS_DIR/Resources/Settings-Info.plist" "$SETTINGS_BUNDLE/Contents/Info.plist"
cp -f "$MACOS_DIR/Resources/MaNongIme.icns" "$SETTINGS_BUNDLE/Contents/Resources/MaNongIme.icns"

# Ad-hoc sign inside-out without --deep so inner helper entitlements stay isolated
for dylib in "$APP_BUNDLE/Contents/Frameworks/"*.dylib; do
    [ -L "$dylib" ] && continue
    [ -f "$dylib" ] && codesign --force --sign - "$dylib"
done
codesign --force --sign - --entitlements "$MACOS_DIR/Packaging/MaNongImeSettings.entitlements" "$SETTINGS_BUNDLE"
codesign --force --sign - --entitlements "$MACOS_DIR/Packaging/MaNongIme.entitlements" "$APP_BUNDLE"

INSTALL_DIR="$HOME/Library/Input Methods"
mkdir -p "$INSTALL_DIR"
pkill -x MaNongIme || true
pkill -x MaNongImeSettings || true
tries=0
while [ "$tries" -lt 20 ]; do
    if ! pgrep -x MaNongIme >/dev/null 2>&1 && ! pgrep -x MaNongImeSettings >/dev/null 2>&1; then
        break
    fi
    sleep 0.1
    tries=$((tries + 1))
done
pkill -9 -x MaNongIme >/dev/null 2>&1 || true
pkill -9 -x MaNongImeSettings >/dev/null 2>&1 || true
rm -rf "$INSTALL_DIR/MaNongIme.app"
cp -R "$APP_BUNDLE" "$INSTALL_DIR/MaNongIme.app"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$INSTALL_DIR/MaNongIme.app" || true
"$INSTALL_DIR/MaNongIme.app/Contents/MacOS/MaNongIme" --register-tis || true

echo "Installed MaNongIme.app to $INSTALL_DIR/MaNongIme.app"
echo "Input source registration/enable attempted automatically; if it does not appear in the input menu, open System Settings > Keyboard > Input Sources and add '码农输入法'."
