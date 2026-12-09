# Workerless Compose release v1.0.0 test evidence

Tested 9 December 2026. No Agentlab commissioning, production Queue intake, live inference, trusted-manifest change, or publication was performed.

## Image provenance

Both published images are multi-platform OCI indexes from source commit `bb32a4c9063a4f13e7f40e1a73271a0d417f231b` on `origin/main`:

| Image | Exact index digest | Publication evidence | Platforms |
| --- | --- | --- | --- |
| Runtime `cyanautomation/rusty-fossil` | `sha256:52f586d868a13a236060aa26f3b73455197a0b21a1fb1b1f5cd8f2c83e270fe4` | [publish workflow run](https://github.com/CyanAutomation/rusty-fossil/actions/runs/48261998047), [job](https://github.com/CyanAutomation/rusty-fossil/runs/148157928505), published 2026-12-09 08:34:09 UTC | `linux/amd64`, `linux/arm64` |
| Pi worker `cyanautomation/rusty-fossil-pi-worker` | `sha256:794776dcb1abbb93c05f9182baf187408217337cefbf9e497f4c85c31d5f0ddd` | [publish workflow run](https://github.com/CyanAutomation/rusty-fossil/actions/runs/48261998059), [job](https://github.com/CyanAutomation/rusty-fossil/runs/148158091122), published 2026-12-09 08:35:38 UTC | `linux/amd64`, `linux/arm64` |

The Pi publication job ran the locked `ws` 8.23.1 dependency check under `linux/arm64` QEMU. Exact registry references and provenance are also machine-readable in `deploy/compose/v1/bundle.lock.json`.

## Results

- **PASS:** `node --test deploy/compose-release.test.mjs` — 5 tests passed. Tests cover read-only reporting of all three missing operator inputs, digest-pinned workerless Compose config, paused Queue and disabled execution, Docker socket confinement, omission of optional credentials, endpoint validation, and install/rerun/status/restart/compatible-upgrade/rollback preservation of disposable state and the once-generated IPC token.
- **PASS:** `bash -n deploy/compose/v1/fossil-release.sh`.
- **PASS:** Docker Compose rendered the release configuration; no service has a `build` directive.
- **PASS:** Native ARM64 Docker Desktop daemon pulled both exact OCI indexes. `docker image inspect` reported `linux/arm64` for both the runtime and Pi worker images.
- **PASS:** The pinned runtime controller started natively on the ARM64 Docker Desktop daemon. `/health` returned `{"status":"ok"}`. `/ready` reported `ready:true`, `stateStoreReady:true`, `queueIntakeActive:false`, and `executionReady:false`.
- **FAIL / host limitation:** `fossil-supervisord` restarted with `DockerUnavailable` when connecting to the Docker Desktop Engine socket from inside the container. The daemon reported Linux, memory limit, CPU CFS period/quota, PID limit, and seccomp support, but the supervisor Docker connection did not pass on this Mac-hosted ARM64 daemon. A clean Linux ARM64 host run remains unverified.
- **Not validated:** SELinux-enforcing hosts are outside the bundle's supported profile until Docker socket access is tested under their host policy; the bundle does not relabel the socket.
- **PASS:** The exact Pi worker digest ran natively on ARM64 for metadata inspection with network disabled and a read-only root filesystem. It reported `architecture: arm64`, UID `65532`, workspace directory owner `65532:65532`, mode `0755`, and `git: missing`.
- **PASS:** The release helper's lifecycle operations were exercised against a temporary disposable Compose project. Rerun, restart, compatible upgrade (same image pins and `state-format`, version incremented to 1.0.1), and rollback retained the disposable state marker and the original IPC secret. A real host database migration was not attempted.

The current trusted worker gate accepts `ghcr.io/cyanautomation/rusty-fossil-pi-worker`; the published Pi digest is under `docker.io/cyanautomation/rusty-fossil-pi-worker`. The gate was not changed. Missing Git and the need for trusted Git metadata and per-run workspace ownership validation are separate execution-readiness blockers. Queue intake and execution therefore remain disabled.

## Clean-host ARM64 test procedure

Use a disposable Linux ARM64 host with a local Docker Engine. Do not point it at Agentlab without separate commissioning approval. Acquire this bundle directory as a small archive from the reviewed commit on a workstation and transfer it to the host; do not clone the source repository or build images on the host.

1. Verify `uname -m` reports `aarch64` or `arm64`, `docker info --format '{{.Architecture}}'` reports `aarch64` or `arm64`, and `docker compose version` succeeds.
2. Place the approved Soyuz worker credential at a protected absolute path and set mode `0400` or `0600`. Use only the approved Soyuz origin and worker identity.
3. Run `./fossil-release.sh preflight` before supplying inputs and confirm it lists `SOYUZ_API_ORIGIN`, `SOYUZ_WORKER_ID`, and `SOYUZ_WORKER_API_TOKEN_HOST_FILE`, with no host-file writes or container changes.
4. Run `install` with the three values from the README. Confirm Queue intake is paused, supervisor mode is disabled, the runtime pulls by digest, and `~/secrets/fossil_supervisor_ipc_token` exists with mode `0400`.
5. Run `status`; record `/health` separately from `/ready`. Confirm `queueIntakeActive:false` and `executionReady:false`. Investigate a restarting supervisor as a test failure; do not alter the trusted manifest to bypass repository or workspace checks.
6. Create a harmless marker under the configured state directory. Rerun install and `restart`; prepare a second bundle directory with the same `state-format` and compatible image pins, then run `upgrade --bundle`; run `rollback --bundle` with the saved prior bundle. Confirm the marker and IPC token are unchanged.
7. Save the daemon architecture, image inspect results, helper output, `/health`, `/ready`, container states, and lifecycle marker checks with the release review.

The desired hands-on setup time is below ten minutes after bundle and credential transfer, excluding image downloads. This timing has not yet been measured on a clean Linux ARM64 host.
