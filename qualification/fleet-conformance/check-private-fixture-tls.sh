#!/usr/bin/env bash
set -euo pipefail

[[ $# == 1 ]] || { echo "Usage: $0 FIXTURE_STATE" >&2; exit 2; }
state="$1"

# The approved fixture window is at most one hour. Never start with a
# certificate that may expire during that window.
for certificate in "$state/ca.pem" "$state/server.pem"; do
  if ! openssl x509 -in "$certificate" -noout -checkend 3600 >/dev/null 2>&1; then
    echo "Fixture certificate is missing, invalid, or expires within one hour. Arrange scoped re-preparation before serving." >&2
    exit 1
  fi
done
if ! openssl verify -purpose sslserver -CAfile "$state/ca.pem" "$state/server.pem" >/dev/null 2>&1; then
  echo "Fixture certificate chain is invalid or not currently valid. Arrange scoped re-preparation before serving." >&2
  exit 1
fi
