# Private combined fixture

This is a test-only, side-by-side Wrangler fixture. Its source lock pins the
Soyuz checkout to `39d6a6b989f686f76efd04e839a1687ad1d4c84a` and hashes every
staged source file, fault table, test seed, and Wrangler configuration. The
selected entry point is `src/rf-private-combined-fixture.ts`; the base config
and `src/rf-private-fixture.ts` remain unchanged.

## Isolation and controls

Preparation creates only
`$HOME/.local/share/rf-fleet-v1014-soyuz-private-combined-18443`. Its local D1
and Queue use the distinct name `rf-fleet-private-combined-local-18443`. It
does not read, copy, migrate, replace, or delete either existing
`rf-fleet-v1014-soyuz-fixture` state directory. The manifest
`preservation-and-rollback.json` records the new entry point, loopback bind,
source revision, original paths to preserve, and cleanup steps. It requires
separate cleanup approval.

`prepare` only builds an isolated checkout, creates a one-day local CA and
server certificate, applies pinned migrations to that fixture's local D1, and
creates the fault-control table. It starts no listener and seeds no registry
identity. `serve` starts Wrangler in local mode, with `workers_dev` disabled,
bound only to `127.0.0.1:18443`. There is no deploy command or public route.
Worker routes still pass through the pinned Soyuz signed handler. Control
routes require the random token stored in the fixture's mode-0600 `.dev.vars`.

The allowlist is method-specific and requires HTTPS at the exact
`soyuz-fixture.test:18443` origin without query, fragment, or user-info:

- Signed worker GET: fenced read of one exact run ID.
- Signed worker POSTs: fleet enrollment, fleet heartbeat, assignment claim,
  and the run `started`, `events`, and `completed` callbacks.
- Token-gated fixture POSTs: local synthetic submit, local operator action,
  and release of the held claim.
- Token-gated GETs: health, registry readback, receipt, redacted combined
  status, and redacted combined result.

The receipt route is intentionally forwarded after token authorization to the
pinned local worker fixture's read-only receipt handler. It returns only a
boolean and event counts; the sidecar smoke checks both denial without the
token and an empty synthetic receipt through the real HTTPS entry point.

Status and result responses omit raw public keys, run IDs, request IDs, and
callback IDs. The status response reports attempts and distinct logical
request/run counts by event kind, along with the claim hold and completion-loss
flags. The result response returns only run status, bounded event counts, and
publication count. Registry readback reuses the validated read-only projection
from the base fixture.

The smoke test runs only with `CI=true` and a disposable `HOME`. It seeds only
synthetic rows in the isolated local D1, checks that missing and wrong tokens,
wrong methods, wrong ports, and unsigned or invalidly signed worker requests
are denied, then verifies the redacted registry and replay-count projections.
It confirms unauthorized release leaves the hold in place and that an
authorized release changes only the isolated fault-control row. The seed SQL
files are included in the source lock and must never be used against a
deployed or existing fixture database.

The hosted CI also creates deterministic expired CA and leaf certificates in
temporary test-only state copies, then verifies `serve` exits before opening
the listener with the specific expired-certificate diagnostic. Fixture
preparation and the one-day certificate lifetime are unchanged.

The managed-fleet workflow keeps the existing hosted lifecycle job through the
older combined-worker entry point. A separate hosted native ARM64 job starts
this exact sidecar entry point on `127.0.0.1:18443` in a separate scratch state
directory, then runs the same pinned runtime and worker through enrollment,
approval, claim loss, controller restart, completion replay, registry
readback, and cleanup. The private transport qualification starts a temporary
OpenSSH server with `GatewayPorts no`, strict temporary host-key verification,
and an exact loopback reverse forward to the sidecar. A bounded peer-restricted
relay binds only the isolated Docker bridge gateway at port 18443 and forwards
only to that loopback SSH listener. It reserves distinct exact IPAM addresses
for the controller and supervisor, verifies each before and after start, and
narrows the peer rule to those two `/32`s with redacted role-derived route
counters. Independent positive controls cover a same-bridge
sibling, the worker network, a second internal bridge, and a **synthetic
LAN-equivalent** bridge. The latter does not establish physical LAN behavior.
Both trusted services must establish traffic through the narrowed route. It
also checks exact-host TLS and denial on tunnel and relay loss. No host
port is published, and the worker network remains internal and isolated. The test
audits one worker launch, one logical claim/start/completion, assignment
counts 0→1→0, zero publications, and released slots. This synthetic hosted
evidence does not establish physical Agentlab or Rurilab readiness.

The separate [private transport runbook](PRIVATE-TRANSPORT-RUNBOOK.md) is for
one separately approved Agentlab transport-only window. It uses the existing
sshd policy without changing host or network settings and does not authorize a
worker lifecycle.

## Local fixture handoff

For a disposable local machine, first check that the Soyuz checkout is clean
and at the exact pinned revision. Review the source lock and config digest,
confirm port 18443 is unused, and check the time before creating the short-lived
certificate. Then prepare into the distinct state directory:

```sh
bash qualification/fleet-conformance/private-combined-fixture.sh prepare "$SOYUZ_CHECKOUT"
```

Preparation is deliberately separate from listening. To start the isolated
local fixture after the listener window is approved:

```sh
bash qualification/fleet-conformance/private-combined-fixture.sh serve
```

Use the exact CA and origin from that new state directory. Keep the control
token inside `.dev.vars` or a mode-0600 header file; do not print it or put it
in command arguments, evidence, or logs. Check the certificate validity and
SHA-256 fingerprint with:

```sh
openssl x509 -in "$PRIVATE_COMBINED_STATE/server.pem" -noout -dates -fingerprint -sha256
```

Use TLS verification with the fixture CA. The script does not renew a
certificate or change host networking.

Stop only the sidecar Wrangler process with Ctrl-C. Verify that
`127.0.0.1:18443` has no listener, retain its manifest and review evidence,
and remove only the exact private-combined state directory after separate
cleanup approval. Do not remove the base fixture paths or restore over them.
Because the sidecar never opens the existing fixture, no backup copy of the
existing D1, identity, certificate, or token is made. If any future action
would edit the existing fixture, stop and require its own owner-approved,
protected backup and rollback plan.

## Physical evidence and approval sequence

This PR does not access Agentlab or Rurilab. A future operator should keep the
following evidence and approvals separate:

1. **Read-only inventory:** preserve the current fixture identity and state;
   record the selected Soyuz commit, Wrangler `main`, config/source digests,
   listener process and port, exact hostname, CA chain, and certificate expiry.
   Verify the existing control-token file's owner and mode without printing
   it. Do not run migrations or write-capable D1 commands against the existing
   fixture.
2. **Registry and heartbeat evidence:** use only the existing token-gated
   registry GET to capture the node fingerprint, generation, state, capacity,
   enrollment expiry, last heartbeat, reported activity, and remote assignment
   count. Compare the fingerprint and generation against the retained local
   identity through the established read-only procedure. Correlate heartbeat
   failures to controller/supervisor and Soyuz health evidence over the same
   time window. Do not attribute failures from a 404 or from missing TLS
   markers alone.
3. **Fixture-preparation approval:** review and authorize the isolated
   sidecar source/config, state path, loopback port, token mode, certificate
   lifetime, local D1/Queue names, and rollback manifest. Keep it disconnected
   from the existing registry identity and production Queue.
4. **Certificate renewal approval:** handle certificate renewal separately,
   only after checking the active certificate and CA dates. Preserve the
   existing identity and certificate state until a protected backup and
   rollback are approved. This fixture preparation does not renew either one.
5. **Single synthetic execution approval:** require healthy exact-head CI,
   reviewed full-lifecycle evidence through the selected fixture entry point,
   healthy read-only registry/heartbeat evidence, and an explicit bounded
   execution window. A green registry preflight or this local smoke alone is
   not that approval.

Until all required physical evidence and separate approvals exist, do not
activate a worker, start an inference, use a live Queue, renew certificates,
or run a physical combined execution.
