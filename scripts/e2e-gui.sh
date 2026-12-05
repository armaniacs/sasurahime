#!/usr/bin/env bash
set -euo pipefail

# GUI E2E: static frontend checks + GUI unit tests + .app bundle assembly
# and integrity. WebView-internal UI automation is out of scope (PBI
# 2026-12-04-03); this script is the automated gate, manual smoke lives in
# the PBI record.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="sasurahime"
APP_DIR="$ROOT_DIR/dist/$APP_NAME.app"

fail() {
  echo "e2e-gui: FAIL: $*" >&2
  exit 1
}

# 1. Zero-build frontend: the files exist, are non-empty, and parse.
for f in index.html styles.css app.js run-gate.js preview-summary.js run-outcome.js; do
  [[ -s "$ROOT_DIR/gui/dist/$f" ]] || fail "gui/dist/$f is missing or empty"
done
# node --check validates only its first file argument, so one call per file.
node --check "$ROOT_DIR/gui/dist/app.js" || fail "app.js syntax check failed"
node --check "$ROOT_DIR/gui/dist/run-gate.js" || fail "run-gate.js syntax check failed"
node --check "$ROOT_DIR/gui/dist/preview-summary.js" || fail "preview-summary.js syntax check failed"
node --check "$ROOT_DIR/gui/dist/run-outcome.js" || fail "run-outcome.js syntax check failed"
echo "e2e-gui: frontend files OK (node --check passed)"

# 1b. Run-gate pin test: the gate predicates' BDD logic (scenario 1's UI half
# + scenario 3) pinned under plain node — no test framework.
node "$ROOT_DIR/scripts/check-gui-run-gate.mjs" || fail "run-gate pin test failed"
echo "e2e-gui: run-gate pin test passed"

# 1c. Preview-summary pin test: the preview byte-source decision (smoke-fix
# wave 2026-12-05 — a 0 B preview falls back to the labeled scan estimate).
node "$ROOT_DIR/scripts/check-gui-preview-summary.mjs" || fail "preview-summary pin test failed"
echo "e2e-gui: preview-summary pin test passed"

# 1d. Web preview wording pin test.
node "$ROOT_DIR/scripts/check-web-preview-text.mjs" || fail "web preview-text pin test failed"
echo "e2e-gui: web preview-text pin test passed"

# 1e. Run-result wording pin tests (GUI and web).
node "$ROOT_DIR/scripts/check-gui-run-outcome.mjs" || fail "run-outcome pin test failed"
node "$ROOT_DIR/scripts/check-web-run-outcome.mjs" || fail "web run-outcome pin test failed"
echo "e2e-gui: run-outcome pin tests passed"

# 2. GUI backend unit tests.
cargo test -p sasurahime-gui --manifest-path "$ROOT_DIR/Cargo.toml" || fail "gui tests failed"
echo "e2e-gui: cargo test -p sasurahime-gui passed"

# 3. .app assembly.
"$ROOT_DIR/scripts/build-macos-app.sh" || fail "build-macos-app.sh failed"

# 4. Bundle integrity.
plutil -lint "$APP_DIR/Contents/Info.plist" >/dev/null || fail "Info.plist lint failed"

APP_BIN="$APP_DIR/Contents/MacOS/$APP_NAME"
[[ -x "$APP_BIN" ]] || fail "executable missing: $APP_BIN"
file "$APP_BIN" | grep -q "Mach-O" || fail "executable is not a Mach-O binary"

ICNS="$APP_DIR/Contents/Resources/icon.icns"
[[ -s "$ICNS" ]] || fail "icon.icns missing or empty"
file "$ICNS" | grep -q "Mac OS X icon" || fail "icon.icns is not a valid icns"

echo "e2e-gui: all green"
