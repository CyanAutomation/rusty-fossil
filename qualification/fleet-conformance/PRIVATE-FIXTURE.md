# Private managed-fleet Soyuz fixture

This is source preparation for an operator-reviewed Mac mini window. It has
not been used to provision either physical node. The local-only Wrangler
worker is never deployed. Its D1 and Queue bindings use the private local
state directory. It exposes the reserved HTTPS origin
`https://soyuz-fixture.test` on one explicitly supplied RFC1918 address.
The separately selected port 8443 provides an unprivileged alternative.

The wrapper permits only signed fleet worker routes, health, and a small
set of control routes protected by a random Mac-only control token. The
existing Soyuz handler verifies signatures and fences. No publication,
client API, dashboard, or legacy bearer route is exposed. Worker URLs are
preserved for signature verification. Control requests are translated to
loopback only after the token check. The base private fixture selects
`src/rf-private-fixture.ts`; it does not expose the hosted combined worker's
`/__rf/combined/status` route.

The read-only `GET /__rf/registry/{nodeId}` control is available only through
the exact HTTPS origin and the fixture control token. It returns schema
version, the requested node's fingerprint, generation, state, capacity,
pending-enrollment expiry classification, last heartbeat time, reported
activity, and the count of remote claimed/running/cancel-requested
assignments. It omits public keys, tokens, run IDs, and request bodies. The
route performs reads only; the smoke test proves an expired pending synthetic
identity is returned twice with identical output. The unit test exercises the
read-only D1 call and fails if the helper attempts a write.

## Interpreting a combined-status 404

The normal prepared fixture uses `src/rf-private-fixture.ts`. Its exact route
allowlist rejects `GET /__rf/combined/status` with 404, whether or not the
control token is supplied. The hosted combined qualification stages
`combined-worker.ts.in` as `src/rf-combined.ts` and explicitly changes the
temporary Wrangler `main` to that file. Only that entry point implements
`/__rf/combined/status`; its missing or incorrect control token returns 403.

For a read-only diagnosis, first verify the requested hostname, port, CA, and
leaf SAN. Then inspect the selected `main` in `wrangler.rf-private.jsonc` and
the exact local fixture files. A 404 from the base entry point is an expected
route mismatch, not evidence about registry identity or heartbeat cause. A
403 means a known control route reached an auth or development-host guard;
check local config and token-file presence/mode without displaying the token.
If the configured combined entry point should serve the route but returns
404, stop and check its staged source, route path, and the running process
configuration. Do not change D1, retry enrollment, or infer that a route
failure is an identity failure.

For heartbeat correlation, compare the local identity fingerprint and
generation with this readback, then compare the request time window with
`lastHeartbeatAt`, the actual HTTP status/error code, and TLS/route evidence.
`pending_expired` is consistent with a registry rejection only when the same
identity and generation are shown and the request has a matching registry
response. A missing HTTP/TLS marker, transport failure, 404, 403, or 503 does
not establish expired enrollment. The readback reports current state; it
cannot explain past failures on its own.

| Redacted observation | Read it as |
| --- | --- |
| No HTTP response or TLS verification failure | Route or transport evidence is missing; registry expiry is not established. |
| HTTP 404 on `/__rf/combined/status` with the base private entry point | Expected missing route. Check the configured `main`; the combined wrapper is a separate entry point. |
| HTTP 403 on a known control route | Check development mode and the local control-token file/permissions. Never print or copy the token. |
| HTTP 503 with a registry-unavailable code | Registry read failed; do not interpret this as an expired identity. |
| HTTP 401 with matching node fingerprint/generation and `pending_expired` | Consistent with an expired pending identity only if timestamps and response code line up for the same attempts. It is not proof of cause by itself. |
| HTTP 401 with no matching expired pending readback | Investigate signature, generation, replay, and registry identity evidence separately. |

## Prepare and serve

Both steps require the separately approved provisioning window. Use a
clean Soyuz checkout at
`39d6a6b989f686f76efd04e839a1687ad1d4c84a`, Node 26 or newer, Git,
Python 3, npm and OpenSSL. Confirm the selected private IP belongs to the
Mac mini and the route and port 443 are appropriate. The script never uses
sudo or changes system DNS, trust, firewall, or Docker configuration.

```sh
bash qualification/fleet-conformance/private-fixture.sh prepare "$SOYUZ_CHECKOUT" "$MAC_PRIVATE_IPV4"
# Inspect the prepared scope and obtain approval to start the private listener.
bash qualification/fleet-conformance/private-fixture.sh serve
```

If separately reviewed and approved, append `8443` to both commands to
select `https://soyuz-fixture.test:8443`. The selected port must also be
passed to the paused renderer. The route rejects every other origin.

Preparation creates only
`$HOME/.local/share/rf-fleet-v1014-soyuz-fixture`. It clones the pinned
source, installs its locked dependencies in that directory, applies local
D1 migrations and generates a one-day CA and matching TLS leaf. Before
serving, the script verifies the chain and requires at least one hour of
remaining validity on both certificates. If this check fails, preserve the
existing state and obtain scoped approval to re-prepare. Any replacement CA
must be copied to approved node paths through the separately approved process.
The CA
private key, TLS key and control token stay on the Mac. Copy only `ca.pem`
to each approved node's scoped CA path. No host is enrolled by this script.
The listener requires port 443 to be available to the non-root account.
If it cannot bind, stop and review the route. Do not use sudo or change
the host trust store as a workaround.

Verify the certificate chain and SAN against the exact origin from each
trusted controller/supervisor route before enrollment or service startup.
The container-local mapping is supplied by the reviewed paused renderer.
The node must remain pending or paused with no claims before paused service
startup. Operator control requests require the Mac-only token in
`soyuz/.dev.vars`; never copy or print that file.

Port 8443 uses the separate directory
`$HOME/.local/share/rf-fleet-v1014-soyuz-fixture-8443`. Existing state is
never overwritten. Selecting a port does not authorize starting a listener.

Stop the foreground listener with Ctrl-C and verify only its listener and
processes stopped. Preserve the fixture directory, keys, D1 state and
node identities. Deletion, rollback and any restart require the separately
scoped operator approval. The script deliberately refuses to overwrite
an existing fixture.

## Evidence

The CI smoke runs preparation for both ports on an isolated Linux runner and tests TLS on
loopback using the reserved hostname and generated CA. It checks route
denial, the expected combined-status 404 from the base entry point, and
authenticated read-only registry status using a synthetic expired pending
identity. It cannot establish Mac port
availability, cross-subnet reachability, native ARM64 execution or the
two standalone entrypoints' full lifecycle. Those require separate
evidence. Run the unit tests with

```sh
node --test qualification/fleet-conformance/private-route.test.mjs
```
