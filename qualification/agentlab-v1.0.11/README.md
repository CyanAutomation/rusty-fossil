# Agentlab v1.0.11 qualification

**NO-GO for production or a workload PR.** The registry pair is verified.
Installation, released-image execution, restart, replay and rollback on
Agentlab remain unqualified. No Queue, gateway, token or task was created.

## Release evidence

Rust CI [51859284981](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51859284981),
[runtime publication](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51859284990)
and [worker publication](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51859284993)
completed successfully for `c1ab8266e44b69f28ecd3c411d598deb23bfabdb`.
The compatible worker was published by
[51191100261](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51191100261)
from `923ebebcd56431d8ab9116fb82149b503727d479`.

[Registry evidence](registry-evidence.json) records the content-addressed
indexes, platform manifests, supervisor hashes, embedded worker pins and
attestation digests. Run `python3 qualification/agentlab-v1.0.11/verify-registry.py`
for a fresh read-only check. It verifies registry content hashes, the two
supervisor binaries, OCI revisions, SPDX subjects, SLSA source metadata and
workflow IDs. BuildKit statements are content-addressed metadata, not
independent signatures. Their source claims are cross-checked against the
successful GitHub runs. The newer worker published from the merge has a
different index and cannot replace the worker embedded in either supervisor.

The installer and manifest require the signed GitHub attestation described in
[bootstrap](../../deploy/bootstrap/README.md). The workflow runs on main after
review and merge. Verify its signer, source ref and approved commit before use.
The checked-in manifest and checksum alone do not authenticate the installer.
No signed attestation or release asset is claimed before that workflow runs.

## Proposed host qualification

Obtain approval for a fresh project, private data directory, port, four
subnets and a bounded window before changing Agentlab. Recheck all values at
execution time. The read-only check on 25 December observed Linux ARM64,
Compose 5.6.1, required memory/CPU/PID controls and built-in seccomp. The
proposed project had no containers, networks or volumes and loopback port
18081 was available. Four candidate /24 subnets in the 10.251.90.0 through
10.251.93.0 range did not appear in the displayed routes. Run the bundle's
network preflight against all route tables and Docker networks before use.
These observations do not reserve resources.

After the installer attestation is independently verified, install the
published candidate with explicit candidate opt-in and a synthetic HTTPS
Soyuz endpoint and synthetic credential. Use a fresh project and private
state. First run the stock dry run and install with intake paused and
execution disabled. Verify service health, IPC, no public binding, the
supervisor-only Docker socket and controller-only Queue credential when
present. Re-run the identical install and check for no service restart.

For a separately approved positive test, preserve the exact runtime and
embedded worker images. The released gateway accepts only the Cloudflare
AI Gateway HTTPS endpoint. The local mock endpoint requires a test-support
build and cannot qualify the released binary. The production Queue client
also uses Cloudflare's API. A dedicated test Queue is needed for that client
unless a supported released transport is demonstrated. Obtain separate
approval for the Queue, short-lived least-privileged token, gateway and mock
route before provisioning or sending anything. Do not use a production
Queue or provider key.

Cloudflare documents
[custom providers](https://developers.cloudflare.com/ai-gateway/configuration/custom-providers/)
through the OpenAI-compatible route with a `custom-<slug>/<model>` model.
A dedicated gateway with only an authenticated HTTPS mock upstream may
support the released broker. Verify routing, streaming tool calls, exact
model identity and absence of real providers or fallbacks before task
activation. Account for Cloudflare service charges and obtain a cost ceiling
from the owner. No provider inference is authorized. The public GitHub
read-only path must remain permitted for the exact Testacoda repository;
the production proxy rejects private destinations. Do not disable TLS or
weaken the proxy to force a local fixture.

Propose one synthetic v3 task, one worker, and a maximum 30-minute window.
Use fake Soyuz claims and callbacks, a private per-run approval, a dedicated
worker network and separate signing-key copies. The approval must bind the
synthetic run ID and the verified Git commit and README blob. The Pi overlay
contains fixed host paths. For host isolation, use a reviewed qualification
copy with fresh scoped paths and record its exact diff. Never modify an
existing host path or use production credentials.

Require a single claim, launch, exact README diff, trusted validation, one
completion and one fake publication intent. Record redacted identities and
prove the worker cannot reach host, LAN, internet or metadata directly.
Confirm broker access and mounts, UID/GID, network membership, and that the
worker receives no Queue, publishing or Docker credentials. Restart only the
isolated services and redeliver the same envelope. Require the same durable
identities, confirmed acknowledgement and no second launch or intent.

Stop on unexpected traffic, wrong identities, duplicate work, failed
isolation or timeout. Pause intake and disable execution. Take a consistent
private backup with the isolated services stopped, then verify the frozen
v1.0.7 bundle and its compatible state format before the approved rollback.
Verify health and disabled execution. Remove only resources bearing the
approved project labels and the dedicated test resources explicitly covered
by cleanup approval. Revoke any separately approved temporary token and
confirm the project and test-resource inventory is empty. Preserve redacted
evidence. Never prune shared resources or change daemon settings.

## Kirisame operator source

The live Soyuz binding lists `SOYUZ_OPERATOR_API_TOKEN` as `secret_text`.
This does not establish caller possession. Repository searches and the
previous inventory did not identify an approved source. Loss is unconfirmed.
Ask the Soyuz credential owner to check the approved secret manager and audit
records. Record only owner, item reference and access status.

If loss is confirmed, seek separate approval for the coordinated
[rotation plan](../agentlab-v1.0.10/KIRISAME-OPERATOR-ROTATION.md). The Worker
has no previous-token slot, so plan for a brief operator-route outage.
After the approved source is available, request one authenticated
`POST /v1/operator/kirisame/preflight`. Require HTTP 200 and
`{"status":"verified","repository":"CyanAutomation/testacoda"}`. Stop on any
other result and investigate before another attempt. Keep dispatch off.

## Remaining canary gate

After qualification and authenticated preflight pass, refresh dispatch-off,
the Testacoda-only PR allowlist, App scope and current Testacoda main and
README blob. Prepare a single-run, one-PR API-link brief with the exact diff,
activation window, cost and stop procedure. Obtain separate approval before
creating the private v3 approval or enabling dispatch. Recheck Git objects
before execution and publication. No automatic merge is authorized.
