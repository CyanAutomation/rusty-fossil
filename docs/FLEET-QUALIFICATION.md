# Two-host qualification after integration

The integrated Rust and Soyuz changes have passed local signed
[cross-repository conformance](../qualification/fleet-conformance/README.md).
The harness uses the pinned real Soyuz Worker source with local D1 and Queue
bindings over HTTPS. It covers staged rotation, capacity, replay and tamper
rejection, lease expiry and readmission, drain, revocation and forward key
rollback. Physical two-host execution and binary rollback remain unqualified.

Read the [managed fleet runtime and qualification](MANAGED-FLEET-RUNBOOK.md)
before proceeding. Agentlab and Rurilab were inventoried read-only on
27 December. Rurilab has no Rusty Fossil installation. The local ARM64 candidate
has no signed published release digest. Obtain approval for a signed
fleet-capable candidate and isolated host projects before installing it.
Native Queue cutover remains a separate decision. Do not run a bearer
controller alongside an enrolled identity.

For the v1.0.13 Agentlab/Rurilab host plan, use the current
[physical-host handoff](../qualification/agentlab-v1.0.13/HANDOFF.md) and
[managed-fleet synthetic fixture notes](../qualification/managed-fleet-fixture/README.md).
The existing v1.0.13 runtime pin does not include the new test-only fixture
feature described there. A separate PR-only build path now compiles both
controller and supervisor with the qualification feature, validates native
AMD64/ARM64 builds, and emits unpublished per-architecture OCI artifacts. It
does not produce a registry pin or authorize installation.

1. Record the current merged Rust and Soyuz SHAs and the signed candidate release digests. Check identical signing vectors against the reviewed Soyuz contract. Require a signed registry digest for the feature-enabled runtime from normal reviewed release CI before any install. The currently trusted Pi worker remains `sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`, with AMD64 child `sha256:90d5f5c8203a858fdb256c26d61659d71362a07474039865b006ca4015c7b37f` and ARM64 child `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45`. Verify those exact manifests from the pinned reference. Do not substitute the newer main worker index without a reviewed trust-pin and compatibility change. Verify the runtime's new AMD64/ARM64 registry child manifests after publication. Record host architecture, synchronized UTC clocks and isolated nonproduction Soyuz origin.
2. After separate approval, on each host choose a different stable worker ID such as lab_arm_1 and lab_arm_2. As the trusted service account run the following with a private directory that never enters worker mounts.

```sh
install -d -m 0700 "$HOME/.fossil-fleet"
rusty-fossil enroll --origin "$SOYUZ_API_ORIGIN" --worker-id "$SOYUZ_WORKER_ID" --directory "$HOME/.fossil-fleet"
```

3. Verify exact public key out of band and repeat after restart. Expect one pending request, unchanged key and no execution. Approve paused, then separately enable only the fixture capability with capacity one. Prove cross-node and stale-key denial, rotation with `stage-rotation --current-generation 1`, rejected replay and no bearer fallback. Capture redacted request IDs and operator audit transitions only.
4. Require one synthetic run per eligible slot, canonical claim/start and fresh supervisor check. Verify no shared workspace, private keys, bearer files, Docker socket or host mounts inside disposable workers. Drain one node during a run and verify completion without a second launch. Revoke the other and confirm all future access fails. No inference, repository writes or publication.
5. On discrepancy stop admission, drain and reconcile outstanding claims in Soyuz. Preserve state and audit records. Disable the candidate and isolate enrolled nodes. Restore only the separately qualified legacy deployment on its original identities using deploy/bootstrap/manifests/v1.0.11.json (runtime sha256:bf8e4d97b95eedc21536fd34af349d03c7b35f72cc5130e55eb1375a51bd217d and Pi worker sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597). Never undo revocation by reverting to shared bearer auth.
