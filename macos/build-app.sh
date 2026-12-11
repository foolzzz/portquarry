#!/usr/bin/env bash
# Build and ad-hoc sign a native macOS PortQuarry.app bundle with Apple Silicon JIT enabled.
# Requires only CommandLineTools (swiftc, clang, ld, sips, iconutil, codesign) and Rust.
# Usage: build-app.sh [output.app] [version] [optional firmware archive]
set -euo pipefail

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"

REPO="$(cd "$(dirname "$0")/.." && pwd)"
OUTPUT="${1:-$REPO/build/dist/PortQuarry.app}"
VERSION="${2:-0.5.36}"
FIRMWARE="${3:-}"

case "$OUTPUT" in
    /*) ;;
    *) OUTPUT="$PWD/$OUTPUT" ;;
esac
if [ -n "$FIRMWARE" ]; then
    case "$FIRMWARE" in
        /*) ;;
        *) FIRMWARE="$PWD/$FIRMWARE" ;;
    esac
    [ -f "$FIRMWARE" ] || { echo "error: firmware archive does not exist: $FIRMWARE" >&2; exit 1; }
fi

SDK_PATH="$(xcrun --show-sdk-path)"
RUST_TARGET_DIR="$REPO/mobile/target/macos"
STATIC_LIB="$RUST_TARGET_DIR/release/libportquarry_mobile.a"

echo "==> Building portquarry-mobile static library (macos-jit, bitmap-accel)"
MACOSX_DEPLOYMENT_TARGET=13.0 cargo build --locked --release --lib \
    --manifest-path "$REPO/mobile/Cargo.toml" \
    --target-dir "$RUST_TARGET_DIR" \
    --features macos-jit,bitmap-accel

[ -f "$STATIC_LIB" ] || { echo "error: missing static library $STATIC_LIB" >&2; exit 1; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

STAGE="$WORK/PortQuarry.app"
mkdir -p "$STAGE/Contents/MacOS" "$STAGE/Contents/Resources/Games"

echo "==> Generating AppIcon.icns"
ICON_SRC="$REPO/ios/PortQuarry/Assets.xcassets/AppIcon.appiconset/icon-1024.png"
ICONSET="$WORK/AppIcon.iconset"
mkdir -p "$ICONSET"
for spec in \
    "16 icon_16x16.png" \
    "32 icon_16x16@2x.png" \
    "32 icon_32x32.png" \
    "64 icon_32x32@2x.png" \
    "128 icon_128x128.png" \
    "256 icon_128x128@2x.png" \
    "256 icon_256x256.png" \
    "512 icon_256x256@2x.png" \
    "512 icon_512x512.png" \
    "1024 icon_512x512@2x.png"
do
    set -- $spec
    /usr/bin/sips -z "$1" "$1" "$ICON_SRC" --out "$ICONSET/$2" >/dev/null
done
/usr/bin/iconutil -c icns "$ICONSET" -o "$STAGE/Contents/Resources/AppIcon.icns"

cp "$REPO/ios/PortQuarry/Assets.xcassets/Logo.imageset/logo.png" "$STAGE/Contents/Resources/logo.png"
cp "$REPO/LICENSE" "$REPO/THIRD-PARTY-NOTICES.txt" "$STAGE/Contents/Resources/"

echo "==> Building bundled BuzzBee.ipa"
env -u SDKROOT -u IPHONEOS_DEPLOYMENT_TARGET -u MACOSX_DEPLOYMENT_TARGET \
    "$REPO/games/buzzbee/build.sh" "$STAGE/Contents/Resources/Games/BuzzBee.ipa" >/dev/null

if [ -n "$FIRMWARE" ]; then
    mkdir -p "$STAGE/Contents/Resources/firmware"
    cp "$FIRMWARE" "$STAGE/Contents/Resources/firmware/"
fi

sed "s/__VERSION__/$VERSION/g" "$REPO/macos/Info.plist" > "$STAGE/Contents/Info.plist"
printf 'APPL????' > "$STAGE/Contents/PkgInfo"

echo "==> Compiling PortQuarry macOS executable"
MACOSX_DEPLOYMENT_TARGET=13.0 swiftc -O \
    -target arm64-apple-macosx13.0 \
    -sdk "$SDK_PATH" \
    -import-objc-header "$REPO/macos/Bridge.h" \
    "$REPO"/macos/Sources/*.swift \
    "$STATIC_LIB" \
    -framework AppKit \
    -framework AudioToolbox \
    -framework SwiftUI \
    -framework UniformTypeIdentifiers \
    -framework IOKit \
    -framework Security \
    -framework SystemConfiguration \
    -liconv -lresolv \
    -o "$STAGE/Contents/MacOS/PortQuarry"

mkdir -p "$(dirname "$OUTPUT")"
rm -rf "$OUTPUT"
mv "$STAGE" "$OUTPUT"

echo "==> Ad-hoc signing $OUTPUT (without Hardened Runtime so Apple Silicon mprotect JIT stays enabled)"
/usr/bin/codesign --force --deep --sign - "$OUTPUT"
/usr/bin/codesign --verify --deep --strict "$OUTPUT"

echo "Built $OUTPUT"
