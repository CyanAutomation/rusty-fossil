#!/usr/bin/env bash
set -euo pipefail
umask 077

# Preparation never starts a listener. Serving is a separate operator action.
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
revision=39d6a6b989f686f76efd04e839a1687ad1d4c84a

usage() {
  echo "Usage: $0 prepare CLEAN_SOYUZ_CHECKOUT PRIVATE_IPV4 [443|8443] | serve [443|8443]"
  echo "Requires separate operator approval, Node >=26, npm, Git and OpenSSL."
}
[[ "${1:-}" != "--help" ]] || { usage; exit 0; }
[[ "${1:-}" == prepare && ( $# == 3 || $# == 4 ) || "${1:-}" == serve && ( $# == 1 || $# == 2 ) ]] || { usage >&2; exit 2; }
if [[ "$1" == prepare ]]; then port="${4:-443}"; else port="${2:-443}"; fi
[[ "$port" == 443 || "$port" == 8443 ]] || { echo "Unsupported fixture port." >&2; exit 2; }
state="$HOME/.local/share/rf-fleet-v1014-soyuz-fixture"
if [[ "$port" == 8443 ]]; then state="$state-8443"; fi
[[ "$(node -p 'Number(process.versions.node.split(".")[0]) >= 26')" == true ]] || {
  echo "Node 26 or newer is required." >&2; exit 2;
}

private_env() {
  env -i PATH="$PATH" HOME="$state/home" TMPDIR="${TMPDIR:-/tmp}" \
    CI=true WRANGLER_SEND_METRICS=false CLOUDFLARE_SEND_METRICS=false "$@"
}

if [[ "$1" == prepare ]]; then
  source_dir="$(cd "$2" && pwd)"
  address="$3"
  python3 - "$address" <<'PY'
import ipaddress, sys
address = ipaddress.ip_address(sys.argv[1])
networks = [ipaddress.ip_network(net) for net in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")]
if address.version != 4 or not any(address in net for net in networks):
    sys.exit("An explicit RFC1918 IPv4 bind address is required")
PY
  [[ "$(git -C "$source_dir" rev-parse HEAD)" == "$revision" ]] || { echo "Unexpected Soyuz revision." >&2; exit 2; }
  [[ -z "$(git -C "$source_dir" status --porcelain --untracked-files=no)" ]] || { echo "Soyuz tracked files are modified." >&2; exit 2; }
  [[ -d "$(dirname "$state")" && ! -e "$state" ]] || { echo "State parent missing or fixture already exists." >&2; exit 2; }
  mkdir -m 0700 "$state"
  mkdir -m 0700 "$state/home"
  printf '%s\n' "$address" > "$state/bind-address"
  git clone --quiet --no-hardlinks --no-checkout "$source_dir" "$state/soyuz"
  git -C "$state/soyuz" checkout --quiet --detach "$revision"
  cp "$root/qualification/fleet-conformance/worker.fixture.ts.in" "$state/soyuz/src/rf-loopback-fixture.ts"
  cp "$root/qualification/fleet-conformance/private-registry-readback.mjs" "$state/soyuz/src/private-registry-readback.mjs"
  cp "$root/qualification/fleet-conformance/private-registry-readback.d.mts" "$state/soyuz/src/private-registry-readback.d.mts"
  cp "$root/qualification/fleet-conformance/private-worker.fixture.ts.in" "$state/soyuz/src/rf-private-fixture.ts"
  cp "$root/qualification/fleet-conformance/private-route.mjs" "$state/soyuz/src/private-route.mjs"
  cp "$root/qualification/fleet-conformance/private-handler.mjs" "$state/soyuz/src/rf-private-handler.mjs"
  cp "$root/qualification/fleet-conformance/wrangler.rf-private.jsonc" "$state/soyuz/wrangler.rf-private.jsonc"
  openssl rand -hex 32 | awk '{print "RF_FIXTURE_CONTROL=" $0}' > "$state/soyuz/.dev.vars"
  cat > "$state/ca.cnf" <<'EOF'
[req]
distinguished_name=dn
x509_extensions=ca
prompt=no
[dn]
CN=rusty-fossil-private-fixture-ca
[ca]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
EOF
  cat > "$state/leaf.cnf" <<'EOF'
[leaf]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:soyuz-fixture.test
EOF
  openssl req -x509 -newkey rsa:2048 -nodes -days 1 -sha256 -config "$state/ca.cnf" \
    -keyout "$state/ca.key" -out "$state/ca.pem" >/dev/null 2>&1
  openssl req -new -newkey rsa:2048 -nodes -subj /CN=soyuz-fixture.test \
    -keyout "$state/tls.key" -out "$state/tls.csr" >/dev/null 2>&1
  openssl x509 -req -in "$state/tls.csr" -CA "$state/ca.pem" -CAkey "$state/ca.key" \
    -CAcreateserial -days 1 -sha256 -extfile "$state/leaf.cnf" -extensions leaf \
    -out "$state/server.pem" >/dev/null 2>&1
  chmod 0444 "$state/ca.pem"
  cd "$state/soyuz"
  private_env npm ci --no-audit --no-fund
  private_env ./node_modules/.bin/wrangler d1 migrations apply DB --local \
    --config wrangler.rf-private.jsonc --persist-to "$state/d1-state"
  echo "Private fixture prepared. No listener started. Preserve state for scoped rollback."
  exit 0
fi

[[ -f "$state/bind-address" && -f "$state/soyuz/wrangler.rf-private.jsonc" ]] || {
  echo "Prepared fixture not found." >&2; exit 2;
}
[[ "$(git -C "$state/soyuz" rev-parse HEAD)" == "$revision" ]] || { echo "Unexpected fixture revision." >&2; exit 2; }
[[ -z "$(git -C "$state/soyuz" status --porcelain --untracked-files=no)" ]] || { echo "Tracked fixture source changed." >&2; exit 2; }
for pair in \
  "worker.fixture.ts.in:src/rf-loopback-fixture.ts" \
  "private-registry-readback.mjs:src/private-registry-readback.mjs" \
  "private-registry-readback.d.mts:src/private-registry-readback.d.mts" \
  "private-worker.fixture.ts.in:src/rf-private-fixture.ts" \
  "private-route.mjs:src/private-route.mjs" \
  "private-handler.mjs:src/rf-private-handler.mjs" \
  "wrangler.rf-private.jsonc:wrangler.rf-private.jsonc"; do
  cmp -s "$root/qualification/fleet-conformance/${pair%%:*}" "$state/soyuz/${pair#*:}" || {
    echo "Prepared fixture files differ from the reviewed source." >&2; exit 2;
  }
done
bash "$root/qualification/fleet-conformance/check-private-fixture-tls.sh" "$state"
address="$(cat "$state/bind-address")"
python3 - "$address" <<'PY'
import ipaddress, sys
address = ipaddress.ip_address(sys.argv[1])
if address.version != 4 or not any(address in ipaddress.ip_network(net) for net in
        ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")):
    sys.exit("Invalid private bind address")
PY
cd "$state/soyuz"
private_env ./node_modules/.bin/wrangler dev --local --config wrangler.rf-private.jsonc \
  --persist-to "$state/d1-state" --ip "$address" --port "$port" --local-protocol https \
  --var "RF_PRIVATE_HTTPS_PORT:$port" \
  --https-key-path "$state/tls.key" --https-cert-path "$state/server.pem" \
  --infer-origin-from-routes=false --show-interactive-dev-session=false
