#!/bin/sh
# Generates the fictional S/MIME test PKI and the test mails in this directory (see README.md).
# Needs OpenSSL 3.4 or newer (for -not_before/-not_after). Private keys live only in a temporary
# directory, except owner.p12 (passphrase "hermod-test").
set -eu
cd "$(dirname "$0")"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
VALID_FROM=20260101000000Z
VALID_UNTIL=20560101000000Z

key() { openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$WORK/$1.key" 2>/dev/null; }

# ca NAME SUBJECT ISSUER(self|name) SERIAL
ca() {
  key "$1"
  openssl req -new -key "$WORK/$1.key" -subj "$2" -out "$WORK/$1.csr" </dev/null
  printf 'basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n' >"$WORK/$1.ext"
  if [ "$3" = self ]; then
    signing="-key $WORK/$1.key"
  else
    signing="-CA $3.pem -CAkey $WORK/$3.key"
    echo 'authorityKeyIdentifier=keyid' >>"$WORK/$1.ext"
  fi
  # shellcheck disable=SC2086
  openssl x509 -req -in "$WORK/$1.csr" $signing -out "$1.pem" -set_serial "$4" \
    -not_before $VALID_FROM -not_after $VALID_UNTIL -extfile "$WORK/$1.ext" </dev/null 2>/dev/null
}

# user NAME EMAIL ISSUER SERIAL NOT_BEFORE NOT_AFTER
user() {
  key "$1"
  openssl req -new -key "$WORK/$1.key" -subj "/O=Hermod Test/CN=$1" -out "$WORK/$1.csr" </dev/null
  cat >"$WORK/$1.ext" <<EXT
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=emailProtection
subjectAltName=email:$2
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid
EXT
  openssl x509 -req -in "$WORK/$1.csr" -CA "$3.pem" -CAkey "$WORK/$3.key" -out "$1.pem" \
    -set_serial "$4" -not_before "$5" -not_after "$6" -extfile "$WORK/$1.ext" </dev/null 2>/dev/null
}

# mail FILE FROM TO SUBJECT: the headers, then the S/MIME entity on stdin
mail() {
  {
    printf 'From: %s\r\nTo: %s\r\nSubject: %s\r\nDate: Thu, 10 Dec 2026 12:00:00 +0000\r\n' "$2" "$3" "$4"
    printf 'Message-ID: <%s@example.invalid>\r\n' "$(basename "$1" .eml)"
    cat
  } >"$1"
}

content() {
  printf 'Content-Type: text/plain; charset=utf-8\r\n\r\n%s\r\n' "$1" >"$WORK/content"
}

# signed NAME FROM SIGNER [EXTRA openssl cms options...]
signed() {
  name=$1 from=$2 signer=$3
  shift 3
  content "$name: a fictional signed test message."
  openssl cms -sign -binary -md sha256 -in "$WORK/content" -signer "$signer.pem" \
    -inkey "$WORK/$signer.key" -outform SMIME -crlfeol "$@" </dev/null |
    mail "$name.eml" "$from" "owner@example.invalid" "S/MIME test: $name"
}

# encrypted NAME CIPHER
encrypted() {
  content "$1: a fictional encrypted test message for the owner."
  openssl cms -encrypt -binary "-$2" -in "$WORK/content" -outform SMIME -crlfeol owner.pem </dev/null |
    mail "$1.eml" "Alice <alice@example.invalid>" "owner@example.invalid" "S/MIME test: $1"
}

ca root "/O=Hermod Test/CN=Hermod Test Root CA" self 1
ca intermediate "/O=Hermod Test/CN=Hermod Test Intermediate CA" root 2
ca rogue-root "/O=Rogue Test/CN=Rogue Test Root CA" self 3
user owner owner@example.invalid intermediate 101 $VALID_FROM $VALID_UNTIL
user alice alice@example.invalid intermediate 102 $VALID_FROM $VALID_UNTIL
user alice-renewed alice@example.invalid intermediate 103 $VALID_FROM $VALID_UNTIL
user expired expired@example.invalid intermediate 104 20200101000000Z 20210101000000Z
user wrong-email mallory@example.invalid intermediate 105 $VALID_FROM $VALID_UNTIL
user rogue-alice alice@example.invalid rogue-root 106 $VALID_FROM $VALID_UNTIL

openssl pkcs12 -export -in owner.pem -inkey "$WORK/owner.key" -certfile intermediate.pem \
  -name "Hermod Test Owner" -out owner.p12 -passout pass:hermod-test </dev/null

ALICE="Alice <alice@example.invalid>"
signed alice-signed "$ALICE" alice -certfile intermediate.pem
signed opaque-signed "$ALICE" alice -certfile intermediate.pem -nodetach
signed wrong-email "$ALICE" wrong-email -certfile intermediate.pem
signed untrusted-ca "$ALICE" rogue-alice -certfile rogue-root.pem
signed expired "Expired <expired@example.invalid>" expired -certfile intermediate.pem
encrypted openssl-enveloped aes-256-cbc
encrypted openssl-authenveloped aes-256-gcm
rm -f rogue-root.pem
