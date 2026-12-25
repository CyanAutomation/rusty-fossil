#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
cd "$root"

worker_image_expected='docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597'
runtime_image_expected='cyanautomation/rusty-fossil@sha256:d6471fd605284beb4138ce914f7f4fef15438e4a6714530d9510c2bfdd22bf01'
worker_image="$(tr -d '\r\n' < crates/fossil-storage/src/pi-worker-release-image.txt)"
if [[ "$worker_image" != "$worker_image_expected" ]]; then
  printf 'The trusted Pi worker pin changed; review the release pair before this test\n' >&2
  exit 2
fi
runtime_image="$(sed -n 's/^[[:space:]]*image:[[:space:]]*//p' deploy/compose/v1.0.4/compose.yaml | head -n 1)"
if [[ "$runtime_image" != "$runtime_image_expected" ]]; then
  printf 'The v1.0.4 runtime pin changed; review the release pair before this test\n' >&2
  exit 2
fi

nonce="$(openssl rand -hex 12)"
project="rustyfossilnormal-${nonce}"
test_root="$root/target/normal-testacoda-${nonce}"
mkdir -p "$test_root/rust-tmp" "$test_root/secrets" "$test_root/operator-secrets" "$test_root/source"
chmod 0700 "$test_root" "$test_root/rust-tmp" "$test_root/secrets" "$test_root/operator-secrets"
secret_dir="$test_root/secrets"
operator_secret_dir="$test_root/operator-secrets"
expected_readme="$test_root/expected-readme.md"
source_dir="$test_root/source/testacoda"
extractor_id=""
compose=(docker compose --project-name "$project" --project-directory "$root" -f "$root/docker-compose.pi-pilot-test.yml")
run_hex="$(openssl rand -hex 16)"
run_id="${run_hex:0:8}-${run_hex:8:4}-4${run_hex:13:3}-8${run_hex:17:3}-${run_hex:20:12}"

cleanup() {
  local status=$?
  trap - EXIT INT TERM
  set +e
  if docker info >/dev/null 2>&1; then
    if [[ -n "$extractor_id" ]]; then
      docker rm -f "$extractor_id" >/dev/null 2>&1
    fi
    local container_ids
    container_ids="$(docker ps -aq \
      --filter "label=io.rusty-fossil.managed=true" \
      --filter "label=io.rusty-fossil.run-id=$run_id")"
    if [[ -n "$container_ids" ]]; then
      while IFS= read -r container_id; do
        [[ -z "$container_id" ]] || docker rm -f "$container_id" >/dev/null 2>&1
      done <<< "$container_ids"
    fi
    "${compose[@]}" down --volumes --remove-orphans --rmi local >/dev/null 2>&1
    if [[ -n "$(docker ps -aq --filter "label=io.rusty-fossil.run-id=$run_id" 2>/dev/null)" ]]; then
      status=1
    fi
    if [[ -n "$("${compose[@]}" ps --all --quiet 2>/dev/null)" ]]; then
      status=1
    fi
    if [[ -n "$(docker network ls --filter "label=com.docker.compose.project=$project" --quiet 2>/dev/null)" ]]; then
      status=1
    fi
  fi
  rm -rf "$test_root"
  if [[ -e "$test_root" ]]; then
    status=1
  fi
  if [[ $status -eq 0 ]]; then
    printf 'Isolated normal-runtime Testacoda pilot and scoped cleanup: PASS\n'
  else
    printf 'Isolated normal-runtime Testacoda pilot or scoped cleanup: FAIL\n' >&2
  fi
  exit "$status"
}
trap cleanup EXIT INT TERM

# Anchor the expected README to an immutable fixture, independent of main.
source_commit='f08cd57ae0fb3a92bc7c539ede83e8babd750504'
source_readme_blob='98b66347ab5b709095e62e5d827e3ae9b901f7ac'
old_line='These source counts are estimates. See docs/metrics.md for the scan limits and methodology.'
new_line='These source counts are estimates. See [docs/metrics.md](docs/metrics.md) for the scan limits and methodology.'

git init --quiet "$source_dir"
git -C "$source_dir" fetch --quiet --depth=1 https://github.com/CyanAutomation/testacoda.git "$source_commit"
git -C "$source_dir" checkout --quiet --detach FETCH_HEAD
actual_commit="$(git -C "$source_dir" rev-parse HEAD)"
actual_blob="$(git -C "$source_dir" rev-parse HEAD:README.md)"
clean_status="$(git -C "$source_dir" status --porcelain --untracked-files=all)"
old_line_count="$(grep -Fxc -- "$old_line" "$source_dir/README.md")"
if [[ "$actual_commit" != "$source_commit" || "$actual_blob" != "$source_readme_blob" || -n "$clean_status" || "$old_line_count" != 1 ]]; then
  printf 'The immutable Testacoda base commit, README, or target line is not suitable for this pilot\n' >&2
  exit 2
fi
sed 's|^These source counts are estimates\. See docs/metrics\.md for the scan limits and methodology\.$|These source counts are estimates. See [docs/metrics.md](docs/metrics.md) for the scan limits and methodology.|' \
  "$source_dir/README.md" > "$expected_readme"
if [[ "$(grep -Fxc -- "$new_line" "$expected_readme")" != 1 ]]; then
  printf 'Expected README does not contain exactly one approved replacement line\n' >&2
  exit 2
fi

openssl rand -hex 32 > "$secret_dir/auth-token"
openssl rand -hex 32 > "$secret_dir/signing-key"
cp "$secret_dir/signing-key" "$operator_secret_dir/gateway-signing-key"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 \
  -keyout "$secret_dir/tls-key.pem" -out "$secret_dir/ca.pem" \
  -subj /CN=fossil-gateway -addext subjectAltName=DNS:fossil-gateway >/dev/null 2>&1
chmod 0444 "$secret_dir/auth-token" "$secret_dir/signing-key" "$secret_dir/tls-key.pem" "$secret_dir/ca.pem"
chmod 0600 "$operator_secret_dir/gateway-signing-key"
cmp -s "$secret_dir/signing-key" "$operator_secret_dir/gateway-signing-key"

export TMPDIR="$test_root/rust-tmp"
export PI_PILOT_SECRET_DIR="$secret_dir"
export FOSSIL_PI_PILOT_EXPECTED_README_FILE="$expected_readme"
export FOSSIL_PI_PILOT_MOCK_IMAGE="rusty-fossil/pi-normal-mock:${nonce}"
export FOSSIL_PI_PILOT_GATEWAY_IMAGE="rusty-fossil/pi-normal-broker:${nonce}"
export PI_PILOT_MOCK_MODE=write
export PI_PILOT_MOCK_DELAY_MILLIS=2000
export PI_PILOT_TEST_MAX_REQUESTS=32
export FOSSIL_SUPERVISOR_PI_WORKER_NETWORK="${project}_pi_worker_internal"
export FOSSIL_SUPERVISOR_GATEWAY_CA_FILE="$secret_dir/ca.pem"
export FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE="$operator_secret_dir/gateway-signing-key"
export FOSSIL_TESTACODA_RUN_ID="$run_id"

if [[ -z "${FOSSIL_PI_PILOT_DOCKER_SOCKET:-}" ]]; then
  if [[ -S "$HOME/.docker/run/docker.sock" ]]; then
    export FOSSIL_PI_PILOT_DOCKER_SOCKET="$HOME/.docker/run/docker.sock"
  else
    export FOSSIL_PI_PILOT_DOCKER_SOCKET=/var/run/docker.sock
  fi
fi
export DOCKER_SOCKET_PATH="$FOSSIL_PI_PILOT_DOCKER_SOCKET"
if [[ ! -S "$DOCKER_SOCKET_PATH" ]]; then
  printf 'Docker socket is unavailable at %s\n' "$DOCKER_SOCKET_PATH" >&2
  exit 2
fi

engine_arch="$(docker info --format '{{.Architecture}}')"
case "$engine_arch" in
  aarch64|arm64) worker_platform=linux/arm64 ;;
  x86_64|amd64) worker_platform=linux/amd64 ;;
  *) printf 'Unsupported local Docker architecture: %s\n' "$engine_arch" >&2; exit 2 ;;
esac
export FOSSIL_SUPERVISOR_PI_WORKER_NETWORK
export FOSSIL_SUPERVISOR_GATEWAY_CA_FILE
export FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE
export FOSSIL_PI_PILOT_EXPECTED_README_FILE
export FOSSIL_PI_PILOT_BASE_README_BLOB="$source_readme_blob"
export FOSSIL_PI_PILOT_MOCK_PROVIDER_CONTAINER_ID=""
export FOSSIL_SUPERVISORD_BIN="${FOSSIL_SUPERVISORD_BIN:-$root/target/debug/fossil-supervisord}"

docker pull --platform "$worker_platform" "$worker_image"
docker pull --platform "$worker_platform" "$runtime_image"
runtime_platform="$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$runtime_image")"
if [[ "$runtime_platform" != "linux/${worker_platform#linux/}" ]]; then
  printf 'Pinned v1.0.4 runtime resolved to %s, expected linux/%s\n' "$runtime_platform" "${worker_platform#linux/}" >&2
  exit 2
fi
"${compose[@]}" build
"${compose[@]}" up --detach --wait
export FOSSIL_PI_PILOT_MOCK_PROVIDER_CONTAINER_ID="$("${compose[@]}" ps --quiet pi-mock-inference)"
[[ -n "$FOSSIL_PI_PILOT_MOCK_PROVIDER_CONTAINER_ID" ]]
export FOSSIL_PI_PILOT_GATEWAY_CONTAINER_ID="$("${compose[@]}" ps --quiet fossil-gateway-broker)"
[[ -n "$FOSSIL_PI_PILOT_GATEWAY_CONTAINER_ID" ]]

~/.cargo/bin/cargo build --locked -p fossil-supervisor --bin fossil-supervisord
~/.cargo/bin/cargo build --locked -p rusty-fossil --bin rusty-fossil
~/.cargo/bin/cargo test --locked -p rusty-fossil --test testacoda_normal_runtime -- --test-threads=1
~/.cargo/bin/cargo test --locked -p rusty-fossil --test testacoda_normal_runtime -- \
  --ignored --skip normal_runtime_completes_one_exact_testacoda_edit_and_replay_cannot_duplicate_work --test-threads=1

# The fixed README edit may already be on main. Exercise the normal pilot
# policy and supervisor lifecycle against the pinned local checkout using a
# separately built test-support binary. Production builds cannot use this hook.
~/.cargo/bin/cargo build --locked -p fossil-supervisor --features test-support --bin fossil-supervisord
fixture_supervisor="$test_root/fixture-fossil-supervisord"
cp "$root/target/debug/fossil-supervisord" "$fixture_supervisor"
export FOSSIL_SUPERVISORD_BIN="$fixture_supervisor"
export FOSSIL_TESTACODA_PINNED_FIXTURE="$source_dir"
~/.cargo/bin/cargo test --locked -p rusty-fossil --test testacoda_normal_runtime \
  normal_runtime_completes_one_exact_testacoda_edit_and_replay_cannot_duplicate_work \
  -- --ignored --exact --test-threads=1

# The published supervisor can exercise the positive lifecycle only while
# main still has the pinned README. Otherwise use the pinned fixture for
# restart coverage and report the published positive check as unverified.
if [[ "$(uname -s)" == Linux ]]; then
  published_supervisor="$test_root/published-fossil-supervisord"
  extractor_id="$(docker create --platform "$worker_platform" "$runtime_image")"
  docker cp "$extractor_id:/usr/local/bin/fossil-supervisord" "$published_supervisor"
  docker rm "$extractor_id" >/dev/null
  extractor_id=""
  chmod 0700 "$published_supervisor"

  if ! command -v strings >/dev/null 2>&1; then
    printf 'The Linux host needs strings to inspect the published supervisor worker pin\n' >&2
    exit 2
  fi
  mapfile -t published_worker_refs < <(
    strings "$published_supervisor" \
      | grep -oE 'docker\.io/cyanautomation/rusty-fossil-pi-worker@sha256:[0-9a-f]{64}' \
      | sort -u
  )
  if [[ "${#published_worker_refs[@]}" != 1 ]]; then
    printf 'Could not identify one trusted Pi worker digest in the published supervisor\n' >&2
    exit 2
  fi
  published_worker_image="${published_worker_refs[0]}"
  if [[ "$published_worker_image" != "$worker_image_expected" ]]; then
    printf 'Published supervisor trusts %s; the v1.0.4 bundle worker index is %s. The offline lifecycle uses the embedded supervisor pin; this does not qualify the bundle image pair.\n' \
      "$published_worker_image" "$worker_image_expected" >&2
  fi
  docker pull --platform "$worker_platform" "$published_worker_image"
  published_worker_platform="$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$published_worker_image")"
  if [[ "$published_worker_platform" != "linux/${worker_platform#linux/}" ]]; then
    printf 'Published supervisor worker resolved to %s, expected linux/%s\n' \
      "$published_worker_platform" "${worker_platform#linux/}" >&2
    exit 2
  fi

  live_main="$(git ls-remote --exit-code https://github.com/CyanAutomation/testacoda.git refs/heads/main | cut -f1)"
  if [[ "$live_main" == "$source_commit" ]]; then
    unset FOSSIL_TESTACODA_PINNED_FIXTURE
    export FOSSIL_SUPERVISORD_BIN="$published_supervisor"
    export FOSSIL_PUBLISHED_SUPERVISOR_WORKER_IMAGE="$published_worker_image"
  else
    printf 'Published positive lifecycle unverified: Testacoda main differs from the pinned fixture; testing restart with the test-support supervisor.\n'
    export FOSSIL_SUPERVISORD_BIN="$fixture_supervisor"
    unset FOSSIL_PUBLISHED_SUPERVISOR_WORKER_IMAGE
  fi
else
  printf 'Published positive lifecycle unverified on this host; testing restart with the test-support supervisor.\n'
fi

~/.cargo/bin/cargo build --locked -p rusty-fossil --features offline-queue-fixture --bin rusty-fossil
export FOSSIL_CONTROLLER_BIN="$root/target/debug/rusty-fossil"
~/.cargo/bin/cargo test --locked -p rusty-fossil --features offline-queue-fixture \
  --test testacoda_normal_runtime offline_controller_restart_replay_acks_without_a_second_worker_launch \
  -- --ignored --exact --test-threads=1
