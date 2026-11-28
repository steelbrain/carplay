#!/usr/bin/env bash
# Decodes the MFi identity from the base64 in $MFI_CERTIFICATE_P7B and $MFI_IDENTITY_PK8
# (repository secrets, passed through the step's environment) into DIR/certificate.p7b and
# DIR/identity.pk8, owner-only, and checks it: the certificate and the key parse, the key is
# the certificate's, and it is not the public development identity.
#
#   decode-identity.sh DIR
#
# Prints nothing about the identity; on a problem, one ::error:: line naming the secret.
set -euo pipefail
umask 077
dir=${1:?usage: decode-identity.sh DIR}
development=$(cd "$(dirname "$0")/../.." && pwd)/identities/dev-identity

fail() {
    echo "::error::$1 See docs/ci.md."
    exit 1
}

mkdir -p "$dir"
printf '%s' "${MFI_CERTIFICATE_P7B:-}" | base64 -d > "$dir/certificate.p7b" 2> /dev/null ||
    fail "MFI_CERTIFICATE_P7B is not base64."
printf '%s' "${MFI_IDENTITY_PK8:-}" | base64 -d > "$dir/identity.pk8" 2> /dev/null ||
    fail "MFI_IDENTITY_PK8 is not base64."
openssl pkcs7 -inform DER -in "$dir/certificate.p7b" -print_certs 2> /dev/null |
    openssl x509 -noout -pubkey > "$dir/certificate-public.pem" 2> /dev/null ||
    fail "MFI_CERTIFICATE_P7B is not a DER PKCS#7 file holding a certificate (certificate.p7b)."
openssl pkey -inform DER -in "$dir/identity.pk8" -pubout > "$dir/key-public.pem" 2> /dev/null ||
    fail "MFI_IDENTITY_PK8 is not a DER PKCS#8 private key (identity.pk8)."
cmp -s "$dir/certificate-public.pem" "$dir/key-public.pem" ||
    fail "MFI_IDENTITY_PK8 is not the private key of the certificate in MFI_CERTIFICATE_P7B."
rm "$dir/certificate-public.pem" "$dir/key-public.pem"
! cmp -s "$dir/certificate.p7b" "$development/certificate.p7b" ||
    fail "MFI_CERTIFICATE_P7B holds the development identity, which iPhones reject."
