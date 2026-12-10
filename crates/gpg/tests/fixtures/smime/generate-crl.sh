#!/bin/sh
# Generates the fictional CRL test PKI in this directory (see README.md): a CA whose user
# certificate names a CRL distribution point, a CRL without revocations, one that revokes the
# certificate, and a detached signature by it. Needs OpenSSL 3.4 or newer. Private keys live
# only in a temporary directory.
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
