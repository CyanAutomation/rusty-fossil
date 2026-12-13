# Testacoda normal-runtime pilot

## Scope and authorization

This is a default-off, operator-owned execution profile for one bounded documentation edit in `CyanAutomation/testacoda`. It is not enabled by Queue data. The controller must be started with `RUSTY_FOSSIL_TESTACODA_PILOT=true`, and the supervisor must separately be configured with `FOSSIL_SUPERVISOR_EXECUTION_MODE=testacoda_pilot`. The profile rejects absent or false enablement, any repository other than the fixed Testacoda origin, any task other than the compiled-in README prompt, any publish mode other than `none`, and any launch whose fresh canonical Soyuz state does not authorize the same run, worker, claim and start fence.

The operator owns the repository, prompt, worker digest, model, gateway certificates and signing key through local runtime configuration. Queue descriptors remain data: they cannot choose a repository, image, prompt, model, or publication mode. The only permitted patch changes one existing sentence in `README.md` by replacing the plain `docs/metrics.md` reference with `[scan limits and methodology](docs/metrics.md)`. Trusted host validation compares the resulting README with the immutable base blob and requires that exact replacement, unchanged file mode, and no other tracked or untracked edits. Validation is deterministic and does not consume model output as permission to widen the patch.

The worker receives only the scoped run token, the broker CA and the read/write checkout. Soyuz/provider/GitHub/Cloudflare/Senku and Docker credentials stay outside the worker. Docker remains supervisor-only; checkout cleanup, prompt cleanup and token cleanup are confined to the unique per-run paths. Workerless startup and Queue defaults are unchanged. There is no publication capability in this profile.

## Normal-runtime integration

`crates/rusty-fossil/tests/testacoda_normal_runtime.rs` drives the normal `rusty-fossil` and `fossil-supervisord` binaries against fake Soyuz, a local mock inference service and a disposable Docker network. Production binaries are built without `test-support`; the mock broker is isolated test infrastructure. The test exercises authorization, claim fencing, immutable ref/commit resolution, profile and digest checks, workspace and prompt staging, token issuance, Docker start/recovery, trusted patch validation, terminal callback persistence, cleanup, and publication counters. Duplicate delivery is replayed while the same worker is active; it must not create a second launch.

The runner `worker/pi/test/run-normal-testacoda.sh` uses a unique Compose project, private temporary state and credentials, a short-lived local certificate, the unchanged trusted worker digest below, and a read-only clone pinned to the Testacoda `main` commit resolved at test start. It removes only the run-labeled worker, its own Compose project/network/images, and its exact temporary directory. It does not prune Docker state or touch other workspaces. No Testacoda write is performed.

Run from the repository root on a host with Docker Engine and registry pull access:

```sh
bash -n worker/pi/test/run-normal-testacoda.sh
node --test worker/pi/test/mock-provider.test.mjs
cargo check --workspace --locked
cargo test -p rusty-fossil --test testacoda_normal_runtime --locked --no-run
bash worker/pi/test/run-normal-testacoda.sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Results from the implementation checkout: shell syntax passed; mock-provider tests passed 4/4; workspace check passed; normal-runtime integration compiled; the isolated normal-runtime test passed (4 enabled policy tests and 3 explicitly run Docker tests); the complete workspace test suite passed (one pre-existing network-proxy case remains ignored by default); Clippy passed with warnings denied. The Docker engine reported local architecture `aarch64`. This establishes a local Docker integration result only, not an Agentlab or Raspberry Pi qualification.

## Released runtime and qualification pair

The trusted worker pin remains `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:830ff8c9b552c953d852ca428eab5cc00c124e6d2d2ad95ce2b65dde603ccb86`, built from source `b9814fbf29f47cd1d42127472bab17a8e6f54f48`. Main-branch [Pi worker publication run 22](https://github.com/CyanAutomation/rusty-fossil/actions/runs/49142365601) succeeded; this pilot continues to trust the existing pinned digest.

The runtime built from merged feature commit `cd9f92bc0d5d02d6490aca4e632048769d4edc4e` is `docker.io/cyanautomation/rusty-fossil@sha256:be5703ab855020e7d32b3d6a7453a31953b4afea54f0ed30cedd9c25168e293c`, the multi-platform OCI index published by [runtime publication run 92](https://github.com/CyanAutomation/rusty-fossil/actions/runs/49142365608). Agentlab pulled that digest and inspected it as `linux/arm64` with OCI source revision `cd9f92bc0d5d02d6490aca4e632048769d4edc4e`. The unchanged worker digest above was the Pi worker used for the qualification.

## ARM64 Agentlab qualification · 13 December 2026

The run used native Agentlab ARM64 (`aarch64`), Docker Engine 29.2.9 (`arm64`) and Compose 5.6.1. The source checkout was the merged commit above. SHA-256 for `/usr/local/bin/fossil-supervisord` extracted from the published runtime image was `8406b34f6542d998ced8113201d97662d102e8737ed03251f24d0d5b238351e6`.

Commands and results:

```sh
bash -n worker/pi/test/run-normal-testacoda.sh                         # PASS
CARGO_BUILD_JOBS=2 FOSSIL_SUPERVISORD_BIN=/home/pi/rf-agentlab-qualify-W06T4C/release-bin/fossil-supervisord bash worker/pi/test/run-normal-testacoda.sh
# PASS: standard target 4 passed, 3 Docker cases ignored by default
# PASS: explicit Docker target 3 passed, 0 failed
```

For this run, the disposable source copy's runner line was changed to accept `FOSSIL_SUPERVISORD_BIN`; this PR makes that optional override reusable. With the variable unset, the runner still uses the normal `target/debug/fossil-supervisord` default. The integration test spawned the released supervisor binary above and used the unchanged worker digest, fake Soyuz and mock inference. It verified the authorized exact README edit, trusted validation, one terminal completion, zero publication attempts, duplicate delivery without duplicate launch, and fail-closed disabled-supervisor, wrong-digest, other-repository, and stale/denied-claim cases. Compose's fake broker used the test-only `test-support` feature; that binary was confined to the test network and was not part of or published with the runtime image.

A separate smoke started the released controller image with no credentials or Docker socket on an internal-only network, read-only root filesystem and resource limits. Logs reported diagnostics-only operation and `queue_intake="paused"`; `/health` returned `{"status":"ok"}` and `/ready` returned `ready=true`, `executionReady=false`. The controller image did not receive a task in this smoke. Its container and network were removed.

The first harness attempt failed during linking because `/tmp` was a full 1.9 GiB tmpfs. The harness's scoped resources were cleaned; the retry moved only the test checkout to Agentlab's root filesystem and passed. The pre-existing `/tmp` cache and unrelated stopped containers were left untouched. Successful-run checks found no run-labeled containers or networks and no remaining `target/normal-testacoda-*` directory. The exact temporary checkout and controller smoke resources were removed.

## Remaining qualification gaps

The task-lifecycle test ran the coordinator integration harness built from the merged source; the published `rusty-fossil` controller binary received only the disabled diagnostics smoke above. No persistent deployment, controller/worker process-restart recovery, or live Queue/Soyuz intake was tested. No live inference/provider call, Testacoda GitHub write, publication, or deployment occurred. Cloudflare One egress enforcement and direct-route denial, deployed Docker socket and UID/GID boundaries, and production credential provisioning remain unverified. Do not enable this profile on a host or perform a real Testacoda task until those operational boundaries have separate review and approval.
