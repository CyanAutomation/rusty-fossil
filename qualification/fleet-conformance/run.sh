#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
source_dir="${SOYUZ_SOURCE_DIR:?Set SOYUZ_SOURCE_DIR to a clean Soyuz checkout at the pinned commit}"
expected=e6daaf795155542f81176ac816e599db070e16bf
[[ "$(git -C "$source_dir" rev-parse HEAD)" == "$expected" ]] || { echo 'Unexpected Soyuz revision' >&2; exit 2; }
[[ -z "$(git -C "$source_dir" status --porcelain --untracked-files=no)" ]] || { echo 'Soyuz source is modified' >&2; exit 2; }
[[ -x "$source_dir/node_modules/.bin/wrangler" ]] || { echo 'Install the locked Soyuz dependencies first' >&2; exit 2; }
[[ "$(node -p 'process.versions.node.split(".")[0]')" -ge 26 ]] || { echo 'Node 26 or newer is required' >&2; exit 2; }

scratch="$(mktemp -d "${TMPDIR:-/tmp}/rf-fleet-conformance.XXXXXXXX")"
chmod 0700 "$scratch"
worker_pid=""
cleanup() {
  status=$?
  trap - EXIT INT TERM
  if [[ -n "$worker_pid" ]]; then kill "$worker_pid" 2>/dev/null || true; wait "$worker_pid" 2>/dev/null || true; fi
  if (( status != 0 )) && [[ -f "$scratch/worker.log" ]]; then tail -n 35 "$scratch/worker.log" >&2; fi
  rm -rf -- "$scratch"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

git clone --quiet --shared --no-checkout "$source_dir" "$scratch/soyuz"
git -C "$scratch/soyuz" checkout --quiet --detach "$expected"
ln -s "$source_dir/node_modules" "$scratch/soyuz/node_modules"
cp "$root/qualification/fleet-conformance/worker.fixture.ts.in" "$scratch/soyuz/src/rf-qualification.ts"
mkdir -m 0700 "$scratch/identities"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -keyout "$scratch/ca.key" \
  -out "$scratch/ca.pem" -subj /CN=rusty-fossil-conformance-ca \
  -addext basicConstraints=critical,CA:TRUE \
  -addext keyUsage=critical,keyCertSign,cRLSign >/dev/null 2>&1
openssl req -newkey rsa:2048 -nodes -keyout "$scratch/tls.key" -out "$scratch/tls.csr" \
  -subj /CN=localhost >/dev/null 2>&1
cat > "$scratch/tls.ext" <<'EOF'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=IP:127.0.0.1,DNS:localhost
EOF
openssl x509 -req -in "$scratch/tls.csr" -CA "$scratch/ca.pem" -CAkey "$scratch/ca.key" \
  -CAcreateserial -out "$scratch/server.pem" -days 1 -sha256 -extfile "$scratch/tls.ext" >/dev/null 2>&1
chmod 0600 "$scratch/tls.key" "$scratch/ca.key"
rm -f "$scratch/ca.key" "$scratch/ca.srl" "$scratch/tls.csr" "$scratch/tls.ext"
export RF_FIXTURE_CONTROL="$(openssl rand -hex 32)"
printf 'RF_FIXTURE_CONTROL=%s\n' "$RF_FIXTURE_CONTROL" > "$scratch/soyuz/.dev.vars"
chmod 0600 "$scratch/soyuz/.dev.vars"
cat > "$scratch/soyuz/wrangler.rf-local.jsonc" <<'EOF'
{
  "name": "rf-fleet-conformance-local",
  "main": "src/rf-qualification.ts",
  "compatibility_date": "2026-10-02",
  "compatibility_flags": ["global_fetch_strictly_public"],
  "vars": {
    "SOYUZ_ENVIRONMENT": "development",
    "CLIENT_API_TOKEN": "local-fixture-client-token-only",
    "WORKER_API_TOKEN": "local-fixture-worker-token-only",
    "RUN_QUEUE_NAME": "rf-fleet-conformance-local",
    "FLEET_ASSIGNMENTS_ENABLED": "true",
    "FLEET_GLOBAL_CONCURRENCY_CAP": "2"
  },
  "d1_databases": [{ "binding": "DB", "database_name": "rf-fleet-conformance-local",
    "database_id": "00000000000000000000000000000000", "migrations_dir": "migrations" }],
  "queues": {
    "producers": [{ "binding": "RUN_QUEUE", "queue": "rf-fleet-conformance-local" }],
    "consumers": [{ "queue": "rf-fleet-conformance-local", "max_batch_size": 10, "max_batch_timeout": 1, "max_retries": 2 }]
  }
}
EOF
port="$(node -e 'const s=require("node:net").createServer(); s.listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close()})')"
cd "$scratch/soyuz"
export CI=true WRANGLER_SEND_METRICS=false
wrangler="$source_dir/node_modules/.bin/wrangler"
"$wrangler" d1 migrations apply DB --local --config wrangler.rf-local.jsonc --persist-to "$scratch/state" > "$scratch/migrations.log" 2>&1 || { cat "$scratch/migrations.log" >&2; exit 1; }
"$wrangler" dev --local --config wrangler.rf-local.jsonc --persist-to "$scratch/state" \
  --ip 127.0.0.1 --port "$port" --local-protocol https --https-key-path "$scratch/tls.key" \
  --https-cert-path "$scratch/server.pem" --infer-origin-from-routes=false --show-interactive-dev-session=false \
  > "$scratch/worker.log" 2>&1 &
worker_pid=$!
export RF_FIXTURE_ORIGIN="https://127.0.0.1:$port" RF_FIXTURE_CA="$scratch/ca.pem" RF_FIXTURE_IDENTITIES="$scratch/identities"
for attempt in $(seq 1 60); do
  if curl --silent --fail --cacert "$RF_FIXTURE_CA" "$RF_FIXTURE_ORIGIN/health" >/dev/null; then break; fi
  kill -0 "$worker_pid" 2>/dev/null || { echo 'Local Soyuz failed to start' >&2; exit 1; }
  [[ "$attempt" != 60 ]] || { echo 'Local Soyuz startup timed out' >&2; exit 1; }
  sleep 1
done
worker_node_pid=""
for attempt in $(seq 1 20); do
  worker_node_pid="$(pgrep -f "$source_dir/node_modules/wrangler/wrangler-dist/cli.js" | head -n 1 || true)"
  [[ -n "$worker_node_pid" ]] && break
  [[ "$attempt" != 20 ]] || { echo 'Could not locate the local Wrangler process for CPU accounting' >&2; exit 1; }
  sleep 1
done
[[ "$worker_node_pid" =~ ^[1-9][0-9]*$ ]] || { echo 'worker_node_pid is empty or invalid; refusing CPU accounting' >&2; exit 1; }
worker_cpu_before="$(awk '{print $14 + $15}' "/proc/$worker_node_pid/stat")"
cd "$root"
"${CARGO:-$HOME/.cargo/bin/cargo}" run --locked -p fossil-soyuz --features conformance-test --example fleet_conformance
worker_cpu_after="$(awk '{print $14 + $15}' "/proc/$worker_node_pid/stat")"
python3 - "$worker_cpu_before" "$worker_cpu_after" "$(getconf CLK_TCK)" <<'PY'
import sys

before, after, ticks_per_second = map(int, sys.argv[1:])
cpu_seconds = max(0, after - before) / ticks_per_second
print(f"Local Wrangler process CPU delta (fixture estimate): {cpu_seconds:.2f} CPU seconds")
print("This includes Wrangler/Miniflare overhead; it is not billed Worker CPU or account headroom.")
PY
