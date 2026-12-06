#!/bin/sh
set -eu

source_dir=/run/pilot
private_dir="$(mktemp -d /tmp/fossil-gateway.XXXXXX)"
chmod 0700 "$private_dir"

copy_private() {
  name="$1"
  cp "$source_dir/$name" "$private_dir/$name"
  chmod 0600 "$private_dir/$name"
}

copy_private auth-token
copy_private signing-key
copy_private ca.pem
copy_private tls-key.pem

export FOSSIL_GATEWAY_AUTH_TOKEN_FILE="$private_dir/auth-token"
export FOSSIL_GATEWAY_SIGNING_KEY_FILE="$private_dir/signing-key"
export FOSSIL_GATEWAY_TLS_CERT_FILE="$private_dir/ca.pem"
export FOSSIL_GATEWAY_TLS_KEY_FILE="$private_dir/tls-key.pem"
export FOSSIL_GATEWAY_LEDGER_PATH="$private_dir/ledger.sqlite3"
exec /usr/local/bin/fossil-gatewayd
