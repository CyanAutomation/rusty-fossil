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

## Soyuz fleet lifecycle client parity

Read-only review of Soyuz PR [#197](https://github.com/CyanAutomation/soyuz/pull/197) at head `b176755cf6a8fed51e3d6aec4bde0da54558d2dd` found these contract edges. Its signed enrollment request is `POST /v1/worker/fleet/enroll` with `{ "publicKey": "<lowercase raw Ed25519 hex>" }`; the existing `enroll` command sends this proof and requires a returned `data.state`. Operator approval and enablement remain separate. Its heartbeat request requires `{ "active": 0|1, "capabilities": ["task:patch"|"task:inspect", ...] }` and may include `softwareVersion` and `architecture`. Rusty-Fossil currently sends only `active`; the client needs an explicit, locally trusted capability policy before it can satisfy this server request. Do not derive capabilities from a Queue envelope or an assignment.

At the reviewed Soyuz PR head, heartbeat success returns `accepted`, `recorded`, and `lastHeartbeatAt`, but omits `data.state` on both the durable-write and throttled-read paths. Rusty-Fossil's parser strictly requires a recognized `data.state`; HTTP 200 alone therefore cannot enable claims. The server owner has been asked to include the authoritative state on both paths. Keep fail-closed parsing until that server change is present and tested.

Soyuz PR #197 also adds signed `POST /v1/worker/fleet/rotate-request` with `{ "publicKey": "<next-generation lowercase raw Ed25519 hex>" }`; final rotation is a separate exact-fingerprint operator action and returns the node paused at the new generation. Rusty-Fossil has no staged next-generation identity or rotation-request client method yet. A follow-up client contract should add a per-node identity staging API, a signed rotation proof at the proposed generation, and tests for wrong key/generation, expired proof, and strict paused-state result. No enrollment, heartbeat, or rotation is sent to deployed Soyuz by this code-only work.

## Durable retry and recovery

SQLite schema version 10 adds a durable `held` state to the local managed-claim outbox. The controller commits the logical request ID before transmission and retains it through timeout, lost reply, process restart, and transport retry. Each attempt receives a new signed timestamp and nonce. A recorded empty response is kept until its bounded retry deadline; only then is that request retired. A recorded assignment is stored and replayed until coordinator processing acknowledges it. If an assigned payload is missing or invalid, startup preserves the request ID and raw stored evidence, durably changes the row to `held`, and stops assignment processing. `/ready` reports `managed_claim_manual_reconciliation_required`; no assignment launch or new claim is attempted while held.

On restart, follow these checks:

1. Keep the existing state database and identity file together. A pending outbox row retries with its original request ID; never delete it to force a fresh claim.
2. For an assigned row, compare canonical Soyuz state to the exact node, claim callback ID, lease expiry, and assignment. A stale or expired pre-start reservation is locally retired only when no `/started` intent, worker launch, callback, or publication intent exists.
3. If a start callback ID or launch exists, use the existing `RecoveryManager` and supervisor reconciliation. Preserve the row and slot through uncertainty. Never reset the start fence or start a replacement container.
4. A paused node waits for Soyuz policy. A revoked or stale generation must fail at Soyuz signing/authorization; isolate that node and reconcile outstanding reservations in Soyuz before rotating identity.
5. For an unrecoverable mismatch, stop admission, preserve database and audit evidence, and require operator review. Do not switch to a bearer token or Cloudflare Queue as a recovery path.

For `managed_claim_manual_reconciliation_required`, stop the service and take a read-only copy of the SQLite database and the matching node identity file. Inspect only the request and hold metadata with `SELECT request_id, state, hold_reason, created_at_ms, updated_at_ms FROM managed_claim_outbox WHERE singleton = 1;`. Have the Soyuz operator reconcile that exact request ID against canonical owner, assignment, lease, start, and cancellation state. Keep the row held while any part is ambiguous. There is no supported in-place unhold command: do not delete or edit the row, clear a reservation, rotate the identity, or switch transports. Resume only after an independently reviewed repair can restore the exact authorized assignment and local state from verified evidence; otherwise leave the node stopped and escalate. `/ready` remains unready until that repair is complete.

Migration from local SQLite schema v8 through v9 to v10 runs automatically at startup and adds only local managed-claim outbox support and its held state. No Soyuz D1 migration is added or reapplied; Soyuz 0013/0014 are already applied. Schema migration is forward-only: an older v9 binary rejects a v10 database. For rollback, keep the v10-capable binary with managed mode disabled, or restore the verified pre-migration database backup before starting an older binary. Never restore an identity from another node or generation.

## Offline qualification and remaining gates

The Rust tests use signed-request v1 golden vectors plus a local bearer-authenticated Soyuz lifecycle simulator and in-process managed-assignment fakes. They cover assignment body/hash validation, stable request IDs after lost replies and restart, two independent identities and state stores, race/replay protection, held-state restart behavior, bounded persistence retry backoff, and no second claim or `/started` callback. The two-node and lost-reply scenarios are mock managed transport tests, not signed Soyuz assignment HTTPS end-to-end tests. These tests do not exercise Soyuz D1, signed HTTPS against the deployed server, Cloudflare Queue, Docker, live inference, a real worker, or physical hosts.

After a separate approval, use an isolated nonproduction Soyuz environment and follow the two-host steps in [Fleet qualification](FLEET-QUALIFICATION.md). Before any install, verify current Rust/Soyuz source SHAs, new signed runtime and worker release digests, architecture, UTC clock synchronization, key approval and generation rotation. Exercise pause, drain, revoke, stale generation, expiry, restart, cancellation, uncertain `/started`, and no-duplicate-launch behavior with a bounded synthetic task. Capture only redacted identifiers and state transitions. Do not use production Queue, credentials, inference, publication, or repository writes in that qualification.
