# Testacoda normal-runtime pilot

## Scope and authorization

This is a default-off, operator-owned execution profile for one bounded documentation edit in `CyanAutomation/testacoda`. It is not enabled by Queue data. The controller must be started with `RUSTY_FOSSIL_TESTACODA_PILOT=true`, and the supervisor must separately be configured with `FOSSIL_SUPERVISOR_EXECUTION_MODE=testacoda_pilot`. The profile rejects absent or false enablement, any repository other than the fixed Testacoda origin, any task other than the compiled-in README prompt, any publish mode other than `none`, and any launch whose fresh canonical Soyuz state does not authorize the same run, worker, claim and start fence.

The operator owns the repository, prompt, worker digest, model, gateway certificates and signing key through local runtime configuration. Queue descriptors remain data: they cannot choose a repository, image, prompt, model, or publication mode. The only permitted patch changes one existing sentence in `README.md` by replacing the plain `docs/metrics.md` reference with `[scan limits and methodology](docs/metrics.md)`. Trusted host validation compares the resulting README with the immutable base blob and requires that exact replacement, unchanged file mode, and no other tracked or untracked edits. Validation is deterministic and does not consume model output as permission to widen the patch.

The worker receives only the scoped run token, the broker CA and the read/write checkout. Soyuz/provider/GitHub/Cloudflare/Senku and Docker credentials stay outside the worker. Docker remains supervisor-only; checkout cleanup, prompt cleanup and token cleanup are confined to the unique per-run paths. Workerless startup and Queue defaults are unchanged. There is no publication capability in this profile.

## Normal-runtime integration

`crates/rusty-fossil/tests/testacoda_normal_runtime.rs` drives the normal `rusty-fossil` and `fossil-supervisord` binaries against fake Soyuz, a local mock inference service and a disposable Docker network. Production binaries are built without `test-support`; the mock broker is isolated test infrastructure. The test exercises authorization, claim fencing, immutable ref/commit resolution, profile and digest checks, workspace and prompt staging, token issuance, Docker start/recovery, trusted patch validation, terminal callback persistence, cleanup, and publication counters. Duplicate delivery is replayed while the same worker is active; it must not create a second launch.

The runner `worker/pi/test/run-normal-testacoda.sh` uses a unique Compose project, private temporary state and credentials, a short-lived local certificate, the unchanged trusted worker digest below, and a read-only clone pinned to the Testacoda `main` commit resolved at test start. It removes only the run-labeled worker, its own Compose project/network/images, and its exact temporary directory. It does not prune Docker state or touch other workspaces. No Testacoda write is performed.

Run from the repository root on a host with Docker Engine and registry pull access:

```sh
bash -n worker/pi/test/run-normal-testacoda.sh
node --test worker/pi/test/mock-provider.test.mjs
cargo check --workspace --locked
cargo test -p rusty-fossil --test testacoda_normal_runtime --locked --no-run
bash worker/pi/test/run-normal-testacoda.sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Results from the implementation checkout: shell syntax passed; mock-provider tests passed 4/4; workspace check passed; normal-runtime integration compiled; the isolated normal-runtime test passed (4 enabled policy tests and 3 explicitly run Docker tests); the complete workspace test suite passed (one pre-existing network-proxy case remains ignored by default); Clippy passed with warnings denied. The Docker engine reported local architecture `aarch64`. This establishes a local Docker integration result only, not an Agentlab or Raspberry Pi qualification.

## Release and qualification gate

The unchanged worker release is `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:830ff8c9b552c953d852ca428eab5cc00c124e6d2d2ad95ce2b65dde603ccb86`, built from source `b9814fbf29f47cd1d42127472bab17a8e6f54f48`. Do not change this trust pin as part of this pilot.

The previously published runtime `cyanautomation/rusty-fossil@sha256:85e366cf50b9f130fd6ece0501802d5b085fe960a9ce2c3226fdb4729421f5ae` is the v1.0.2 predecessor from source `3c104f7bc7d90c7498149fc98ae4794192286004`; it predates this implementation and is **not** a runtime release for this feature. The qualification pair to capture after merge and a separately approved runtime release is:

- Runtime: `cyanautomation/rusty-fossil@sha256:<manifest digest from the successful release built from the merged pilot commit>`.
- Worker: `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:830ff8c9b552c953d852ca428eab5cc00c124e6d2d2ad95ce2b65dde603ccb86`.

The runtime digest is intentionally not fabricated here: producing it requires the later approved registry release, which is outside this change. A separately approved ARM64 Agentlab exercise must record the merged source commit, successful runtime release run and manifest digest, exact worker digest, both image architectures, host/runtime identity, and test output before enabling this profile on any host.

Remaining qualification gaps: Agentlab/native Pi execution and restart recovery, deployed host Docker socket and UID/GID boundaries, Cloudflare One egress enforcement and direct-route denial, production credential provisioning, and a published runtime manifest built from the merged feature commit. The local mock test does not contact Cloudflare or a live model. Production Queue polling, Testacoda GitHub writes, registry publication and deployment were not performed.
