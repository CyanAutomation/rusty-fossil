# Workerless Compose release candidate 1.0.2

This directory is a self-contained, versioned Compose bundle. Copy this directory to the target host; it does not need the Rusty Fossil source tree, Rust or Node.js, or a local image build. The controller and supervisor use the same published runtime image pinned by OCI index digest in `compose.yaml`. The Pi worker digest and provenance are recorded in `bundle.lock.json`, but the worker is not pulled or started by this bundle.

## Host requirements

- Linux on AMD64 or ARM64 with a local Docker Engine and Docker Compose plugin. The Engine must expose memory, CPU quota, PID limits, and the default seccomp profile required by the supervisor.
- Bash, `curl`, and standard Unix utilities used by `fossil-release.sh`, including `awk` and `od` for bounded credential validation.
- One approved Soyuz HTTPS origin, the registered worker identity, and a credential file on the host with mode `0400` or `0600`.

SELinux-enforcing hosts are not validated by this release and are outside its supported host profile until the supervisor's Docker socket access is tested under the host policy. The bundle does not relabel the host Docker socket.

Queue intake starts paused, supervisor execution starts disabled, and optional Senku or Queue credentials are not part of bootstrap. The Docker socket is mounted into `fossil-supervisord` only. The host-only IPC token is created once at `~/secrets/fossil_supervisor_ipc_token` with mode `0400`; reruns reuse that file, and a missing token on an existing install must be restored instead of silently regenerated.

The bundle stores durable data under `~/.local/share/rusty-fossil/state` and runtime IPC files under `~/.local/share/rusty-fossil/run`. Set `RUSTY_FOSSIL_RELEASE_DATA_DIR` before running the helper to use another absolute data directory. The API is published on host loopback at port 8080 by default.

## Install and operate

Run the read-only preflight first. It reports all missing Soyuz inputs and host prerequisites without creating files or changing containers:

```sh
./fossil-release.sh preflight
```

Preflight reads the Soyuz credential without displaying it. The file must be valid UTF-8, no larger than 4096 bytes, contain a non-empty value after trimming edge whitespace, and have no whitespace within the resulting token. These checks match the runtime validator and reject unusable credentials before any image pull or container start.

Install using the three operator-provided values:

```sh
./fossil-release.sh install \
  --soyuz-endpoint https://soyuz.example.net \
  --worker-id worker-123 \
  --credential-file /absolute/path/to/soyuz-worker-token
```

Check service health separately from execution readiness:

```sh
./fossil-release.sh status
```

`/health` reports whether the runtime service is responding. `/ready` reports state and execution readiness; `executionReady:false`, `productionCodingExecutionReady:false`, and `queueIntakeActive:false` are expected for this workerless bootstrap.

Rerun `install` to reconcile the same release, or use `restart` for a service restart. Keep the current and prior bundle directories for compatible upgrades and rollback:

```sh
./fossil-release.sh upgrade --bundle /opt/rusty-fossil/bundles/v1.0.2
./fossil-release.sh rollback --bundle /opt/rusty-fossil/bundles/v1.0.1
```

Upgrade and rollback require identical `state-format` files. Back up the state directory before a release change. These commands never remove the durable state directory or generate a replacement IPC secret.

## Execution readiness

This candidate does not enable coding execution. Its runtime image is pinned to the multi-platform OCI index in `bundle.lock.json`, and its source pin trusts exactly the Git-capable Pi worker digest recorded there. The worker remains out of this workerless install. Docker Hub publication is provenance evidence, not execution approval. A separately approved native ARM64 Agentlab run must verify the bounded checkout, exact README edit, trusted validation, one completion, zero publication, and scoped cleanup before any later Testacoda workload is considered. See [the test evidence](../../../docs/COMPOSE-RELEASE-V1-TEST-EVIDENCE.md) and [Pi worker release pairing](../../../docs/PI-WORKER-RELEASE-TRUST.md).

The requested target is under ten minutes of hands-on setup, excluding image downloads. That time target has not been measured on a clean host.
