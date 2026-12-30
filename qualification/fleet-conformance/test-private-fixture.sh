#!/usr/bin/env bash
set -euo pipefail
umask 077

# CI only. The fixture must already have been prepared under a disposable HOME.
state="$HOME/.local/share/rf-fleet-v1014-soyuz-fixture"
[[ -f "$state/server.pem" && -f "$state/soyuz/.dev.vars" ]] || exit 2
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
  --https-key-path "$state/tls.key" --https-cert-path "$state/server.pem" \
  --infer-origin-from-routes=false --show-interactive-dev-session=false > "$state/smoke.log" 2>&1 &
pid=$!
curl_fixture() {
  curl --silent --show-error --noproxy '*' --connect-to "soyuz-fixture.test:443:127.0.0.1:$port" \
    --cacert "$state/ca.pem" "$@"
}
for attempt in $(seq 1 60); do
  if curl_fixture --fail https://soyuz-fixture.test/health >/dev/null 2>&1; then break; fi
  kill -0 "$pid" 2>/dev/null || { echo "Private fixture exited." >&2; exit 1; }
  [[ "$attempt" != 60 ]] || { echo "Private fixture startup timed out." >&2; exit 1; }
  sleep 1
done
status() { curl_fixture --output /dev/null --write-out '%{http_code}' "$@"; }
[[ "$(status https://soyuz-fixture.test/__rf/metrics)" == 403 ]]
[[ "$(status https://soyuz-fixture.test/v1/runs)" == 404 ]]
[[ "$(status --request POST https://soyuz-fixture.test/v1/worker/fleet/heartbeat)" == 401 ]]
awk -F= '$1 == "RF_FIXTURE_CONTROL" { print "x-rf-fixture-control: " $2 }' \
  "$state/soyuz/.dev.vars" > "$state/control-header"
curl_fixture --fail --header "@$state/control-header" https://soyuz-fixture.test/__rf/metrics |
  python3 -c 'import json,sys; data=json.load(sys.stdin); assert "intakeReceipts" in data'
echo "Private HTTPS fixture smoke passed using loopback and the scoped CA."
