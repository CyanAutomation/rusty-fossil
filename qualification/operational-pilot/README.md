# Bounded Testacoda operational pilot

**Prepared for review. Activation is not approved.** This plan uses the normal
Rusty Fossil → Soyuz → private Kirisame publisher path. It creates no resources,
credentials, runs or PRs. The new `testacoda-pr-v4` profile is source-only and
default-off. It is absent from the frozen v1.0.11 runtime. Qualify and publish
a separately reviewed runtime before using it. Preserve the v1.0.11 release
and its compatible worker pin.

## Proposed change

- Repository `CyanAutomation/testacoda`, ref `main`, PR mode, patch mode.
- Refreshed 27 December 2026 base `9200507a83857756d7474dc7a6abc204da79f77d`, README blob
  `c1b22d2dd4fc06686133a881a655534d97cd2dc8`, verified 27 December 2026.
- In the Portfolio backup section, link the opening
  `portfolio-backup/index.html` reference as
  `[portfolio-backup/index.html](portfolio-backup/index.html)`. Preserve every
  other byte and file mode. Only `README.md` may change.
- Expected result blob `fd88583dfb6877b3664f8b496857c1264ee1e1ec`,
  SHA-256 `cfce491cf35199f6d85bae3df9a0d9c786c56e259a3e314b0bb7f4f051c3c0d1`.
  The trusted validator computes the exact result from the approved Git base.
- Maximum diff 8,192 bytes, one active worker, one run and one PR, at most
  30 minutes of worker runtime. A human reviews the PR. No automatic merge.

Recheck main and its README blob before submission. If either changes, stop
and obtain a new review of the base and exact result. Kirisame must reject a
moved base at publication. Do not silently rebase or widen the task.

## Admission and isolation

The controller requires `RUSTY_FOSSIL_TESTACODA_PR_V4=true` and the supervisor
requires `FOSSIL_SUPERVISOR_EXECUTION_MODE=testacoda_pr_v4`. All other Testacoda
profiles must be off. Set `RUSTY_FOSSIL_TESTACODA_APPROVAL_FILE` and
`FOSSIL_SUPERVISOR_TESTACODA_APPROVAL_FILE` to the same absolute container
path. Mount a dedicated private operator-owned directory read-only into the
controller and supervisor only. Both must run as the file owner. The file must
be regular, non-symlink, single-link, at most 1 KiB, and mode 0400 or 0600.
The worker and broker must never receive it.

After approval of the exact run, create the schema below with the actual
canonical UUIDv7 from Soyuz. The example is deliberately unusable.

```json
{
  "schemaVersion": 2,
  "runId": "<approved canonical UUIDv7>",
  "commit": "9200507a83857756d7474dc7a6abc204da79f77d",
  "readmeBlob": "c1b22d2dd4fc06686133a881a655534d97cd2dc8"
}
```

The controller rejects a different run before claim and retries if the file
is unavailable. The supervisor checks the run, resolved commit and README
object before launch and again before publication. Never change the approval
while the run is active. A new run needs a new approval.

Use a fresh isolated Compose project with private state and dedicated worker
network, and isolated Soyuz and Kirisame deployments with their own Queue,
database and artifact storage. Keep the production deployment unchanged.
Only the supervisor mounts Docker. Only the controller receives the Queue
credential. The worker receives its checkout, prompt, scoped broker token and
CA. Provider, Soyuz, GitHub App and Cloudflare credentials stay outside it.
Use the owner-selected `dynamic/kaseki-agent` gateway route. Observe request
counts, latency and reported usage and cost. Provider charges depend on the
configured route and actual usage. Review the estimate and applicable limits
with the owner before activation.

## Normal publication path

Use the normal authorized Soyuz run submission, claim, start, manifest upload,
validation event, publication intent and completion. The Soyuz publication
reconciler dispatches through its private `KIRISAME` binding to
`PublisherEntrypoint` with caller ID `soyuz` and its dedicated
`KIRISAME_API_KEY`. Kirisame holds the GitHub App credential. No temporary
publisher or GitHub App key belongs in Rusty Fossil.

The normal Kirisame entrypoint authenticates callers and gates publishing.
Its general publisher does not itself impose the Soyuz repository allowlist.
Verify the installation token is restricted to the approved repository and
the isolated receiver accepts only the dedicated Soyuz caller. If those
restrictions cannot be demonstrated, stop and review a receiver-side policy
change before provisioning.

For the isolated Soyuz deployment, restrict
`PUBLICATION_REPOSITORY_ALLOWLIST` to the following rule.

```json
[{"owner":"CyanAutomation","name":"testacoda","modes":["pr"],"baseRefs":["main"]}]
```

Keep `PUBLICATION_DISPATCH_ENABLED=false` until the separate dispatch gate.
The isolated Kirisame publisher must accept only the authenticated Soyuz
caller and fixed Testacoda/main target, with `PUBLISHING_ENABLED` enabled only
for the approved window. Check the App installation scope and private binding
against the actual deployed revisions. If deployment or credentials change,
the authorized operator may request the read-only
`POST /v1/operator/kirisame/preflight` on that Soyuz origin. Require HTTP 200,
`status=verified` and repository `CyanAutomation/testacoda`. Stop on any
other response. The operator token stays outside runtime services.

Source revisions reviewed for this plan were
[Soyuz `99c2354`](https://github.com/CyanAutomation/soyuz/tree/99c2354038fd68f2c86f5b4c332156308a2ca4c3)
and [Kirisame `415eddd`](https://github.com/CyanAutomation/kirisame/tree/415edddb01521b0c50778a206e9ced98ce70b4c0).
These are source revisions, not evidence of isolated deployments.

## Approval and execution gates

1. Review the v4 source and tests. Build and attest a new runtime with the
   compatible pinned worker. Run native ARM64 qualification against the
   released pair with isolated fake Soyuz and mock inference, including
   denied approval, exact diff, restart, redelivery and cleanup. Record image
   digests and provenance. The v1.0.11 qualification does not cover v4.
2. Obtain separate provisioning approval for exact deployment revisions,
   resources, credentials, host project, port, subnets and teardown. Recheck
   current state and provision only the approved isolated resources. Keep
   intake paused, supervisor disabled and dispatch off. Verify isolation,
   service health, private binding, policy and App preflight as applicable.
3. Obtain approval for the exact task, base, result, model route, cost
   estimate and 30-minute window. With intake paused, submit exactly one run
   through Soyuz. Record its returned ID and obtain activation approval for
   that ID before creating the private approval file. Confirm no other
   messages or active workers. Enable v4 and controlled intake only for this run.
4. Obtain separate dispatch approval for the isolated Soyuz and Kirisame
   revisions. Enable publication only after the trusted validation and
   completion evidence match. Observe one publication ID, one branch and one
   open PR. Verify the exact Git diff and checks. Send the PR to human review.
   Do not merge it.
5. Pause intake and disable dispatch. Replay the same envelope only within
   the approved isolated test, if separately authorized. Confirm the same
   durable identities, acknowledgement, no second launch and no second PR.

## Stop and cleanup

Stop on a scope, identity, base, isolation, cost or time anomaly. Pause intake
and disable dispatch first, cancel the active run through Soyuz if necessary,
and stop the scoped services. Reconcile any pending or ambiguous publication
before retrying. Preserve private state and redacted evidence. Under the
approved cleanup scope, remove only the pilot project and dedicated resources,
revoke temporary credentials and confirm the scoped inventory is empty.
Retain shared images and unrelated resources. A rollback requires a consistent
backup and a compatible verified bundle.

## Offline evidence

The v4 tests exercise exact policy matching, approval schema separation,
pre-claim rejection, exact diff validation, lost-response replay and durable
publication identity with a local Soyuz simulator. Run
`cargo test -p rusty-fossil --features test-support --test testacoda_pr_handoff --locked`
and `cargo test --workspace --locked`. These tests do not establish native
released-image execution or live publication. Those gates remain open.
