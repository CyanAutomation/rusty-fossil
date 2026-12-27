# 27 December qualification record

**NO-GO for live v4 or native Queue cutover.** The signed installer and paused
installation passed. A separately approved isolated retry passed released-image
execution, restart, replay and paused rollback with a corrected Compose overlay.
No live run was submitted or approved.

## Isolated mock resources

The dedicated Cloudflare resources were created with owner authorization and
read back. They contain no external model integration.

| Resource | Scope |
| --- | --- |
| AI Gateway and custom provider | Dedicated authenticated mock only |
| Worker | Deterministic synthetic responses |
| Queue and HTTP pull consumer | Dedicated qualification resources |
| Mock expiry | 28 December 2026, 18:21 UTC |

Resource identifiers and credentials are kept in the private operator record.

The gateway requires authentication and BYOK, disables log collection and
caching, and has one retry. Its 20 requests per minute limit is per location.
The Worker independently enforces a transactional total of 20 authenticated
valid requests and the expiry above. It produces deterministic tool and final
streams and never calls another service. That budget does not cap Cloudflare
billing or other account traffic. The mock key is stored in the dedicated
Worker secret and custom-provider configuration. Do not copy it into a worker,
repository or shared evidence.

The initial attempt used one denied and one approved synthetic envelope. The
separately approved retry used one denied, one approved and one replay envelope. The pull consumer has batch size one, two retries,
a 120-second visibility timeout and a one-hour retention period. The resource
is dedicated to qualification. Cloudflare Queue API token permissions are
account-scoped, so dedication of the Queue alone does not scope a token to it.

An unauthenticated direct Worker request returned 401. An OAuth gateway
probe returned 401. With an approved gateway-only Run token, the first
synthetic probe returned 404 with an empty body. The mock was updated to
accept both chat-completion paths and one approved retry returned HTTP 200
with the expected tool stream. The mock now emits the exact v4 edit and its local tests pass. The isolated
retry below also exercised the released broker and worker.

The owner approved a short-lived gateway-only Run token and an account-wide
Queues Read/Write token. Both were created in the dashboard and stored in
private mode on Agentlab, expiring 28 December at 18:21 UTC. The Queue token
is controller-only and the gateway token is broker-only. The owner chose to retain both tokens until expiry after the failed attempt. Cloudflare Queue
permissions are account-scoped even though the Queue resource is dedicated.
Do not expose either credential to the disposable worker. The owner chose to
retain them until expiry after the initial anomaly. Cleanup remains separate. The gateway compatibility route uses the dedicated mock gateway.
No real model was invoked.

## Read-only host inventory

Both hosts reported synchronized UTC clocks. No host configuration or
containers were changed during inventory.

| Host | Architecture and Docker server | Capacity and storage | Existing resources |
| --- | --- | --- | --- |
| Agentlab | ARM64, 29.9.2 | 4 CPUs, about 3.98 GB RAM, 9.6 GB free, 83% used | 61 containers, 48 networks, 6 volumes. The v1.0.12 paused project has two exited containers. |
| Rurilab | ARM64, 26.1.5+dfsg1 | 4 CPUs, about 3.98 GB RAM, 51 GB free, 10% used | One unrelated container, 4 networks, one volume. Rusty Fossil is absent. |

Counts and free space are snapshots. Recheck ports, routes, networks, project
labels, storage and time before any installation. Rurilab needs an explicitly
approved isolated installation and host-specific private state. Neither host
has passed two-node execution qualification.

## Fleet evidence

The local signed conformance harness passed against the pinned real Soyuz
source over loopback HTTPS with local D1 and Queue bindings. It exercised
staged proof and forward rotation, expired proof rejection, two reservations
under a global cap of two and one slot per node, replay and tamper rejection,
fenced lifecycle, duplicate completion, claim expiry and readmission, drain
and revocation. This is control-plane evidence without Docker execution.
See [the harness](../fleet-conformance/README.md).

An ARM64 local build of the updated client and supervisor was smoke-tested
without networking. Its image ID is
`sha256:fd03d24a8eb457984a044f88313141035d82713958ce3d460535da662b28ffc3`.
It is a local, unsigned candidate and has no released registry digest. The
frozen v1.0.12 release was left unchanged. A separately reviewed, signed and
published fleet-capable image is required before the physical test.

## Proposed v4 pins

The Testacoda main and README were rechecked on 27 December. The proposed
base is `9200507a83857756d7474dc7a6abc204da79f77d` and the README blob is
`c1b22d2dd4fc06686133a881a655534d97cd2dc8`. The expected result blob is
`fd88583dfb6877b3664f8b496857c1264ee1e1ec` with SHA-256
`cfce491cf35199f6d85bae3df9a0d9c786c56e259a3e314b0bb7f4f051c3c0d1`.
These pins were checked again at isolated activation. An exact-run approval file was created for the synthetic attempt only. No live approval was created.
Recheck the base and result before admission and follow the separate run,
activation and dispatch approvals in the [operational pilot](../operational-pilot/README.md).

## Isolated Agentlab attempt

The owner separately approved provisioning, a scoped ownership repair, and
synthetic activation and rollback. The released v1.0.12 services started in a
private project. Local service readiness did not establish execution readiness.
The denied envelope was acknowledged with an approval mismatch and no launch.
The approved envelope reached the fake claim/start boundary. Docker created a
worker container but could not start it because the CA bind source resolved to
a directory on the host. The supervisor retried the failed start. The fake
control plane recorded one failure, zero completions and zero publication
evidence. The broker independently exited with a file-not-found error.

Read-only inspection confirmed the released Compose configuration validates
the CA at a container-only path, which Docker then uses as a host bind source.
Docker created a directory at that path. Inspection also confirmed that the
broker's signing-key environment path differs from its mounted secret name.
The isolated project and event monitor were stopped and zero qualification
containers were running. The failed state and event evidence were preserved.
No replay, restart, rollback, live inference or publication was performed.
The owner elected to keep the dedicated tokens until expiry. No resources
were deleted. The unexpected host directory remains for scoped cleanup review.

A local Compose overlay corrects both paths. The rendered Compose regression
test failed against the original paths and passes with the overlay. The frozen
v1.0.12 assets remain unchanged.

## Separately approved isolated retry

The fresh isolated project passed provisioning checks and broker health before
activation. The released v1.0.12 runtime and worker ran with the corrected
overlay, the dedicated mock gateway and Queue, and fake Soyuz. The denied
envelope was acknowledged without a launch. The approved envelope produced
one Docker create, start, exit and destroy with exit code zero. Fake Soyuz
recorded one claim, one start and one completion with the expected synthetic
publication evidence. No real publication occurred.

After restarting the controller and supervisor, the replay was acknowledged
with `run_already_terminal`. The worker event count remained four and the
fake control-plane counts did not change. The pinned v1.0.7 pair then started
with readiness true, Queue intake paused and execution disabled. All isolated
retry containers were stopped and zero were running. Evidence remains on
Agentlab. The initial failed project remains stopped and untouched.

This qualifies the pinned images under the corrected isolated configuration.
The original release configuration still has the two path defects. Incorporate
and review the fixes in a new release before ordinary deployment. No live
inference, live v4 run, real PR or native Queue cutover was performed.

## Remaining qualification and stop procedure

1. Prepare a corrected, reviewed release without modifying the frozen assets.
   Before any live v4 canary, recheck the base and result pins, create a fresh
   exact-run approval and obtain separate activation and dispatch approvals.
   Verify isolated Soyuz/Kirisame preflight, cost and window.
2. Obtain approval for a signed fleet candidate and isolated host projects.
   Stage and compare each node's key proof, drain and pause before rotation,
   verify the new signed heartbeat, and enable only within the approved
   qualification window. Exercise one slot per node, global capacity two,
   replay, expiry, drain, revocation and binary rollback.
3. On an unexpected response stop scoped execution, preserve state and
   reconcile uncertain launches before retrying. Remove only the named mock
   resources under an approved cleanup plan. Expiry does not delete resources.
   Native Queue cutover and live v4 activation remain separate decisions.
