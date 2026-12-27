# Architecture

## Purpose and ownership

Rusty-Fossil is the host controller for a future disposable coding worker. Soyuz is the mandatory control plane and canonical run ledger. Soyuz authenticates submissions, assigns the canonical UUIDv7, owns lifecycle and cancellation state, and publishes the Queue message. Rusty-Fossil has no submission route and treats Queue data as untrusted input. It cannot start work without Soyuz claim and start evidence.

Phase 2A.1 implements durable reconciliation and Queue/outbox hardening; Phase 2A-S adds the optional Senku advisory client. Phase 2B adds a proof-gated Docker supervisor, durable container lifecycle journal, authenticated local IPC, and a fixed synthetic worker image. The normal runtime also has a default-off, operator-configured Testacoda-only Pi pilot for one exact README patch. It requires an explicit controller flag and supervisor mode, independently checks fresh canonical Soyuz state, fixes repository/task/image/publication policy in trusted local configuration, and validates the exact final diff. Queue intake remains paused by default and Queue data cannot grant repository, image, prompt, or publication authority. The pilot has local mock-Docker integration evidence; production host egress and native ARM64 Agentlab qualification remain outstanding. See [the Testacoda pilot record](TESTACODA-NORMAL-RUNTIME-PILOT.md).

```mermaid
flowchart LR
    Client[Existing client] -->|authenticated submission| Soyuz[Soyuz control plane]
    Soyuz -->|normalized request| Queue[Cloudflare Queue]
    Queue -->|one leased message, when enabled| Coordinator[Rusty-Fossil coordinator]
    Coordinator -->|canonical read, claim, started, callbacks| Soyuz
    Coordinator --> SQLite[(Private local SQLite journal)]
    Coordinator -.->|advisory task admission only| Senku[Senku decision API]
    Recovery[RecoveryManager] -->|canonical reconciliation| Soyuz
    Recovery --> SQLite
    Coordinator -->|authenticated run ID over private Unix socket| Supervisor[fossil-supervisord]
    Supervisor -->|restricted Engine API calls| Docker[Docker Engine]
    Docker --> Worker[Fixed synthetic worker image]
    Supervisor -->|fresh canonical gate| Soyuz
    Supervisor -->|durable terminal callback intent| SQLite
    Coordinator -->|callback outbox replay| Soyuz
```

## Intake and authorization sequence

```mermaid
sequenceDiagram
    participant Q as Cloudflare Queue
    participant C as Coordinator
    participant D as SQLite
    participant S as Soyuz
    participant I as Supervisor IPC
    participant X as fossil-supervisord
    participant E as Docker Engine
    Q->>C: pull one message and lease
    C->>C: base64 decode, cap and validate contract-v1
    C->>D: persist run, descriptor and exclusive intake slot
    C->>S: GET canonical run
    C->>D: persist claim intent and stable claim callback ID
    C->>S: POST claim using persisted callback ID
    S-->>C: accepted or uncertain response
    C->>S: GET canonical run to reconcile uncertain claim
    C->>D: persist claim authorization proof
    C->>D: persist stable /started callback ID
    C->>S: POST /started
    S-->>C: accepted or uncertain response
    C->>D: persist accepted start proof
    C->>S: GET canonical state and verify run, worker and claim fence
    C->>D: confirm persisted start proof against the reserved slot
    C->>I: authenticated launch(runId), only when configured
    I->>X: narrow request; no prompt, image or command
    X->>D: reload descriptor, proof, fence and reserved slot
    X->>S: fresh canonical authorization
    X->>D: persist deterministic launch intent and create request
    X->>E: create fixed-profile container by exact image digest
    E-->>X: persist container ID and effective profile
    X->>S: recheck gate immediately before a new start
    X->>E: start, inspect, monitor and stop exact container
    E-->>X: bounded logs and exit/resource result
    X->>D: persist terminal result and callback intent atomically
    X->>E: remove only the exact labeled container
    X->>D: release slot after confirmed cleanup
    C->>S: replay terminal callback from outbox
    C->>Q: acknowledge only after durable supervisor handoff
    Note over C,X: Process startup does not poll Queue or launch work.
```

The implementation persists claim and start callback IDs before the corresponding network request. After an uncertain result it reuses the same ID and reconciles against Soyuz; it does not generate a speculative replacement. The final gate requires canonical `running` state, matching worker and claim callback ID, and no cancellation timestamp. `ExecutionGateAuthorization` has private fields and storage checks the run, worker, claim, start callback, descriptor, and reserved slot before marking a handoff active. The IPC request itself is not authorization: the supervisor reloads the persisted descriptor and proof and rereads Soyuz before creating or starting a container.

## Host service identity and Docker access

The [Docker Compose definition](../docker-compose.yml) maps the controller and supervisor to operator-configured numeric service IDs; only `fossil-supervisord` receives the Docker socket and its required group. The controller receives neither and uses an internal Compose network. This is process-level separation, not a distinct host security principal when services share an identity. Rootful Docker access grants host-level authority, so verify service-account separation, daemon listeners, and socket permissions on each deployment target. The project does not implement host firewall rules. Trusted components use ordinary outbound HTTPS via the operator-managed LAN; Compose egress bridges are not destination allowlists. The untrusted worker is restricted to its local broker. See [ADR 0015](DECISIONS/0015-cloudflared-egress-path.md).

## Startup and periodic recovery

The RecoveryManager enumerates nonterminal records and records with pending or blocked callbacks. It reloads the immutable descriptor and persisted identities, then enters the same canonical Soyuz validation and claim/start code used for a Queue delivery. The production service runs recovery and callback replay without a Queue lease when Soyuz is configured; controlled Queue intake is separately gated. This does not enable Pi coding execution.

`fossil-supervisord` runs a separate five-second reconciliation loop over Docker launch rows. It resumes only persisted launches, reattaches by deterministic name and stored container ID, and never repeats an ambiguous create. Confirmed running containers are monitored after restart; create/start uncertainty and missing or mismatched identity stay fenced for manual review. The controller and supervisor share the same private SQLite database under the same Unix account.

```mermaid
stateDiagram-v2
    [*] --> LaunchIntentPersisted: proof and slot revalidated
    LaunchIntentPersisted --> CreateRequested: persist create fence
    CreateRequested --> ContainerCreated: inspect exact name and labels
    CreateRequested --> ManualReviewRequired: missing after uncertainty window
    ContainerCreated --> StartRequested: persist start fence
    StartRequested --> ContainerRunning: fresh Soyuz gate and Docker inspection
    StartRequested --> ContainerExited: worker exited before monitor attached
    StartRequested --> ManualReviewRequired: identity or state ambiguous
    ContainerRunning --> ContainerExited: Docker confirms exit
    ContainerRunning --> StopRequested: persist cancellation, timeout or outage reason
    StopRequested --> ContainerExited: Docker confirms stopped
    StopRequested --> ManualReviewRequired: state cannot be proven
    ContainerExited --> CleanupPending: terminal result and callback outbox commit
    CleanupPending --> CleanupCompleted: exact container removed or already absent
    CleanupPending --> CleanupPending: Docker unavailable; retain slot
    ManualReviewRequired --> [*]: operator investigation only
    CleanupCompleted --> [*]
```

`CreateRequested` and `StartRequested` are durable side-effect fences. Recovery inspects the same deterministic identity; it never creates a replacement when an earlier side effect may have succeeded. An absent container after a create/start/running fence is not proof that execution never happened, so the single slot stays reserved for review.

```mermaid
sequenceDiagram
    participant X as fossil-supervisord
    participant S as Soyuz
    participant D as SQLite
    participant E as Docker Engine
    participant O as Callback outbox
    X->>E: inspect exact running container
    X->>S: read canonical run and claim fence
    alt Soyuz requests cancellation
        X->>D: persist stop_requested(cancelled)
        X->>E: graceful stop within bounded grace
        X->>E: force stop if still running; inspect terminal state
        E-->>X: confirmed exit and timestamps
        X->>D: persist cancelled result and stable callback ID
    else runtime deadline reached
        X->>D: persist stop_requested(timeout)
        X->>E: graceful stop, then force stop if needed
        E-->>X: confirmed exit and timestamps
        X->>D: persist timeout failure and stable callback ID
    else worker exits before stop intent
        E-->>X: observed exit status wins race
        X->>D: persist actual terminal result and callback ID
    end
    D->>O: terminal state and callback intent commit atomically
    X->>E: remove only the matching managed container
    X->>D: release slot after confirmed cleanup
    Note over O: Existing controller callback replay delivers the stable event ID
```

```mermaid
sequenceDiagram
    participant R as RecoveryManager
    participant D as SQLite
    participant S as Soyuz
    participant O as Callback outbox
    R->>D: enumerate unresolved runs and callbacks
    R->>D: load descriptor and stable claim/start IDs
    R->>S: read canonical run and current fence
    alt safe queued or current-owner state
        R->>S: resume only the persisted claim/start operation
        R->>D: persist proof and reconciliation outcome
    else another worker owns canonical run
        R->>D: terminalize local superseded intake and release slot
        Note over R,D: No false callback and no takeover
    else run may already be active locally
        R->>D: persist ambiguous execution for review
        Note over R,S: Never launch a replacement
    end
    R->>O: replay eligible durable callbacks independent of slot
```

| Canonical Soyuz observation | Local execution may be active? | Local action | Queue lease policy |
| --- | --- | --- | --- |
| Queued and unclaimed | No | Reuse persisted claim ID and ask Soyuz to claim | Ack only after durable authorization handoff; otherwise bounded retry |
| Claimed by this worker with matching persisted fence | No | Reconcile the matching claim and stable start ID | Same as above |
| Claimed by another worker | No | Mark local intake superseded and release its slot; emit no terminal callback | Acknowledge duplicate delivery |
| Running by another worker | No | Supersede local intake; never take over | Acknowledge duplicate delivery |
| Current worker but fence differs or claim expired | Unknown | Manual review; Soyuz must establish any new claim/fence | Acknowledge after durable review state |
| Cancelled or terminal | No | Reconcile terminal state and any required callback intent | Ack after durable local transition |
| Canonical read unavailable | Any | Persist awaiting/reconcile state; keep safe local state | Bounded retry on delivery; periodic recovery independent of delivery |
| Canonical run is running and local state is `ExecutionActive` | Yes or unknown | Persist ambiguous execution, do not release authorization or relaunch | Ack after durable ambiguity state |

## Failure and recovery matrix

| Failure point | Durable state | Recovery behavior |
| --- | --- | --- |
| Before observing a message | None | Queue redelivery starts validation again. |
| Invalid or oversized envelope | Validation counter only | Return a bounded Queue retry; never call Soyuz claim/start. |
| Descriptor write fails | Run observed, no authorization | Retry/review; do not claim or acknowledge. |
| Claim intent saved, request result uncertain | Stable claim callback ID | Re-read canonical run; reconcile exact worker and fence. Do not create another ID. |
| Claim accepted, local proof write fails | Claim intent only | Do not call `/started`; reconcile on redelivery. |
| `/started` result uncertain | Stable start callback ID and claim proof | Reconcile canonical `running` owner/fence; do not relaunch from local state alone. |
| Cancellation before handoff | Local run remains non-active | Keep execution gate closed; reconcile terminal/cancel state. |
| Final canonical gate fails | Start proof remains journaled | Retry/reconcile, or stop on terminal/cancellation; no handoff. |
| Queue ack fails after handoff | Durable descriptor, authorization and slot | Redelivery recognizes local handoff and acknowledges without creating another handoff. |
| Canonical owner is another worker | No local active execution | Mark superseded, release local slot, emit no callback, acknowledge duplicate. |
| Restart with possibly active execution | Existing slot and nonterminal record | Do not launch a replacement automatically; operator/recovery policy must resolve it. |
| Docker create request has uncertain outcome | `create_requested` and stable container name | Inspect that exact name and labels. Do not issue a second create; after the uncertainty window, require manual review. |
| Docker start response is lost | `start_requested`, exact container identity | Inspect the same container. Reattach if running; if still created, recheck Soyuz before starting. |
| Supervisor restarts during a confirmed run | Existing launch row, container name and ID | Reattach only to the matching container and continue cancellation, deadline and exit monitoring. |
| Stop intent was persisted | `stop_requested` plus the first stop reason | Retry stop and inspection for that exact container, then finalize using that durable reason. |
| Terminal result stored, cleanup incomplete | `cleanup_pending` and reserved slot | Retry exact-identity removal; do not admit another workload until cleanup completes. |
| Expected container is missing after a side effect may have occurred | Create/start/running history remains | Mark manual review and never speculate a replacement. |
| Callback result uncertain | Stable outbox event ID and payload | Retry after persisted deadline with the same logical request. |
| Permanent callback rejection or stale fence | Outbox state `blocked`, classified failure | Surface in diagnostics and require operator review; do not mark delivered. |
| Corrupt database or descriptor | Startup/read fails closed | Do not pull work; investigate or restore trusted state. |

The target is at-most-once container creation for one durably authorized run under the documented single-host SQLite and Docker identity assumptions. A lost Docker response is reconciled by deterministic name and immutable labels; if those observations cannot prove the container identity or state, execution remains fenced for manual review. This is not a distributed exactly-once guarantee across Cloudflare, Soyuz, SQLite and Docker.

## Request preservation and local state

`fossil-core` parses the entire currently supported normalized Soyuz request. Unknown fields, including unsupported control settings, fail validation instead of disappearing. The descriptor preserves the normalized request, contract version, run ID, created-at value, correlation ID, and request ID. It does not preserve Cloudflare message ID, lease ID, raw Queue response, or credentials.

The descriptor includes `taskPrompt` and can contain repository configuration. It is stored locally so restart recovery can reconstruct the exact authorized input. SQLite, WAL and shared-memory files live in a state directory restricted to the service account (0700 when created; database 0600). Existing state directories with group/other access are rejected. Operators should use a private durable volume and host disk encryption where the prompt has confidentiality requirements. Descriptors may be deleted after terminal state and callback delivery; small run records are retained for reconciliation.

## Components

| Crate | Responsibility |
| --- | --- |
| `fossil-core` | Contract-v1 IDs, normalized request validation, Queue envelope and Cloudflare pull/ack models, external statuses, lifecycle. |
| `fossil-queue` | One-message Cloudflare HTTP pull, ack/retry, bounded response decode, shutdown loop, jitter, low-cardinality counters. |
| `fossil-soyuz` | Worker API client, strict callback request models, canonical read and unforgeable claim/start/gate proofs. |
| `fossil-storage` | SQLite migrations, secure local state, immutable execution descriptors and IDs, atomic slot reservation, recovery queries, bounded callback outbox. |
| `fossil-senku` | Five Kaseki profile request types, bounded/redacted evidence, authenticated transport, strict response validation and per-profile client counters. |
| `fossil-supervisor` | Proof-gated mock, Docker Engine backend, bounded container profile, crash recovery, authenticated Unix IPC server/client, and `fossil-supervisord` executable. |
| `fossil-workspace` | Exact Testacoda repository policy, bounded Git ref/commit resolution, restricted HTTPS transport, safe-tree validation and private per-run workspace lifecycle; called only by the default-off Testacoda pilot. |
| `fossil-gateway` | Run-fenced HMAC capability validation, bounded OpenAI-compatible request broker and fixed upstream; the pilot issues scoped tokens and attaches workers to its internal broker network. The tested service is local mock inference; target-host worker isolation remains unqualified. |
| `fossil-synthetic-worker` | Fixed Rust worker scenarios; no shell, repository checkout, credentials, network, or task-prompt interpretation. |
| `rusty-fossil` | Configuration, coordinator, RecoveryManager, callback replay, advisory task-admission seam, and read-only Axum diagnostics. |

## SQLite and transaction boundaries

SQLite is appropriate for one controller host and one execution slot because local state is a restart journal, not a multi-host scheduler. Soyuz claim compare-and-set and callback fencing remain the cross-host authority. The store uses WAL mode, a busy timeout, schema migrations, and rejects newer schema versions.

| Operation | Commit boundary |
| --- | --- |
| Record message | Run row, complete descriptor and exclusive host intake slot are persisted before any Soyuz claim/start call. Descriptor is immutable for a run. |
| Claim | Stable claim intent is committed before network I/O. Soyuz proof is persisted before `/started`. |
| Start | Stable start callback ID is committed before `/started`. Start proof is persisted only from client evidence or matching canonical read. |
| Handoff | The unique slot is reserved before authorization to serialize different runs; the final canonical proof and persisted start proof are rechecked against that reservation before Queue ack. Generic lifecycle transitions cannot manufacture claim/start proofs. |
| Docker launch | Deterministic container name, synthetic workload version, exact image identity, profile version, effective resource/runtime policy, and authorization fence commit before the first Docker API side effect. The absolute deadline is committed from Docker's observed start time. A separate state row records create/start/stop/exit/cleanup progress. |
| Terminal callback | Local terminal transition, stable callback payload and `cleanup_pending` commit atomically. The execution slot remains reserved until Docker removal or confirmed absence and cleanup completion. |
| Callback attempt | Attempt count and next eligible timestamp are committed before network I/O. Delivery is marked only after a successful Soyuz response. |

Outbox events have bounded typed payloads, worker identity, current claim fence, stable event ID, attempt count, next retry deadline and a low-cardinality failure class. Retry delay is capped exponential with stable per-event jitter. Permanent response classes and stale/conflicting claims become blocked for operator review. The outbox is limited to 1,000 pending or blocked entries; new intake stops at 999 outstanding entries to reserve one terminal callback slot. SQLite enforces the reservation in its immediate insertion transaction: heartbeat and other optional events are suppressed at 999, and an active admitted run may insert its mandatory terminal callback into the reserved slot. Duplicate callback IDs remain idempotent and optional suppression does not cancel execution. Existing run reservations are idempotently recoverable even after the threshold. Callback replay is independent of the execution slot; blocked entries are never deleted to clear backpressure. Successful delivery frees capacity. An operator may resolve a blocked entry only after verifying canonical Soyuz state and the exact callback identity. See ADR 0011.

## Readiness, metrics and service boundary

`GET /health` reports process liveness. `GET /ready` reports service readiness when the state store is usable and no local recovery backlog is unresolved; `executionReady` and `executionHandoffReady` separately report whether work can be admitted. The service can therefore be healthy while execution is disabled. Readiness never calls inference, claims a run, or pulls a Queue message. Queue transport is shown as unprobed because the diagnostics server does not probe the adapter. When Soyuz is configured, production `main` starts recovery/callback replay and can construct the supervisor IPC client. Queue polling is paused by default and requires the controlled isolated-Queue configuration. Production coding readiness remains false because Pi launch and its remaining safety controls are incomplete.

`GET /metrics` remains read-only and reports HTTP counters, callback pending/blocked counts and age, execution-slot availability, outbox and recovery intake blocking, recovery attempts/outcomes, ownership conflicts, ambiguous execution, and manual-review gauges. It also reports whether the controller has probed a supervisor, whether the supervisor is reachable, whether synthetic execution is wired, and whether production coding execution is ready. The supervisor and synthetic readiness gauges remain conservative until their runtime health is actively probed; production coding execution remains false. Recovery and Queue component snapshots expose more detailed counters. `fossil-senku` exposes per-profile attempts, successes, invalid responses, transport failures, degraded calls, and total duration. Senku and coordinator snapshots are not yet exported by the diagnostic endpoint. No metric labels contain prompts, request data, credentials, run IDs, or Queue leases.

The supervisor keeps fixed-cardinality counters for optional callback enqueue, heartbeat suppression and insertion errors, terminal persistence retries/failures, restart reconciliation, reattachment, ambiguous states, duplicate launch prevention, cleanup retries and recovery backlog. The actual supervisor process emits a structured snapshot every 60 seconds. IPC client request/failure counts are exposed on its component snapshot. These counters are not exported by the controller's `/metrics`. No run ID is used as a metric label.

The only service routes are `/health`, `/ready`, and `/metrics`. There is no submission, claim, retry, or execution route. The default listener is `127.0.0.1:8080`.

## Follow-on boundaries

### Phase 2A-S: Senku advisory decisions

Implemented in the repository: the `fossil-senku` client supports `task_admission_v1`, `kaseki_context_routing_v1`, `validation_recovery_v1`, `kaseki_goal_check_v1`, and `kaseki_run_evaluation_v1`. Requests use `/v1/profiles/{profileId}/evaluate`, schema version `1`, a separate bearer token, redirect refusal, bounded body reads and profile-specific validation. Context routing and goal-check dynamic answers are validated against submitted evidence/criteria. Task-admission can be attached to the coordinator but its output is telemetry only; the client is not instantiated by production `main`.

Senku is advisory. Its availability or result cannot authorize claims, starts, retries, validation bypass, execution or publication. Deterministic rules and Soyuz remain authoritative. Senku currently grants these profiles to the Kaseki identity. Rusty-Fossil must be provisioned a suitable separate credential only through an authorized process; a dedicated Rusty-Fossil identity requires a separately reviewed Senku permission change. Never reuse the Soyuz worker token. Do not add JEV or direct OpenRouter calls.

| Profile | Rust type | Degradation rule |
| --- | --- | --- |
| `task_admission_v1` | `TaskAdmissionInput` | Deterministic request validation remains mandatory; unavailable advisory is recorded as degraded and cannot grant safety. |
| `kaseki_context_routing_v1` | `ContextRoutingInput` | Keep required context; do not drop uncertain content or block initialization. |
| `validation_recovery_v1` | `ValidationRecoveryInput` | Preserve failure; no retry is authorized solely by missing advice. |
| `kaseki_goal_check_v1` | `GoalCheckInput` | Unavailable is not success; deterministic completion/publication gates remain. |
| `kaseki_run_evaluation_v1` | `RunEvaluationInput` | Record degraded evaluation without fabricating score or confidence. |

### Phase 2B: Docker worker execution

The supported startup modes are `disabled`, `synthetic`, and the explicitly configured `testacoda_pilot`. In `disabled` mode the supervisor needs no worker image and rejects launch IPC; it refuses startup if durable launches still require reconciliation. In `synthetic` mode `fossil-supervisord` remains the only workspace process that opens the Docker Engine socket and uses its fixed digest-pinned synthetic image. `testacoda_pilot` is separately default-off and accepts only the compiled-in Testacoda task, exact repository, publish-none request, trusted Pi image digest, and fresh canonical claim/start proof. It prepares a private immutable-commit checkout, stages the fixed prompt and scoped broker token, and runs a bounded worker with the writable checkout as its only host data mount. Host-side validation permits only the exact README replacement. Queue intake remains paused by default; Queue data cannot select the repo, image, prompt, model, or publication mode. Local Docker tests cover the normal runtime and fake Soyuz/mock inference; deployed egress and native ARM64 Agentlab qualification remain open. See [the Testacoda pilot record](TESTACODA-NORMAL-RUNTIME-PILOT.md).

The supervisor uses one durable execution slot, records deterministic launch identity before Docker create, verifies exact name/labels/image/effective security profile before start, checks Soyuz immediately before start, and reattaches only to that identity after restart. Missing or mismatched containers after a side effect may have happened become manual review. Cancellation and timeout persist stop intent before Docker's graceful stop signal, force-stop after a bounded grace period, persist the terminal result and outbox callback, then release the slot only after cleanup.

The default resource profile is 500 millicores, 256 MiB memory with no swap, 32 PIDs, 16 MiB noexec/nosuid/nodev tmpfs, 15-minute maximum runtime, 5-second stop grace, no network, and Docker's default seccomp confinement with all capabilities dropped. A Docker-enabled CI job runs the real synthetic container. Production Queue polling, live Senku inference, Pi CLI, coding tasks and publication remain disabled.

Phase 2B.1 additionally exercises the coordinator, Queue envelope, mock Soyuz, private Unix IPC, actual `fossil-supervisord` process, Docker Engine, terminal outbox replay and duplicate Queue delivery. Test-support-only marker barriers exercise process crashes around launch intent, create/start, exit, terminal persistence and cleanup; real Docker tests verify no repeated create for an uncertain `create_requested` row and same-container recovery after later side effects. A separate process test covers SIGTERM and verifies the persisted `execution_uncertain` result. Existing Docker tests cover synthetic success, failure, timeout, cancellation, output truncation and abrupt worker termination. Lost API responses with a continuing process and the full malformed-identity/error matrix remain follow-up work; no distributed exactly-once claim is made.

The Linux target matrix builds both `rusty-fossil` and `fossil-supervisord` for AMD64 and ARM64; the synthetic worker OCI image is built for both platforms. These checks do not establish compatibility with a specific Raspberry Pi model or prove thermal, memory, storage or cgroup behaviour under sustained coding workloads.

### Phase 2C-A: Pi coding worker foundation (partial)

The Pi 1.6.0 worker wrapper reads a bounded read-only prompt file, emits a byte-count/SHA-256 seal over its JSONL output, and rejects unsafe prompt payloads. The supervisor checks the complete bounded Docker output before mapping Pi outcomes; missing or inconsistent evidence cannot become success. Schema v8 persists the versioned workload and repository/ref/commit identity. The `fossil-workspace` library and `fossil-gateway` token/broker path are wired into one default-off Testacoda-only supervisor profile. Trusted policy supplies the fixed repo, prompt, model, immutable worker digest and publish-none mode; Queue descriptors cannot choose those values. The host validates one exact README diff before recording a terminal completion. The broker logs metadata and observed cost estimates but does not enforce per-run spending, request-count, request-rate or inference-token budgets. Production Queue intake remains paused by default. The #81 main release pair is `cyanautomation/rusty-fossil@sha256:d6471fd605284beb4138ce914f7f4fef15438e4a6714530d9510c2bfdd22bf01` and `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`; the bundle lock records the ARM64 children. The native ARM64 test-support fixture passed with the exact worker but did not dispatch through the published runtime/supervisor pair. Agentlab reachability, deployed host egress and released-runtime task execution remain separate gates. Existing v4 launch rows retain their lifecycle data and migrate without fabricated image, deadline or repository identity.

The deployment model uses a known Docker host on a trusted LAN behind the existing firewall, without internet-initiated ingress. Trusted components use ordinary outbound HTTPS for their assigned service calls; the worker must reach only its local broker. Keep Docker Engine, SSH, supervisor IPC and administration inaccessible from the worker and internet. Rusty-Fossil does not implement host firewall rules. Verify the effective worker boundary, including host, LAN, internet and metadata denial and IPv4/IPv6/DNS bypass tests, before enabling execution. See [ADR 0015](DECISIONS/0015-cloudflared-egress-path.md).

### Managed fleet signed assignment intake

The signed managed-fleet path is an explicit default-off mode separate from the controlled Cloudflare Queue. It persists one logical claim request ID in local SQLite before transmission, reuses it after lost responses and process restart, and lets the signed identity create a fresh nonce for each attempt. Only an `enabled` Soyuz node heartbeat admits new requests. Assignments are already claimed by Soyuz and are processed through the same canonical owner, claim-fence, `/started`, execution-gate, callback, and supervisor checks as the legacy path; the controller never issues a second `/claim`. Managed mode cannot construct or pull a Cloudflare Queue. Controller and supervisor use the same private per-node key and generation from the trusted host state volume; disposable workers receive neither.

This milestone adds SQLite schema v10 for the durable managed-claim outbox and a manual-reconciliation hold for invalid assigned payloads. Migration from v8/v9 is local and forward-only; it does not change or reapply Soyuz D1 migrations 0013/0014. Pre-start stale assignments may be retired only after a canonical read proves their claim fence is no longer current and local state has no `/started` intent, launch, callback, or publication side effect. Start uncertainty continues through existing recovery and cannot trigger a replacement launch. Exact contract and operational gates are in the [managed fleet runbook](MANAGED-FLEET-RUNBOOK.md); two-host qualification remains separate.

Keep timeout policy split by workload: synthetic timeout remains 15 minutes (current supported maximum 30 minutes); introduce a separately bounded coding-job timeout only with the coding runtime. Keep cancellation grace, Soyuz outage grace, supervisor shutdown grace and container recovery deadline as separate controls. Do not increase the synthetic runtime or global supervisor defaults to accommodate coding jobs. The proposal and shutdown review are recorded in [ADR 0012](DECISIONS/0012-phase-2c-long-running-execution-policy.md). End-to-end Phase 2C-A still requires a `PiCodingV1` workload and profile, validated disposable repository preparation, an enforced egress broker, non-production gateway credentials, durable Pi result handling, native Pi testing, and operator-reviewed drain/maintenance semantics. Production Queue polling and coding execution remain disabled.

## Rust and targets

The workspace uses edition 2024 and Rust 1.89 minimum. `Cargo.lock` pins dependencies. CI runs formatting, Clippy with warnings denied, workspace tests, release build, dependency audit, MSRV, and Linux AMD64/ARM64 builds. The controller image remains small and non-root.
