# Rusty Fossil v1.0.8 candidate

The candidate uses the published images from main at
`8d2a0aca1f7fa6b7549f35731d20a4f420f2e93f` (merged #94). The
[bundle lock](../deploy/compose/v1.0.8/bundle.lock.json) records the full
index and platform digests, source labels and workflow links. The runtime's
embedded worker is `a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`;
the newer worker published from main is not used. No worker pin change or
rebuild is needed.

| Image | Index SHA-256 | ARM64 child SHA-256 |
| --- | --- | --- |
| Runtime | `5b4920148befba1e691f9aae1f055af3cf26728385842bc7ae827dc91386125f` | `82f0f5805f9d4470fe7cc2b8a53d463fadd38f58b2395fa09df2aece7a9f0d44` |
| Trusted worker | `a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597` | `b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45` |

[Rust CI](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51646645371),
[runtime publish](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51646645380)
and [worker publish](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51646645384)
passed after merge. Registry inspection confirmed the index, both platform
manifests and revision labels; the trusted worker source is
`923ebebcd56431d8ab9116fb82149b503727d479`.

The [archive](../deploy/compose/releases/rusty-fossil-compose-v1.0.8.tar.gz)
has SHA-256 `44f6bdc3757ece9fbd31d626d2f947446c279508105fb0738a2c117f54f4ed5f`.
Rollback is the unchanged v1.0.7 bundle with SQLite state format v8. Stop
the candidate and review state compatibility before using the versioned
rollback helper. Its archive SHA-256 is
`0ad8cd292b0a16c3e65906bbf3ff3445e5e0a78ef7e2b15c37302f98c400e6fd`.
Keep the candidate and rollback state separate.

## Isolated qualification

On native ARM64 Agentlab, a fresh Compose project started with intake paused
and supervisor execution disabled. The controller returned HTTP 200 from
`/ready` with `executionReady=false` and `queueIntakeActive=false`.
The supervisor socket was present and its Docker socket GID matched the
host (985). The rendered CA and workspace bind sources matched the host
paths. Only the supervisor mounted the Docker socket; service secrets were
scoped to their declared consumers: controller (Soyuz and supervisor IPC),
supervisor (those plus signing key and CA), broker (gateway token, signing key,
CA and TLS key). No host ports were published. A worker
network probe reached the broker over TLS and could not connect directly
to an external TCP endpoint. The broker and worker used internal networks.

The separate test-support fixture uses the pinned worker, mock inference
and fake Soyuz. Its controller checks the PR scope; the test drives the
production trusted handoff against the disposable workspace. This is source
test harness evidence, not execution by the published controller and
supervisor binaries. The published images were checked for startup only.

The native ARM64 offline PR case passed. It checked the pinned Testacoda
commit and README blob, the exact README change, rejection of expanded scope
and corrupted validation with no intent, and one trusted manifest, validation
event, intent and completion. Lost manifest, event, intent and completion
responses were replayed with the same durable identities. A reconstructed
controller acknowledged the duplicate without another launch or inference.
The separate denied-authorization case also passed. The isolated Compose
project and fixture containers and networks were stopped and removed.

Synthetic fixture evidence (24 December 2026): run
`01a2a9fd-5165-767a-8ff4-fe7ffbe50071`, artifact
`01a2a9fd-7c1f-772d-b3c5-731c0b929654`, validation event
`01a2a9fd-7c1f-772d-b3c5-731dee25d85a`, publication intent
`01a2a9fd-903e-7278-9596-3ad80a55df08`, terminal event
`d241e798-3648-4c09-906e-49537b947549`. No live Queue, inference or
publication was used. The test runner uses a normal `022` umask for the
worker subprocess so the staged read-only prompt is readable by its UID.

## Canary brief — window not started

**NO-GO until the App preflight is authorized and verified.** Recheck the
following pins and settings immediately before any activation:

- [Testacoda main](https://github.com/CyanAutomation/testacoda/commit/f08cd57ae0fb3a92bc7c539ede83e8babd750504)
  `f08cd57ae0fb3a92bc7c539ede83e8babd750504`, README blob
  `98b66347ab5b709095e62e5d827e3ae9b901f7ac`. The only change replaces
  the plain `docs/metrics.md` reference in the source-counts sentence with
  `[docs/metrics.md](docs/metrics.md)`. Diff SHA-256:
  `0a1d68de3ae5a97f67bcfe5d45877cd27934fe09daf001358038789295ff2bfc`.

  ```diff
  -These source counts are estimates. See docs/metrics.md for the scan limits and methodology.
  +These source counts are estimates. See [docs/metrics.md](docs/metrics.md) for the scan limits and methodology.
  ```
- Soyuz deployment version `fe458601-3a68-4700-918d-b87cca9fc5f6` has
  dispatch off, the sole Testacoda/main/PR policy and private Kirisame
  binding. Kirisame version `2b35cb04-46fc-490d-9fca-ca1f7e70ae02`
  (source `f041a6f70fbb20c9e9dda0ce63c17654e1ac3e87`) has publishing enabled
  at the receiver. The Soyuz operator token and Kirisame App private key
  bindings are present as secrets. Binding presence does not verify App
  installation, permission or credential validity.
- Obtain separate authorization and the approved source for the existing
  `SOYUZ_OPERATOR_API_TOKEN` before one read-only
  `POST /v1/operator/kirisame/preflight`. Require HTTP 200 and
  `{"status":"verified","repository":"CyanAutomation/testacoda"}`.
  Do not expose token values. Main rulesets require dependency-review,
  zizmor, worker, portfolio and actionlint checks and a PR.
- After all gates, the already approved window is at most 15 minutes.
  Use the exact v1.0.8 pins, `RUSTY_FOSSIL_TESTACODA_PR=true` and
  `FOSSIL_SUPERVISOR_EXECUTION_MODE=testacoda_pr`; keep the publication-off
  pilot off. Submit one bounded PR request through `POST /v1/runs` with
  the compiled prompt, patch mode, only README.md allowed and at most
  8192 diff bytes. The candidate has no GitHub write credential. A real
  inference provider and its approved model/usage budget require separate
  confirmation; no global cost cap is established here.

  Proposed request body (do not send during preparation):

  ```json
  {
    "repoUrl": "https://github.com/CyanAutomation/testacoda",
    "ref": "main",
    "taskMode": "patch",
    "publishMode": "pr",
    "taskPrompt": "Edit README.md only. On the existing line beginning `These source counts are estimates.`, replace the plain `docs/metrics.md` reference with `[docs/metrics.md](docs/metrics.md)`. Preserve every other byte and do not edit any other file.",
    "changedFilesAllowlist": ["README.md"],
    "maxDiffBytes": 8192
  }
  ```

  Omit validation commands, alternate allowlists and lint cleanup.
- Expect one trusted validation, completion and intent and one open,
  unmerged `kirisame/p/<publicationId>` PR. Duplicate delivery must reuse
  durable identities without another launch. Stop on drift, unexpected
  results or uncertain delivery; reconcile read-only before any identical
  retry. At stop or expiry pause intake, disable supervisor and dispatch,
  verify dispatch off, and clean up only the isolated candidate. Do not
  merge the PR. No window was started during preparation.
