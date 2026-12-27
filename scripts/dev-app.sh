#!/usr/bin/env bash
# Starts Hermod (debug build, UI from `trunk serve`) against the local test servers of
# scripts/dev-servers.sh, with a config file, data directory and GnuPG home of its own under
# ~/.hermod-dev/app: never the owner's real Hermod config, data or ~/.gnupg.
#
#   scripts/dev-app.sh            set up (once) and start the app
#   scripts/dev-app.sh --setup    set up only, and check every account with Hermod's engine
#   scripts/dev-app.sh --fresh    forget the app's state first, then set up and start
#   scripts/dev-app.sh --env      print the environment that points any Hermod build here
#   scripts/dev-app.sh --clean    remove the app directory and its keychain entry
#
# Accounts (ids prefixed dev-): dev-alice and dev-bob (IMAP), dev-carol (POP3), dev-dave (IMAP
# with a wrong password in the keychain), dev-cloud (Nextcloud) and dev-radicale (DAV). They
# use `security = "insecure-plain-loopback"`: plain connections, to this computer only. Their
# fictional passwords go into one entry of the macOS keychain (service
# org.fuchss.hermod.secrets); elsewhere the app asks for them (scripts/dev-common.sh).
#
# Quit a running Hermod first: the app runs as a single instance.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=scripts/dev-common.sh
source scripts/dev-common.sh

APP_DIR="$HERMOD_DEV_DIR/app"
export HERMOD_CONFIG="$APP_DIR/accounts.toml"
export HERMOD_DATA_DIR="$APP_DIR/data"
export GNUPGHOME="$APP_DIR/gnupg"
KEYRING_SERVICE=org.fuchss.hermod.secrets
IDS=(dev-alice dev-bob dev-carol dev-dave dev-cloud dev-radicale)

password_of() {
    case $1 in
    dev-alice) echo "$HERMOD_DEV_ALICE_PASSWORD" ;;
    dev-bob) echo "$HERMOD_DEV_BOB_PASSWORD" ;;
    dev-carol) echo "$DEV_CAROL_PASSWORD" ;;
    dev-dave) echo "$DEV_DAVE_WRONG_PASSWORD" ;;
    dev-cloud) echo "$HERMOD_DEV_CLOUD_PASSWORD" ;;
    dev-radicale) echo "$HERMOD_DEV_RADICALE_PASSWORD" ;;
    esac
}

mail_account() { # id user name protocol port
    cat <<EOF

[[account]]
id = "$1"
[account.$4]
host = "127.0.0.1"
port = $5
security = "insecure-plain-loopback"
username = "$2@$DEV_DOMAIN"
[account.smtp]
host = "127.0.0.1"
port = $HERMOD_DEV_SUBMISSION_PORT
security = "insecure-plain-loopback"
username = "$2@$DEV_DOMAIN"
[account.sender]
name = "$3"
email = "$2@$DEV_DOMAIN"
EOF
}

write_accounts() {
    {
        echo "# Hermod against the local test servers of scripts/dev-servers.sh (scripts/dev-app.sh)."
        echo "# Plain connections without TLS, to this computer only: insecure-plain-loopback."
        mail_account dev-alice alice "Alice Example" imap "$HERMOD_DEV_IMAP_PORT"
        mail_account dev-bob bob "Bob Example" imap "$HERMOD_DEV_IMAP_PORT"
        mail_account dev-carol carol "Carol Pop" pop3 "$DEV_POP3_PORT"
        mail_account dev-dave dave "Dave Wrongpass" imap "$HERMOD_DEV_IMAP_PORT"
        cat <<EOF

[[dav]]
id = "dev-cloud"
url = "http://127.0.0.1:$DEV_NEXTCLOUD_PORT/remote.php/dav"
username = "alice"
insecure_plain_loopback = true

[[dav]]
id = "dev-radicale"
url = "http://127.0.0.1:$DEV_RADICALE_PORT/"
username = "alice"
contacts = false
insecure_plain_loopback = true
EOF
    } >"$HERMOD_CONFIG"
}

# The user name of the accounts file's keychain entry, as the engine names it
# (crates/engine/src/secrets.rs): its absolute path with the links of its folder resolved.
keychain_account() {
    local folder
    folder=$(cd "$APP_DIR" 2>/dev/null && pwd -P) || folder=$APP_DIR
    echo "passwords:$folder/accounts.toml"
}

keychain() {
    if [ "$(uname -s)" != Darwin ]; then
        dev_say "no macOS keychain: the app asks for the passwords (scripts/dev-common.sh)"
        return
    fi
    # One entry with all passwords as JSON; the fictional ones need no escaping.
    local id passwords=""
    for id in "${IDS[@]}"; do
        passwords+="${passwords:+,}\"$id\":\"$(password_of "$id")\""
    done
    # -U replaces an existing entry; -A lets the debug build read it without a prompt.
    security add-generic-password -U -A -s "$KEYRING_SERVICE" -a "$(keychain_account)" \
        -l "Hermod dev test" -w "{$passwords}"
}

clean() {
    local account
    account=$(keychain_account)
    rm -rf "$APP_DIR"
    if [ "$(uname -s)" = Darwin ]; then
        security delete-generic-password -s "$KEYRING_SERVICE" -a "$account" >/dev/null 2>&1 || true
    fi
    dev_say "removed $APP_DIR and its keychain entry"
}

setup() {
    dev_require_docker
    local seed="$HERMOD_DEV_STATE/seeded"
    [ -f "$seed" ] && [ "$(cat "$seed")" = "$(dev_container_ids)" ] ||
        dev_fail "the servers are not running or not seeded: scripts/dev-servers.sh start"
    # A new seed (dev-servers.sh reset) makes the old data directory and keys stale.
    if [ -f "$APP_DIR/seeded" ] && [ "$(cat "$APP_DIR/seeded")" != "$(cat "$seed")" ]; then
        dev_say "the servers were reseeded: starting the app over"
        rm -rf "$APP_DIR"
    fi
    mkdir -p "$APP_DIR" "$HERMOD_DATA_DIR"
    if [ ! -f "$HERMOD_CONFIG" ]; then
        write_accounts
    fi
    dev_tool gnupg "$GNUPGHOME"
    keychain
    cp "$seed" "$APP_DIR/seeded"
}

check() {
    local id
    for id in "${IDS[@]}"; do
        export "HERMOD_DEV_PASSWORD_$(echo "$id" | tr 'a-z-' 'A-Z_')=$(password_of "$id")"
    done
    dev_say "checking every account with Hermod's engine (dev-dave must fail: wrong password)"
    dev_tool check "$HERMOD_CONFIG" || true
}

report() {
    cat <<EOF

Created (all fictional, local test servers only):
  $HERMOD_CONFIG     accounts (HERMOD_CONFIG)
  $HERMOD_DATA_DIR             offline store (HERMOD_DATA_DIR)
  $GNUPGHOME            GnuPG home (GNUPGHOME): alice's secret key, bob's key, S/MIME test root
  macOS keychain: service $KEYRING_SERVICE, account $(keychain_account)
  (dev-dave holds a wrong password on purpose; its real one is $DEV_DAVE_PASSWORD)
Clean up:
  scripts/dev-app.sh --clean       the app directory and its keychain entry, i.e.
      rm -rf $APP_DIR
      security delete-generic-password -s $KEYRING_SERVICE -a "$(keychain_account)"
  scripts/dev-servers.sh stop      (or reset); then colima stop
  everything: scripts/dev-app.sh --clean; docker rm -f -v \$(docker ps -aq --filter label=$DEV_LABEL); rm -rf $HERMOD_DEV_DIR
EOF
}

print_env() {
    printf 'export HERMOD_CONFIG=%q HERMOD_DATA_DIR=%q GNUPGHOME=%q\n' \
        "$HERMOD_CONFIG" "$HERMOD_DATA_DIR" "$GNUPGHOME"
}

# Starts `trunk serve` unless something serves the UI on its port already; prints its pid.
ui_server() {
    if curl -fsS -o /dev/null http://localhost:1420/ 2>/dev/null; then
        return 0
    fi
    dev_say "starting trunk serve (log: $APP_DIR/trunk.log)" >&2
    (cd app/ui && exec trunk serve >"$APP_DIR/trunk.log" 2>&1) &
    echo $!
    local tries=0
    until curl -fsS -o /dev/null http://localhost:1420/ 2>/dev/null; do
        tries=$((tries + 1))
        [ $tries -gt 300 ] && dev_fail "trunk serve did not come up; see $APP_DIR/trunk.log"
        sleep 1
    done
}

launch() {
    if pgrep -xq hermod || pgrep -xq Hermod; then
        dev_say "a Hermod is running; quit it first (single instance)" >&2
    fi
    dev_say "building the app (debug, without the demo feature)"
    cargo build -q -p hermod
    local trunk
    trunk=$(ui_server)
    [ -n "$trunk" ] && trap 'kill "$trunk" 2>/dev/null || true' EXIT
    dev_say "starting Hermod against the local test servers"
    target/debug/hermod
}

case "${1:-}" in
"") setup && report && launch ;;
--setup) setup && check && report ;;
--fresh) clean && setup && report && launch ;;
--env) print_env ;;
--clean) clean ;;
*)
    sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
