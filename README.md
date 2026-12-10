# Rusty-Fossil

Rusty-Fossil is the host-side controller foundation for disposable repository workers. **Soyuz is the only run-control authority**: it accepts submissions, assigns canonical run IDs, owns lifecycle and cancellation state, and publishes Cloudflare Queue messages. Rusty-Fossil has no submission endpoint or local-run fallback.

Phase 2A.1 and 2A-S provide independent durable reconciliation, callback-outbox headroom, observable Queue failures, and an optional contract-validated Senku advisory client. Phase 2B adds an authenticated supervisor process, durable single-container Docker lifecycle, bounded security profile, and a fixed synthetic worker. Phase 2B.1 hardens outbox capacity, adds coordinator-to-supervisor process integration and restart coverage, and builds both controller and supervisor for Linux AMD64 and ARM64. Senku remains advisory and Soyuz remains the sole run authority. The controller now runs recovery/callback replay when Soyuz is configured. Queue-derived descriptors select `PiCodingV1` through trusted local policy; Queue payloads cannot select the synthetic workload. The supervisor rejects Pi until its execution path is integrated, so the controller does not turn normal coding tasks into synthetic success. Even when controlled Queue mode is configured, the controller keeps intake paused until Pi support is present.

Phase 2C-A adds a pinned Pi 1.6.0 worker image and bounded prompt wrapper. The wrapper reads a fixed-path, read-only payload file (maximum 32 KiB), but the supervisor does not yet stage or mount it. The Rust Pi event parser and terminal callback classifier are implemented, but Pi launch validation still rejects `PiCodingV1` before Docker create. Schema v8 persists Pi identity and repository metadata; `fossil-workspace` implements a restricted pilot checkout library, but neither is wired into the controller or supervisor. The standalone `fossil-gateway` broker records run-fenced request identities and Cloudflare log IDs, then exposes observed estimated cost through an authenticated cost-report endpoint. It imposes no per-run spending, request-count, or rate ceiling and strips the worker client's output-token ceiling before forwarding; provider/model limits still apply. Cost reporting is telemetry for Soyuz's cost-per-PR accounting, not a request-admission policy. The coordinator has a durable, idempotent progress-event enqueue method; no supervisor runtime currently fetches the report or invokes it. Fixed route/model authorization and transport/request safety checks remain. Cloudflare's reported cost is an estimate, and log availability may lag a request. The connected default gateway was read-only inspected: request logging is enabled, zero data retention is disabled, and no gateway spend rule is configured; no prompt or repository content was sent. The supervisor still rejects Pi launches, and no coding runtime is enabled.

The Phase 2C.2 workload-selection guard persists a trusted local `workloadKind` with each execution descriptor. Queue descriptors default to `PiCodingV1`; legacy descriptors without the field deserialize to Pi so they cannot silently resume as synthetic work. Synthetic execution requires an explicit local selector used by isolated integration tests. The supervisor rejects unsupported Pi runs before container creation and marks a persisted workload/profile mismatch for manual review. This closes the synthetic-success fallback; it does not complete Phase 2C.2a or enable Queue execution.

The Compose stack runs the controller and supervisor with operator-configured numeric service IDs; only `fossil-supervisord` receives Docker Engine access. The controller is on an internal network and publishes diagnostics only on host loopback. This is a proposed process boundary, not proof of host-level account separation or Engine isolation. A generalized Raspberry Pi host profile and read-only preflight are recorded in [ARM64 host compatibility](docs/ARM64-HOST-COMPATIBILITY.md) and [ARM64 host validation](docs/ARM64-HOST-VALIDATION.md); they do not establish a successful coding workload.

The versioned workerless Compose release bundle is in [`deploy/compose/v1`](deploy/compose/v1/README.md). It installs published digest-pinned images without a target-host source checkout, language toolchain, or build. Native ARM64 results, clean-host test steps, exact digest provenance, and the v1.0.0 execution blockers are recorded in [Compose release test evidence](docs/COMPOSE-RELEASE-V1-TEST-EVIDENCE.md). The [Pi worker image trust policy](docs/PI-WORKER-RELEASE-TRUST.md) explains the Docker Hub approval in source and how to keep it paired with a future runtime release.

The intended deployment runs one operator-managed `cloudflared` container per host. Approved outbound service and port mappings are configured through Cloudflare, and host traffic must be routed through Cloudflare One egress policies; ordinary Tunnel hostname-to-origin routes do not filter server-initiated API calls. Rusty-Fossil will not implement host operating-system firewall rules. Never map Docker Engine, SSH, supervisor IPC, or administration interfaces. Keep Pi worker egress limited to the local broker. See [ADR 0015](docs/DECISIONS/0015-cloudflared-egress-path.md) for the required routing and verification model.

## Workspace

- `crates/fossil-core` — canonical IDs, normalized Soyuz request schema, Queue parsing, and local lifecycle rules.
- `crates/fossil-queue` — Cloudflare HTTP pull, ack/retry, response bounds, backoff, shutdown handling, and transport counters.
- `crates/fossil-soyuz` — worker API client, claim/start/canonical proofs, callback requests, and bounded error classification.
- `crates/fossil-storage` — SQLite migrations, private local state, durable descriptors and intents, one-slot reservation, recovery, and callback outbox.
- `crates/fossil-senku` — versioned profile inputs, bounded authenticated transport, additive response-envelope parsing with strict profile-answer validation, evidence redaction, request-failure context, and advisory metrics.
- `crates/fossil-supervisor` — proof-gated Docker supervisor, restricted Unix IPC, crash recovery, and the `fossil-supervisord` service binary.
- `crates/fossil-workspace` — isolated, allowlisted Git repository preparation policy and bounded HTTPS fetch/checkout (library only; not supervisor-integrated).
- `crates/fossil-gateway` — bounded Cloudflare AI Gateway broker with run-fenced tokens (prototype; not supervisor-integrated).
- `crates/fossil-synthetic-worker` — six fixed synthetic scenarios for lifecycle tests; no shell or prompt interpretation.
- `crates/rusty-fossil` — controller configuration, authorization coordinator, opt-in supervisor handoff, read-only diagnostics, and callback replay logic.
- `docs/` — contracts, architecture, compatibility evidence, decisions, and follow-on plan.

## Authorization path

```mermaid
sequenceDiagram
    participant Q as Cloudflare Queue
    participant C as Rusty-Fossil coordinator
    participant DB as Local SQLite
    participant S as Soyuz
    participant IPC as Private Unix socket
    participant X as fossil-supervisord
    participant D as Docker Engine
    Q->>C: pull one leased message
    C->>C: decode base64 and validate full contract-v1 request
    C->>DB: persist observed run, descriptor and intake slot
    C->>S: GET canonical run
    C->>DB: persist claim intent and stable claim callback ID
    C->>S: POST claim with worker ID and fence
    S-->>C: accepted claim, or reconcile canonical owner/fence
    C->>DB: persist claim proof and stable started callback ID
    C->>S: POST started
    S-->>C: start accepted
    C->>DB: persist start proof
    C->>S: final canonical authorization check
    C->>DB: confirm durable proof against the reserved slot
    C->>IPC: authenticated runId request, only when explicitly configured
    IPC->>X: no image, command, prompt, or arbitrary Docker options
    X->>DB: reload persisted descriptor, proof, fence, and reserved slot
    X->>S: recheck current run and cancellation state
    X->>DB: persist launch intent before Docker side effects
    X->>D: create exact fixed-profile synthetic container only for explicit synthetic selection
    X->>S: recheck immediately before new container start
    X->>D: monitor, stop if needed, inspect, and remove exact container
    X->>DB: persist result and terminal callback before cleanup release
    C->>Q: ack after supervisor has durably accepted the handoff
    Note over C,Q: Queue intake stays paused unless a separate controlled Queue is configured.
```

The canonical run UUID is the deduplication key. Queue message and lease IDs are transport identities only. The database retains the complete normalized request, claim/start IDs, and recovery state needed for restart reconciliation; SQLite files and their directory are restricted to the service account. Terminal callback intents are stored with local terminal transitions in one transaction.

`RecoveryManager` can reconcile durable runs at startup and periodically without a Queue lease. The Docker supervisor separately scans durable container launch rows and reattaches only to a matching container. It reuses persisted IDs, re-reads canonical Soyuz state, and never creates a replacement after ambiguous Docker history. Intake pauses while local recovery state is unresolved, while callback replay remains independent of the execution slot. SQLite reserves one outbox entry transactionally for a mandatory terminal callback: optional events, including heartbeats, are suppressed at 999 outstanding rows, and an authorized active launch may use the reserved slot for its stable terminal callback.

The Senku client supports `task_admission_v1`, `kaseki_context_routing_v1`, `validation_recovery_v1`, `kaseki_goal_check_v1`, and `kaseki_run_evaluation_v1`. Inputs are bounded and redacted, and responses are checked against the selected profile. Only task admission has a coordinator seam; no Senku answer authorizes a claim, start, retry, or execution.

## Build and local diagnostics

Requirements: Rust stable (minimum 1.89). Docker builds both `rusty-fossil` and `fossil-supervisord`; only the separate supervisor process receives Docker socket access. See the [Phase 2B operations guide](docs/PHASE-2B-OPERATIONS.md) before configuring it.

```sh
cargo build --workspace --release --locked
cargo run -p rusty-fossil
```

The service binds to `127.0.0.1:8080` by default and creates `./state/fossil.sqlite3`.

- `GET /docs/` serves the hand-built API reference; `/docs` redirects there.
- `GET /openapi.json` serves the OpenAPI 3.1.1 contract used by the page. The page renderer is written in TypeScript and compiled to a checked-in static asset without a runtime UI dependency.
- `GET /health` reports process liveness.
- `GET /ready` reports service readiness, configuration, local state, Queue probe, recovery backlog, handoff readiness, supervisor probe state, synthetic execution availability, and production coding readiness. It returns 200 when the state store is usable and no recovery backlog is unresolved; `executionReady` remains false while Queue intake or workload support is unavailable.
- `GET /metrics` reports read-only diagnostics, separate `fossil_service_ready` and `fossil_execution_ready` gauges, callback backlog, recovery outcomes, intake blocking, local slot availability, Docker-supervisor probe state, synthetic execution availability, and production coding readiness. Senku is optional and advisory; its metrics are not yet exported by this service endpoint.

There are no `POST /runs`, `POST /execute`, retry, claim, or start routes. The supervisor IPC accepts only a canonical run ID, authenticates a private token, reloads the persisted handoff, and revalidates Soyuz. Queue intake remains paused unless an isolated controlled-Queue configuration is selected and the supervisor supports Pi. Queue work selects Pi and is rejected by the current supervisor until the actual Pi path is integrated. Synthetic execution is available only through the test-support build for isolated integration tests. Senku remains optional and advisory.

## Docker Compose deployment

The root [`docker-compose.yml`](docker-compose.yml) is the supported host process layout. It starts the controller and `fossil-supervisord` as containers managed by Docker Engine restart policies. Both use operator-configured host UID/GID values; only the supervisor gets the Docker socket and its required numeric group. The controller receives no supervisor credential or Engine socket. This is process-level confinement and does not create a separate host security principal. Access to a rootful Docker daemon is host-level authority; prefer a dedicated supervisor identity and verify the socket and daemon listeners before deployment.

Set the service UID/GID and Docker group values for the target host, then prepare private state and secret directories before starting Compose:

```sh
cp .env.example .env
# Set the operator-approved host account before using these values.
FOSSIL_SERVICE_USER=replace-with-approved-account
FOSSIL_UID="$(id -u "$FOSSIL_SERVICE_USER")"
FOSSIL_GID="$(id -g "$FOSSIL_SERVICE_USER")"
FOSSIL_DOCKER_GID="$(getent group docker | cut -d: -f3)"
# Copy those numeric values into .env; replace the Soyuz values.
sudo install -d -o "$FOSSIL_UID" -g "$FOSSIL_GID" -m 0700 /var/lib/rusty-fossil /var/lib/rusty-fossil/run
install -d -m 0700 secrets
# Copy the authorized Soyuz worker token to secrets/soyuz_worker_api_token.
umask 077
openssl rand -hex 32 > secrets/fossil_supervisor_ipc_token
chmod 0400 secrets/soyuz_worker_api_token secrets/fossil_supervisor_ipc_token
sudo chown "$FOSSIL_UID:$FOSSIL_GID" secrets/soyuz_worker_api_token secrets/fossil_supervisor_ipc_token
docker compose config --quiet
docker compose pull rusty-fossil fossil-supervisord
docker compose up -d --no-build
docker compose ps
curl --fail http://127.0.0.1:8080/health
curl --fail http://127.0.0.1:8080/ready
docker compose logs -f rusty-fossil fossil-supervisord
```

The default supervisor mode is `disabled`: it starts without a worker image and rejects launches. To exercise synthetic lifecycle scenarios, set `FOSSIL_SUPERVISOR_EXECUTION_MODE=synthetic`, set `FOSSIL_SUPERVISOR_IMAGE` to the trusted GHCR worker pinned by its published SHA-256 digest, and pull that exact image before startup. The supervisor does not pull worker images. Disabled mode requires an empty supervisor recovery backlog; use synthetic mode to recover existing launches before switching modes. Do not put token contents in `.env`, environment variables or command arguments. `docker compose down` stops and removes only this Compose project's containers and network; it leaves the state directory and secret files intact. The controller's diagnostics port is bound to `127.0.0.1`; use an SSH tunnel for remote access. The supervisor's Compose bridge currently has direct outbound connectivity and does not enforce destination mappings. Before enabling coding workloads, route its approved API traffic through the per-host Cloudflare egress path described in [ADR 0015](docs/DECISIONS/0015-cloudflared-egress-path.md).

This layout does not make Pi execution ready. The supervisor currently accepts the fixed synthetic workload only when selected explicitly and rejects Queue-selected Pi work. No broker token issuance, worker network attachment, or Cloudflare egress route/policy is enabled. The dormant Pi Compose overlay is a deployment scaffold, not verified enforcement. Production Queue polling remains disabled. See the [Phase 2C-A operations guide](docs/PHASE-2C-A-OPERATIONS.md) for startup, recovery, rollback and enablement gates.

## Published container image

The [Rusty Fossil image workflow](.github/workflows/publish-rusty-fossil.yml) builds the root `Dockerfile` for `linux/amd64` and `linux/arm64`. Pull requests build both platforms without publishing. Pushes to `main` publish `cyanautomation/rusty-fossil:main`, `:latest`, and a `:sha-*` tag; `v*` tags publish the matching version tag and commit tag. The publishing job uses the GitHub Actions environment `docker`, with `DOCKERHUB_USERNAME` as an environment variable and `DOCKERHUB_TOKEN` as an environment secret; configure the token for push access to `cyanautomation/rusty-fossil`.

The Compose template defaults to `cyanautomation/rusty-fossil:latest`, so Agentlab and other host deployments do not need a Rusty-Fossil checkout or local build. For a deployment rollout, copy the image digest from the successful workflow run into `.env` as `RUSTY_FOSSIL_IMAGE=cyanautomation/rusty-fossil@sha256:<manifest-digest>`, then run `docker compose pull` and `docker compose up -d --no-build`. Keep the prior digest in the deployment record for rollback.

The separate [Pi worker release workflow](.github/workflows/publish-pi-worker.yml) publishes `cyanautomation/rusty-fossil-pi-worker` for AMD64 and ARM64 from `main` only, after production npm auditing and worker tests. Use the verified manifest digest in the successful workflow summary, not a floating tag. Provision the registry repository and push permissions first. See the [Pi worker release and rollout guide](docs/PHASE-2C-A-OPERATIONS.md#pi-worker-image-release-and-security-updates). Publication does not enable Pi execution or change Queue intake.

To rebuild the TypeScript API docs renderer after editing `docs-ui/src/docs.ts`, run `npm ci --ignore-scripts --no-audit --no-fund && npm run build` from `docs-ui/`. CI checks that the generated static bundle is current.

## Configuration

The Compose supervisor receives the Soyuz worker token and IPC token as mounted secret files. Cloudflare Queue credentials are not mounted because production Queue polling is disabled. Worker IDs remain restricted to 1–64 ASCII letters, digits, `-`, or `_`.

See [Soyuz, Queue, and Senku contract notes](docs/CONTRACTS.md#configuration-boundary) and `.env.example`. Senku requires a separate bearer credential; never reuse the Soyuz worker token. Configuration validity alone does not enable intake or mark coding execution ready.

## Checks

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --release --locked
```

Default tests use local HTTP mocks and a stateful Soyuz worker API simulator; they need no production credentials, public network, paid inference, Docker daemon, or GitHub publication credentials. The simulator-backed integration tests run the real Rust client, coordinator, and SQLite store through claim races, callback replay, uncertain responses, and cancellation gates. A separate Docker-enabled CI job runs the Docker lifecycle tests and an actual `fossil-supervisord` process through coordinator authorization, duplicate Queue delivery, process restart, callback replay, cancellation and cleanup. CI checks Linux AMD64 and ARM64 builds of both binaries, builds the worker image for both architectures, and audits dependencies. These builds are not Raspberry Pi hardware validation.

## Design documents

- [Architecture and recovery boundaries](docs/ARCHITECTURE.md)
- [Soyuz and Cloudflare contracts](docs/CONTRACTS.md)
- [Soyuz worker API simulator](docs/SOYUZ-SIMULATOR.md)
- [Compatibility inventory](docs/COMPATIBILITY.md)
- [Phase 2B supervisor operations](docs/PHASE-2B-OPERATIONS.md)
- [Phase 2C-A operations](docs/PHASE-2C-A-OPERATIONS.md)
- [Phase 2C-A.3 integration map](docs/PHASE-2C-A.3-INTEGRATION-MAP.md)
- [Agentlab validation record](docs/AGENTLAB-VALIDATION.md)
- [ARM64 host compatibility](docs/ARM64-HOST-COMPATIBILITY.md)
- [ARM64 host validation record](docs/ARM64-HOST-VALIDATION.md)
- [Phase 2C.2c native ARM64 fixture checklist](docs/PHASE-2C.2C-NATIVE-ARM64-CHECKLIST.md)
- [Architecture decisions](docs/DECISIONS/)
- [Implementation plan and Phase 2B status](docs/IMPLEMENTATION-PLAN.md)
- [Phase 2C-A long-running execution policy proposal](docs/DECISIONS/0012-phase-2c-long-running-execution-policy.md)
- [Repository preparation trust boundary](docs/DECISIONS/0013-repository-preparation-boundary.md)
- [Pi model broker boundary](docs/DECISIONS/0014-pi-model-broker-boundary.md)
- [Per-host Cloudflare egress path](docs/DECISIONS/0015-cloudflared-egress-path.md)
