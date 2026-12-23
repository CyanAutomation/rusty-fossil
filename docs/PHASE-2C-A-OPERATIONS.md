# Phase 2C-A Pi worker operations

## Status

**Phase 2C-A status: DEFAULT-OFF TESTACODA PILOT IMPLEMENTED; operational qualification remains open.** The normal `rusty-fossil` and `fossil-supervisord` binaries support an explicit operator-owned profile for one immutable Testacoda checkout and one exact README link replacement. The profile requires both `RUSTY_FOSSIL_TESTACODA_PILOT=true` and `FOSSIL_SUPERVISOR_EXECUTION_MODE=testacoda_pilot`; both defaults remain off. Queue defaults are unchanged and Queue payloads cannot choose a repository, worker image, prompt, model, or publication mode. Soyuz still owns the claim/start authority.

The profile calls `fossil-workspace` to resolve and prepare the trusted repository, stages the fixed prompt and a run-fenced broker token before Docker side effects, attaches the worker to the broker-only network, and uses the existing Pi stream seal and terminal persistence. Trusted host validation permits only this same-line README change: replacing `docs/metrics.md` with `[docs/metrics.md](docs/metrics.md)`. Duplicate Queue delivery cannot start a second launch. The isolated integration uses normal runtime binaries, fake Soyuz and mock inference, and reports one terminal completion, zero publication, and cleanup scoped to its unique test. Commands and results are in the [pilot record](TESTACODA-NORMAL-RUNTIME-PILOT.md).

The local test does not establish released-runtime task dispatch, deployed host egress, a live Cloudflare request, or an Agentlab run. The #81 runtime and worker are published and their ARM64 images were pulled and inspected, but the successful local lifecycle suite dispatched through the source-built test-support coordinator and DockerSupervisor. Keep the profile off on operational hosts until released-runtime task execution and host egress/security gates have separate evidence and review.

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

Compare the printed version with the release's lockfile and audit outcome (PR #42 updated `ws` to 8.23.1). Record the release commit, manifest digest, ARM64 smoke result and the prior approved digest. The supervisor does not pull worker images; pre-pull only the approved digest. This smoke check is a release artifact inspection only and does not qualify the Testacoda feature. Do not repoint the synthetic image or enable Queue intake. The profile remains disabled unless its dedicated operator flag and supervisor mode are both explicitly set. Publication and this dependency-inspection smoke check are not a live coding canary.

Once the separately reviewed Pi runtime and image allowlist exist, pause new intake, reconcile or drain active runs and recovery state, and select the approved immutable worker digest through that reviewed configuration. Preserve the previous digest for rollback (only use a security-approved prior image; otherwise keep execution disabled). Verify the configured digest and a Soyuz-authorised disposable-repository canary before resuming intake. Never retag a vulnerable image as an approved rollback or mutate an in-flight run's image identity.

## Enablement gates

The profile integration is complete for this one bounded task, but remains unqualified for operational hosts. The root `docker-compose.pi.yml` broker profile and normal runtime credential mounts require target-host review. The local Docker test proves the broker-only worker network topology only inside its isolated mock project; it does not validate the target's Cloudflare paths or host listener exposure.

Remaining gates before a real ARM64 exercise:

1. The published #81 runtime `cyanautomation/rusty-fossil@sha256:d6471fd605284beb4138ce914f7f4fef15438e4a6714530d9510c2bfdd22bf01` and worker `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597` were pulled and inspected as ARM64. The native local Git fixture suite passed with the exact worker. It did not run the coding task through the published runtime/supervisor pair; keep that as an explicit blocker before calling the pair qualified or requesting an Agentlab run.
2. Obtain separate approval for the ARM64 Agentlab run, then capture exact runtime/worker digests, source/release identity, startup, immutable checkout, recovery behavior and cleanup evidence.
3. Verify the deployed Docker socket, service UID/GID, private files, broker CA and host service boundaries. Route intended outbound traffic through the approved Cloudflare One service/port mappings and demonstrate denial of direct, unmapped, private, metadata, host and IPv4/IPv6 bypass destinations.
4. Review operational Cloudflare logging/retention policy, worker resource and runtime limits, and drain/maintenance behavior before any broader duration or workload is considered.

The broker exposes observed cost estimates but enforces no spending, request-count, request-rate or inference-token ceiling. Its report-to-Soyuz runtime retrieval is not part of this pilot. The reusable provider credential remains broker-only; the run-scoped worker token is visible to Pi shell tools. Never pass reusable provider, GitHub, Soyuz, Cloudflare or Senku credentials into the worker.

Production Queue polling, Senku inference and publication remain out of scope. There is no push token or publication path in this worker.

## Current ARM64 host disposition

The 2026-11-26 read-only ARM64 preflight and the 2026-11-27 Agentlab/Cloudflare checks are recorded in [Agentlab validation](AGENTLAB-VALIDATION.md), [host compatibility](ARM64-HOST-COMPATIBILITY.md), and [host validation](ARM64-HOST-VALIDATION.md). The operator confirmed the observed Docker TCP listener is expected; no reachability test was made. The Cloudflare default gateway has logging enabled and zero data retention disabled. No Rusty-Fossil image or container was created. Per-host egress mappings, Cloudflare policies, the deployed Compose socket boundary, approved data handling, worker egress, repository preparation, and the full software lifecycle remain unverified.
