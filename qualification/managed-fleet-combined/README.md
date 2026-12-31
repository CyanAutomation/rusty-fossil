# Combined managed-fleet qualification

This gate exercises the released standalone controller and supervisor together
with the real pinned Pi worker and a local, synthetic Soyuz implementation.
It is a GitHub-hosted native ARM64 test only. It does not qualify a physical
host, activate a deployment, publish an image, or use a live Queue, inference
provider, publication service or enrollment.

## Hosted evidence

The [workflow](../../.github/workflows/managed-fleet-combined.yml) verifies the
runtime index's GitHub attestation from the v1.0.14 publisher, then runs one
bounded lifecycle on a GitHub-hosted ARM64 Linux runner. The runner must have a
local rootful Unix Docker socket, no existing containers, and only default
networks. The script rejects custom Docker endpoints and self-hosted runners.
The runtime and worker index pins are fixed in the script. The worker's ARM64
child must match the release contract. The runtime's ARM64 child is resolved
from its attested index and recorded.

The pinned Soyuz source runs in a disposable local Wrangler instance with
local D1 and Queue storage. HTTPS uses a fresh, strictly verified local CA.
No CA is installed in the host or worker trust store. Only the synthetic
controller and supervisor receive the CA and generation-1 identity. The
controller's legacy Queue intake stays paused. A single approved node has
capacity one and the local global cap is one.

The fixture submits exactly one fixed README patch with `PublishMode::None`.
The signed handler commits the claim and the fixture withholds its response.
The controller is stopped and restarted on the same SQLite state, then the
claim response is released. The first successful completion response is also
withheld to exercise the trusted callback outbox. The gate requires the same
logical claim and completion identifiers on replay, one claimed/started/completed
event, one worker create/start, an exact worker-only network attachment and
restricted container policy, successful Pi validation, zero publication
records, a delivered callback and a released local slot. It also checks
unauthorized fixture controls, unsigned heartbeat, wrong CA and wrong hostname.
A failure stops the gate without a second run.

The redacted JSON and SHA-256 are retained as a workflow artifact for 14 days.
They contain no private keys, tokens, prompts, raw request bodies or logs.
Cleanup checks ownership before removing only the unique service containers,
worker, Compose project, locally built image tags and temporary files.
It leaves pulled release images and unrelated resources alone. If cleanup
fails, the gate fails and keeps the restricted temporary directory for
inspection on the hosted runner. No Docker prune or host-wide configuration
changes are used.

Offline tests require only Python:

    python3 -B -m unittest discover -s qualification/managed-fleet-combined -p 'test_*.py' -v

The hosted entry point requires an explicit `--run-hosted` and is intentionally
unavailable on physical Agentlab and Rurilab. Review the successful workflow
run and its redacted artifact before using it as combined entry-point evidence.
A local HTTPS smoke or offline test is insufficient.

## Proposed Agentlab window

This is a review plan. No physical execution configuration, worker launch,
rollback or fixture cleanup is authorized by the hosted workflow or this PR.

1. Review the exact PR head, successful native ARM64 run, attestation and
   redacted evidence. Confirm the v1.0.14 runtime index and worker index and
   child against the signed release. Record the review and approve one
   explicit UTC start and stop time, a single run, and scoped rollback.
2. Immediately before the window, recheck `rf-fleet-v1013-agentlab`,
   `lab_arm_1`, the original
   `$HOME/.local/share/rusty-fossil-v1.0.13-agentlab` state directory,
   loopback port 18081, the local rootful Docker socket and the six retained
   volumes. Verify the controller is healthy, legacy intake paused, supervisor
   execution disabled, and there are no assigned or active jobs or workers.
   Verify the private `soyuz-fixture.test:8443` route, strict CA/leaf validity,
   generation-1 node state and credential validity. Stop on stale trust,
   expired enrollment or any mismatch. Obtain separate scoped renewal approval
   if needed.
3. Review the rendered configuration and exact run-scoped repository,
   workspace, broker, network and credential paths before approving the window.
   The proposed configuration uses the runtime and worker index pins in
   `run_combined.py`, `RUSTY_FOSSIL_QUEUE_INTAKE=paused`,
   `RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE=true`,
   `FOSSIL_SUPERVISOR_EXECUTION_MODE=synthetic` and
   `FOSSIL_SUPERVISOR_SCENARIO=success`. Both trusted processes use
   `https://soyuz-fixture.test:8443`, generation 1 and the scoped CA.
   Use the fixed request in `run_combined.py` and the pinned local source
   commit `13af0760607eb9a898ea4951515df3c10b93d138`. The proposed worker
   limit is 500 mCPU, 256 MiB, 32 PIDs, 16 MiB temporary storage, 300 seconds
   and 64 KiB output. The operator must supply the exact reviewed paths,
   private network and UTC window before any physical configuration.
   Keep publication off, one slot, the pinned worker, the fixed local README
   task and the internal mock inference endpoint.
   Keep publication off, one slot, the pinned worker, the fixed local README
   task and the internal mock inference endpoint. Verify no production origin,
   credential, Queue transport or publication path is present. Start only the
   approved synthetic supervisor and the one signed fixture assignment after
   those checks. Never enable production intake.
4. Require one worker launch, one trusted completion callback, released slot,
   exact README validation and no publication. Use only the approved fault and
   restart sequence if explicitly included in the window. Stop on the first
   unexpected response and preserve redacted evidence outside temporary paths.
5. Return the supervisor to disabled and the controller to paused, preserving
   state and the existing identity. Verify health, no active workers or jobs,
   zero capacity as required by the paused configuration, unchanged retained
   volumes and absence of run-owned resources. Pausing a Soyuz node retains
   its configured capacity. Review and approve a supported fixture-only
   procedure to restore capacity zero before starting. Do not revoke the
   identity or edit database state as a shortcut. Remove only the individually
   approved run-owned resources. Keep the private Soyuz fixture and existing
   state unless separate cleanup is approved.

No Rurilab changes, production activation, live inference, live Queue access,
publication, host-wide networking changes or pruning are part of this plan.
