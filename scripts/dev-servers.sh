#!/usr/bin/env bash
# Local test servers in Docker for clicking through Hermod against real servers instead of
# real accounts (docs/manual-test-checklist.md, items marked [DOCKER]):
#
#   docker-mailserver 17.0   Dovecot IMAP/POP3 and Postfix submission, users alice, bob,
#                            carol (POP3), dave @example.test
#   Nextcloud 34 (SQLite)    alice's contacts and two calendars
#   Radicale 3.9             a second calendar of alice
#
# Persistent containers (label org.fuchss.hermod.dev), published on 127.0.0.1 only, filled
# once through the servers' own protocols (IMAP APPEND, SMTP, DAV PUT) by `hermod-dev seed`.
# Users and passwords are fictional (scripts/dev-common.sh). Pulls images, never builds any.
#
#   scripts/dev-servers.sh start            create or start, and seed once
#   scripts/dev-servers.sh stop             stop (everything is kept)
#   scripts/dev-servers.sh status           containers and ports
#   scripts/dev-servers.sh reset            remove containers and volumes, create and seed anew
#   scripts/dev-servers.sh send <user> [subject]   Bob mails <user> through Postfix
#   scripts/dev-servers.sh event [summary]  another client adds an event to alice's Nextcloud
#   scripts/dev-servers.sh contact <name> <address>  ... or stores a contact (bob@... edits Bob)
#   scripts/dev-servers.sh doveadm <args>   doveadm in the mail container, e.g.
#                                           doveadm search -u alice@example.test mailbox Archive all
#
# Then run scripts/dev-app.sh. Stop colima when done (`colima stop`).
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=scripts/dev-common.sh
source scripts/dev-common.sh

exists() { docker inspect "$1" >/dev/null 2>&1; }
running() { [ "$(docker inspect -f '{{.State.Running}}' "$1" 2>/dev/null)" = true ]; }

# Waits until 127.0.0.1:$1 answers with a line starting with $2 (a server greeting).
wait_greeting() {
    local port=$1 expected=$2 line tries=0
    while :; do
        if exec 3<>"/dev/tcp/127.0.0.1/$port" 2>/dev/null; then
            line=""
            read -r -t 5 line <&3 || true
            exec 3<&- 3>&-
            [[ "$line" == "$expected"* ]] && return 0
        fi
        tries=$((tries + 1))
        [ $tries -gt 150 ] && dev_fail "nothing answers on 127.0.0.1:$port"
        sleep 2
    done
}

# Waits until GET http://127.0.0.1:$1$2 contains $3.
wait_http() {
    local tries=0
    until grep -q "$3" <<<"$(curl -fsS "http://127.0.0.1:$1$2" 2>/dev/null)"; do
        tries=$((tries + 1))
        [ $tries -gt 150 ] && dev_fail "http://127.0.0.1:$1$2 never got ready"
        sleep 2
    done
}

mail_config() {
    local directory=$1 user
    mkdir -p "$directory/config" "$directory/tls"
    dev_tool cert "$directory/tls"
    : >"$directory/config/postfix-accounts.cf"
    for user in alice:$HERMOD_DEV_ALICE_PASSWORD bob:$HERMOD_DEV_BOB_PASSWORD \
        carol:$DEV_CAROL_PASSWORD dave:$DEV_DAVE_PASSWORD; do
        printf '%s@%s|{PLAIN}%s\n' "${user%%:*}" "$DEV_DOMAIN" "${user#*:}" >>"$directory/config/postfix-accounts.cf"
    done
    # Login without TLS for Hermod's loopback-only plain mode (the TLS ports stay as they are).
    printf 'auth_allow_cleartext = yes\nssl = yes\n' >"$directory/config/dovecot.cf"
    printf 'smtpd_tls_auth_only = no\n' >"$directory/config/postfix-main.cf"
    printf 'submission/inet/smtpd_tls_security_level=may\n' >"$directory/config/postfix-master.cf"
}

create_mail() {
    local staging
    staging=$(mktemp -d)
    mail_config "$staging"
    docker create --name "$DEV_MAIL" --label "$DEV_LABEL=1" --hostname "mail.$DEV_DOMAIN" \
        -p "127.0.0.1:$DEV_SMTP_PORT:25" -p "127.0.0.1:$HERMOD_DEV_IMAP_PORT:143" \
        -p "127.0.0.1:$DEV_IMAPS_PORT:993" -p "127.0.0.1:$DEV_POP3_PORT:110" \
        -p "127.0.0.1:$DEV_POP3S_PORT:995" -p "127.0.0.1:$HERMOD_DEV_SUBMISSION_PORT:587" \
        -p "127.0.0.1:$DEV_SUBMISSIONS_PORT:465" \
        -e ENABLE_POP3=1 -e ENABLE_AMAVIS=0 -e ENABLE_CLAMAV=0 -e ENABLE_FAIL2BAN=0 \
        -e ENABLE_OPENDKIM=1 -e ENABLE_OPENDMARC=0 -e ENABLE_POLICYD_SPF=0 \
        -e ENABLE_UPDATE_CHECK=0 -e SSL_TYPE=manual \
        -e SSL_CERT_PATH=/tmp/dev-tls/cert.pem -e SSL_KEY_PATH=/tmp/dev-tls/key.pem \
        "$DEV_MAIL_IMAGE" >/dev/null
    docker cp -q "$staging/config" "$DEV_MAIL:/tmp/docker-mailserver"
    docker cp -q "$staging/tls" "$DEV_MAIL:/tmp/dev-tls"
    rm -rf "$staging"
}

create_nextcloud() {
    docker create --name "$DEV_NEXTCLOUD" --label "$DEV_LABEL=1" \
        -p "127.0.0.1:$DEV_NEXTCLOUD_PORT:80" -e SQLITE_DATABASE=nextcloud \
        -e NEXTCLOUD_ADMIN_USER=admin -e NEXTCLOUD_ADMIN_PASSWORD="$DEV_NEXTCLOUD_ADMIN_PASSWORD" \
        -e NEXTCLOUD_TRUSTED_DOMAINS="localhost 127.0.0.1" "$DEV_NEXTCLOUD_IMAGE" >/dev/null
}

create_radicale() {
    local staging
    staging=$(mktemp -d)
    printf '[server]\nhosts = 0.0.0.0:5232\n\n[auth]\ntype = htpasswd\nhtpasswd_filename = /config/users\nhtpasswd_encryption = plain\n\n[storage]\nfilesystem_folder = /data/collections\n' \
        >"$staging/config"
    printf 'alice:%s\n' "$HERMOD_DEV_RADICALE_PASSWORD" >"$staging/users"
    docker create --name "$DEV_RADICALE" --label "$DEV_LABEL=1" \
        -p "127.0.0.1:$DEV_RADICALE_PORT:5232" "$DEV_RADICALE_IMAGE" >/dev/null
    docker cp -q "$staging/config" "$DEV_RADICALE:/config/config"
    docker cp -q "$staging/users" "$DEV_RADICALE:/config/users"
    rm -rf "$staging"
}

# Creates (if missing) and starts (if stopped) container $1 with create_$2.
up() {
    if ! exists "$1"; then
        dev_say "creating $1"
        "create_$2"
    fi
    running "$1" || docker start "$1" >/dev/null
}

occ() {
    docker exec -u www-data "$@"
}

nextcloud_users() {
    if ! occ "$DEV_NEXTCLOUD" php occ user:info alice >/dev/null 2>&1; then
        dev_say "Nextcloud: user alice"
        occ -e OC_PASS="$HERMOD_DEV_CLOUD_PASSWORD" "$DEV_NEXTCLOUD" \
            php occ user:add --password-from-env --display-name "Alice Example" alice >/dev/null
        occ "$DEV_NEXTCLOUD" php occ user:setting alice settings email "alice@$DEV_DOMAIN"
    fi
}

# A DKIM key for example.test, so OpenDKIM signs submitted mail (once). The container only
# installs keys at its first start, so they are put in place as its setup would.
dkim() {
    if ! docker exec "$DEV_MAIL" test -s /etc/opendkim/KeyTable; then
        dev_say "mail: DKIM key for $DEV_DOMAIN"
        docker exec "$DEV_MAIL" setup config dkim keysize 2048 domain "$DEV_DOMAIN" >/dev/null
        docker exec "$DEV_MAIL" sh -c 'cp -a /tmp/docker-mailserver/opendkim/* /etc/opendkim/ &&
            chown -R opendkim:opendkim /etc/opendkim/ && chmod -R 0700 /etc/opendkim/keys/ &&
            supervisorctl restart opendkim' >/dev/null
    fi
}

seed() {
    local ids marker="$HERMOD_DEV_STATE/seeded"
    ids=$(dev_container_ids)
    if [ -f "$marker" ]; then
        [ "$(cat "$marker")" = "$ids" ] && return 0
        dev_fail "the containers changed since they were seeded; run 'scripts/dev-servers.sh reset'"
    fi
    dev_say "seeding (takes a minute)"
    if ! dev_tool seed; then
        dev_fail "seeding failed; run 'scripts/dev-servers.sh reset' to start over"
    fi
    echo "$ids" >"$marker"
}

start() {
    dev_require_docker
    dev_say "building the seed tool (hermod-dev)"
    cargo build -q -p hermod-testkit --features dev --bin hermod-dev
    up "$DEV_MAIL" mail
    up "$DEV_NEXTCLOUD" nextcloud
    up "$DEV_RADICALE" radicale
    dev_say "waiting for the servers (Nextcloud installs itself on its first start)"
    wait_greeting "$HERMOD_DEV_IMAP_PORT" "* OK"
    wait_greeting "$HERMOD_DEV_SUBMISSION_PORT" "220"
    wait_greeting "$DEV_POP3_PORT" "+OK"
    wait_http "$DEV_RADICALE_PORT" /.web/ Radicale
    wait_http "$DEV_NEXTCLOUD_PORT" /status.php '"installed":true'
    nextcloud_users
    dkim
    seed
    status
}

stop() {
    dev_require_docker
    local name
    for name in "${DEV_CONTAINERS[@]}"; do
        if running "$name"; then
            dev_say "stopping $name"
            docker stop -t 30 "$name" >/dev/null
        fi
    done
}

status() {
    dev_require_docker
    docker ps -a --filter "label=$DEV_LABEL" --format 'table {{.Names}}\t{{.Status}}\t{{.Ports}}'
    if [ -f "$HERMOD_DEV_STATE/seeded" ] && [ "$(cat "$HERMOD_DEV_STATE/seeded")" = "$(dev_container_ids)" ]; then
        echo "seeded: yes (state in $HERMOD_DEV_STATE)"
    else
        echo "seeded: no"
    fi
    cat <<EOF
IMAP 127.0.0.1:$HERMOD_DEV_IMAP_PORT (TLS: $DEV_IMAPS_PORT)  POP3 127.0.0.1:$DEV_POP3_PORT (TLS: $DEV_POP3S_PORT)
SMTP submission 127.0.0.1:$HERMOD_DEV_SUBMISSION_PORT (TLS: $DEV_SUBMISSIONS_PORT)  Nextcloud http://127.0.0.1:$DEV_NEXTCLOUD_PORT  Radicale http://127.0.0.1:$DEV_RADICALE_PORT
EOF
}

reset() {
    dev_require_docker
    local leftovers
    leftovers=$(docker ps -aq --filter "label=$DEV_LABEL")
    if [ -n "$leftovers" ]; then
        dev_say "removing the containers and their volumes"
        # shellcheck disable=SC2086
        docker rm -f -v $leftovers >/dev/null
    fi
    rm -rf "$HERMOD_DEV_STATE"
    start
}

send() {
    [ $# -ge 1 ] || dev_fail "usage: scripts/dev-servers.sh send <user> [subject]"
    dev_tool send "$1" "${2:-New mail at $(date +%H:%M:%S)}"
}

case "${1:-}" in
start | stop | status | reset) "$1" ;;
send) shift && send "$@" ;;
event) dev_tool event "${2:-Added on the server at $(date +%H:%M:%S)}" ;;
contact)
    [ $# -eq 3 ] || dev_fail "usage: scripts/dev-servers.sh contact <name> <address>"
    dev_tool contact "$2" "$3"
    ;;
doveadm) shift && docker exec "$DEV_MAIL" doveadm "$@" ;;
*)
    sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
