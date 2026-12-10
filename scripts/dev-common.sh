# shellcheck shell=bash
# shellcheck disable=SC2034 # the variables are for the scripts that source this file
# Shared settings of scripts/dev-servers.sh and scripts/dev-app.sh (sourced, not run): local
# test servers in Docker for clicking through Hermod (docs/manual-test-checklist.md).
#
# Every user and password here is fictional and only exists in these containers. The servers
# listen on 127.0.0.1 only; Hermod reaches them without TLS through the explicit account
# setting `security = "insecure-plain-loopback"` (loopback addresses only).

# Everything on the host lives here: the seed state, the app's config, data and GnuPG home.
# Keep the path short and without spaces (gpg-agent's socket path is limited).
HERMOD_DEV_DIR=${HERMOD_DEV_DIR:-$HOME/.hermod-dev}
export HERMOD_DEV_STATE="$HERMOD_DEV_DIR/seed"

DEV_LABEL=org.fuchss.hermod.dev
DEV_MAIL=hermod-dev-mail
DEV_NEXTCLOUD=hermod-dev-nextcloud
DEV_RADICALE=hermod-dev-radicale
DEV_CONTAINERS=("$DEV_MAIL" "$DEV_NEXTCLOUD" "$DEV_RADICALE")
export HERMOD_DEV_NEXTCLOUD_CONTAINER=$DEV_NEXTCLOUD HERMOD_DEV_RADICALE_CONTAINER=$DEV_RADICALE

DEV_MAIL_IMAGE=mailserver/docker-mailserver:17.0
DEV_NEXTCLOUD_IMAGE=nextcloud:34-apache
DEV_RADICALE_IMAGE=tomsquest/docker-radicale:3.9.3.1

# Fixed host ports on 127.0.0.1 (container port in the comment).
DEV_SMTP_PORT=10025        # 25, delivery from other servers
export HERMOD_DEV_IMAP_PORT=10143       # 143, IMAP (plain or STARTTLS)
DEV_IMAPS_PORT=10993       # 993, IMAP with TLS (certificate of an untrusted throwaway CA)
DEV_POP3_PORT=10110        # 110, POP3
DEV_POP3S_PORT=10995       # 995, POP3 with TLS
export HERMOD_DEV_SUBMISSION_PORT=10587 # 587, SMTP submission
DEV_SUBMISSIONS_PORT=10465 # 465, SMTP submission with TLS
DEV_NEXTCLOUD_PORT=10080   # 80, Nextcloud (HTTP)
DEV_RADICALE_PORT=10232    # 5232, Radicale (HTTP)

# Fictional users: alice and bob read mail over IMAP, carol over POP3; the app gets a wrong
# password for dave (the "password rejected" checks).
DEV_DOMAIN=example.test
export HERMOD_DEV_ALICE_PASSWORD=Fictional-Alice-Pass-1
export HERMOD_DEV_BOB_PASSWORD=Fictional-Bob-Pass-2
DEV_CAROL_PASSWORD=Fictional-Carol-Pass-3
DEV_DAVE_PASSWORD=Fictional-Dave-Pass-4
DEV_DAVE_WRONG_PASSWORD=Not-Daves-Password
# Nextcloud: admin, and alice (contacts, calendars); Radicale: alice (a second calendar).
DEV_NEXTCLOUD_ADMIN_PASSWORD=Fictional-Admin-Pass-34
export HERMOD_DEV_CLOUD_PASSWORD=Fictional-Cloud-Pass-34
export HERMOD_DEV_RADICALE_PASSWORD=Fictional-Radicale-Pass-39

if [ -d /opt/homebrew/opt/rustup/bin ]; then
    export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
fi
if [ -z "${DOCKER_HOST:-}" ] && [ -S "$HOME/.colima/default/docker.sock" ]; then
    export DOCKER_HOST="unix://$HOME/.colima/default/docker.sock"
fi

dev_say() { printf '==> %s\n' "$*"; }
dev_fail() { printf 'error: %s\n' "$*" >&2; exit 1; }

dev_require_docker() {
    docker info >/dev/null 2>&1 ||
        dev_fail "Docker is not reachable (DOCKER_HOST=${DOCKER_HOST:-unset}); start it, e.g. 'colima start'"
}

# The seed and GnuPG helper (crates/testkit, feature dev), built once.
dev_tool() {
    cargo run -q -p hermod-testkit --features dev --bin hermod-dev -- "$@"
}

# The ids of the three containers, one line: what the seed in $HERMOD_DEV_STATE belongs to.
dev_container_ids() {
    local name ids=()
    for name in "${DEV_CONTAINERS[@]}"; do
        ids+=("$(docker inspect -f '{{.Id}}' "$name" 2>/dev/null | cut -c1-12)")
    done
    echo "${ids[*]}"
}
