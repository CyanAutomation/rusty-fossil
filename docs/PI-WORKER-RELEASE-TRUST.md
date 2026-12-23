# Pi worker image trust and release pairing

Docker Hub is the sole publication registry for the Pi worker. Runtime source approves exactly the full, canonical reference in [the compiled release pin](../crates/fossil-storage/src/pi-worker-release-image.txt); the current pin and candidate pairing are recorded below. The [older publish job](https://github.com/CyanAutomation/rusty-fossil/runs/148158091122) produced the historical v1.0.1 worker from `bb32a4c9063a4f13e7f40e1a73271a0d417f231b`. That worker's older digest remains in the v1.0.1 bundle and is not trusted by the current source pin. A tag, different digest, unqualified reference or the old GHCR repository is not an approved Pi worker. Job and operator config can select an image, but cannot declare a different digest trusted. The isolated `test-support` fixture retains its existing local immutable-image path.

## Workerless v1.0.0 is unchanged

The [v1.0.0 bundle lock](../deploy/compose/v1/bundle.lock.json) records both previously published artifacts; its runtime predates this policy. The new source pin does not change that immutable runtime or activate Pi. The bundle still starts workerless, with Queue intake paused and no worker image configured or pulled. Preserve v1.0.0 and its evidence as the rollback baseline, not as an executable Pi release.

## Next reviewed release

1. Verify the Pi worker index is published from an approved commit by the main-only workflow. Record the exact Docker Hub reference, index digest, source, publish workflow and architecture checks; verify the provenance and ARM64 child. A digest determines the bytes, not their publisher.
2. If the approved Pi digest changes, update the source pin in a reviewed PR, then obtain a verified runtime built from that source. Review the matching runtime and worker in one new versioned bundle with their source and workflow identities and compatible state format. Point the release-policy CI check at the new reviewed inventory when selecting a different worker; do not change the historical v1 lock or use a mutable tag to bridge releases.
3. On an approved clean Linux ARM64 host, test install and supervisor readiness, then retain the whole prior bundle and known-good images. Exercise compatible rollback with matching state format while Queue intake, execution and publication stay off. Check that rollback restores the paired runtime, worker reference and approval, not a mix of pins from two releases. If rolling back to v1.0.0, remain workerless. The v1.0.0 helper still calls Compose pull during rollback, so a cached image does not by itself prove offline recovery.

The current local Pi fixture does not turn on production Pi. Git availability, trusted Git metadata, per-run workspace ownership, and the native Linux ARM64 coding and installation gates are separate. No production rollout or GitHub publication is authorised by changing this pin.

## 12 December 2026 · b9814fbf evidence and v1.0.2 candidate

`origin/main` is at `295ac39` (the merged #61 native-image build change); merged #60 `b9814fbf29f47cd1d42127472bab17a8e6f54f48` is in its history. At #60, the main Rust CI run [#368](https://github.com/CyanAutomation/rusty-fossil/actions/runs/48894198398) and both Docker Hub publish runs completed successfully. The runtime publish [run #82, job 150367554902](https://github.com/CyanAutomation/rusty-fossil/runs/150367554902) produced `cyanautomation/rusty-fossil@sha256:9a03f87c60b3b2e42669096c479432d75a31572ac8acf59314dd633076b3573b`, which still trusted the earlier worker digest `794776dcb1abbb93c05f9182baf187408217337cefbf9e497f4c85c31d5f0ddd`. That runtime is not compatible with the new Pi worker.

The Pi worker publish [run #18, job 150367728206](https://github.com/CyanAutomation/rusty-fossil/runs/150367728206) produced the Docker Hub multi-platform index `cyanautomation/rusty-fossil-pi-worker@sha256:830ff8c9b552c953d852ca428eab5cc00c124e6d2d2ad95ce2b65dde603ccb86` from the same #60 source. Its successful digest checks ran Git `2.39.5` on both `linux/amd64` and `linux/arm64`; the workflow also emitted SBOM and BuildKit `mode=max` provenance. The original runtime was not republished as part of this run.

The source pin was updated in local commit `3c104f7bc7d90c7498149fc98ae4794192286004` to that exact Pi index. A two-platform runtime candidate was then built with Docker Buildx and pushed as `cyanautomation/rusty-fossil@sha256:85e366cf50b9f130fd6ece0501802d5b085fe960a9ce2c3226fdb4729421f5ae`. The registry index was read back and showed AMD64 and ARM64 manifests plus per-platform BuildKit SLSA provenance attestations; BuildKit metadata records the full source commit, build reference, base-image digests and SPDX 2.3 SBOM. The `deploy/compose/v1.0.2/bundle.lock.json` records this pair and the prior incompatible publish evidence. This runtime candidate was built locally; it has no GitHub Actions release run or GitHub review.

The v1.0.2 candidate keeps Queue intake paused and supervisor execution disabled. Docker Hub publication and successful image checks establish provenance and byte identity, not approval to execute. One separately approved native Linux ARM64 Agentlab fixture run remains the next gate; only after it passes should a separately approved Testacoda workload be prepared from the Soyuz #175 checklist, with publication off. The v1 and v1.0.1 rollback bundle files remain unchanged.

## 22 December 2026 · #81 release pair

Main commit `923ebebcd56431d8ab9116fb82149b503727d479` published the current
runtime and Pi worker through the main-only workflows. The runtime index is
`cyanautomation/rusty-fossil@sha256:d6471fd605284beb4138ce914f7f4fef15438e4a6714530d9510c2bfdd22bf01`
with ARM64 child `sha256:43342c6359f74ec93a00c1496f242ce6746a29f967aa6b481b5029c06ba9027a`.
The worker index is
`docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`
with ARM64 child `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45`.
The exact references are in the compiled source pin and Compose v1.0.4 lock.

The local native ARM64 fixture suite passed with the exact worker index, fake
Soyuz, mock inference and publication disabled in its acceptance case. Its
task dispatch used the source-built coordinator and `DockerSupervisor`
test-support harness; the published runtime/supervisor pair did not dispatch
the task. Keep that distinction in release status. Queue intake and execution
remain off in v1.0.4, and released-runtime task qualification remains open.
