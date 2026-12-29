#!/usr/bin/env bash
# Exercise the exact registry digest on its native runner without network access.
set -euo pipefail
image="${1:?expected immutable runtime reference}"
worker="docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597"
[[ "$image" =~ ^docker.io/cyanautomation/rusty-fossil@sha256:[0-9a-f]{64}$ ]]

help="$(docker run --rm --network none --read-only "$image" enroll --help)"
grep -F -- '--fixture-ca-file' <<<"$help"

set +e
controller="$(docker run --rm --network none --read-only \
  --env SOYUZ_API_ORIGIN=https://soyuz-fixture.test \
  --env SOYUZ_WORKER_ID=lab_arm_1 \
  --env SOYUZ_FLEET_IDENTITY_FILE=/tmp/no-identity.pk8 \
  --env SOYUZ_FLEET_GENERATION=1 \
  --env RUSTY_FOSSIL_SUPERVISOR_SOCKET=/tmp/fossil-supervisor.sock \
  --env RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE=/tmp/no-ipc-token \
  --env RUSTY_FOSSIL_MANAGED_FLEET_ENABLED=true \
  --env RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE=true "$image" 2>&1)"
controller_status=$?
supervisor="$(docker run --rm --network none --read-only \
  --entrypoint /usr/local/bin/fossil-supervisord \
  --env FOSSIL_SUPERVISOR_SOCKET=/tmp/fossil-supervisor.sock \
  --env FOSSIL_SUPERVISOR_STATE_DB=/tmp/fossil-supervisor.sqlite3 \
  --env FOSSIL_SUPERVISOR_EXECUTION_MODE=synthetic \
  --env SOYUZ_WORKER_ID=lab_arm_1 \
  --env SOYUZ_API_ORIGIN=https://soyuz-fixture.test \
  --env RUSTY_FOSSIL_MANAGED_FLEET_ENABLED=true \
  --env RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE=true "$image" 2>&1)"
supervisor_status=$?
gateway="$(docker run --rm --network none --read-only \
  --entrypoint /usr/local/bin/fossil-gatewayd \
  --env FOSSIL_GATEWAY_TEST_MOCK_MODE=1 \
  --env FOSSIL_GATEWAY_ENDPOINT=http://pi-mock-inference:8788/v1/chat/completions "$image" 2>&1)"
gateway_status=$?
set -e
test "$controller_status" -ne 0
test "$supervisor_status" -ne 0
test "$gateway_status" -ne 0
grep -F 'managed-fleet fixture requires SOYUZ_FLEET_FIXTURE_CA_FILE' <<<"$controller"
grep -F 'missing required configuration SOYUZ_FLEET_IDENTITY_FILE' <<<"$supervisor"
grep -F 'missing required configuration FOSSIL_GATEWAY_MODEL' <<<"$gateway"
docker run --rm --network none --read-only --entrypoint /bin/sh "$image" \
  -c 'grep -aFq "$1" /usr/local/bin/fossil-supervisord' sh "$worker"
printf 'Feature guards and embedded worker pin verified for %s\n' "$image"
