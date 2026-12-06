#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
cd "$root"
project="rustyfossilpilot"
secret_dir="$(mktemp -d "${TMPDIR:-/tmp}/rusty-fossil-pi-pilot.XXXXXX")"
compose=(docker compose --project-name "$project" --project-directory "$root" -f "$root/docker-compose.pi-pilot-test.yml")

cleanup() {
  status=$?
  trap - EXIT INT TERM
  if [[ $status -ne 0 ]]; then
    "${compose[@]}" logs --no-color >&2 || true
  fi
  if [[ -n "${FOSSIL_PI_PILOT_INSTANCE_ID:-}" ]]; then
    docker ps -aq --filter "label=io.rusty-fossil.test-pilot-instance=$FOSSIL_PI_PILOT_INSTANCE_ID" \
      | xargs -r docker rm -f >/dev/null 2>&1 || true
  fi
  "${compose[@]}" down --volumes --remove-orphans >/dev/null 2>&1 || true
  rm -rf "$secret_dir"
  exit "$status"
}
trap cleanup EXIT INT TERM

openssl rand -hex 32 > "$secret_dir/auth-token"
openssl rand -hex 32 > "$secret_dir/signing-key"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 \
  -keyout "$secret_dir/tls-key.pem" -out "$secret_dir/ca.pem" \
  -subj /CN=fossil-gateway -addext subjectAltName=DNS:fossil-gateway >/dev/null 2>&1
chmod 0444 "$secret_dir/auth-token" "$secret_dir/signing-key" \
  "$secret_dir/tls-key.pem" "$secret_dir/ca.pem"

export PI_PILOT_SECRET_DIR="$secret_dir"
export PI_PILOT_AUTH_TOKEN="$(cat "$secret_dir/auth-token")"
export PI_PILOT_MOCK_MODE=write
worker_image_tag=rusty-fossil/pi-worker:pilot
node_base_image=node:26-bookworm-slim@sha256:add5c17c14752c54d2f3d519ec46a3815684d41c33f198bcb09fb998f7dcbf68
export FOSSIL_PI_PILOT_INSTANCE_ID="$(openssl rand -hex 16)"
export FOSSIL_PI_PILOT_NETWORK="${project}_pi_worker_internal"
export DOCKER_SOCKET_PATH="${DOCKER_SOCKET_PATH:-${HOME}/.docker/run/docker.sock}"
CARGO_BIN="${CARGO_BIN:-${HOME}/.cargo/bin/cargo}"

if [[ "${FOSSIL_PI_PILOT_REUSE_BUILT_IMAGES:-0}" != 1 ]]; then
  "${compose[@]}" build
  docker build --file "$root/worker/pi/Dockerfile.pi-worker" --tag "$worker_image_tag" "$root"
fi
export FOSSIL_PI_PILOT_WORKER_IMAGE_ID="$(docker image inspect "$worker_image_tag" --format '{{.Id}}')"
printf 'Pi worker image ID: %s\n' "$FOSSIL_PI_PILOT_WORKER_IMAGE_ID"
docker image inspect rusty-fossil/pi-pilot-gateway:test --format 'Gateway image ID: {{.Id}}'
docker image inspect rusty-fossil/pi-mock-inference:test --format 'Mock provider image ID: {{.Id}}'
"${compose[@]}" up --detach --wait
docker run --rm \
  --network "$FOSSIL_PI_PILOT_NETWORK" \
  --volume "$secret_dir/ca.pem:/tmp/pilot-ca.pem:ro" \
  --env NODE_EXTRA_CA_CERTS=/tmp/pilot-ca.pem \
  --entrypoint node "$node_base_image" \
  -e 'fetch("https://fossil-gateway:8787/healthz").then((r) => process.exit(r.status === 204 ? 0 : 1)).catch(() => process.exit(1))'

run_case() {
  local mode="$1"
  local test_name="$2"
  if [[ "$mode" != write ]]; then
    "${compose[@]}" down --volumes --remove-orphans >/dev/null
    export PI_PILOT_MOCK_MODE="$mode"
    "${compose[@]}" up --detach --wait
  fi
  export FOSSIL_PI_PILOT_GATEWAY_CA="$secret_dir/ca.pem"
  export FOSSIL_PI_PILOT_SIGNING_KEY="$(cat "$secret_dir/signing-key")"
  export FOSSIL_PI_PILOT_AUTH_TOKEN="$PI_PILOT_AUTH_TOKEN"
  "$CARGO_BIN" test -p rusty-fossil --features test-support --test pi_pilot_docker "$test_name" -- --ignored --nocapture
}

run_case write real_pi_run_is_authorised_diffed_and_replayed_once
run_case no-tool incomplete_pi_result_fails_closed_and_cleans_up
run_case hold cancellation_stops_the_real_pi_worker_and_cleans_up

"$CARGO_BIN" test -p rusty-fossil --features test-support --test pi_pilot_docker denied_authorisation_never_claims_or_launches -- --nocapture
