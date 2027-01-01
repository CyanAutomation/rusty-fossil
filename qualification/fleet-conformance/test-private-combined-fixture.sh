#!/usr/bin/env bash
set -euo pipefail
umask 077

[[ "${CI:-}" == true && $# == 1 ]] || {
  echo "This integration smoke test requires a disposable CI HOME and pinned Soyuz checkout." >&2
  exit 2
}
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
source_dir="$(cd "$1" && pwd)"
state="$HOME/.local/share/rf-fleet-v1014-soyuz-private-combined-18443"
port=18443
origin="https://soyuz-fixture.test:$port"
fixture="$root/qualification/fleet-conformance/private-combined-fixture.sh"

bash -n "$fixture"
bash "$fixture" prepare "$source_dir"
[[ -f "$state/preservation-and-rollback.json" ]]
[[ -f "$state/soyuz/.dev.vars" && -f "$state/server.pem" ]]

private_env() {
  env -i PATH="$PATH" HOME="$state/home" TMPDIR="${TMPDIR:-/tmp}" \
    CI=true WRANGLER_SEND_METRICS=false CLOUDFLARE_SEND_METRICS=false "$@"
}
cd "$state/soyuz"
private_env "$state/soyuz/node_modules/.bin/wrangler" d1 execute DB --local \
  --config wrangler.rf-private-combined.jsonc --persist-to "$state/d1-state" \
  --file "$state/soyuz/fixture/registry-seed.sql" >/dev/null
private_env "$state/soyuz/node_modules/.bin/wrangler" d1 execute DB --local \
  --config wrangler.rf-private-combined.jsonc --persist-to "$state/d1-state" \
  --file "$state/soyuz/fixture/event-seed.sql" >/dev/null

python3 - "$state" "$port" <<'PY'
import pathlib, socket, sys
state, port = pathlib.Path(sys.argv[1]), int(sys.argv[2])
sock = socket.socket()
try:
    sock.bind(("127.0.0.1", port))
except OSError:
    sys.exit("The dedicated loopback test port is already occupied")
finally:
    sock.close()
values = dict(line.split("=", 1) for line in (state / "soyuz/.dev.vars").read_text().splitlines() if "=" in line)
token = values.get("RF_FIXTURE_CONTROL", "")
if len(token) != 64 or any(char not in "0123456789abcdef" for char in token):
    sys.exit("Private control token file failed format validation")
(state / "control-header").write_text("x-rf-fixture-control: " + token + "\n")
(state / "control-header").chmod(0o600)
PY

pid=""
stop() {
  result=$?
  trap - EXIT INT TERM
  if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  if (( result != 0 )); then
    echo "Private combined smoke failed; the isolated server log follows with local control material redacted." >&2
    if [[ -f "$state/smoke.log" ]]; then
      python3 - "$state/smoke.log" "$state/soyuz/.dev.vars" <<'PY'
import pathlib, sys
log_path, vars_path = map(pathlib.Path, sys.argv[1:])
content = log_path.read_text(errors="replace")
for line in vars_path.read_text().splitlines():
    name, separator, value = line.partition("=")
    if separator and value:
        content = content.replace(value, "[redacted]")
print("\n".join(content.splitlines()[-60:]), file=sys.stderr)
PY
    fi
  fi
  exit "$result"
}
trap stop EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
bash "$fixture" serve > "$state/smoke.log" 2>&1 &
pid=$!

curl_fixture() {
  curl --silent --show-error --noproxy '*' \
    --connect-to "soyuz-fixture.test:$port:127.0.0.1:$port" \
    --cacert "$state/ca.pem" "$@"
}
http_status() { curl_fixture --output /dev/null --write-out '%{http_code}' "$@"; }
for attempt in $(seq 1 60); do
  if [[ "$(http_status --header "@$state/control-header" "$origin/health" 2>/dev/null || true)" == 200 ]]; then break; fi
  kill -0 "$pid" 2>/dev/null || { echo "Private combined fixture exited." >&2; exit 1; }
  [[ "$attempt" != 60 ]] || { echo "Private combined fixture startup timed out." >&2; exit 1; }
  sleep 1
done

[[ "$(http_status "$origin/health")" == 403 ]]
[[ "$(http_status --header 'x-rf-fixture-control: wrong' "$origin/__rf/combined/status")" == 403 ]]
[[ "$(http_status "$origin/__rf/registry/rf_fixture_combined_ci")" == 403 ]]
result_id="018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02"
[[ "$(http_status "$origin/__rf/combined/result/$result_id")" == 403 ]]
[[ "$(http_status "$origin/__rf/receipt/$result_id")" == 403 ]]
[[ "$(http_status --header "@$state/control-header" "$origin/__rf/combined/release")" == 404 ]]
[[ "$(http_status --request POST --data '{}' --header 'x-rf-fixture-control: wrong' \
  "$origin/__rf/combined/release")" == 403 ]]
[[ "$(http_status --request POST --data '{}' "$origin/v1/worker/assignments/claim")" == 401 ]]
[[ "$(http_status --request POST --data '{"requestId":"018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02","available":1}' \
  --header 'content-type: application/json' --header 'x-soyuz-worker-id: rf_fixture_combined_ci' \
  --header 'x-fleet-generation: 7' --header 'x-fleet-signature: synthetic-invalid' \
  "$origin/v1/worker/assignments/claim")" == 401 ]]
[[ "$(curl --silent --show-error --noproxy '*' --connect-to "soyuz-fixture.test:18444:127.0.0.1:$port" \
  --cacert "$state/ca.pem" --output /dev/null --write-out '%{http_code}' \
  "https://soyuz-fixture.test:18444/health")" == 404 ]]

curl_fixture --fail --header "@$state/control-header" "$origin/__rf/registry/rf_fixture_combined_ci" \
  > "$state/readback.json"
curl_fixture --fail --header "@$state/control-header" "$origin/__rf/combined/status" \
  > "$state/status-before.json"
curl_fixture --fail --header "@$state/control-header" "$origin/__rf/combined/result/$result_id" \
  > "$state/result-empty.json"
curl_fixture --fail --header "@$state/control-header" "$origin/__rf/receipt/$result_id" \
  > "$state/receipt-empty.json"
curl_fixture --fail --header "@$state/control-header" "$origin/__rf/combined/status" \
  > "$state/status-after-receipt.json"
python3 - "$state" "$result_id" <<'PY'
import hashlib, json, pathlib, sys
state, result_id = pathlib.Path(sys.argv[1]), sys.argv[2]
manifest = json.loads((state / "preservation-and-rollback.json").read_text())
assert manifest["entrypoint"] == "src/rf-private-combined-fixture.ts"
assert manifest["listener"] == {"scheme": "https", "bind": "127.0.0.1", "port": 18443}
assert manifest["preservation"]["action"] == "preserve in place; do not read, copy, migrate, replace, or delete"
assert manifest["cleanupRequiresExplicitApproval"] is True
readback = json.loads((state / "readback.json").read_text())
node = readback["node"]
assert readback["schemaVersion"] == 1
assert node["nodeId"] == "rf_fixture_combined_ci" and node["generation"] == 7
assert node["fingerprint"] == hashlib.sha256(bytes.fromhex("a4" * 32)).hexdigest()
assert node["state"] == "pending" and node["capacity"] == 0
assert node["enrollment"] == {"status": "pending_expired", "expiresAt": "1970-01-01T00:00:00.002Z"}
assert node["lastHeartbeatAt"] is None and node["reportedActive"] is False
assert node["remoteAssignments"] == 0
encoded_readback = json.dumps(readback, sort_keys=True)
assert "public_key" not in encoded_readback and "a4a4a4a4" not in encoded_readback
status = json.loads((state / "status-before.json").read_text())
assert status == {
    "schemaVersion": 1,
    "control": {"claimHeld": True, "completionResponseLost": False},
    "events": [
        {"kind": "claim", "attempts": 2, "logicalRequests": 1, "logicalRuns": 1},
        {"kind": "completed", "attempts": 2, "logicalRequests": 1, "logicalRuns": 1},
    ],
}
assert "synthetic-claim" not in json.dumps(status)
assert "synthetic-completion" not in json.dumps(status)
assert json.loads((state / "status-after-receipt.json").read_text()) == status
result = json.loads((state / "result-empty.json").read_text())
assert result == {"schemaVersion": 1, "runStatus": None, "events": [], "publicationCount": 0}
assert result_id not in json.dumps(result)
receipt = json.loads((state / "receipt-empty.json").read_text())
assert receipt == {"received": False, "events": []}
assert result_id not in json.dumps(receipt)
PY

curl_fixture --fail --request POST --data '{}' --header "@$state/control-header" \
  "$origin/__rf/combined/release" > "$state/release.json"
curl_fixture --fail --header "@$state/control-header" "$origin/__rf/combined/status" \
  > "$state/status-after.json"
python3 - "$state" <<'PY'
import json, pathlib, sys
state = pathlib.Path(sys.argv[1])
release = json.loads((state / "release.json").read_text())
status = json.loads((state / "status-after.json").read_text())
assert release == {"released": True}
assert status["control"] == {"claimHeld": False, "completionResponseLost": False}
assert status["events"] == [
    {"kind": "claim", "attempts": 2, "logicalRequests": 1, "logicalRuns": 1},
    {"kind": "completed", "attempts": 2, "logicalRequests": 1, "logicalRuns": 1},
]
PY
echo "Private combined local entry point, authorization, registry readback, redaction, and synthetic replay audit passed."
