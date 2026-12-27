# Two-host qualification after integration

Review only. The offline signed managed-fleet runtime and enrollment command are documented in [managed fleet runtime and qualification](MANAGED-FLEET-RUNBOOK.md). The Rusty-Fossil baseline for this implementation is `a63f6da49ee724421ebd46ce4497c0710659f5e8`; the Soyuz contract baseline is `1784fbcb4a1183d5f7a891481693609a3e8b47ff`. The implementation branch has no published image and has not been installed. Before qualification, record the reviewed merged Rust and Soyuz SHAs and new release artifact digests. This plan remains review-only. Do not run a bearer controller alongside an enrolled identity.

1. Record reviewed Rust, Soyuz and B merge SHAs with git rev-parse HEAD. Check identical signing vectors against the reviewed Soyuz contract. Require new signed runtime and worker image digests from release CI before any install. Verify both architectures with docker buildx imagetools inspect on the pinned references. Record host architecture, synchronized UTC clocks and isolated nonproduction Soyuz origin.
2. After separate approval, on each host choose a different stable worker ID such as lab_arm_1 and lab_arm_2. As the trusted service account run the following with a private directory that never enters worker mounts.

```sh
install -d -m 0700 "$HOME/.fossil-fleet"
rusty-fossil enroll --origin "$SOYUZ_API_ORIGIN" --worker-id "$SOYUZ_WORKER_ID" --directory "$HOME/.fossil-fleet"
```

3. Verify exact public key out of band and repeat after restart. Expect one pending request, unchanged key and no execution. Approve paused, then separately enable only the fixture capability with capacity one. Prove cross-node and stale-key denial, rotation with --generation 2, rejected replay and no bearer fallback. Capture redacted request IDs and operator audit transitions only.
4. Require one synthetic run per eligible slot, canonical claim/start and fresh supervisor check. Verify no shared workspace, private keys, bearer files, Docker socket or host mounts inside disposable workers. Drain one node during a run and verify completion without a second launch. Revoke the other and confirm all future access fails. No inference, repository writes or publication.
5. On discrepancy stop admission, drain and reconcile outstanding claims in Soyuz. Preserve state and audit records. Disable the candidate and isolate enrolled nodes. Restore only the separately qualified legacy deployment on its original identities using deploy/bootstrap/manifests/v1.0.11.json (runtime sha256:bf8e4d97b95eedc21536fd34af349d03c7b35f72cc5130e55eb1375a51bd217d and Pi worker sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597). Never undo revocation by reverting to shared bearer auth.
