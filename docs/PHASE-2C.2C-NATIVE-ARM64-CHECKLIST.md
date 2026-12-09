# Phase 2C.2c native ARM64 run checklist

This checklist describes the isolated Phase 2C.2c native ARM64 fixture on
Agentlab. Any run on another host requires separate operator approval naming
that host and its allowed time window.

The isolated fixture uses the local pinned Git repository, the in-process
Soyuz v1 simulator, and deterministic mock inference. It creates no production
Queue work, remote task checkout, live inference request, GitHub publication,
or persistent service deployment. An Agentlab workerless smoke test is a
separate operation with its own approval.

## Before the run

- Confirm operator approval names the host and the allowed time window.
- Confirm the reviewed source is present in a local Agentlab checkout. If it
  must be staged, transfer only a locally verified Git bundle containing the
  reviewed commit; after checkout, record the full `git rev-parse HEAD` and
  confirm it matches that commit. Do not clone or resolve a remote task repo.
- Confirm `cargo` and `rustc` are available locally and all pinned Docker base
  images needed by the fixture are present. If a toolchain install or image
  pull is needed, obtain explicit operator approval for that exact action and
  pull only the approved immutable image digest. Never substitute a moving tag.
- Verify native host and Docker Engine architecture, plus Compose v2:

  ```sh
  uname -m
  docker info --format '{{.Architecture}}'
  docker compose version
  ```

- Continue only when both host and Engine report `aarch64` or `arm64`. Stop if
  either is AMD64, unknown, or using emulation. Do not start a service stack.
- Confirm no other run of the fixture is using its fixed local tags or
  Compose project name.

## Run all cases

From the repository root, preserve the test script's redacted summary in a
temporary file. Keep that file as the run evidence and do not copy prompts,
credentials, tokens, signing material, or TLS private keys into it.

```sh
summary_file="$(mktemp "${TMPDIR:-/tmp}/rusty-fossil-pi-arm64-summary.XXXXXX")"
GITHUB_STEP_SUMMARY="$summary_file" bash worker/pi/test/run-docker-pilot.sh
```

The script builds the local fixture images, runs the trusted-manifest
acceptance tests (which do not use Docker), and then starts the stack for the
six existing Phase 2C.2b real-Pi cases:

1. `real_pi_run_is_authorised_diffed_and_replayed_once`
2. `incomplete_pi_result_fails_closed_and_cleans_up`
3. `cancellation_stops_the_real_pi_worker_and_cleans_up`
4. `broker_outage_fails_closed_and_cleans_up`
5. `fixture_budget_exhaustion_fails_closed_and_cleans_up`
6. `denied_authorisation_never_claims_or_launches`

The first case also verifies the exact trusted diff, approved deterministic
validation, canonical Kirisame v1 manifest, run/claim/base/digest binding,
lost-ack recovery, one eligible intent, terminal callback replay, token
isolation, and cleanup. The other cases must leave zero eligible publication
intents. A green run does not establish a native workerless service smoke or
production Queue readiness.

## Evidence and teardown

Retain the redacted summary with:

- checked out commit SHA, `uname -m`, and Docker Engine architecture;
- Pi worker, broker, and mock-provider image IDs;
- pass/fail outcome of each named case and the trusted-manifest acceptance
  group;
- explicit Compose and generated-credential teardown result.

Confirm the fixture's exit status is zero and the summary reports successful
teardown. If interrupted, follow the scoped recovery steps in the
[Phase 2C.2b runbook](PHASE-2C.2B-NATIVE-ARM64-RUNBOOK.md), using only the
printed fixture instance ID and exact temporary credential directory. Do not
use Docker-wide prune commands.

The native checklist and redacted fixture summary are evidence for review.
They do not authorize deployment, Agentlab access, live inference, or a
Testacoda PR.

## Recorded native Agentlab run

The isolated fixture completed on 9 December 2026 at reviewed revision
`a4c1241dfc7729a48c717524ada9e89440d3f724`. The operator approved idle
Agentlab and explicitly stated that no separate time window applied. The host
and Docker Engine both reported `aarch64`; Docker Compose was `v5.6.1`.

The approved pinned base images were `node:26-bookworm-slim` at
`sha256:add5c17c14752c54d2f3d519ec46a3815684d41c33f198bcb09fb998f7dcbf68`,
`rust:1.89.0-bookworm` at
`sha256:948f9b08a66e7fe01b03a98ef1c7568292e07ec2e4fe90d88c07bb14563c84ff`,
and `debian:bookworm-slim` at
`sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e`.
The locally built fixture image IDs were:

- Pi worker: `sha256:e9350c1983f47bf9a12425d6b036a34ecf9723bc47f48f52e3011ddc681ae0aa`
- Test broker: `sha256:c56d0029c88a4b0e1481b309eb952a68257eb6dbc8640deae8aaebfc5bdd49b`
- Mock provider: `sha256:f392bc165cb9152171f39aa88225cd2b98bbbbbcb410ddba85f98afd61674b40b`

The trusted-manifest, validation, claim-fence, failure-gate, and intent-replay
acceptance group passed (5 passed, 0 failed). The exact one-file `README.md`
diff and approved deterministic validation passed. Duplicate publication
registration returned the same publication ID and retained one eligible
intent across callback replay. A simulated lost terminal-callback response
produced two requests but one canonical `completed` callback; the callback
outbox drained, and replay did not launch another container.

All six Docker cases passed:

1. `real_pi_run_is_authorised_diffed_and_replayed_once`
2. `incomplete_pi_result_fails_closed_and_cleans_up`
3. `cancellation_stops_the_real_pi_worker_and_cleans_up`
4. `broker_outage_fails_closed_and_cleans_up`
5. `fixture_budget_exhaustion_fails_closed_and_cleans_up`
6. `denied_authorisation_never_claims_or_launches`

Each negative case ended with zero eligible publication intents. Scoped
teardown passed: the fixture summary and post-run checks found no project
containers, project networks, or matching temporary credential directories;
run workspaces, run tokens, and generated credentials were removed. The
summary was redacted. No persistent service, production Queue, remote task
checkout, live inference, or GitHub publication was used. The workerless image
smoke, live preflight, and Testacoda canary remain separately approved steps.
