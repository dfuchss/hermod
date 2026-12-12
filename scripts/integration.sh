#!/usr/bin/env bash
# Runs the integration tests against real servers in Docker (crates/testkit): Dovecot and
# Postfix (docker-mailserver), Nextcloud and Radicale. Not part of check.sh, as they need
# Docker and pull about 900 MB of images on the first run.
#
#   scripts/integration.sh              # every suite
#   scripts/integration.sh imap dav     # some of them (imap, mutations, smtp, pop3, dav,
#                                       # contacts_edit, calendar_edit, imip, crypto, discovery,
#                                       # transfer)
#
# Uses DOCKER_HOST if set, else colima's socket (macOS) if there is one, else the default Docker,
# else the rootless Podman socket (`systemctl --user start podman.socket`). Containers are removed after each
# suite (shared ones live as long as their test binary); only this run's, so runs side by side
# on one Docker keep their servers.
set -uo pipefail
cd "$(dirname "$0")/.."

label="org.fuchss.hermod.testkit"
# The value of the label on this run's containers (crates/testkit/src/docker.rs).
export HERMOD_TESTKIT_RUN="${HERMOD_TESTKIT_RUN:-$(hostname)-$$-$RANDOM}"
suites=("$@")
[ ${#suites[@]} -eq 0 ] && suites=(imap mutations smtp pop3 dav contacts_edit calendar_edit imip crypto discovery transfer)

if [ -z "${DOCKER_HOST:-}" ] && [ -S "$HOME/.colima/default/docker.sock" ]; then
    export DOCKER_HOST="unix://$HOME/.colima/default/docker.sock"
fi
podman_socket="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/podman/podman.sock"
if [ -z "${DOCKER_HOST:-}" ] && ! docker info >/dev/null 2>&1 && [ -S "$podman_socket" ]; then
    export DOCKER_HOST="unix://$podman_socket"
fi
if ! docker info >/dev/null 2>&1; then
    echo "Docker is not reachable (DOCKER_HOST=${DOCKER_HOST:-unset}); start it, e.g. 'colima start' or 'systemctl --user start podman.socket'." >&2
    exit 2
fi

cleanup() {
    local leftovers
    leftovers=$(docker ps -aq --filter "label=$label=$HERMOD_TESTKIT_RUN")
    # -v: their anonymous volumes too (Nextcloud alone leaves about 1 GB).
    [ -n "$leftovers" ] && docker rm -f -v $leftovers >/dev/null
    return 0
}
trap cleanup EXIT
cleanup

printf '\n==> clippy (hermod-testkit with the integration tests)\n'
if ! cargo clippy -p hermod-testkit --features it --all-targets -- -D warnings; then
    exit 1
fi

summary=()
failed=0
started=$SECONDS
for suite in "${suites[@]}"; do
    printf '\n==> %s\n' "$suite"
    log=$(mktemp)
    begin=$SECONDS
    cargo test -p hermod-testkit --features it --test "$suite" -- --ignored 2>&1 | tee "$log"
    status=${PIPESTATUS[0]}
    cleanup
    result=$(grep -E '^test result:' "$log" | tail -1 | sed -E 's/^test result: ([a-zA-Z]+)\. ([0-9]+ passed; [0-9]+ failed).*/\1, \2/')
    rm -f "$log"
    [ "$status" -ne 0 ] && failed=1
    summary+=("$(printf '%-6s %-28s %4ds' "$suite" "${result:-did not run}" $((SECONDS - begin)))")
done

printf '\n==> summary\n'
printf '%s\n' "${summary[@]}"
printf 'total %ds\n' $((SECONDS - started))
exit $failed
