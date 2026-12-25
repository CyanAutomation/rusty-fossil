# Released-image test Queue qualification

Status remains blocked pending separate approval and verification of the mock
route. No Queue, gateway, Worker, or host project has been created or changed.

## Proposed isolated scope

- Use a new dedicated Cloudflare Queue, provisionally named
  `rusty-fossil-v1010-qual-20261225-01`. Confirm the name is unused and record
  its account and ID after approved creation. Do not reuse older qualification
  or production Queues. Queue API permissions may apply account-wide, so use a
  short-lived credential and explicitly approve that scope. Never record its
  value. Use `RUSTY_FOSSIL_CONTROLLED_QUEUE_ID` for the new ID and leave the
  production Queue ID unset. Keep the token controller-only.
- Use the exact runtime and embedded worker indexes in the README, one fresh
  ARM64 project and private state, a unique worker network and fake HTTPS
  Soyuz with synthetic credentials. Confirm a free port, nonoverlapping
  subnets, resource labels and no existing project before installation.
- Permit only the approved test Queue, mock gateway, fake Soyuz and read-only
  Git access to the exact Testacoda repository. The production Git proxy
  requires the GitHub hostname. Confirm anonymous read access and deny write
  credentials and other egress. Stop if the repository cannot be read under
  that scope.

## Mock inference with unchanged images

Cloudflare documents [custom providers](https://developers.cloudflare.com/ai-gateway/configuration/custom-providers/)
on the OpenAI-compatible `/compat/chat/completions` route using model IDs
prefixed with `custom-<slug>/`. A possible route is a dedicated AI Gateway
whose only configured provider points to a separately approved, authenticated
HTTPS mock endpoint. The mock would return deterministic streaming tool calls
for the requested README edit and final completion. Configure the same exact
custom model ID in the Pi worker and broker. Validate that the published
worker preserves the ID and that the gateway forwards only to the mock.

This is a proposed route, with no live verification. Approve the gateway,
mock endpoint, provider authentication, network access, limits and cleanup
separately before provisioning or sending even a synthetic request. Disable
fallbacks and real providers, use no production provider keys, and verify
the route with a synthetic request before starting any workload. Account for
Cloudflare service charges. If any condition cannot be demonstrated, stop.
The gateway's cost-log lookup may need separate read permission and may not
return a cost for a mock response. Record that limitation.

## One-run evidence and teardown

After approval, send one synthetic envelope to the dedicated Queue. Allow
one concurrent worker and a maximum 30-minute window. Use the API README
variant with fake Soyuz claims and callbacks, and capture the exact diff,
validation, launch and callback identities, Queue receipt and ACK. Restart
only the isolated services, then redeliver the same envelope within the
approved scope. Require the same durable run identity, no second launch,
and a confirmed ACK. Capture any mock publication intent without invoking a
real publisher. Stop on unexpected traffic, duplicate work or timeout.

Pause intake and disable execution before a consistent state backup and the
approved v1.0.7 rollback. Verify state format, health and disabled execution.
Remove only the labeled qualification resources, dedicated Queue, mock route,
temporary credentials and private data covered by the approved cleanup scope.
Preserve redacted evidence and confirm the resource inventory is empty.
No production Queue, live inference or workload PR is authorized.
