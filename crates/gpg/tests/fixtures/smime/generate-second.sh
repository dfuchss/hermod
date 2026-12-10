#!/bin/sh
# Generates the second fictional test PKI in this directory (see README.md): a CA whose user
# certificate names a CRL distribution point, a CRL without revocations, one that revokes the
# certificate, and a detached signature by it; and certificates that carry their address only
# in the subject (CN or emailAddress), with mail signed by them. Needs OpenSSL 3.4 or newer.
# Private keys live only in a temporary directory.
set -eu
cd "$(dirname "$0")"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
VALID_FROM=20260101000000Z
VALID_UNTIL=20560101000000Z

openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$WORK/ca.key" 2>/dev/null
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$WORK/alice.key" 2>/dev/null
printf 'basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n' >"$WORK/ca.ext"
openssl req -new -key "$WORK/ca.key" -subj "/O=Hermod Test/CN=Hermod Test CRL CA" -out "$WORK/ca.csr" </dev/null
openssl x509 -req -in "$WORK/ca.csr" -key "$WORK/ca.key" -out crl-root.pem -set_serial 201 \
  -not_before $VALID_FROM -not_after $VALID_UNTIL -extfile "$WORK/ca.ext" </dev/null 2>/dev/null

cat >"$WORK/alice.ext" <<EXT
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=emailProtection
subjectAltName=email:alice@example.invalid
crlDistributionPoints=URI:http://crl.example.invalid/hermod-test.crl
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid
EXT
openssl req -new -key "$WORK/alice.key" -subj "/O=Hermod Test/CN=crl-alice" -out "$WORK/alice.csr" </dev/null
openssl x509 -req -in "$WORK/alice.csr" -CA crl-root.pem -CAkey "$WORK/ca.key" -out crl-alice.pem \
  -set_serial 202 -not_before $VALID_FROM -not_after $VALID_UNTIL -extfile "$WORK/alice.ext" \
  </dev/null 2>/dev/null

# The CRLs: `openssl ca` keeps its revocations in an index file.
: >"$WORK/index.txt"
echo 01 >"$WORK/crlnumber"
cat >"$WORK/ca.cnf" <<CNF
[ca]
default_ca = test
[test]
database = $WORK/index.txt
crlnumber = $WORK/crlnumber
default_md = sha256
default_crl_days = 10950
CNF
crl() {
  openssl ca -batch -config "$WORK/ca.cnf" -gencrl -keyfile "$WORK/ca.key" -cert crl-root.pem \
    -out "$WORK/$1.pem" </dev/null 2>/dev/null
  openssl crl -in "$WORK/$1.pem" -outform DER -out "$1.der" </dev/null
}
crl crl-good
openssl ca -batch -config "$WORK/ca.cnf" -revoke crl-alice.pem -keyfile "$WORK/ca.key" \
  -cert crl-root.pem </dev/null 2>/dev/null
crl crl-revoked

printf 'Content-Type: text/plain\r\n\r\nSigned by the CRL test certificate.\r\n' >crl-alice.txt
openssl cms -sign -binary -md sha256 -in crl-alice.txt -signer crl-alice.pem \
  -inkey "$WORK/alice.key" -outform DER -out crl-alice.p7s </dev/null

# subject_only NAME SUBJECT: a certificate without subjectAltName, and mail from alice signed
# with it.
subject_only() {
  openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$WORK/$1.key" 2>/dev/null
  printf 'basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=emailProtection\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n' >"$WORK/$1.ext"
  openssl req -new -key "$WORK/$1.key" -subj "$2" -out "$WORK/$1.csr" </dev/null
  openssl x509 -req -in "$WORK/$1.csr" -CA crl-root.pem -CAkey "$WORK/ca.key" -out "$1.pem" \
    -set_serial "$3" -not_before $VALID_FROM -not_after $VALID_UNTIL -extfile "$WORK/$1.ext" \
    </dev/null 2>/dev/null
  printf 'Content-Type: text/plain; charset=utf-8\r\n\r\n%s: a fictional signed test message.\r\n' "$1" \
    >"$WORK/content"
  {
    printf 'From: Alice <alice@example.invalid>\r\nTo: owner@example.invalid\r\n'
    printf 'Subject: S/MIME test: %s\r\nDate: Thu, 10 Dec 2026 12:00:00 +0000\r\n' "$1"
    printf 'Message-ID: <%s@example.invalid>\r\n' "$1"
    openssl cms -sign -binary -md sha256 -in "$WORK/content" -signer "$1.pem" \
      -inkey "$WORK/$1.key" -outform SMIME -crlfeol </dev/null
  } >"$1.eml"
}
subject_only cn-only "/O=Hermod Test/CN=alice@example.invalid" 203
subject_only dn-email "/O=Hermod Test/CN=Alice/emailAddress=alice@example.invalid" 204
