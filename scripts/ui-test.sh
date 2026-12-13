#!/usr/bin/env bash
# Click-through tests of the UI in a browser (Playwright, WebKit), headless: builds the UI and
# the demo app with the test-only `ui-bridge` feature, then runs app/ui-tests. The browser
# shows the UI; its commands go to the real command handlers of the demo app (fake servers,
# throwaway directories, mock keyring; see app/src-tauri/src/ui_bridge.rs).
#
# Arguments go to `playwright test` (e.g. a file name or `-g 'compose'`).
# Screenshots: app/ui-tests/output/screenshots; traces and the report: app/ui-tests/output.
# Needs Node.js (npm) besides the Rust toolchain and Trunk.
set -euo pipefail
cd "$(dirname "$0")/.."

step() { printf '\n==> %s\n' "$*"; }

# The test runner stops every app it starts; this catches what a crash or Ctrl-C leaves.
exe=""
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) exe=".exe" ;; esac
bridge="$PWD/target/ui-bridge/hermod$exe"
cleanup() {
    pkill -KILL -f "^$bridge" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

step "trunk build"
# Debug assertions on, but optimised: the dev wasm is some 200 MB, which every test's page
# would load and compile again (slow and unreliable on a busy machine).
(cd app/ui && trunk build --cargo-profile ui-test)

step "demo app with the UI test bridge"
# Its own copy, taken from cargo's report of what it built: any other build of the app
# writes target/debug/hermod too (and the tests refuse a binary without the bridge).
built=$(cargo build -p hermod --features ui-bridge --message-format=json-render-diagnostics |
    node -e '
        let found = "";
        require("readline").createInterface({ input: process.stdin }).on("line", (line) => {
            const message = JSON.parse(line);
            if (message.executable && message.target?.name === "hermod") found = message.executable;
        }).on("close", () => console.log(found));
    ')
[[ -n "$built" ]] || { echo "cargo built no hermod executable" >&2; exit 1; }
mkdir -p target/ui-bridge
cp "$built" "$bridge"

cd app/ui-tests
export PLAYWRIGHT_BROWSERS_PATH="$PWD/node_modules/.browsers"
if [[ ! -d node_modules/@playwright/test ]]; then
    step "npm ci"
    npm ci
fi
if ! compgen -G "$PLAYWRIGHT_BROWSERS_PATH/webkit-*" >/dev/null; then
    step "WebKit for Playwright"
    npx playwright install webkit
fi

step "UI tests"
rm -rf output/screenshots output/run
npx playwright test "$@"
