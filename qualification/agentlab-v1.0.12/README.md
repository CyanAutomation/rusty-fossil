# v1.0.12 released-image qualification

**NO-GO for live publication.** Registry provenance has been verified for the
pinned runtime and compatible worker. Isolated synthetic released-image execution passed with a corrected Compose
overlay. Isolated Soyuz/Kirisame preflight and the exact-run and dispatch gates
remain open. No candidate approval is included in the release.

The [registry evidence](registry-evidence.json) records platform manifests,
supervisor hashes, embedded worker pins and BuildKit attestation digests.
Run `python3 qualification/agentlab-v1.0.12/verify-registry.py` to repeat the
read-only verification. BuildKit metadata is cross-checked against successful
GitHub workflow runs and is not an independent signature.

The [candidate release workflow](../../.github/workflows/publish-v1012-candidate.yml)
signs the installer, manifest and archive and publishes their exact bytes and
verification bundles after the reviewed manifest reaches main. It refuses an
existing version. Verify the release assets against the workflow and its exact
main commit before installation. Preserve all v1.0.11 assets.

## Native qualification

Use the [operational pilot](../operational-pilot/README.md) gates. Recheck
Agentlab architecture, Docker controls, project labels, loopback port, routes
and all Docker networks before selecting a new project, data directory and
four nonoverlapping subnets. Install with candidate opt-in, paused intake and
disabled execution. Check health, mounts, IPC and idempotent reinstall.

The optional v4 overlay requires a dedicated Queue, controller-only Queue
credential, private approval directory, scoped Pi root and broker. Use an
isolated fake Soyuz and mock inference for native qualification. The released
broker only accepts the Cloudflare AI Gateway HTTPS endpoint. A dedicated
authenticated custom provider must be verified to route exclusively to the
mock with no real provider or fallback. Do not weaken TLS or use production
credentials. Record exact diff, denied approval, one launch and completion,
restart, redelivery, acknowledgement and scoped cleanup. The test-support
broker does not qualify the released broker.

See the [27 December preparation record](2026-12-27-preparation.md) for the
isolated resources, read-only host inventory, refreshed proposed pins and
remaining gates. A synthetic gateway probe passed. The initial isolated attempt failed before
worker start due to a CA bind-path mismatch and a broker signing-key path
mismatch. A separately approved retry with the local path correction overlay
proved one released-image launch and completion, restart and replay without a
duplicate launch, and pinned v1.0.7 paused rollback. Both projects are stopped.
The frozen release still contains the path defects and needs a reviewed
correction before ordinary deployment.
The qualification-only overlay corrects the supervisor CA bind and broker
signing-key paths. The rendered Compose regression test can be run with
`node --test qualification/agentlab-v1.0.12/test-ca-host-path.test.mjs`.
The mock provider tests run with
`node --test qualification/agentlab-v1.0.12/mock-provider.test.mjs`.
Private one-off host provisioning and activation scripts are not distributed.
Any further activation requires a fresh isolated project and separate approval.

## Isolated control plane

Use fresh Soyuz and Kirisame Workers, D1, Queue, artifact bucket and private
bindings. Disable intake, execution and dispatch. Restrict Soyuz publication
to CyanAutomation/testacoda, main, PR mode. Authenticate only the dedicated
Soyuz caller at the private Kirisame entrypoint and verify the GitHub App
installation scope. The general publisher has no repository allowlist of its
own. Keep shared production bindings unchanged. Record deployed revisions and
resource IDs and require the authorized read-only preflight to return HTTP 200
with the exact repository before requesting activation.

The exact-run, activation and dispatch gates require separate approval.
Stop on any scope, identity, base, isolation, cost or time anomaly. Pause intake
and disable dispatch, reconcile ambiguous publication and remove only
explicitly scoped resources under the approved cleanup plan.
