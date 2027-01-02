# Combined managed-fleet qualification

This hosted-only gate runs the frozen v1.0.14 controller and standalone
supervisor, then launches the exact pinned Pi worker against one local
README-only synthetic task. It is not physical-host evidence and does not
activate a deployment, publish an image, use a live Queue, call real inference,
or publish a result.

## Hosted evidence and pins

The [workflow](../../.github/workflows/managed-fleet-combined.yml) verifies the
runtime index attestation from source commit
`834e582517fdc7909e32077471791d3f6ce22dcf` and the v1.0.14 publisher workflow.
The test then compares both native ARM64 children to the frozen release pins:

| Image | Frozen OCI index | ARM64 child checked by this gate |
| --- | --- | --- |
| Runtime | `sha256:e6d66207473a2e05b5edeb4baa23934100cbd3f7bea08551576f332b14c39929` | `sha256:e7d69210df2b5dd9fff76fea2c08d0fc9a526e274f5bd4864b4c033e1b0b197d` |
| Pi worker | `sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597` | `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45` |

Combined execution runs only on a GitHub-hosted native ARM64 runner, matching
the Pi architecture. This gate does not execute a combined AMD64 lifecycle.
The runtime index is attested; no image is rebuilt or retagged by this test.

The runner must be rootful Linux ARM64 with a local Unix Docker socket, no
existing containers, and only default networks before the gate creates its
scoped resources. Resource preflight requires at least 4 CPUs, 3 GiB of
reported memory, and 8 GiB free at both the Docker storage root and the
temporary workspace. The evidence records those values. If a check is missing
or below its threshold, the test stops before creating its fixture network.

## Private fixture route

The test creates one uniquely labeled Docker bridge with `--internal` and
IPv6 disabled. The
released runtime containers and the enrollment container attach only to that
bridge. They resolve `soyuz-fixture.test` to that bridge's gateway and trust
only the fresh local fixture CA. Wrangler listens on the gateway address, not
on a host-wide interface. Host-side controls use a loopback-only TCP forwarder
whose destination is fixed to that gateway and fixture port. The controller's
readiness endpoint uses a separate loopback-only forwarder to its verified
address inside the same private subnet; neither trusted service publishes a
host port. The worker remains attached only to the existing `pi_worker_internal`
network, with the exact five audited mounts and existing capability, identity,
resource, and read-only constraints. No route, host firewall, daemon setting,
or host networking mode is changed.

The combined control routes exist only because this hosted runner stages
`combined-worker.ts.in` as `src/rf-combined.ts` and selects it as the local
Wrangler `main`. The existing private-fixture runbook selects
`src/rf-private-fixture.ts`, whose explicit route allowlist intentionally
returns 404 for `/__rf/combined/status`. Do not attribute a 404 from that
base entry point to registry or credential state. Its separate
`/__rf/registry/{nodeId}` readback is token-gated and read-only; it reports
only a fingerprint and bounded state fields, never key or run contents.

The registry readback is only an identity and remote-assignment preflight. It
does not show the combined fixture's fault controls or event history. The base
private fixture still returns 404 for `/__rf/combined/status` with either a
missing or valid token because that route is not in its selected entry point.
The hosted run's controlled lost-response, restart, replay, and event-audit
evidence applies to its disposable synthetic D1 state only. It does not make
Agentlab ready for a combined physical execution.

The separate [private-combined fixture](../fleet-conformance/PRIVATE-COMBINED-FIXTURE.md)
wraps that pinned fault worker behind an exact loopback origin, token-gated
controls, and redacted status/result projections. The workflow has a separate
hosted native ARM64 job that runs the full signed lifecycle through the exact
new sidecar entry point. Wrangler stays on `127.0.0.1:18443` in its own scratch
state; the job exercises a temporary SSH reverse forward with `GatewayPorts
no` and strict host-key verification. It reproduces the frozen v1.0.13
network roles: the controller attaches to `controller_internal` and
`controller_egress`, while the supervisor attaches only to `supervisor_egress`.
Separate bounded relays bind only the controller and supervisor egress gateway
addresses; each accepts only that inspected role's exact `/32` and forwards to
the same loopback reverse listener. Credential-free probes verify their actual
source IP, gateway, TLS identity, and HTTP denial. Redacted per-listener
counters identify each role and record cross-role route attempts; they count an
ACL denial only when an attempt reaches that listener. Same-egress sibling
controls directly verify that each listener denies an untrusted peer. The
isolated worker, another bridge, and a synthetic LAN-equivalent bridge have
independent positive controls. The job checks fail-closed tunnel and
per-listener loss/recovery before the synthetic lifecycle. The synthetic LAN
comparator does not prove physical LAN behavior. The older combined-worker
entry point still has its separate hosted lifecycle job. Neither synthetic
result is physical registry or heartbeat evidence.

The [private transport runbook](../fleet-conformance/PRIVATE-TRANSPORT-RUNBOOK.md)
documents one separately approved Agentlab transport-only window. It does not
authorize a worker lifecycle or changes to sshd, bridge, firewall, or host
network settings.

The gate audits each trusted container's exact network and fixture host
mapping, rejects every host port binding, and verifies the controller proxy
target lies inside the inspected private subnet. It verifies the private
network label and `Internal` flag, then removes that network only after its
owned services have exited. The network and container cleanup checks fail
closed if ownership or attachment differs.

## Lifecycle and controls

The pinned Soyuz source runs in local Wrangler with local D1 and Queue storage.
One synthetic node is enrolled, approved for one slot, and enabled. Before
approval, actual signed claim requests must prove that pending admission is
rejected with 401 and generation 2 is rejected as stale with 401. After
approval, an actual signed claim with an invalid schema must be rejected. The
lifecycle then submits one fixed README task with `PublishMode::None`. The
signed claim commits while the
fixture withholds its response. The controller is stopped and restarted on the
same SQLite state; claim and completion retries must each preserve one logical
request ID and occur exactly twice. The first successful completion response
is withheld to exercise the durable callback outbox.

While the first claim occupies the only slot and the controller is stopped for
the replay boundary, a fresh signed claim must receive `204 No Content`. It
creates no second task or worker launch.

The gate requires one worker create and start, one claimed/started/completed
event, the exact worker image ID and security policy, successful local README
validation, zero publication records, one delivered completion, and a released
slot. It also checks unauthorized fixture controls, unsigned heartbeat, wrong
CA, wrong TLS hostname, pending and stale signed claims, an invalid signed
claim, a tampered signed claim, and a claim rejected while the slot is
occupied. Any missing evidence, unexpected duplicate, route
mismatch, extra mount, unexpected image, or cleanup failure fails the gate.
The registry readback must match the synthetic worker fingerprint, generation,
enabled state, and one-slot capacity. Its remote assignment count must move
from zero to one while the claim is active and return to zero after completion;
the response contains no public key or run ID.

The workflow retains bounded redacted JSON evidence and its SHA-256 for 14
days. It does not retain raw credentials, keys, request bodies, prompts, or
service logs. Cleanup removes only labeled fixture containers, the worker,
scoped Compose resources, temporary fixture images, the private bridge, and
temporary files. Pulled release images and unrelated resources are left alone.

Offline entry-point tests:

```sh
python3 -B -m unittest discover -s qualification/managed-fleet-combined -p 'test_*.py' -v
```

The hosted lifecycle requires `--run-hosted` and rejects non-hosted and
non-native runners. Offline tests and local HTTPS checks do not establish the
combined release behavior. Review the exact-head hosted ARM64 run and its
redacted artifact.

## Future Agentlab execution overlay

This is a bounded plan for a separate review. This PR performs no physical
configuration, worker launch, enrollment renewal, fixture cleanup, or rollback
on Agentlab. A successful hosted ARM64 result is required but does not approve
the physical task. The operator must provide the exact reviewed and approved
merged `main` SHA; do not infer a candidate SHA from a branch head or use a
floating `HEAD`.

The current physical fixture path is not qualified for the requested combined
fault gate. Do not change the existing `wrangler.rf-private.jsonc` `main` to
`combined-worker.ts.in`, do not use the hosted harness on the real fixture,
and do not treat a successful registry readback as a substitute for fault
injection and event audit. This follow-on adds a separately isolated
private-combined entry point with exact source/config digests, strict
token/host/method authorization, and synthetic local D1/Queue state. Its
preparation, backup, and rollback requirements are listed in [the private
fixture upgrade plan](../fleet-conformance/PRIVATE-FIXTURE.md#separate-combined-fixture-upgrade).
The existing fixture state and registry rows remain untouched. Physical
combined execution stays gated on exact-head hosted ARM64 proof through the
new sidecar plus current Agentlab read-only evidence and separate approvals.

Before any separate approval, review the final exact-head CI, attestation,
frozen ARM64 runtime and worker children, and redacted combined evidence. Then
recheck Agentlab's architecture and daemon, UTC clock, paused controller,
disabled supervisor, queue intake, capacity, active assignments, workers,
ports, network, state path, six retained volumes, disk headroom, and exact
run-owned resource labels. Recheck the enrolled node generation, certificate
chain and hostname, CA and identity file permissions, and every credential and
certificate expiry. If any value is stale, expired, or different, stop. There
is no automatic renewal; renewal needs its own explicit approval.

Use only the existing explicitly scoped private route to
`soyuz-fixture.test:8443`. Confirm the route terminates at the approved local
fixture over its private interface, has no public or host-network fallback,
and presents a currently valid certificate for the exact hostname under the
scoped CA. If the route or trust chain cannot be proven, stop without
configuration changes. Do not add a host route, firewall exception, global
listener, or daemon networking change as part of this plan.

The proposed overlay remains paused and synthetic: legacy Queue intake paused,
supervisor execution disabled until the approved start, one slot, one fixed
README-only request, `PublishMode::None`, the frozen runtime and worker pins,
the internal mock inference endpoint, and no production origin, credential,
Queue, inference, or publication path. Confirm the exact rendered paths,
worker network, mounts, resource limits, certificate route, and fresh
enrollment lifetime before the operator authorizes one bounded UTC window and
one run. No second run or renewal is implied.

During that separately approved window, require the single worker launch, the
signed assignment and completion replay across the reviewed restart boundary,
exact README validation, one completion callback, zero publications, and a
released slot. Stop on the first unexpected status, identity, trace, network,
image, or resource value. Preserve only allowlisted redacted evidence. For
rollback, disable supervisor execution and keep Queue intake paused; confirm
no active run, no assignment or callback pending, no worker, the expected slot
state, unchanged retained volumes, and absence of run-owned resources. Keep
the existing identity and state. Remove only individually reviewed run-owned
resources; do not revoke, edit database rows, prune, or clean the existing
fixture as a shortcut.

Operator approval of this overlay and the exact execution window remains a
separate gate after hosted evidence review. No Rurilab changes, production
activation, real inference, live Queue access, publication, or physical host
operation is included here.
