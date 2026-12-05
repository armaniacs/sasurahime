#!/usr/bin/env bash
set -euo pipefail

# Assembles dist/sasurahime.app from the release GUI binary without the
# Tauri CLI or npm. The zero-build frontend (gui/dist) is embedded into the
# binary at compile time by tauri's generate_context!, so the bundle needs
# only the executable, the icon and an Info.plist.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="sasurahime"
BUNDLE_ID="net.armaniacs.sasurahime"
BINARY_NAME="sasurahime" # the executable inside the .app (PBI 2026-12-04-03)
GUI_PACKAGE="sasurahime-gui"

# Version from the root Cargo.toml [package] (the workspace single source).
VERSION="$(grep -m1 '^version = ' "$ROOT_DIR/Cargo.toml" | sed 's/^version = "\(.*\)"$/\1/')"

# 1. Icons: regenerate only when missing (they are committed; Python is a
#    dev-time convenience, never a build requirement).
if [[ ! -s "$ROOT_DIR/gui/src-tauri/icons/icon.png" || ! -s "$ROOT_DIR/gui/src-tauri/icons/icon.icns" ]]; then
  echo "build-macos-app: icons missing, regenerating"
  python3 "$ROOT_DIR/scripts/generate-icon.py"
fi

# 2. Release build of the GUI binary.
cargo build --release -p "$GUI_PACKAGE" --manifest-path "$ROOT_DIR/Cargo.toml"
BIN="$ROOT_DIR/target/release/$GUI_PACKAGE"
[[ -x "$BIN" ]] || { echo "build-macos-app: binary not found: $BIN" >&2; exit 1; }

# 3. Bundle assembly.
APP_DIR="$ROOT_DIR/dist/$APP_NAME.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp "$BIN" "$APP_DIR/Contents/MacOS/$BINARY_NAME"
cp "$ROOT_DIR/gui/src-tauri/icons/icon.icns" "$APP_DIR/Contents/Resources/icon.icns"

cat >"$APP_DIR/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key>
	<string>${APP_NAME}</string>
	<key>CFBundleDisplayName</key>
	<string>さすらひめ</string>
	<key>CFBundleExecutable</key>
	<string>${BINARY_NAME}</string>
	<key>CFBundleIdentifier</key>
	<string>${BUNDLE_ID}</string>
	<key>CFBundleShortVersionString</key>
	<string>${VERSION}</string>
	<key>CFBundleVersion</key>
	<string>${VERSION}</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleIconFile</key>
	<string>icon</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>LSMinimumSystemVersion</key>
	<string>11.0</string>
</dict>
</plist>
PLIST

# 4. Ad-hoc local signature: keeps the bundle double-clickable on Apple
#    Silicon. Real signing/notarization is ON HOLD (PBI 2026-12-04-07).
if command -v codesign >/dev/null 2>&1; then
  codesign --force -s - "$APP_DIR" >/dev/null 2>&1 || true
fi

echo "build-macos-app: built $APP_DIR (v${VERSION})"
