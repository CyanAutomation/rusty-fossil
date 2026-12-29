#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
cd "$root"
fixture_instance_id="$(openssl rand -hex 16)"
image_suffix="${fixture_instance_id:0:12}"
project="rustyfossilpilot-${image_suffix}"
secret_dir="$(mktemp -d "${TMPDIR:-/tmp}/rusty-fossil-pi-pilot.XXXXXX")"
expected_dir="$(mktemp -d "${TMPDIR:-/tmp}/rusty-fossil-pi-expected.XXXXXX")"
expected_readme_file="$expected_dir/README.md"
testacoda_source_dir=""
summary_file="$(mktemp "${TMPDIR:-/tmp}/rusty-fossil-pi-summary.XXXXXX")"
compose=(docker compose --project-name "$project" --project-directory "$root" -f "$root/docker-compose.pi-pilot-test.yml")
if [[ -n "${FOSSIL_PI_PILOT_WORKER_SUBNET:-}" || -n "${FOSSIL_PI_PILOT_MOCK_SUBNET:-}" ]]; then
  [[ "${FOSSIL_PI_PILOT_WORKER_SUBNET:-}" =~ ^[0-9.]+/24$ &&
     "${FOSSIL_PI_PILOT_MOCK_SUBNET:-}" =~ ^[0-9.]+/24$ &&
     "$FOSSIL_PI_PILOT_WORKER_SUBNET" != "$FOSSIL_PI_PILOT_MOCK_SUBNET" ]] || {
    printf 'Both distinct fixture /24 subnets must be supplied\n' >&2
    exit 2
  }
  cat > "$secret_dir/ipam.yaml" <<EOF
networks:
  pi_worker_internal:
    ipam:
      config: [{subnet: $FOSSIL_PI_PILOT_WORKER_SUBNET}]
  pi_mock_internal:
    ipam:
      config: [{subnet: $FOSSIL_PI_PILOT_MOCK_SUBNET}]
EOF
  compose+=(-f "$secret_dir/ipam.yaml")
fi
worker_image_tag="rusty-fossil/pi-worker:pilot-${image_suffix}"
worker_image_ref="${FOSSIL_PI_PILOT_WORKER_IMAGE:-$worker_image_tag}"
worker_image_is_remote=0
worker_local_image_owned=0
temporary_image_tags_owned=0
if [[ -n "${FOSSIL_PI_PILOT_WORKER_IMAGE:-}" ]]; then
  worker_image_is_remote=1
fi
gateway_image_tag="rusty-fossil/pi-pilot-gateway:test-${image_suffix}"
mock_image_tag="rusty-fossil/pi-mock-inference:test-${image_suffix}"
node_base_image=node:26-bookworm-slim@sha256:add5c17c14752c54d2f3d519ec46a3815684d41c33f198bcb09fb998f7dcbf68
CARGO_BIN="${CARGO_BIN:-${HOME}/.cargo/bin/cargo}"
outcomes=()
worker_image_id=unavailable
gateway_image_id=unavailable
mock_image_id=unavailable
test_features=test-support
if [[ "${PI_PILOT_TEST_CASE:-all}" == all ||
      "${PI_PILOT_TEST_CASE:-}" == managed_fleet_runtime_runs_the_bounded_fixture_once_after_a_lost_claim_reply ]]; then
  test_features=managed-fleet-qualification
fi

docker_socket_default="${HOME}/.docker/run/docker.sock"
if [[ -S /var/run/docker.sock ]]; then
  docker_socket_default=/var/run/docker.sock
fi
export DOCKER_SOCKET_PATH="${DOCKER_SOCKET_PATH:-$docker_socket_default}"
export PI_PILOT_SECRET_DIR="$secret_dir"
export FOSSIL_PI_PILOT_INSTANCE_ID="$fixture_instance_id"
export FOSSIL_PI_PILOT_NETWORK="${project}_pi_worker_internal"
export FOSSIL_PI_PILOT_GATEWAY_NETWORK="${project}_pi_mock_internal"
export FOSSIL_PI_PILOT_GATEWAY_IMAGE="$gateway_image_tag"
export FOSSIL_PI_PILOT_MOCK_IMAGE="$mock_image_tag"
export FOSSIL_PI_PILOT_NODE_IMAGE="$node_base_image"
export FOSSIL_PI_PILOT_EXPECTED_README_FILE="$expected_readme_file"
export PI_PILOT_TEST_MAX_REQUESTS=32
export PI_PILOT_MOCK_MODE=write

safe_image_id() {
  if [[ "$1" =~ ^sha256:[a-f0-9]{64}$ ]]; then
    printf '%s' "$1"
  else
    printf 'unavailable'
  fi
}

write_ci_summary() {
  [[ -n "${GITHUB_STEP_SUMMARY:-}" ]] || return 0
  {
    printf '# Phase 2C.2c isolated Pi fixture\n\n'
    printf '## Local image IDs\n\n'
    printf -- '- Pi worker: `%s`\n' "$(safe_image_id "$worker_image_id")"
    printf -- '- Test broker: `%s`\n' "$(safe_image_id "$gateway_image_id")"
    printf -- '- Mock provider: `%s`\n\n' "$(safe_image_id "$mock_image_id")"
    printf '## Fixture outcomes\n\n'
    for outcome in "${outcomes[@]}"; do
      printf -- '- %s\n' "$outcome"
    done
    printf -- '- Compose containers, networks, per-run image tags, run workspaces, run tokens, and generated credentials: %s\n\n' "$cleanup_result"
    printf '## Enforced fixture limits\n\n'
    printf -- '- Pi worker: 500 mCPU, 256 MiB memory and swap, 32 PIDs, 16 MiB `/tmp`, 15 minute wall clock, 64 KiB captured output, and 1 MiB Docker log cap.\n'
    printf -- '- Broker requests: 32 per run in normal fixture cases; 1 in the budget exhaustion case. The request cap and revocation route exist only in `test-support`.\n'
    printf -- '- Network: the worker and broker networks are internal. The Pi worker is attached only to the broker network; the mock provider is attached only to the broker upstream network.\n\n'
    printf '**Redaction:** the task prompt, provider credential, run token, signing key, and TLS key are omitted. These are not copied into this summary.\n'
  } > "$summary_file"

  if grep -Eq 'Read README\.md|Changed by the real Pi tool call|Original text\.' "$summary_file"; then
    cleanup_status=1
    cleanup_result=FAIL
    printf '# Phase 2C.2c isolated Pi fixture\n\n- Redacted summary withheld because a prompt or fixture-content guard matched.\n' > "$summary_file"
  fi
  for secret_file in "$secret_dir"/*; do
    [[ -f "$secret_file" && "$secret_file" != "$summary_file" ]] || continue
    while IFS= read -r secret_line || [[ -n "$secret_line" ]]; do
      if [[ -n "$secret_line" ]] && grep -Fq -- "$secret_line" "$summary_file"; then
        cleanup_status=1
        cleanup_result=FAIL
        printf '# Phase 2C.2c isolated Pi fixture\n\n- Redacted summary withheld because a credential guard matched.\n' > "$summary_file"
        break 2
      fi
    done < "$secret_file"
  done
}

cleanup() {
  local status=$?
  local cleanup_status=0
  trap - EXIT INT TERM
  set +e
  if [[ $status -ne 0 ]]; then
    "${compose[@]}" logs --no-color >&2 || true
    if [[ -n "${FOSSIL_PI_PILOT_INSTANCE_ID:-}" ]]; then
      while IFS= read -r container_id; do
        [[ -n "$container_id" ]] || continue
        docker logs --tail 100 "$container_id" >&2 || true
      done < <(docker ps -aq --filter "label=io.rusty-fossil.test-pilot-instance=$FOSSIL_PI_PILOT_INSTANCE_ID")
    fi
  fi

  if [[ -n "${FOSSIL_PI_PILOT_INSTANCE_ID:-}" ]]; then
    docker ps -aq --filter "label=io.rusty-fossil.test-pilot-instance=$FOSSIL_PI_PILOT_INSTANCE_ID" \
      | xargs -r docker rm -f >/dev/null 2>&1
    if [[ -n "$(docker ps -aq --filter "label=io.rusty-fossil.test-pilot-instance=$FOSSIL_PI_PILOT_INSTANCE_ID" 2>/dev/null)" ]]; then
      cleanup_status=1
    fi
  fi
  "${compose[@]}" down --volumes --remove-orphans >/dev/null 2>&1 || cleanup_status=1
  if [[ -n "$("${compose[@]}" ps --all --quiet 2>/dev/null)" ]]; then
    cleanup_status=1
  fi
  if [[ -n "$(docker network ls --filter "label=com.docker.compose.project=$project" --quiet 2>/dev/null)" ]]; then
    cleanup_status=1
  fi
  if [[ "$temporary_image_tags_owned" == 1 ]]; then
    for temporary_image in "$gateway_image_tag" "$mock_image_tag"; do
      if docker image inspect "$temporary_image" >/dev/null 2>&1; then
        docker image rm "$temporary_image" >/dev/null 2>&1 || cleanup_status=1
      fi
      if docker image inspect "$temporary_image" >/dev/null 2>&1; then
        cleanup_status=1
      fi
    done
  fi
  if [[ "$worker_local_image_owned" == 1 ]]; then
    docker image rm "$worker_image_tag" >/dev/null 2>&1 || cleanup_status=1
    if docker image inspect "$worker_image_tag" >/dev/null 2>&1; then
      cleanup_status=1
    fi
  fi
  if [[ $cleanup_status -eq 0 ]]; then
    outcomes+=("Compose teardown, per-run image tags, and generated credential cleanup: PASS")
    cleanup_result=PASS
  else
    outcomes+=("Compose teardown, per-run image tags, and generated credential cleanup: FAIL")
    cleanup_result=FAIL
  fi
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    write_ci_summary
  fi
  rm -rf "$secret_dir" || cleanup_status=1
  [[ ! -e "$secret_dir" ]] || cleanup_status=1
  rm -rf "$expected_dir" || cleanup_status=1
  [[ ! -e "$expected_dir" ]] || cleanup_status=1
  if [[ $cleanup_status -ne 0 && "$cleanup_result" != FAIL ]]; then
    cleanup_result=FAIL
    outcomes[${#outcomes[@]}-1]="Compose teardown, per-run image tags, and generated credential cleanup: FAIL"
    if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
      write_ci_summary
    fi
  fi
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    cat "$summary_file" >> "$GITHUB_STEP_SUMMARY" || cleanup_status=1
  fi
  rm -f "$summary_file"
  if [[ $status -ne 0 ]]; then
    exit "$status"
  fi
  exit "$cleanup_status"
}
trap cleanup EXIT INT TERM

openssl rand -hex 32 > "$secret_dir/auth-token"
openssl rand -hex 32 > "$secret_dir/signing-key"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 \
  -keyout "$secret_dir/tls-key.pem" -out "$secret_dir/ca.pem" \
  -subj /CN=fossil-gateway -addext subjectAltName=DNS:fossil-gateway >/dev/null 2>&1
chmod 0444 "$secret_dir/auth-token" "$secret_dir/signing-key" \
  "$secret_dir/tls-key.pem" "$secret_dir/ca.pem"
printf 'Fixture instance ID: %s\n' "$fixture_instance_id"
printf 'Temporary fixture credential directory: %s\n' "$secret_dir"

if [[ "${PI_PILOT_TEST_CASE:-all}" == testacoda_readme_link_is_validated_with_publication_off ||
      "${PI_PILOT_TEST_CASE:-all}" == testacoda_pr_fixture_handoff_replays_without_another_launch ]]; then
  source_bundle="${FOSSIL_TESTACODA_SOURCE_BUNDLE:-}"
  if [[ -z "$source_bundle" || ! -e "$source_bundle" || -L "$source_bundle" ]]; then
    printf 'FOSSIL_TESTACODA_SOURCE_BUNDLE must name the exact local Testacoda checkout or Git bundle\n' >&2
    exit 2
  fi
  testacoda_source_dir="$expected_dir/testacoda-source"
  if ! git clone --quiet --no-checkout "$source_bundle" "$testacoda_source_dir"; then
    printf 'Could not clone the staged local Testacoda source\n' >&2
    exit 2
  fi
  git -C "$testacoda_source_dir" checkout --quiet --detach f08cd57ae0fb3a92bc7c539ede83e8babd750504
  source_commit="$(git -C "$testacoda_source_dir" rev-parse HEAD)"
  source_readme_blob="$(git -C "$testacoda_source_dir" hash-object README.md)"
  source_clean="$(git -C "$testacoda_source_dir" status --porcelain --untracked-files=all)"
  old_line_count="$(grep -Fxc -- 'These source counts are estimates. See docs/metrics.md for the scan limits and methodology.' "$testacoda_source_dir/README.md")"
  if [[ "$source_commit" != f08cd57ae0fb3a92bc7c539ede83e8babd750504 \
    || "$source_readme_blob" != 98b66347ab5b709095e62e5d827e3ae9b901f7ac \
    || -n "$source_clean" || "$old_line_count" != 1 ]]; then
    printf 'Staged Testacoda source did not match the pinned commit, README blob, and clean-checkout requirements\n' >&2
    exit 2
  fi
  sed 's|^These source counts are estimates\. See docs/metrics\.md for the scan limits and methodology\.$|These source counts are estimates. See [docs/metrics.md](docs/metrics.md) for the scan limits and methodology.|' \
    "$testacoda_source_dir/README.md" > "$expected_readme_file"
  export FOSSIL_TESTACODA_SOURCE_REPOSITORY="$testacoda_source_dir"
else
  printf '# Pi fixture\n\nChanged by the real Pi tool call.\n' > "$expected_readme_file"
fi
# The mock runs as an unprivileged UID, including with a restrictive umask.
chmod 0444 "$expected_readme_file"

worker_platform_args=()
if [[ "${PI_PILOT_REQUIRE_NATIVE_ARM64:-0}" == 1 ]]; then
  host_arch="$(uname -m)"
  engine_arch="$(docker info --format '{{.Architecture}}')"
  case "$host_arch" in aarch64|arm64) ;; *) printf 'Native ARM64 host required; got %s\n' "$host_arch" >&2; exit 2 ;; esac
  case "$engine_arch" in aarch64|arm64) ;; *) printf 'Native ARM64 Docker Engine required; got %s\n' "$engine_arch" >&2; exit 2 ;; esac
  worker_platform_args=(--platform linux/arm64)
fi
if [[ "$worker_image_is_remote" == 1 && ! "$worker_image_ref" =~ @sha256:[a-f0-9]{64}$ ]]; then
  printf 'FOSSIL_PI_PILOT_WORKER_IMAGE must be pinned by digest\n' >&2
  exit 2
fi

for temporary_image in "$gateway_image_tag" "$mock_image_tag"; do
  if docker image inspect "$temporary_image" >/dev/null 2>&1; then
    printf 'Per-run image tag unexpectedly exists: %s\n' "$temporary_image" >&2
    exit 2
  fi
done
if [[ "$worker_image_is_remote" != 1 ]] && docker image inspect "$worker_image_tag" >/dev/null 2>&1; then
  printf 'Per-run worker image tag unexpectedly exists: %s\n' "$worker_image_tag" >&2
  exit 2
fi

temporary_image_tags_owned=1
"${compose[@]}" build
if [[ "$worker_image_is_remote" == 1 ]]; then
  docker pull --platform linux/arm64 "$worker_image_ref"
else
  worker_local_image_owned=1
  docker build --file "$root/worker/pi/Dockerfile.pi-worker" --tag "$worker_image_tag" "$root"
fi
worker_platform="$(docker image inspect "$worker_image_ref" --format '{{.Os}}/{{.Architecture}}')"
if [[ "${PI_PILOT_REQUIRE_NATIVE_ARM64:-0}" == 1 && "$worker_platform" != linux/arm64 ]]; then
  printf 'Linux ARM64 worker image required; got %s\n' "$worker_platform" >&2
  exit 2
fi
worker_image_id="$(docker image inspect "$worker_image_ref" --format '{{.Id}}')"
gateway_image_id="$(docker image inspect "$gateway_image_tag" --format '{{.Id}}')"
mock_image_id="$(docker image inspect "$mock_image_tag" --format '{{.Id}}')"
worker_image_id="$(safe_image_id "$worker_image_id")"
gateway_image_id="$(safe_image_id "$gateway_image_id")"
mock_image_id="$(safe_image_id "$mock_image_id")"
export FOSSIL_PI_PILOT_WORKER_IMAGE_ID="$worker_image_id"
printf 'Pi worker image ID: %s\n' "$worker_image_id"
printf 'Gateway image ID: %s\n' "$gateway_image_id"
printf 'Mock provider image ID: %s\n' "$mock_image_id"

docker run --rm "${worker_platform_args[@]}" \
  --network none \
  --read-only \
  --cap-drop ALL \
  --security-opt no-new-privileges \
  --user 65532:65532 \
  --entrypoint git "$worker_image_ref" --version

if [[ "${PI_PILOT_TEST_CASE:-all}" == all ]]; then
  if "$CARGO_BIN" test -p rusty-fossil --features "$test_features" --test pi_pilot_docker --locked -- --nocapture; then
    outcomes+=("Local fixture contract and publication-intent simulator tests: PASS")
  else
    code=$?
    outcomes+=("Local fixture contract and publication-intent simulator tests: FAIL")
    exit "$code"
  fi
elif [[ "${PI_PILOT_TEST_CASE}" == approved_pi_fixture_edit_is_validated_and_cleaned_up_with_publication_off ]]; then
  if "$CARGO_BIN" test -p rusty-fossil --features test-support --test pi_pilot_docker --locked --no-run; then
    outcomes+=("Publication-off fixture test binary compiled: PASS")
  else
    code=$?
    outcomes+=("Publication-off fixture test binary compiled: FAIL")
    exit "$code"
  fi
elif [[ "${PI_PILOT_TEST_CASE}" == testacoda_readme_link_is_validated_with_publication_off ||
        "${PI_PILOT_TEST_CASE}" == testacoda_pr_fixture_handoff_replays_without_another_launch ]]; then
  if "$CARGO_BIN" test -p rusty-fossil --features test-support --test pi_pilot_docker --locked --no-run; then
    outcomes+=("Testacoda publication-off workload test binary compiled: PASS")
  else
    code=$?
    outcomes+=("Testacoda publication-off workload test binary compiled: FAIL")
    exit "$code"
  fi
elif [[ "${PI_PILOT_TEST_CASE}" == pi_fixture_coordinator_reconstruction_and_duplicate_complete_once_with_publication_off ]]; then
  if "$CARGO_BIN" test -p rusty-fossil --features test-support --test pi_pilot_docker --locked --no-run; then
    outcomes+=("Coordinator reconstruction and duplicate publication-off test binary compiled: PASS")
  else
    code=$?
    outcomes+=("Coordinator reconstruction and duplicate publication-off test binary compiled: FAIL")
    exit "$code"
  fi
elif [[ "${PI_PILOT_TEST_CASE}" == managed_fleet_runtime_runs_the_bounded_fixture_once_after_a_lost_claim_reply ]]; then
  if "$CARGO_BIN" test -p rusty-fossil --features "$test_features" --test pi_pilot_docker --locked --no-run; then
    outcomes+=("Managed-fleet fixture test binary compiled: PASS")
  else
    code=$?
    outcomes+=("Managed-fleet fixture test binary compiled: FAIL")
    exit "$code"
  fi
else
  printf 'Unsupported PI_PILOT_TEST_CASE: %s\n' "$PI_PILOT_TEST_CASE" >&2
  exit 2
fi

"${compose[@]}" up --detach --wait

docker run --rm \
  --network "$FOSSIL_PI_PILOT_NETWORK" \
  --volume "$secret_dir/ca.pem:/tmp/pilot-ca.pem:ro" \
  --env NODE_EXTRA_CA_CERTS=/tmp/pilot-ca.pem \
  --entrypoint node "$node_base_image" \
  -e 'fetch("https://fossil-gateway:8787/healthz").then((r) => process.exit(r.status === 204 ? 0 : 1)).catch(() => process.exit(1))'

capture_compose_container_ids() {
  export FOSSIL_PI_PILOT_BROKER_CONTAINER_ID="$("${compose[@]}" ps --quiet fossil-gateway-broker)"
  export FOSSIL_PI_PILOT_MOCK_PROVIDER_CONTAINER_ID="$("${compose[@]}" ps --quiet pi-mock-inference)"
  [[ -n "$FOSSIL_PI_PILOT_BROKER_CONTAINER_ID" && -n "$FOSSIL_PI_PILOT_MOCK_PROVIDER_CONTAINER_ID" ]]
}
capture_compose_container_ids

run_case() {
  local test_name="$1"
  local mock_mode="$2"
  local max_requests="$3"
  local outcome="${test_name}"
  if [[ "${#outcomes[@]}" -gt 0 ]]; then
    "${compose[@]}" down --volumes --remove-orphans >/dev/null
  fi
  export PI_PILOT_MOCK_MODE="$mock_mode"
  export PI_PILOT_TEST_MAX_REQUESTS="$max_requests"
  "${compose[@]}" up --detach --wait
  capture_compose_container_ids
  export FOSSIL_PI_PILOT_GATEWAY_CA="$secret_dir/ca.pem"
  export FOSSIL_PI_PILOT_SIGNING_KEY_FILE="$secret_dir/signing-key"
  export FOSSIL_PI_PILOT_AUTH_TOKEN_FILE="$secret_dir/auth-token"
  # The worker reads staged prompts as an unprivileged UID. Keep the fixture
  # secrets private while giving read-only prompt files their intended mode.
  if (umask 022; "$CARGO_BIN" test -p rusty-fossil --features "$test_features" --test pi_pilot_docker "$test_name" -- --ignored --nocapture); then
    outcomes+=("\`${outcome}\`: PASS")
  else
    local code=$?
    outcomes+=("\`${outcome}\`: FAIL")
    return "$code"
  fi
}

if [[ "${PI_PILOT_TEST_CASE:-all}" == all ]]; then
  run_case real_pi_run_is_authorised_diffed_and_replayed_once write 32
  run_case incomplete_pi_result_fails_closed_and_cleans_up no-tool 32
  run_case cancellation_stops_the_real_pi_worker_and_cleans_up hold 32
  run_case broker_outage_fails_closed_and_cleans_up write 32
  run_case fixture_budget_exhaustion_fails_closed_and_cleans_up write 1
  run_case pi_fixture_coordinator_reconstruction_and_duplicate_complete_once_with_publication_off write 32
  run_case managed_fleet_runtime_runs_the_bounded_fixture_once_after_a_lost_claim_reply write 32
elif [[ "${PI_PILOT_TEST_CASE}" == testacoda_readme_link_is_validated_with_publication_off ]]; then
  run_case approved_testacoda_readme_link_is_validated_with_publication_off write 32
elif [[ "${PI_PILOT_TEST_CASE}" == pi_fixture_coordinator_reconstruction_and_duplicate_complete_once_with_publication_off ]]; then
  run_case pi_fixture_coordinator_reconstruction_and_duplicate_complete_once_with_publication_off write 32
else
  run_case "$PI_PILOT_TEST_CASE" write 32
fi

if "$CARGO_BIN" test -p rusty-fossil --features "$test_features" --test pi_pilot_docker denied_authorisation_never_claims_or_launches -- --nocapture; then
  outcomes+=("\`denied_authorisation_never_claims_or_launches\`: PASS")
else
  code=$?
  outcomes+=("\`denied_authorisation_never_claims_or_launches\`: FAIL")
  exit "$code"
fi
