# Pi worker image trust and release pairing

Docker Hub is the sole publication registry for the Pi worker. Runtime source approves exactly the full, canonical reference in [the compiled release pin](../crates/fossil-storage/src/pi-worker-release-image.txt). The [successful publish job](https://github.com/CyanAutomation/rusty-fossil/runs/148158091122) identifies the OCI index digest, its Linux AMD64 and ARM64 builds, and the published-image check. The worker was built from `bb32a4c9063a4f13e7f40e1a73271a0d417f231b`. A tag, different digest, unqualified reference or the old GHCR repository is not an approved Pi worker. Job and operator config can select an image, but cannot declare a different digest trusted. The isolated `test-support` fixture retains its existing local immutable-image path.

## Workerless v1.0.0 is unchanged

The [v1.0.0 bundle lock](../deploy/compose/v1/bundle.lock.json) records both previously published artifacts; its runtime predates this policy. The new source pin does not change that immutable runtime or activate Pi. The bundle still starts workerless, with Queue intake paused and no worker image configured or pulled. Preserve v1.0.0 and its evidence as the rollback baseline, not as an executable Pi release.

## Next reviewed release

1. Verify the Pi worker index is published from an approved commit by the main-only workflow. Record the exact Docker Hub reference, index digest, source, publish workflow and architecture checks; verify the provenance and ARM64 child. A digest determines the bytes, not their publisher.
2. If the approved Pi digest changes, update the source pin in a reviewed PR, then obtain a verified runtime built from that source. Review the matching runtime and worker in one new versioned bundle with their source and workflow identities and compatible state format. Point the release-policy CI check at the new reviewed inventory when selecting a different worker; do not change the historical v1 lock or use a mutable tag to bridge releases.
3. On an approved clean Linux ARM64 host, test install and supervisor readiness, then retain the whole prior bundle and known-good images. Exercise compatible rollback with matching state format while Queue intake, execution and publication stay off. Check that rollback restores the paired runtime, worker reference and approval, not a mix of pins from two releases. If rolling back to v1.0.0, remain workerless. The v1.0.0 helper still calls Compose pull during rollback, so a cached image does not by itself prove offline recovery.

The current local Pi fixture does not turn on production Pi. Git availability, trusted Git metadata, per-run workspace ownership, and the native Linux ARM64 coding and installation gates are separate. No production rollout or GitHub publication is authorised by changing this pin.
