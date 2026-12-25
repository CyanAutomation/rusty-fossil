# v1.0.9 qualification and next pilot

## Decision

**Packaging and scoped ARM64 checks pass. Stock installation and the next
live pilot remain NO-GO.** Agentlab exhausted Docker's default address pools
and already had port 8080 occupied. The successful offline test used
project-only subnet allocations and a free loopback port. No daemon settings
or existing projects were changed. Released-image positive execution remains
unverified for the proposed task.

## Release evidence

- [Main at #98](https://github.com/CyanAutomation/rusty-fossil/commit/55b66348d19436784dcc6e8717b05a9c13d66225)
  contains the frozen v1.0.9 archive. SHA-256
  `83dc4c94ac0931bcc88e5423ef8c4e4ed7e22806c575c60be6d7e957a7bef09c`
  matches the adjacent checksum and the reviewed file bytes and modes.
  The adjacent checksum alone does not authenticate provenance.
- [Rust CI](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51763554702)
  and [runtime publication](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51763554675)
  succeeded for `ecd1727a5b4da2da6c13e0932fc306a4092f829a`.
  [Pinned worker publication](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51191100261)
  succeeded for `923ebebcd56431d8ab9116fb82149b503727d479`.
- Registry index and platform manifests match the lock. The published runtime
  binary contains the exact worker reference below. The newer
  `df2650cf…` worker cannot replace it without a reviewed runtime pin change.

| Image | Index | ARM64 child |
| --- | --- | --- |
| Runtime | `sha256:4138da3069526e060a8830e979f335005950671ccdaa01a07b1db0462ef4384e` | `sha256:99aa8ccf38b307a50ce2d6d2479da99af8a633e5afdea41420410eda61edce30` |
| Worker | `sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597` | `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45` |

The [lock](../deploy/compose/v1.0.9/bundle.lock.json) also records both AMD64
children and the publication jobs. v1.0.7, v1.0.8 and v1.0.9 were not edited.

## Live canary evidence

The redacted [Page](https://chatgpt.com/space/page_a825c76aa40c81919f55845c1001a895)
reports run `01a2acb6-6c75-7a3b-ac09-845e49564bb7`, one execution and
publication `01a2acb6-d1c0-733d-96fe-eda5ca1bfb6f`. The retained scoped
evidence reports one completed launch and one run-cost record, four gateway
requests and no measured USD cost. [Testacoda #57](https://github.com/CyanAutomation/testacoda/pull/57)
is already merged at `73f90159a622b17eb73bc726165d25c79d41ff5f`. Its
README diff matches the approved metrics link. The Page reports scoped
cleanup. The available redaction does not independently bind the live run to
both exact image child digests or establish a complete teardown inventory.
Do not infer those missing records from the release lock. No callback was
replayed and no PR was recreated.

## Offline host checks

Docker Desktop reproduced `DockerUnavailable` with a host socket group that
did not match the group visible in the container. A disposable diagnostic
with the container socket group exposed the next failure, inability to set
IPC socket permissions on a macOS bind mount. With an isolated Docker volume
for the IPC directory, the supervisor remained stable and the socket was
0600. This diagnostic changed the test environment and does not qualify a
Linux installation. Its controller reported service ready with execution
and Queue intake off.

On separately approved ARM64 Linux/Agentlab, the fixed
`/srv/rusty-fossil-pi` path was initially absent. Stock installation stopped
with Docker's “all predefined address pools have been fully subnetted”
error. The isolated retry used a unique project, a free loopback port, and
four unused /28 subnets selected against the host routes and existing
Docker networks. A temporary Docker wrapper supplied IPAM only to the new
project. The archive and images remained unchanged.

- The exact v1.0.9 helper installed the pinned pair with Queue paused and
  execution disabled. Controller readiness and both service states were
  checked separately. Supervisor running state and restart count were
  unchanged across each five-second observation.
- The IPC socket was 0600 and the generated credential 0400 or 0600.
  Authenticated launch was rejected as `execution_disabled`; an invalid
  token was rejected. Only the supervisor mounted the Docker socket.
- The disabled Pi overlay used the fixed workspace and CA paths. The
  root-owned parent was 0755, the supervisor-owned workspace root 0700 and
  the public CA 0444. A separately isolated, non-root broker using the
  pinned runtime accepted a TLS handshake from a disposable pinned-worker
  probe. The probe could write only its selected workspace, had no Docker
  socket or credentials, and could not connect to an external TCP target.
  The broker had no external network and no inference request was sent.
- Restart and rollback to the compatible v1.0.7 bundle passed readiness,
  stability and disabled IPC checks. The IPC secret remained unchanged.
  Scoped containers and networks were zero after cleanup, and the temporary
  directory and fixed Pi path were absent. Pulled pinned images were left in
  the shared image cache.
- This was a transport and isolation probe, not a supervisor-launched coding
  job. The repository's offline normal-runtime harness passed its fake Soyuz
  and mocked inference lifecycle and restart tests using the pinned
  historical Testacoda fixture and a test-support supervisor. That result
  does not prove positive execution of the released v1.0.9 image.

### Pi overlay signing-key blocker

The frozen overlay mounts the same file-backed signing key into both the
supervisor and broker. Both binaries require private files with no group or
other permission bits. An ARM64 probe with a 0400 synthetic file was readable
by the supervisor identity and denied to a distinct broker identity.
The successful TLS probe above used separate, identically valued private
copies with distinct owners. It did not validate the unmodified overlay's
broker startup or supervisor signing-key access in an enabled mode.

Prepare a reviewed packaging change in a new version if the Pi overlay is
to support distinct service accounts. Mount separate private file copies
for the two identities, verify equality without printing the key, and test
the actual Compose broker and supervisor together. Do not widen permissions
or edit the frozen archive. No runtime-code defect or image-pin change was
established by this test.

## Bootstrap checks

The [ADR 0016 bootstrap](../deploy/bootstrap/README.md) is local tooling under
review. Its manifest digest must come from an independently authenticated
release record. No release assets or qualified bootstrap were published.
The bootstrap requires an explicit version, downloads to files over HTTPS,
verifies the manifest and archive, checks safe extraction and delegates to
the existing helper. Dry-run does not start containers or read credentials.
It rejects occupied ports and existing projects, preserves file secrets,
checks supervisor stability, and leaves a journal for interrupted installs.
It does not configure Docker networking or authorize activation.

The release helper and archive suite passed 41 tests with no skips when
local Unix socket creation was available. The bootstrap passed 16 tests
with no skips. The bootstrap tests use the real
archive and a mocked host/helper for install and recovery. The offline
normal-runtime harness passed 8 test executions across its four invocations.
Its initial run marked three integration cases ignored and then ran those
cases explicitly. See the current CI workflow for repeatable commands.
The Fallow new-only audit passed for all seven changed files.

## Next Testacoda pilot

**Proposal only, NO-GO.** Recheck main and the file blob immediately before
admission. Current main is `73f90159a622b17eb73bc726165d25c79d41ff5f`,
README blob `19ec99b3f1ca1a9459baaa2df60934e09e850f62` and proposed
blob `c1b22d2dd4fc06686133a881a655534d97cd2dc8`. The target
`docs/api.md` exists. The only proposed diff is

~~~diff
--- a/README.md
+++ b/README.md
@@ -31 +31 @@
-See docs/api.md for response details.
+See [docs/api.md](docs/api.md) for response details.
~~~

Use one repository, one task, one concurrent run and only `README.md`.
Reject base drift, additional bytes, files, commands or a different diff.
The released runtime's `testacoda-pr-v1` policy is fixed to the earlier
metrics-link task. It rejects this API-link proposal. A separately reviewed
versioned task policy and compatible new runtime pin and candidate are
required before this proposal can be admitted. Keep the frozen releases
unchanged. No runtime defect was demonstrated by the Linux restart test.

Fresh read-only Cloudflare settings show Soyuz dispatch `false`, synthetic
smoke `false`, and the sole allowlist rule Testacoda/main/PR. Kirisame
reports publishing enabled. These settings do not authorize dispatch.
The authenticated App preflight was **not** rerun. The earlier HTTP 403
remains unexplained and the approved operator token is unavailable here.
Obtain the approved operator environment and resolve that response before
one separately approved read-only preflight. Require HTTP 200 with exactly
`{"status":"verified","repository":"CyanAutomation/testacoda"}`. Stop on
any other result. No GitHub App credentials were read or substituted.

After separate approval, trusted validation must check the exact diff and
required checks before Soyuz may authorize one publication intent and
Kirisame may open one PR. Marc reviews and decides merge. Senku remains
advisory. Reconcile identical retries by run, claim, launch, completion,
intent and PR identities. Reject conflicting retries. Agree the runtime,
request and token bounds and approval window before activation. Record
redacted request and token counts and measured cost where available.
Unmeasured cost stays unavailable. On failure or expiry pause intake,
disable execution and dispatch, stop the scoped worker, reconcile durable
state, verify cleanup and preserve redacted evidence. No replay, merge,
production activation or publication is authorized by this proposal.
