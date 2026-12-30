#!/usr/bin/env bash
set -euo pipefail
umask 077

# CI only. The fixture must already have been prepared under a disposable HOME.
fixture_port="${1:-443}"
[[ $# -le 1 && ( "$fixture_port" == 443 || "$fixture_port" == 8443 ) ]] || exit 2
state="$HOME/.local/share/rf-fleet-v1014-soyuz-fixture"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
origin="https://soyuz-fixture.test"
if [[ "$fixture_port" == 8443 ]]; then state="$state-8443"; origin="$origin:8443"; fi
[[ -f "$state/server.pem" && -f "$state/soyuz/.dev.vars" ]] || exit 2
bash "$root/qualification/fleet-conformance/check-private-fixture-tls.sh" "$state"
port="$(node -e 'const s=require("node:net").createServer();s.listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close()})')"
pid=""
stop() {
  status=$?
  trap - EXIT INT TERM
  if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  if (( status != 0 )); then echo "Private smoke failed; inspect the scoped local log without disclosing secrets." >&2; fi
  exit "$status"
}
trap stop EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
cd "$state/soyuz"
env -i PATH="$PATH" HOME="$state/home" TMPDIR="${TMPDIR:-/tmp}" CI=true \
  WRANGLER_SEND_METRICS=false CLOUDFLARE_SEND_METRICS=false \
  ./node_modules/.bin/wrangler dev --local --config wrangler.rf-private.jsonc \
  --persist-to "$state/d1-state" --ip 127.0.0.1 --port "$port" --local-protocol https \
  --var "RF_PRIVATE_HTTPS_PORT:$fixture_port" \
  --https-key-path "$state/tls.key" --https-cert-path "$state/server.pem" \
  --infer-origin-from-routes=false --show-interactive-dev-session=false > "$state/smoke.log" 2>&1 &
pid=$!
curl_fixture() {
  curl --silent --show-error --noproxy '*' --connect-to "soyuz-fixture.test:$fixture_port:127.0.0.1:$port" \
    --cacert "$state/ca.pem" "$@"
}
for attempt in $(seq 1 60); do
  if curl_fixture --fail "$origin/health" >/dev/null 2>&1; then break; fi
  kill -0 "$pid" 2>/dev/null || { echo "Private fixture exited." >&2; exit 1; }
  [[ "$attempt" != 60 ]] || { echo "Private fixture startup timed out." >&2; exit 1; }
  sleep 1
done
status() { curl_fixture --output /dev/null --write-out '%{http_code}' "$@"; }
[[ "$(status "$origin/__rf/metrics")" == 403 ]]
[[ "$(status "$origin/v1/runs")" == 404 ]]
[[ "$(status --request POST "$origin/v1/worker/fleet/heartbeat")" == 401 ]]
other_port=8443
if [[ "$fixture_port" == 8443 ]]; then other_port=443; fi
[[ "$(curl --silent --show-error --noproxy '*' --cacert "$state/ca.pem" \
  --connect-to "soyuz-fixture.test:$other_port:127.0.0.1:$port" --output /dev/null \
  --write-out '%{http_code}' "https://soyuz-fixture.test:$other_port/health")" == 404 ]]
awk -F= '$1 == "RF_FIXTURE_CONTROL" { print "x-rf-fixture-control: " $2 }' \
  "$state/soyuz/.dev.vars" > "$state/control-header"
curl_fixture --fail --header "@$state/control-header" "$origin/__rf/metrics" |
  python3 -c 'import json,sys; data=json.load(sys.stdin); assert "intakeReceipts" in data'
echo "Private HTTPS fixture smoke passed using loopback and the scoped CA."
