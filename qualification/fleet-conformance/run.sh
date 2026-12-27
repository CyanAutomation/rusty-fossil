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
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -keyout "$scratch/tls.key" \
  -out "$scratch/ca.pem" -subj /CN=localhost -addext subjectAltName=IP:127.0.0.1,DNS:localhost >/dev/null 2>&1
chmod 0600 "$scratch/tls.key"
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
  --https-cert-path "$scratch/ca.pem" --infer-origin-from-routes=false --show-interactive-dev-session=false \
  > "$scratch/worker.log" 2>&1 &
worker_pid=$!
export RF_FIXTURE_ORIGIN="https://127.0.0.1:$port" RF_FIXTURE_CA="$scratch/ca.pem" RF_FIXTURE_IDENTITIES="$scratch/identities"
for attempt in $(seq 1 60); do
  if curl --silent --fail --cacert "$RF_FIXTURE_CA" "$RF_FIXTURE_ORIGIN/health" >/dev/null; then break; fi
  kill -0 "$worker_pid" 2>/dev/null || { echo 'Local Soyuz failed to start' >&2; exit 1; }
  [[ "$attempt" != 60 ]] || { echo 'Local Soyuz startup timed out' >&2; exit 1; }
  sleep 1
done
cd "$root"
"${CARGO:-$HOME/.cargo/bin/cargo}" run --locked -p fossil-soyuz --features conformance-test --example fleet_conformance
