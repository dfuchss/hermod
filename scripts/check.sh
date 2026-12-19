#!/usr/bin/env bash
# Runs every check the code must pass (also in CI): formatting, the UI build, clippy with the
# workspace lints (native and wasm, warnings are errors) and the tests.
#
# Needs Rust with the wasm32-unknown-unknown target and Trunk.
set -euo pipefail
cd "$(dirname "$0")/.."

step() { printf '\n==> %s\n' "$*"; }

step "rustfmt"
cargo fmt --all --check

# The dependency trees below are read offline, which needs every dependency's manifest at
# hand: on a fresh machine (a first CI run) nothing is downloaded yet. The versions of the lock
# file, for every target.
step "fetch dependencies"
cargo fetch --locked

# The test-only extra TLS roots (hermod-core feature `test-roots`, which the TLS crates' own
# `test-roots` features turn on) must never reach the app or the CLI, not even through a
# dev-dependency. Inverted on hermod-core, as the plain tree omits repeated feature nodes.
step "test-roots stays out of the app and the CLI"
for package in hermod hermod-cli; do
    tree=$(cargo tree --offline --target all -e features -i hermod-core -p "$package")
    if grep -F 'test-roots' <<<"$tree"; then
        echo "$package pulls in the test-only feature test-roots (see above)" >&2
        exit 1
    fi
done

# Likewise the planted DNS answers of the DKIM/DMARC checker and of mail server discovery
# (hermod-engine feature `test-dns`): an app with them could be told any DKIM key, and its
# discovery would connect to this machine. And discovery's own `test-roots`.
step "test-dns and test-roots stay out of the app's and the CLI's engine"
for package in hermod hermod-cli; do
    tree=$(cargo tree --offline --target all -e features -i hermod-engine -p "$package")
    if grep -E 'test-dns|test-roots' <<<"$tree"; then
        echo "$package pulls in a test-only feature of hermod-engine (see above)" >&2
        exit 1
    fi
done

# The test pinentry of hermod-gpg's test homes (feature `test-pinentry`, built on Windows by
# crates/gpg/build.rs) is for tests: the app and the CLI never build it. Their tests turn it on
# as a dev-dependency, so only what they are built from counts here.
step "test-pinentry stays out of the app and the CLI"
for package in hermod hermod-cli; do
    tree=$(cargo tree --offline --target all -e features,normal,build -i hermod-gpg -p "$package")
    if grep -F 'test-pinentry' <<<"$tree"; then
        echo "$package builds hermod-gpg with the test-only feature test-pinentry (see above)" >&2
        exit 1
    fi
done

# And the testkit (Docker servers, the network gate that cuts connections) entirely.
step "hermod-testkit stays out of the app and the CLI"
for package in hermod hermod-cli; do
    tree=$(cargo tree --offline --target all -e normal,build,dev --prefix none -f '{p}' -p "$package")
    if grep -F 'hermod-testkit' <<<"$tree"; then
        echo "$package depends on hermod-testkit (see above)" >&2
        exit 1
    fi
done

# The UI tests' bridge (hermod feature `ui-bridge`, see app/src-tauri/src/ui_bridge.rs) runs
# any command a test sends; only `scripts/ui-test.sh` may turn it on. It refuses builds
# without debug assertions itself, which a release profile with debug-assertions = true
# would get past; here: no other package turns it on, and neither it nor the demo accounts
# (feature `demo`) are among hermod's default features. Inverted on hermod, as the plain tree
# omits repeated feature nodes. Likewise `update-testing` (a folder to update from, read from
# the environment) of the app and of the UI, and the updater library's `dev-release-dir`,
# which lets a release build honour that folder.
step "ui-bridge, demo and update-testing stay out of the app"
if git ls-files '*Cargo.toml' | grep -vx 'app/src-tauri/Cargo.toml' | xargs grep -n 'ui-bridge'; then
    echo "a package turns on hermod/ui-bridge" >&2
    exit 1
fi
tree=$(cargo tree --offline --target all -e features -i hermod -p hermod)
if grep -E 'hermod feature "(demo|ui-bridge|update-testing)"' <<<"$tree"; then
    echo "hermod's default features turn on demo, ui-bridge or update-testing (see above)" >&2
    exit 1
fi
tree=$(cargo tree --offline --target all -e features -i hermod-ui -p hermod-ui)
if grep -F 'hermod-ui feature "update-testing"' <<<"$tree"; then
    echo "hermod-ui's default features turn on update-testing (see above)" >&2
    exit 1
fi
tree=$(cargo tree --offline --target all -e features -i tauri-plugin-self-update -p hermod)
if grep -F 'tauri-plugin-self-update feature "dev-release-dir"' <<<"$tree"; then
    echo "hermod's default features turn on tauri-plugin-self-update/dev-release-dir (see above)" >&2
    exit 1
fi

# The app embeds app/ui/dist, so the UI is built before the app is compiled.
step "trunk build"
(cd app/ui && trunk build)

step "clippy (native)"
cargo clippy --workspace --all-targets -- -D warnings

step "clippy (the app with the UI test bridge)"
cargo clippy -p hermod --all-targets --features ui-bridge -- -D warnings

step "clippy (wasm UI)"
cargo clippy -p hermod-ui --target wasm32-unknown-unknown -- -D warnings

step "tests"
# The UI tests (pure logic such as filter.rs) run natively too.
cargo test --workspace

step "all checks passed"
