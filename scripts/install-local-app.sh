#!/usr/bin/env bash
set -euo pipefail

# Prefer rustup toolchain over Homebrew rustc so target/ and sccache stay consistent
if [ -d "$HOME/.cargo/bin" ]; then
    export PATH="$HOME/.cargo/bin:$PATH"
fi

PROFILE="release-fast"
APP_PATH="/Users/hiroshi/Applications/Zee.app"

for arg in "$@"; do
    case "$arg" in
        --full|--release)
            PROFILE="release"
            ;;
        *)
            APP_PATH="$arg"
            ;;
    esac
done

if [ ! -d "$APP_PATH" ]; then
    echo "Error: Application bundle $APP_PATH not found."
    exit 1
fi

if [ -z "${RUSTC_WRAPPER:-}" ] && command -v sccache >/dev/null 2>&1; then
    export RUSTC_WRAPPER="$(command -v sccache)"
fi

echo "Building zee-gui (zeeg) with profile '${PROFILE}'..."
cargo build --profile "$PROFILE" -p zee-gui --bin zeeg

BIN_PATH="target/${PROFILE}/zeeg"
echo "Updating $APP_PATH binary from $BIN_PATH..."
mkdir -p "$APP_PATH/Contents/MacOS"
rm -f "$APP_PATH/Contents/MacOS/zeeg"
cp "$BIN_PATH" "$APP_PATH/Contents/MacOS/Zee"
chmod +x "$APP_PATH/Contents/MacOS/Zee"

INFO_PLIST="$APP_PATH/Contents/Info.plist"
APP_VERSION=$(sed -n 's/^version = "\([^"]*\)"/\1/p' crates/zee-gui/Cargo.toml | head -n 1)
if [ -f "$INFO_PLIST" ] && [ -x /usr/libexec/PlistBuddy ]; then
    /usr/libexec/PlistBuddy -c "Set :CFBundleExecutable Zee" "$INFO_PLIST" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :CFBundleExecutable string Zee" "$INFO_PLIST"
    /usr/libexec/PlistBuddy -c "Set :CFBundleName Zee" "$INFO_PLIST" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :CFBundleName string Zee" "$INFO_PLIST"
    /usr/libexec/PlistBuddy -c "Set :CFBundleDisplayName Zee" "$INFO_PLIST" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :CFBundleDisplayName string Zee" "$INFO_PLIST"
    if [ -n "$APP_VERSION" ]; then
        echo "Syncing Info.plist version to $APP_VERSION..."
        /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $APP_VERSION" "$INFO_PLIST" 2>/dev/null \
            || /usr/libexec/PlistBuddy -c "Add :CFBundleShortVersionString string $APP_VERSION" "$INFO_PLIST"
        /usr/libexec/PlistBuddy -c "Set :CFBundleVersion $APP_VERSION" "$INFO_PLIST" 2>/dev/null \
            || /usr/libexec/PlistBuddy -c "Add :CFBundleVersion string $APP_VERSION" "$INFO_PLIST"
    fi
fi

echo "Stripping quarantine and extended attributes..."
xattr -cr "$APP_PATH" || true

echo "Applying ad-hoc code signature to bundle..."
codesign --force --deep --sign - "$APP_PATH"

echo "Verifying code signature..."
codesign -vvv --deep "$APP_PATH"

echo "✓ Successfully installed and signed Zee.app at $APP_PATH"
