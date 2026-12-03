# Phase 2C-A Pi worker operations

## Status

**Phase 2C-A.3 status: PARTIALLY IMPLEMENTED.** The current branch does not activate Pi execution or demonstrate a live canary.

Phase 2C.2's local workload guard records a trusted `workloadKind` on the durable descriptor. Queue input selects `PiCodingV1`; the current supervisor rejects that workload before Docker creation and does not fall back to synthetic success. The controller also keeps controlled Queue intake paused while Pi remains unsupported, and its coordinator retries a new Pi delivery before observing or claiming the run. Only the test-support build exposes explicit synthetic selection for integration tests. This guard is not a Pi execution implementation; do not enable Queue intake on the assumption that it is.

The branch contains a Pi 1.6.0 worker wrapper, a locked runtime dependency graph, a fixed multi-architecture Node base digest, and a Rust JSONL event classifier. The worker reads a fixed-path prompt file and has a fixed OpenAI-compatible provider definition for `https://fossil-gateway:8787/v1`. It requires a bounded read-only run token at `/run/fossil/gateway-token` and a trusted broker CA certificate at `/run/fossil/gateway-ca.pem`; it writes transient Pi configuration under `/tmp/pi-agent`. The wrapper forwards only the Pi child stdout bytes and writes a final `RUSTY_FOSSIL_PI_STREAM_V1 <bytes> <sha256>` seal on its own stderr after child closure. The supervisor compares that seal with the complete bounded Docker stdout log stream; missing, duplicate, trailing or mismatched seals cannot produce a successful Pi outcome. Durable completion classification also checks workload kind, zero exit, Pi truncation state and any stop intent. The `fossil-gateway` crate implements a run-fenced HMAC token verifier, a fixed Cloudflare universal compatibility endpoint, TLS for worker-to-broker and broker-to-provider traffic, redirect refusal, timeouts, bounded transport bodies and metadata-only gateway log collection. Its durable ledger records request and log correlation plus observed Cloudflare cost estimates. It imposes no per-run cost, request-count, request-rate, or inference-token budget and strips `max_tokens` and `max_completion_tokens` supplied by the worker client. `/v1/cost` exposes the estimate and pending log count, and the coordinator can durably enqueue the Soyuz cost-per-PR event. The supervisor does not yet retrieve or enqueue it. The crate requires a private state directory and database, and reads secret files without following symlinks. `docker-compose.pi.yml` adds a dormant `pi-pilot` broker profile on an internal worker network and the supervisor egress network. The supervisor does not mint tokens, attach workers to that network, or stage prompts; no worker can use this broker through the supervisor path. Cloudflare logging and retention remain operator policy. No live model request was made. SQLite/outbox can persist Pi-specific result classes with a stable callback identity. CI tests the wrapper and builds the AMD64/ARM64 worker image with SBOM and provenance attestations. SQLite schema v8 persists the `PiCodingV1` workload/version, immutable image/profile identity, effective policy/deadline and opaque workspace identity. `fossil-workspace` provides an exact pilot repository allowlist, bounded branch/ref and tree validation, hostname-restricted HTTPS Git transport, commit verification and private per-run checkout/cleanup. It has not been used for a remote fetch and is not wired into the supervisor. The supervisor still rejects Pi image creation, so the parser/result path is not reachable from a live Pi container.

This is still not an operational coding runtime. The supervisor accepts only its synthetic workload when that workload is selected explicitly by trusted local code. Queue-derived descriptors select Pi, which the supervisor rejects because it does not call the repository library, mount a repository, provide Pi configuration, contact a gateway, or persist Pi event counters. The durable Pi record is not permission to launch; do not launch the image as an execution fallback.

## Running the Docker Compose stack as `pi`

The root [`docker-compose.yml`](../docker-compose.yml) maps both containers to operator-configured numeric UID/GID values; the supervisor alone gets the Docker socket and its required group. The controller has no Docker socket mount, Docker group, or supervisor secret mount, and runs on an internal Compose network. Diagnostics are published on host loopback only. Compose-managed restart policies let Docker Engine bring the containers back after a daemon restart.

Both services may share a host UID and SQLite directory. The container split hides the Docker socket mount and credentials from the controller container, but it does not create a separate Unix security principal. Keep Docker Engine, SSH, supervisor IPC and administration endpoints out of Cloudflare routes. Verify daemon listeners and socket permissions on the target host. The intended outbound path is a per-host `cloudflared` container with explicit approved service/port mappings and Cloudflare One Gateway policy; Rusty-Fossil does not implement host firewall rules. The current Compose egress bridges permit direct outbound access and do not yet enforce that path. See [ADR 0015](DECISIONS/0015-cloudflared-egress-path.md).

For each target host, configure `.env` from [`.env.example`](../.env.example) with operator-approved service UID/GID values and the Docker socket's numeric group. Recheck those values and confirm `DOCKER_SOCKET_PATH` matches the intended socket before deployment. Create the state/runtime directories with the dedicated service identity and mode 0700. Put the authorized Soyuz worker token and a generated 32–256 byte visible-ASCII IPC token in `secrets/`, owned by that identity with mode 0400. Keep these files out of source control.

For synthetic supervisor lifecycle validation, set `FOSSIL_SUPERVISOR_EXECUTION_MODE=synthetic`, set `FOSSIL_SUPERVISOR_IMAGE` to the fixed trusted GHCR synthetic-worker repository with a published SHA-256 digest, and pull that exact image before startup; the supervisor never pulls it. The default `disabled` mode starts the service stack without a worker image and rejects launches. Validate and start the containers with:

```sh
docker compose config --quiet
docker compose pull rusty-fossil fossil-supervisord
# Replace the placeholder with the digest configured in .env.
docker pull ghcr.io/cyanautomation/rusty-fossil-synthetic-worker@sha256:REPLACE_WITH_64_HEX_DIGEST
docker compose up -d --no-build
docker compose ps
curl --fail http://127.0.0.1:8080/health
curl --fail http://127.0.0.1:8080/ready
docker compose logs -f rusty-fossil fossil-supervisord
```

For normal stop/restart recovery, use `docker compose stop -t 90 fossil-supervisord` and `docker compose up -d fossil-supervisord`. `docker compose down` removes this project's containers and network but preserves the bind-mounted state and secret files. If upgrading from the previous Compose definition, back up the existing named `rusty-fossil-state` volume before switching to the bind-mounted state path; inspect and verify the copied SQLite database before retiring that volume.

## Update and rollback

Pin each controller/supervisor deployment to the published Docker Hub manifest digest in `RUSTY_FOSSIL_IMAGE` and keep the previous digest for rollback. Before an upgrade, stop both containers and back up the entire state directory. To roll back the binaries, set `RUSTY_FOSSIL_IMAGE` in `.env` to the previous digest, run `docker compose pull rusty-fossil fossil-supervisord`, then `docker compose up -d --no-build`. Preserve the current state and secrets. SQLite migrations are forward-only; only restore an older state backup when no run is active and the prior binaries and database backup are a matching pair. Never use `docker compose down -v` or Docker-wide prune commands for rollback.

The supervisor's default bridge allows outbound connectivity and does not provide destination filtering. The disposable synthetic workers currently receive `network_mode: none`. Do not treat Compose bridge membership or an ordinary published-application Tunnel route as outbound filtering. Before coding workloads start, route repository-preparation, controller, supervisor, and broker traffic through their approved Cloudflare service/port mappings; the Pi worker must reach only the broker. Verify direct and unmapped traffic is denied by the configured Cloudflare One egress path, then complete the Pi launch, repository preparation, broker, and recovery tests.

When durable prompt delivery is integrated, stage the canonical descriptor prompt as an atomically created per-run file under the private workspace root before any Docker create/start request. The file must be bounded, complete, read-only, readable by container UID `65532` (normally mode `0444` inside a parent directory private to `pi`), and mounted read-only at `/run/fossil/task-prompt.txt`. Persist the payload identity before Docker side effects, never put the prompt in environment, labels or command arguments, and never rewrite or replay it into a second container after ambiguous launch state. The wrapper's file reader alone does not implement these lifecycle guarantees.

## Local checks

Run the focused checks from the repository root:

```sh
node --test worker/pi/worker.test.mjs
cargo test -p fossil-supervisor --lib pi_events --locked
cargo test -p fossil-workspace --locked
```

The default workspace-preparation tests are Docker-free and do not use network sockets. The optional live CONNECT-proxy test is ignored by default because some test environments prohibit loopback binding; run it explicitly only in a network-enabled environment with loopback access.

The multi-platform image build is:

```sh
docker buildx build \
  --platform linux/amd64,linux/arm64 \
  --file worker/pi/Dockerfile.pi-worker \
  --output type=oci,dest=/tmp/pi-worker.oci \
  .
```

The build uses the digest-pinned Node 26 Bookworm slim image and Pi 1.6.0 lockfile. It runs `pi --version` during image construction. Dependency lifecycle scripts are disabled. CI also emits SBOM and provenance attestations. Do not treat a successful cross-architecture build as a Raspberry Pi runtime test.

## Pi worker image release and security updates

Pi 1.6.0 pins vulnerable transitive versions of `cross-spawn` and `minimatch`. The root npm manifest temporarily overrides them to `7.1.2` and `11.0.8` respectively (with `@isaacs/nonrecursive-glob-match` locked to `1.1.0`). This addresses GHSA-ghv9-86vm-4v8m, GHSA-cf2h-pxjq-68xw, GHSA-c859-jr93-m5j4 and GHSA-hqmv-qgp3-jx75 without downgrading Pi or weakening the audit. Review and remove these overrides when a separately reviewed Pi upgrade pins fixed versions; update the regression assertions together with the reviewed lockfile. CI must validate a clean install and the fresh audit before release.

The [Pi worker release workflow](../.github/workflows/publish-pi-worker.yml) is separate from the controller/supervisor/broker image workflow. Every push to `main`, or manual dispatch on `main`, audits the production npm lockfile (high/critical findings or audit errors fail the job), installs locked dependencies with lifecycle scripts disabled, and runs the worker and release-policy tests before accessing registry credentials. Manual dispatch from any other ref fails explicitly before checkout or registry access. Pull requests run the npm audit and the existing multi-platform build without publication. Structural YAML contract tests exercise reordered jobs and negative credential, branch and audit-policy fixtures. Do not bypass a failed audit; resolve or explicitly review the advisory before releasing.

Provision the Docker Hub repository `cyanautomation/rusty-fossil-pi-worker` with the intended visibility and push access for the existing GitHub Actions `docker` environment's `DOCKERHUB_USERNAME` variable and `DOCKERHUB_TOKEN` secret. Do not put registry credentials in the worker. The release publishes AMD64 and ARM64 with SBOM and provenance, tagged `sha-<full-commit-sha>` only (no floating latest tag). It pulls and checks the actual installed `ws` version against the lockfile for both architectures using the published manifest digest, without network access inside the test container. Use only a digest from a successful workflow; a failed post-push smoke check may leave a tag in the registry, which is not an approved release.

For Agentlab, copy the verified manifest digest from the workflow summary and run this offline-runtime smoke check before any later enablement:

```sh
# Set the actual verified manifest digest (not the commit SHA).
image=cyanautomation/rusty-fossil-pi-worker@sha256:REPLACE_WITH_64_HEX_DIGEST
docker pull --platform linux/arm64 "$image"
docker run --rm --platform linux/arm64 --network none --read-only \
  --cap-drop ALL --security-opt no-new-privileges --entrypoint node "$image" \
  -p "require('/opt/pi/node_modules/ws/package.json').version"
```

Compare the printed version with the release's lockfile and audit outcome (PR #42 updated `ws` to 8.23.1). Record the release commit, manifest digest, ARM64 smoke result and the prior approved digest. The supervisor does not pull worker images; pre-pull only the approved digest. The current supervisor rejects Pi execution, so do **not** set its synthetic image to this Pi image, start a coding container manually, enable Queue intake, or change the dormant broker profile. Publication and this dependency-inspection smoke check are not a live coding canary.

Once the separately reviewed Pi runtime and image allowlist exist, pause new intake, reconcile or drain active runs and recovery state, and select the approved immutable worker digest through that reviewed configuration. Preserve the previous digest for rollback (only use a security-approved prior image; otherwise keep execution disabled). Verify the configured digest and a Soyuz-authorised disposable-repository canary before resuming intake. Never retag a vulnerable image as an approved rollback or mutate an in-flight run's image identity.

## Enablement gates

The `docker-compose.pi.yml` overlay is configuration scaffolding for a future broker integration. Do not start `fossil-gateway-broker` from the `pi-pilot` profile as a usable worker service: the supervisor has no token issuer or revocation path, it does not attach workers to `pi_worker_internal`, and no tested per-host Cloudflare egress mapping or worker egress policy is in place. A later deployment also needs an operator-provisioned dedicated gateway UID/GID, its private mode-0700 state directory, mode-0400 credential, signing-key, and TLS private-key files owned by that identity, and a certificate whose SAN matches `fossil-gateway`. Mount the certificate's CA into each Pi worker at `/run/fossil/gateway-ca.pem`; the wrapper passes that path as `NODE_EXTRA_CA_CERTS`, so Node verifies the broker certificate. Compose-profile rendering tests validate declared secret references and network membership; they do not validate certificate contents, Cloudflare routes/policies, or actual container egress.

Before connecting the image to the supervisor, implement and review all of these:

1. Extend the schema v8 Pi launch identity into an executable supervisor profile. The synthetic path must keep its existing resource policy and recovery behavior.
2. An explicit Pi image digest allowlist and a separately bounded Pi resource profile. Inspect image, labels, workload version, workspace identity, and the effective security profile before start and during recovery.
3. Host-side preparation of the exact Soyuz-authorized descriptor. Restrict the pilot to an approved HTTPS repository, resolve the ref to a commit, disable submodules and Git LFS, reject unsafe redirects and local/private destinations, and bind only a per-run workspace.
4. Separate repository-preparation egress from Pi worker egress. Repository preparation may reach only its approved HTTPS Git origin. The Pi worker may reach only the broker. Configure the per-host `cloudflared` connector and Cloudflare One egress routes/policies with explicit destination service and port mappings. Route the actual service traffic through that path; ordinary Tunnel application routes alone do not filter server-initiated requests. Verify metadata, Docker Engine, other host services, private destinations, unmapped services, and IPv4/IPv6 bypasses are denied. Host firewall implementation is outside this project's scope.
5. Complete the broker integration: supervisor token issuance/revocation, worker network attachment, and verified host/Tunnel and worker network policy remain open. The broker records observed Cloudflare cost estimates for Soyuz cost-per-PR reporting; it imposes no spending, request-count, rate, or inference-token limits. The authenticated report endpoint and durable, idempotent coordinator enqueue method exist; supervisor retrieval and invocation remain open. Cloudflare logging and retention remain operator policy. Keep the reusable Cloudflare gateway credential in the broker; the worker token is visible to Pi's shell tools and must be scoped to one run. Do not pass reusable provider, GitHub, Soyuz, Cloudflare or Senku credentials into a shell-capable worker.
6. Bounded JSONL capture integrated into durable outcomes and the existing callback outbox. Missing, truncated, malformed, aborted, provider-error, timed-out or ambiguous output must not become success.
7. Cancellation, timeout, restart reconciliation, slot retention, cleanup, and callback replay tests for the Pi workload type.
8. Verify the per-host Cloudflare egress routes and service/port mappings, confirm no direct-route fallback, then review host capacity and worker resource limits. Record memory under an actual Pi run before setting production-like limits.

Production Queue polling, Senku inference and publication remain out of scope. There is no push token or publication path in this worker.

## Current ARM64 host disposition

The 2026-11-26 read-only ARM64 preflight and the 2026-11-27 Agentlab/Cloudflare checks are recorded in [Agentlab validation](AGENTLAB-VALIDATION.md), [host compatibility](ARM64-HOST-COMPATIBILITY.md), and [host validation](ARM64-HOST-VALIDATION.md). The operator confirmed the observed Docker TCP listener is expected; no reachability test was made. The Cloudflare default gateway has logging enabled and zero data retention disabled. No Rusty-Fossil image or container was created. Per-host egress mappings, Cloudflare policies, the deployed Compose socket boundary, approved data handling, worker egress, repository preparation, and the full software lifecycle remain unverified.
