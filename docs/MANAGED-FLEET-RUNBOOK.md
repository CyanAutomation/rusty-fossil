# Managed Fleet runtime and qualification

This runbook covers the default-off signed Soyuz managed assignment path. It is an implementation and recovery guide; it does not authorize a production enablement. The two-host qualification remains a separate Marc-coordinated phase.

## Soyuz API contract

The controller calls `POST /v1/worker/assignments/claim` over HTTPS using the v1 signed fleet identity. It sends no `Authorization: Bearer` header. The signed request has a stable logical UUID in both the body and `idempotency-key`:

```json
{"requestId":"<durable UUID>","available":1}
```

Soyuz may return `204 No Content` with a numeric `Retry-After` from 1 to 300 seconds when no work is available. The other successful response is the standard API envelope:

```json
{
  "data": {
    "requestId": "<same durable UUID>",
    "assignment": {
      "runId": "<canonical run UUID>",
      "contractVersion": "1",
      "createdAt": "<RFC 3339 timestamp>",
      "correlationId": "<canonical correlation ID>",
      "requestId": "<canonical run request ID>",
      "requestHash": "<64 lowercase hex SHA-256>",
      "claimCallbackId": "<Soyuz claim fence UUID>",
      "claimExpiresAt": "<RFC 3339 timestamp>",
      "request": { "...": "complete normalized Soyuz v1 request" },
      "scope": {
        "repoUrl": "<same request repoUrl>",
        "ref": "<same request ref>",
        "taskMode": "<same request taskMode>",
        "publishMode": "<same request publishMode>"
      }
    }
  },
  "requestId": "<Soyuz API request ID>"
}
```

The client rejects a mismatched logical request ID, unknown fields, invalid canonical queue envelope, request-hash mismatch, scope drift, or malformed lease expiry. Soyuz computes `requestHash` as SHA-256 of stable JSON for the normalized execution request after removing `idempotencyKey` and `tracing`. The upstream fleet-v1 signature fixture includes the assignment-claim method, URL, body, and idempotency header. Callback and supervisor operations use the same signed identity and the existing worker ID and claim fence.

The response's `assignment` is already reserved by Soyuz. Rusty-Fossil does not call the legacy per-run `/claim` route for it. Before any launch, the coordinator reads canonical state, persists the exact claim fence, reconciles the claim, sends `/started` with a durable callback ID, persists Soyuz's authorization, and checks the execution gate again. A lost `/started` response is reconciled with that same ID. A local start intent, launch, callback, or publication side effect is never retired or relaunched from an ambiguous observation.

## Mode selection and identity setup

`RUSTY_FOSSIL_MANAGED_FLEET_ENABLED` defaults to `false`. When true, configuration requires an HTTPS Soyuz origin, stable `SOYUZ_WORKER_ID`, absolute `SOYUZ_FLEET_IDENTITY_FILE`, `SOYUZ_FLEET_GENERATION`, and authenticated supervisor IPC configuration. Controlled Cloudflare Queue intake is rejected. `main` selects the signed client and assignment loop explicitly; it does not construct or pull a Cloudflare Queue in this mode. The supervisor loads the same key path and generation for canonical proof checks. The private key stays in the trusted shared host state directory and is not mounted into disposable workers.

The enrollment command creates or opens the key and displays the public key for out-of-band comparison. Prepare a private host directory owned by the service account before running it:

```sh
install -d -o "$RUSTY_FOSSIL_UID" -g "$RUSTY_FOSSIL_GID" -m 0700 \
  "$RUSTY_FOSSIL_HOST_STATE_DIR/fleet-identity"
docker compose run --rm rusty-fossil enroll \
  --origin "$SOYUZ_API_ORIGIN" \
  --worker-id "$SOYUZ_WORKER_ID" \
  --generation "$SOYUZ_FLEET_GENERATION" \
  --directory /var/lib/rusty-fossil/fleet-identity
```

The key is written with mode `0600`; its parent directory must be `0700` and owned by the running service UID. Compare the printed public key in Soyuz before approval. Enrollment does not itself start the controller or a worker. Keep the identity outside every worker mount. Controller and supervisor must run as the same host UID so both can open the same identity file.

Only the heartbeat state `enabled` admits a new claim. Heartbeats default to 60 seconds and are bounded to 15–300 seconds. Paused, draining, pending, rejected, revoked, or failed-heartbeat states do not open new claim requests. Soyuz remains authoritative for existing reservations, callback authorization, cancellation, and execution-gate checks. Keep server-side stale-generation and revoked-key rejection enabled; a successful local heartbeat is not an execution proof.

## Staged identity rotation and signed lifecycle

The pinned Soyuz #197 merge is `e6daaf795155542f81176ac816e599db070e16bf`.
Enrollment and rotation proofs require a UUID `idempotency-key` covered by the
fleet signature. Run reads and lifecycle callbacks require the exact worker
and claim fence in signed headers. The Rust client supplies those headers for
reconciliation, execution-gate checks, callbacks, and supervisor monitoring.
Heartbeat sends the locally reported active count. Soyuz remains authoritative
for the capabilities approved by its operator.

Stage a new identity on the same node using the private identity directory.

```sh
rusty-fossil stage-rotation --origin "$SOYUZ_API_ORIGIN" \
  --worker-id "$SOYUZ_WORKER_ID" --directory /var/lib/rusty-fossil/fleet-identity \
  --current-generation "$SOYUZ_FLEET_GENERATION"
```

The current key must already exist. The command creates or reopens only the
next generation, rejects a reused key, and submits a signed proof. It prints
the public fingerprint and proof expiry. It does not enable the node, rotate
the registry, or switch the running services. Use the same service UID and
private directory as the current identity. Keep private key bytes out of logs.

Drain the node and reconcile all active reservations, then pause it. An
operator must compare the exact staged fingerprint and approve rotation
before its proof expires. Rotation leaves the node paused. Stop both services,
switch both to the new file and generation, verify the new signed heartbeat,
and obtain separate enablement. Retain the retired key securely for audit
according to the operator's retention policy. Never re-enable it as a
rollback. If reverting an identity, stage and approve a fresh higher
generation. A binary rollback also requires state-format compatibility.

The [signed conformance harness](../qualification/fleet-conformance/README.md)
exercises the Rust client against the actual pinned Soyuz Worker, local D1
and local Queue. It verifies replay and tamper rejection, two reservations,
lease expiry and readmission, idempotent completion, drain, revocation and
forward identity rollback. It does not launch Docker workers or qualify
physical hosts. Production enrollment and rotation remain operator actions.

## Durable retry and recovery

SQLite schema version 10 adds a durable `held` state to the local managed-claim outbox. The controller commits the logical request ID before transmission and retains it through timeout, lost reply, process restart, and transport retry. Each attempt receives a new signed timestamp and nonce. A recorded empty response is kept until its bounded retry deadline; only then is that request retired. A recorded assignment is stored and replayed until coordinator processing acknowledges it. If an assigned payload is missing or invalid, startup preserves the request ID and raw stored evidence, durably changes the row to `held`, and stops assignment processing. `/ready` reports `managed_claim_manual_reconciliation_required`; no assignment launch or new claim is attempted while held.

On restart, follow these checks:

1. Keep the existing state database and identity file together. A pending outbox row retries with its original request ID; never delete it to force a fresh claim.
2. For an assigned row, compare canonical Soyuz state to the exact node, claim callback ID, lease expiry, and assignment. A stale or expired pre-start reservation is locally retired only when no `/started` intent, worker launch, callback, or publication intent exists.
3. If a start callback ID or launch exists, use the existing `RecoveryManager` and supervisor reconciliation. Preserve the row and slot through uncertainty. Never reset the start fence or start a replacement container.
4. A paused node waits for Soyuz policy. A revoked or stale generation must fail at Soyuz signing/authorization; isolate that node and reconcile outstanding reservations in Soyuz before rotating identity.
5. For an unrecoverable mismatch, stop admission, preserve database and audit evidence, and require operator review. Do not switch to a bearer token or Cloudflare Queue as a recovery path.

For `managed_claim_manual_reconciliation_required`, stop the service and take a read-only copy of the SQLite database and the matching node identity file. Inspect only the request and hold metadata with `SELECT request_id, state, hold_reason, created_at_ms, updated_at_ms FROM managed_claim_outbox WHERE singleton = 1;`. Have the Soyuz operator reconcile that exact request ID against canonical owner, assignment, lease, start, and cancellation state. Keep the row held while any part is ambiguous. There is no supported in-place unhold command: do not delete or edit the row, clear a reservation, rotate the identity, or switch transports. Resume only after an independently reviewed repair can restore the exact authorized assignment and local state from verified evidence; otherwise leave the node stopped and escalate. `/ready` remains unready until that repair is complete.

Migration from local SQLite schema v8 through v9 to v10 runs automatically at startup and adds only local managed-claim outbox support and its held state. No Soyuz D1 migration is added or reapplied; Soyuz 0013–0015 are already applied. Schema migration is forward-only: an older v9 binary rejects a v10 database. For rollback, keep the v10-capable binary with managed mode disabled, or restore the verified pre-migration database backup before starting an older binary. Never restore an identity from another node or generation.

The opt-in managed-fleet qualification build stores a `managedAssignmentProvenance` object in the existing execution descriptor JSON. It binds the verified claim fence, lease expiry, and canonical request hash; SQLite remains at schema v10. The frozen v1.0.13 runtime's descriptor decoder rejects that unknown field, so it fails closed if asked to recover an active qualification run. Do not downgrade a database with an active fixture run to v1.0.13. Drain the run to terminal state first, retain the matching state backup, and only then evaluate the binary rollback with the supported disposable fixture.

## Offline qualification and remaining gates

The Rust tests use signed-request v1 golden vectors plus a local bearer-authenticated Soyuz lifecycle simulator and in-process managed-assignment fakes. They cover assignment body/hash validation, stable request IDs after lost replies and restart, two independent identities and state stores, race/replay protection, held-state restart behavior, bounded persistence retry backoff, and no second claim or `/started` callback. The separate signed conformance harness runs the Rust client against the pinned actual Soyuz Worker over loopback HTTPS with local D1 and Queue bindings. It exercises the signed API contract, including rotation and expiry. Neither suite proves a deployed server, Cloudflare Queue, live inference, Docker worker launch or physical hosts.

The feature-gated, default-off Pi fixture path and its trust setup are
documented in [managed-fleet fixture qualification](../qualification/managed-fleet-fixture/README.md).
Its Docker integration uses the real managed runtime, coordinator, supervisor
components, and pinned Pi worker with a local assignment adapter. The adapter
does not prove the signed HTTP route, and the test constructs the supervisor
IPC service in-process instead of starting `fossil-supervisord`. Do not use
the current v1.0.13 digest with the feature; its runtime image was published
before this source change. The separate feature-enabled Docker build and
PR-only OCI validation path is documented with the fixture. It retains the
existing trusted Pi worker index
`sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`
and its verified AMD64/ARM64 child manifests. The newer main worker index is
not paired with this runtime. The new feature-enabled runtime still has no
published registry index or signed release pin; a local OCI artifact is not a
substitute. Physical host execution requires a separately reviewed,
feature-enabled runtime publication, exact immutable platform manifests, and
release/signature verification.

Soyuz #201's offline acceptance record is at merged source `39d6a6b`. Its
exact task uses the typed `main` ref, README-only file allowlist, and 1024-byte
diff bound. Its expected base SHA and README blob are prompt/evidence values;
the prompt alone is not a checkout fence. Its local D1/Queue/publisher fixtures
do not prove a deployed service or physical host. Keep that contract evidence
separate from Rusty Fossil's pinned Pi fixture and from any future publication.

After a separate approval, use an isolated nonproduction Soyuz environment and follow the two-host steps in [Fleet qualification](FLEET-QUALIFICATION.md). Before any install, verify current Rust/Soyuz source SHAs, the feature-enabled runtime's signed registry index and both platform children, the exact trusted Pi worker index and both platform children, architecture, UTC clock synchronization, key approval, and generation rotation. A new worker publication is required only if a reviewed compatibility change updates the worker trust pin. Exercise pause, drain, revoke, stale generation, expiry, restart, cancellation, uncertain `/started`, and no-duplicate-launch behavior with a bounded synthetic task. Capture only redacted identifiers and state transitions. Do not use production Queue, credentials, inference, publication, or repository writes in that qualification.
