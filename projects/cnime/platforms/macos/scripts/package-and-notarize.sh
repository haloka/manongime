#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
MACOS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CNIME_DIR="$(cd "$MACOS_DIR/../.." && pwd)"
RELEASE_TAG="${CNIME_VERSION:-0.5.1}"
RAW_VER="${RELEASE_TAG#v}"
if [[ "$RAW_VER" =~ ^([0-9]+(\.[0-9]+){0,2}) ]]; then
    BUNDLE_VERSION="${BASH_REMATCH[1]}"
else
    BUNDLE_VERSION="0.0.0"
fi
BUILD_NUMBER="${GITHUB_RUN_NUMBER:-1}"

export CNIME_MACOS_UNIVERSAL="${CNIME_MACOS_UNIVERSAL:-1}"
"$SCRIPT_DIR/fetch-macos-assets.sh"
"$SCRIPT_DIR/build-rust-macos.sh" release

ARCH_ARGS=()
if [ "$CNIME_MACOS_UNIVERSAL" = "1" ]; then
    ARCH_ARGS=(--arch arm64 --arch x86_64)
fi

swift build --package-path "$MACOS_DIR" -c release ${ARCH_ARGS[@]+"${ARCH_ARGS[@]}"}
BIN_DIR="$(swift build --package-path "$MACOS_DIR" -c release ${ARCH_ARGS[@]+"${ARCH_ARGS[@]}"} --show-bin-path)"

STAGE_ROOT="$MACOS_DIR/build/pkg-root"
STAGE_SCRIPTS="$MACOS_DIR/build/pkg-scripts"
APP_BUNDLE="$STAGE_ROOT/Library/Input Methods/MaNongIme.app"
SETTINGS_BUNDLE="$APP_BUNDLE/Contents/Helpers/MaNongImeSettings.app"
OUT_DIR="$MACOS_DIR/build/release"

cleanup_stage() {
    rm -rf "$STAGE_ROOT" "$STAGE_SCRIPTS" "${APP_ZIP:-}" "${COMPONENT_PKG:-}" "${COMP_PLIST:-}" "${STAGED_DIST:-}"
}
trap cleanup_stage EXIT

rm -rf "$STAGE_ROOT" "$STAGE_SCRIPTS" "$OUT_DIR"
mkdir -p \
    "$APP_BUNDLE/Contents/MacOS" \
    "$APP_BUNDLE/Contents/Frameworks" \
    "$APP_BUNDLE/Contents/Resources/Engine" \
    "$APP_BUNDLE/Contents/Resources/Licenses" \
    "$APP_BUNDLE/Contents/Helpers" \
    "$SETTINGS_BUNDLE/Contents/MacOS" \
    "$SETTINGS_BUNDLE/Contents/Resources" \
    "$STAGE_SCRIPTS" \
    "$OUT_DIR"

cp -f "$BIN_DIR/MaNongImeApp" "$APP_BUNDLE/Contents/MacOS/MaNongIme"
cp -f "$MACOS_DIR/Resources/Info.plist" "$APP_BUNDLE/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $BUNDLE_VERSION" "$APP_BUNDLE/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $BUILD_NUMBER" "$APP_BUNDLE/Contents/Info.plist"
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
if [ -f "$CNIME_DIR/platforms/android/app/src/main/assets/licenses/cldr-LICENSE.txt" ]; then
    cp -f "$CNIME_DIR/platforms/android/app/src/main/assets/licenses/cldr-LICENSE.txt" "$APP_BUNDLE/Contents/Resources/Licenses/cldr-LICENSE.txt"
fi
if [ -f "$CNIME_DIR/platforms/android/app/src/main/assets/licenses/pinyin-data-LICENSE.txt" ]; then
    cp -f "$CNIME_DIR/platforms/android/app/src/main/assets/licenses/pinyin-data-LICENSE.txt" "$APP_BUNDLE/Contents/Resources/Licenses/pinyin-data-LICENSE.txt"
fi
cp -R "$MACOS_DIR/build/assets/Frameworks/." "$APP_BUNDLE/Contents/Frameworks/"

cp -f "$BIN_DIR/MaNongImeSettings" "$SETTINGS_BUNDLE/Contents/MacOS/MaNongImeSettings"
cp -f "$MACOS_DIR/Resources/Settings-Info.plist" "$SETTINGS_BUNDLE/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $BUNDLE_VERSION" "$SETTINGS_BUNDLE/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $BUILD_NUMBER" "$SETTINGS_BUNDLE/Contents/Info.plist"
cp -f "$MACOS_DIR/Resources/MaNongIme.icns" "$SETTINGS_BUNDLE/Contents/Resources/MaNongIme.icns"

APP_SIGN_ID="${MACOS_APP_SIGN_IDENTITY:--}"
INSTALLER_SIGN_ID="${MACOS_INSTALLER_SIGN_IDENTITY:-}"

if [ "$APP_SIGN_ID" != "-" ]; then
    SIGN_ARGS=(--options runtime --timestamp --force --sign "$APP_SIGN_ID")
else
    SIGN_ARGS=(--force --sign -)
fi

for dylib in "$APP_BUNDLE/Contents/Frameworks/"*.dylib; do
    [ -L "$dylib" ] && continue
    [ -f "$dylib" ] && codesign "${SIGN_ARGS[@]}" "$dylib"
done
codesign "${SIGN_ARGS[@]}" --entitlements "$MACOS_DIR/Packaging/MaNongImeSettings.entitlements" "$SETTINGS_BUNDLE"
codesign "${SIGN_ARGS[@]}" --entitlements "$MACOS_DIR/Packaging/MaNongIme.entitlements" "$APP_BUNDLE"
codesign --verify --deep --strict "$APP_BUNDLE"

NOTARY_READY=0
if [ "$APP_SIGN_ID" != "-" ] && [ -n "${NOTARY_KEY_PATH:-}" ] && [ -n "${NOTARY_KEY_ID:-}" ] && [ -n "${NOTARY_ISSUER_ID:-}" ]; then
    NOTARY_READY=1
    APP_ZIP="$OUT_DIR/MaNongIme-notarize-app.zip"
    ditto -c -k --keepParent "$APP_BUNDLE" "$APP_ZIP"
    echo "Submitting MaNongIme.app to Apple notarytool..."
    xcrun notarytool submit "$APP_ZIP" \
        --key "$NOTARY_KEY_PATH" \
        --key-id "$NOTARY_KEY_ID" \
        --issuer "$NOTARY_ISSUER_ID" \
        --wait
    xcrun stapler staple "$APP_BUNDLE"
    rm -f "$APP_ZIP"
fi

cp -f "$MACOS_DIR/Packaging/Scripts/postinstall" "$STAGE_SCRIPTS/postinstall"
chmod 755 "$STAGE_SCRIPTS/postinstall"

COMP_PLIST="$OUT_DIR/component.plist"
pkgbuild --analyze --root "$STAGE_ROOT" "$COMP_PLIST"
# Newer pkgbuild (Xcode 27) omits the key, so add it when Set fails. It must be false: a
# relocatable bundle is installed over any copy with the same identifier found elsewhere
# (for example a dev build in ~/Library/Input Methods) instead of /Library/Input Methods.
idx=0
while /usr/libexec/PlistBuddy -c "Print :${idx}:RootRelativeBundlePath" "$COMP_PLIST" >/dev/null 2>&1; do
    /usr/libexec/PlistBuddy -c "Set :${idx}:BundleIsRelocatable false" "$COMP_PLIST" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :${idx}:BundleIsRelocatable bool false" "$COMP_PLIST"
    /usr/libexec/PlistBuddy -c "Set :${idx}:BundleIsVersionChecked false" "$COMP_PLIST" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :${idx}:BundleIsVersionChecked bool false" "$COMP_PLIST"
    idx=$((idx + 1))
done

COMPONENT_PKG="$OUT_DIR/MaNongIme-component.pkg"
FINAL_PKG="$OUT_DIR/MaNongIme-${RELEASE_TAG}-macOS.pkg"

pkgbuild \
    --root "$STAGE_ROOT" \
    --component-plist "$COMP_PLIST" \
    --scripts "$STAGE_SCRIPTS" \
    --identifier "com.manongime.inputmethod.MaNongIme.pkg" \
    --version "$BUNDLE_VERSION" \
    --install-location "/" \
    "$COMPONENT_PKG"

STAGED_DIST="$OUT_DIR/Distribution.xml"
sed "s/__VERSION__/$BUNDLE_VERSION/g" "$MACOS_DIR/Packaging/Distribution.xml" > "$STAGED_DIST"

PRODUCTBUILD_ARGS=(
    --distribution "$STAGED_DIST"
    --package-path "$OUT_DIR"
)
if [ -n "$INSTALLER_SIGN_ID" ]; then
    PRODUCTBUILD_ARGS+=(--timestamp --sign "$INSTALLER_SIGN_ID")
fi
productbuild "${PRODUCTBUILD_ARGS[@]}" "$FINAL_PKG"
rm -f "$COMPONENT_PKG" "$COMP_PLIST" "$STAGED_DIST"

if [ "$NOTARY_READY" -eq 1 ] && [ -n "$INSTALLER_SIGN_ID" ]; then
    echo "Submitting $FINAL_PKG to Apple notarytool..."
    xcrun notarytool submit "$FINAL_PKG" \
        --key "$NOTARY_KEY_PATH" \
        --key-id "$NOTARY_KEY_ID" \
        --issuer "$NOTARY_ISSUER_ID" \
        --wait
    xcrun stapler staple "$FINAL_PKG"
    spctl --assess --type install -v "$FINAL_PKG"
fi

cp -f "$MACOS_DIR/Packaging/Uninstall MaNongIme.command" "$OUT_DIR/"
chmod 755 "$OUT_DIR/Uninstall MaNongIme.command"

(
    cd "$OUT_DIR"
    shasum -a 256 "MaNongIme-${RELEASE_TAG}-macOS.pkg" "Uninstall MaNongIme.command" > "SHA256SUMS-macos.txt"
)
echo "macOS release artifacts written to $OUT_DIR"
