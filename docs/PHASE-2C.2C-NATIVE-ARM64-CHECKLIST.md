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
  images needed by the fixture are already present. Stop if a prerequisite is
  missing; do not install toolchains or pull images as part of this run.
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
