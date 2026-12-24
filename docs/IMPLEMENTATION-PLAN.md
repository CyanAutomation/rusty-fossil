# Implementation plan

Soyuz remains the sole run-control authority through every phase. Rusty-Fossil never creates an independent run or treats an advisory result as authorization.

## Phase 2C.2 progress (13 December 2026)

**Status: DEFAULT-OFF PILOT IMPLEMENTED; commissioning not ready.** The durable execution descriptor has a code-selected workload kind; Queue-derived work remains governed by trusted local policy. The normal runtime now supports one explicit operator-owned Testacoda-only Pi profile with repository preparation, fixed prompt staging, a run-fenced broker token, trusted exact-diff validation, completion persistence and scoped cleanup. Queue input cannot choose the repository, image, prompt, model or publication mode. The capability requires separate controller and supervisor opt-ins and is disabled by default. An isolated Docker integration with normal runtime binaries, fake Soyuz and mock inference passes, including authorization failures and duplicate delivery. No production deployment, live provider request, Testacoda write or native ARM64 Agentlab run was performed. See [the pilot record](TESTACODA-NORMAL-RUNTIME-PILOT.md).

## Deployment usability — versioned convenience installer (planned)

The deployment target is a single download/install entry point for a known Linux AMD64/ARM64 Docker host. See [ADR 0016](DECISIONS/0016-versioned-convenience-installer.md) for the design and acceptance tests.

- First complete the current versioned candidate and live qualification gates. Do not alter existing bundle pins in place.
- Add a small, inspectable, versioned bootstrap script and authenticated release metadata. Select an explicitly reviewed version, verify its archive, and invoke the existing `fossil-release.sh` preflight/install/status functions; avoid duplicating installer logic.
- Verify a clean ARM64 installation, idempotent reruns, failure-before-mutation, readable diagnostics, compatible upgrade/rollback, file-based secrets, preserved state and default-off execution and Queue intake. A successful install is not live worker qualification.
- Publish the script only with a verified release and document the exact download and verification steps in the README. No automatic installation of Docker, privileged account changes, live Queue traffic, or firewall/network changes.

## Phase 0 — Contract and architecture baseline

Completed: Soyuz contract and requirement IDs, Kaseki operation index, OpenAPI, compatibility inventory and trust boundary are recorded.

## Phase 1 — Controller foundation

Completed: Rust workspace, redacted typed config, read-only Axum API, Prometheus diagnostics, migration-managed SQLite, contract-v1 core types and fixtures, typed Soyuz worker client, CI, and non-root controller packaging.

## Phase 2A — Soyuz Queue intake and durable authorization

Implemented in the repository: Cloudflare Queues HTTP pull/ack/retry adapter, complete supported Soyuz contract-v1 request validation and durable descriptor retention, claim/start intents, canonical final gate, one SQLite slot, duplicate/uncertain response recovery, typed callbacks and persisted retry state, bounded outbox, and readiness/diagnostics. Production Queue polling and callback replay remain unwired in the service binary. No Docker worker or coding process is started by the controller.

## Phase 2A.1 — Recovery and Queue ownership hardening

Merged in the repository. `RecoveryManager` reconciles persisted nonterminal runs independently of Queue delivery, reuses stable callback identities, recognizes cross-host ownership, and stops on ambiguous active work. Intake checks both the single-slot/recovery state and outbox headroom. Queue ack/retry failures and permanent polling suspension are counted and logged. No production Queue resource is enabled by this implementation.

## Phase 2A-S — Senku advisory decision foundation

Merged in the repository. The `fossil-senku` crate supports all five Kaseki-owned profile IDs with typed inputs, versioned envelopes, authenticated bounded transport, strict response validation, evidence minimization/redaction, and per-profile client metrics. `task_admission_v1` has a mockable coordinator seam. Senku output never authorizes a claim/start/retry or overrides deterministic checks. The client is optional and is not instantiated by the production binary. Provision its credential only through an authorized process; never reuse the Soyuz token.

## Phase 2B — Disposable worker execution

Merged in the repository as a synthetic capability, with the separate Testacoda pilot documented below:

- `fossil-supervisor` provides the deterministic mock, Bollard Docker Engine backend and `fossil-supervisord` binary. The controller does not receive Docker socket access.
- A private Unix socket accepts authenticated, bounded `launch`, `cancel` and `reconcile` messages containing only a canonical run ID. The supervisor reloads the descriptor, slot, worker, claim fence and start proof from SQLite.
- The supervisor revalidates Soyuz before launch and immediately before a new start. Launch intent, stable container name, Docker IDs, lifecycle state, terminal result and callback identity are persisted around external side effects.
- Recovery inspects exact container name, ID, labels, image and effective isolation profile. Ambiguous create/start state is not replayed and becomes manual review. The slot remains reserved until terminal callback persistence and cleanup completion.
- The fixed synthetic worker supports success, controlled failure, timeout, cancellation, bounded output and unexpected termination. It has no shell, prompt interpretation, repository, credentials or network capability.
- Cancellation and timeout persist stop intent, stop the exact container, record a terminal result and outbox entry, then clean up.
- The Docker profile enforces non-root UID, read-only root, dropped capabilities, no-new-privileges, no network, no host mounts/devices/ports, resource/runtime/log limits, Docker's default seccomp profile and no OOM-killer disablement.
- Production `main` constructs the coordinator when Soyuz credentials are configured, runs recovery/callback replay, and can attach optional Senku and authenticated supervisor clients. Queue polling remains paused unless an isolated controlled Queue is configured.

Multi-host SQLite coordination, automatic cross-host takeover, production Queue polling and general-purpose coding workloads are out of scope. See [Phase 2B operations](PHASE-2B-OPERATIONS.md) and ADRs 0008–0010.

## Phase 2B.1 — Docker execution reliability and integration hardening

This implementation strengthens the synthetic path without activating production Queue consumption:

- SQLite transactionally reserves the 1,000th outbox row for a mandatory terminal callback. Optional events and heartbeats are suppressed at 999; duplicate callback IDs remain idempotent, and no pending or blocked callback is deleted. See ADR 0011.
- `DockerSupervisor` observes heartbeat insertion outcomes, keeps the worker running when capacity suppresses a heartbeat, and exposes low-cardinality callback, reconciliation, duplicate-launch, cleanup and backlog counters. The supervisor process logs a structured snapshot; the counters are not connected to controller `/metrics` while production wiring remains disabled.
- The ignored Docker process integration runs the actual coordinator and `fossil-supervisord` binaries with mock Soyuz and disposable SQLite state. It validates the Queue fixture, durable handoff, duplicate delivery, one container ID across ungraceful supervisor restart, cancellation, callback replay with the stable event ID, cleanup and slot release. A separate case validates SIGTERM as an `execution_uncertain` terminal result.
- Real Docker lifecycle tests pass on a native ARM64 Docker Engine. A `test-support`-only marker barrier injects process termination at launch-intent, create-request, container identity, start-request, Docker start, running monitor, Docker exit, terminal persistence and cleanup boundaries. The process tests cover no create retry after an uncertain create request, same-container reattachment after successful create/start side effects, and terminal/cleanup recovery. The suite does not yet simulate every lost API response while the supervisor remains alive or every malformed Docker identity/error response; do not claim a complete Docker Engine fault matrix.
- CI builds `rusty-fossil` and `fossil-supervisord` for Linux AMD64 and ARM64, builds the synthetic worker OCI image for AMD64 and ARM64, and retains Rust 1.89 MSRV, format, Clippy, workspace tests, release build, dependency audit and Docker integration jobs.
- No production Queue, general-purpose coding workload or publication capability is enabled. The only implemented coding path is the explicitly configured, default-off Testacoda README pilot; it is not production-qualified.

The operational and hardware validation prerequisites are in [Phase 2B operations](PHASE-2B-OPERATIONS.md). AMD64/ARM64 build success is not a Raspberry Pi hardware test.

## Phase 2C-A — Pi coding worker foundation (pilot integrated; qualification open)

The Pi 1.6.0 package, prompt reader, transcript-free JSONL parser and output seal feed a default-off Testacoda-only supervisor profile. Schema v8 carries the immutable repository/ref/commit and workspace identity. The normal runtime now prepares the exact allowed checkout, stages the compiled-in task prompt and scoped broker token, attaches the worker to a broker-only network, validates the one approved README change on the host, and persists one terminal result. The integration test runs normal `rusty-fossil` and `fossil-supervisord` binaries against fake Soyuz and mock inference; it covers fail-closed disabled/repo/claim/digest cases, duplicate delivery, completion, zero publication, and test-scoped cleanup. The broker remains observational for cost and imposes no per-run cost, request-count, request-rate or inference-token limit. Queue intake and its defaults are unchanged. See [the pilot record](TESTACODA-NORMAL-RUNTIME-PILOT.md) for exact commands and evidence.

Qualification still requires a successful runtime image release built from the merged feature commit, paired with the unchanged trusted worker digest, and a separately approved native ARM64 Agentlab exercise. Verify worker-to-broker connectivity and denial of direct host, LAN, internet, metadata and alternate network paths, and record launch/recovery evidence on the target host. Trusted services use ordinary LAN outbound HTTPS. Host firewall implementation is outside this project. Preserve Soyuz proof-gating, the existing supervisor boundary, and the single-host execution slot. Keep separate coding-job timeout, cancellation grace, Soyuz outage grace, supervisor shutdown grace and container recovery deadline settings; do not raise the synthetic timeout globally. Resolve drain-mode and maintenance behavior before multi-hour jobs are enabled. The policy proposal is [ADR 0012](DECISIONS/0012-phase-2c-long-running-execution-policy.md); egress intent is [ADR 0015](DECISIONS/0015-cloudflared-egress-path.md). Production Queue, generic coding work and publication remain out of scope.

The generalized read-only ARM64 host review is recorded in [host compatibility](ARM64-HOST-COMPATIBILITY.md) and [host validation](ARM64-HOST-VALIDATION.md). The Agentlab listener observed during the specific preflight was confirmed as expected by the operator; its effective reachability and authentication were not independently tested. No worker is running. The current host, Cloudflare, and software disposition is in [Agentlab validation](AGENTLAB-VALIDATION.md). Follow the operational gates in [Phase 2C-A operations](PHASE-2C-A-OPERATIONS.md) before attempting a real run.

The broker boundary and remaining egress gates are captured in [ADR 0014](DECISIONS/0014-pi-model-broker-boundary.md). The local integration uses disposable test-only secrets and makes no provider call; production host identity and credential provisioning were not changed or verified.

## Phase 3 — Verification and publication

Add deterministic validation, quality gates, bounded artifacts, diff/result collection and GitHub publication. Treat model output, files, logs and validation output as untrusted. Keep publication credentials and repository content out of bounded Soyuz operational metadata.

## Phase 4 — Operational conformance

Run controlled Queue and Soyuz integration tests, confirm idempotent callback behavior and DLQ handling, measure Linux ARM64/Pi use, test outage and restoration procedures, and compare Rust behavior with the Kaseki inventory. Changes to Soyuz, Senku or Kaseki require separate changes and review.

## Rollout prerequisites

1. Keep production Queue polling, callback replay, recovery supervision and Senku inference disabled until transport, recovery, DLQ, credential and worker controls are separately reviewed.
2. Verify Queue producer content type and payload encoding with a non-production Queue; define DLQ retention and controlled redrive.
3. Provision Senku credentials only through the currently authorized process, or review a separate permission change for a dedicated Rusty-Fossil identity.
4. Require the Docker-enabled lifecycle and process integration tests plus AMD64/ARM64 builds before merging Phase 2B.1.
5. Validate the actual Raspberry Pi model, OS, Docker Engine, cgroup controls, seccomp, memory headroom, storage and shutdown/recovery behavior before any Pi rollout.
6. Keep real coding workloads, GitHub publication and multi-host takeover disabled until their separate phases and reviews are complete.
