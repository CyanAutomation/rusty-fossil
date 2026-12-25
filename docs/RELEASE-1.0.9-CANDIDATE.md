# Rusty Fossil v1.0.9 candidate

The [bundle lock](../deploy/compose/v1.0.9/bundle.lock.json) pins the runtime
published from `ecd1727a5b4da2da6c13e0932fc306a4092f829a` and its
compiled-in worker. [Rust CI](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51763554702),
[runtime publication](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51763554675)
and [newer worker publication](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51763554677)
succeeded. The runtime publication and registry inspection identify the
index and ARM64 child below. The [pinned worker publication](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51191100261)
was built from `923ebebcd56431d8ab9116fb82149b503727d479`. Its index and
platform digests remain recorded in the lock.

| Image | Index | ARM64 child |
| --- | --- | --- |
| Runtime | `sha256:4138da3069526e060a8830e979f335005950671ccdaa01a07b1db0462ef4384e` | `sha256:99aa8ccf38b307a50ce2d6d2479da99af8a633e5afdea41420410eda61edce30` |
| Worker | `sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597` | `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45` |

The newer `df2650cf…` worker is incompatible with the runtime's embedded
pin. Changing that relationship requires a reviewed runtime change.
v1.0.7 and v1.0.8 remain frozen. The candidate archive checksum is in its
adjacent .sha256 file. The checksum must be authenticated independently.

## Live canary evidence

The [Rusty Fossil Page](https://chatgpt.com/space/page_a825c76aa40c81919f55845c1001a895)
reports run `01a2acb6-6c75-7a3b-ac09-845e49564bb7`, one execution and
publication `01a2acb6-d1c0-733d-96fe-eda5ca1bfb6f`. The
[Testacoda PR #57](https://github.com/CyanAutomation/testacoda/pull/57)
contains the exact README methodology link and the matching run/publication
identities. A fresh GitHub read shows it merged at
`73f90159a622b17eb73bc726165d25c79d41ff5f`; no merge was performed
by this work. The reported four gateway requests have no USD cost estimate.
Cleanup was reported and production dispatch was previously reported off.
The redacted summary does not independently establish exact live image child
digests, launch/completion counts, or teardown inventory. The table above
establishes the published compatible pair, with live host evidence still
needed to bind every digest to that run. No callback replay or live activity
is required for this candidate.

## Release helper

Run `node --test deploy/compose-v109.test.mjs deploy/compose-release.test.mjs`
and `bash -n deploy/compose/v1.0.9/fossil-release.sh`.
The helper's install, status, restart and compatible rollback are documented
in the [bundle README](../deploy/compose/v1.0.9/README.md). Use a private
0400 or 0600 credential file. The IPC secret is host-only and retained on
rerun. The helper uses separate service health and execution readiness checks.
Rollback requires matching state-format files and a reviewed backup. Stop
work and preserve the old bundle and state before changing versions.

## Next pilot proposal

This is a proposal requiring a fresh operator approval. Use one
`CyanAutomation/testacoda` task with one concurrent run. Pin main to
`73f90159a622b17eb73bc726165d25c79d41ff5f` and permit only
`README.md`. The proposed exact edit changes
`See docs/api.md for response details.` to
`See [docs/api.md](docs/api.md) for response details.`. Confirm the base,
file blob and link target again before admission. Reject any other diff or
base drift. Trusted validation checks the actual diff and approved checks.
Soyuz alone may authorize the validated publication intent, Kirisame alone
may open one PR, and Marc decides merge. Senku remains advisory.

Correlate run, claim, launch, validation, completion, intent and PR.
Identical retries reconcile to the same identities. Conflicting retries
fail closed. Record redacted request counts, tokens and available cost, and
mark missing measurements unavailable. Agree provider limits and a short
activation window before approval. On error or expiry pause intake, stop
the isolated worker, disable execution and dispatch, reconcile durable
state and verify scoped cleanup. Preserve evidence and use the compatible
rollback only after checking state. No historical callback replay, automatic
merge or production activation is authorized.

## Scoped host check

On the local ARM64 Docker Desktop engine, a unique Compose project installed
with synthetic file credentials. /health returned OK and /ready reported
ready=true, executionReady=false and queueIntakeActive=false. Restart and
rollback to v1.0.7 returned healthy controller responses. IPC file mode was
0400 and project cleanup left zero containers. The supervisor was observed
restarting during status checks, so stable supervisor readiness remains
unverified. Offline coding execution was not run in this host check. Diagnose
the supervisor before qualifying the candidate for a pilot. No live
inference, Queue intake or publication was enabled.
