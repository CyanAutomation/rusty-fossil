# v1.0.11 candidate qualification

## Decision

**Local offline policy and native ARM64 build passed. Installation and execution
remain unqualified.** Do not provision Cloudflare tokens, activate intake, send
a task, publish a workload PR or use live inference on the strength of this
record. No existing host project or daemon configuration was changed.

## Approved task and policy

A read-only fetch of Testacoda main returned
`e3a1b2fe9c5a6c5314b30c25b0c1826579b730ee`. Its README blob is
`19ec99b3f1ca1a9459baaa2df60934e09e850f62` and the exact line
`See docs/api.md for response details.` occurs once. The replacement is
`See [docs/api.md](docs/api.md) for response details.` All other bytes must
remain unchanged, and README.md must be the only changed regular file.

The new opt-in `testacoda-pr-v3` profile retains the fixed repository, main
ref, prompt, PR mode, file allowlist, diff bound and trusted byte validation.
The legacy v2 profile retains its release-owned pin. V3 requires a separate
operator-owned approval for exactly one run ID, commit and README blob.
The controller checks the approved run ID before claim or start. The
supervisor compares the resolved main commit and Git README object with
the approval before launch and before publication. Recovery also checks the
approval. A missing, malformed, changed or mismatched approval fails closed.
Queue data cannot create the approval.

The supervisor reads an absolute, regular, non-symlink file owned by its
effective UID, with no group or other permissions and one link. Limit the
file to 1 KiB. Mount only a dedicated private approval directory read-only
into the controller and supervisor. Both must run as the file owner. Do not
mount it into the worker or broker. The controller retries if the file cannot
be read and acknowledges a mismatched run without claiming it.
The approval format is below. The run ID is a canonical UUIDv7 supplied by
the separately approved task. This example is not an active approval.

```json
{
  "schemaVersion": 1,
  "runId": "<approved canonical UUIDv7>",
  "commit": "e3a1b2fe9c5a6c5314b30c25b0c1826579b730ee",
  "readmeBlob": "19ec99b3f1ca1a9459baaa2df60934e09e850f62"
}
```

For a future separately approved run, set
`RUSTY_FOSSIL_TESTACODA_APPROVAL_FILE` and
`FOSSIL_SUPERVISOR_TESTACODA_APPROVAL_FILE` to the same absolute container path,
select `testacoda_pr_v3` on the supervisor and explicitly opt the controller
into `RUSTY_FOSSIL_TESTACODA_PR_V3=true`. Defaults remain disabled and intake
paused. Recheck main immediately before the run. A changed main requires a
new reviewed approval and matching README blob, without rebuilding the
runtime. Never edit an approval for an in-flight run. Removing it may require
manual recovery review. Use a new run ID for a new approval.

## Verified locally

- Base `0376c99b95af673be01534afe08a196faf9ab7ee` from a fresh clone of main.
  The candidate is a local change set. The [bundle lock](../deploy/compose/v1.0.11/bundle.lock.json)
  records the source fingerprint and pinned build bases.
- Rust workspace tests passed, 260 passed and 4 ignored. Clippy passed with
  warnings denied. Four offline handoff tests passed with test support,
  including exact-edit rejection, lost-response replay, duplicate delivery and
  pre-claim approval enforcement against fake Soyuz. The new intake regression failed before the fix with one
  unapproved claim and passed afterward with zero claims or starts. It also
  checks missing approval and a matching approval. These tests do not execute
  the released controller.
- Approval tests cover run and commit mismatches, invalid hashes, unknown
  fields, unsafe permissions and symlinks. Workspace tests check the actual
  Git commit and README object. The source tests use synthetic repositories.
- Native Linux ARM64 Docker build passed. Local image ID
  `sha256:39cffada3b352d9dd3c2643e72ddb5f899263d04d9133cab4c9d8397ffd0fa85`.
  Network-disabled, read-only inspection confirmed the embedded worker
  `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`.
  Both images were inspected as Linux ARM64. The runtime is a local image ID
  without a published index or independent release attestation.
- Bootstrap tests passed 24/24, network preflight tests 3/3, and the
  Compose suite passed 49/49. Shell syntax passed. Fallow
  staged and main-based new-only audits passed with one warning about
  registering the new Compose test as a support entry. No test exclusions
  were added. The bundle and bootstrap manifest are local candidate artifacts.
  Their checksums do not establish independent provenance.

## Remaining gates and cleanup

For repair commit `4498e4a15278beae4ef6387183c1224427361f07`, hosted
[Rust CI](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51857698849),
[native AMD64 and ARM64 image builds](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51857698855)
and [Fallow](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51857698856)
passed. The PR workflow skipped image publication. A real isolated Agentlab
installation, released-image execution, restart, replay, rollback and scoped
cleanup remain unverified. The approved Kirisame operator source remains
unresolved. No Cloudflare tokens, queues or gateways were created for this
candidate. No live task, callback replay, publication or inference occurred.

Use a fresh isolated project and private state directory for any future
approved install. The bootstrap requires explicit candidate opt-in, an
independently authenticated manifest digest and the exact preloaded images.
Keep existing projects and daemon settings unchanged. Recheck the actual
host, port, subnets and image identities before requesting the next gate.
The compatible v1.0.7 rollback bundle and all frozen releases remain intact.
