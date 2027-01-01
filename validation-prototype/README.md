# Independent validation prototype

This directory is a standalone Rust crate (`[workspace]` is intentionally empty). It is a phase 1 design and local synthetic runner, not a production workload. The crate has no dependency on the Rusty Fossil crate graph and does not change the root manifest, supervisor, CI workflows, images, fleet admission, dispatch, or releases.

## Architecture decision

Keep deterministic comparison in a small library and validation execution in a separately launched, short-lived worker. Soyuz will eventually own stage ordering and the gate; Rusty Fossil will own generic worker lifecycle and resource isolation. This prototype owns neither integration. The runner accepts an immutable repository identity, a content digest, and one trusted profile identity. It returns versioned evidence with stable check IDs. Requests carry no paths, commands, shell fragments, or environment overrides.

The only built-in profile is `fixture-validation@1`, pinned to `rustc-1.89.0` and `synthetic-no-install-v1`. It runs fixed byte comparisons against tiny synthetic snapshots, includes a fixed child-process timeout probe, and reports dependency installation as unavailable. It installs no packages and never runs project code. The timeout probe invokes only this same binary with one fixed internal delay argument; the parent kills it at 120 ms. All subprocess environment variables and standard streams are cleared or discarded.

The wire types are in `src/lib.rs`: `ValidationRequest`, `ValidationResult`, `CheckOutcome`, and `ComparisonReport`. All use schema version 1. Immutable sources identify a repository and either a full Git commit hash or a SHA-256 snapshot digest. The tree digest has a versioned domain separator, file count, and length-framed path/content fields. The runner checks the digest before and after validation. Comparison requires matching profile/toolchain/dependency strategy, repository, and revision kind. Results have bounded output (192 bytes), a digest, a redaction marker, bounded snapshot size (256 regular files / 1 MiB), and a 256 KiB report parser limit. Root and nested symlinks and special files are rejected. Checks are profile-owned and cannot be added by request data.

Snapshot trust is an upstream requirement. The production worker must receive a trusted, immutable staging directory on a read-only bind mount. The container smoke below uses such a mount. The CLI does not prove that a host path is immutable, and hashing before/after does not prevent a concurrent path race. This fixture runner is not hardened for arbitrary mutable host repositories. The unkeyed deterministic `request_id` binds a result to the trusted profile/source/check contract; it is not a signature. `parse_result` validates untrusted JSON structure, not who produced it. Any future transport needs a separately reviewed provenance/authentication contract.

Failure classification is deterministic by stable check ID:

| Baseline | Post-change | Classification |
| --- | --- | --- |
| pass | pass | unchanged pass |
| fail or timeout | fail or timeout | pre-existing failure |
| pass | fail or timeout | newly introduced regression |
| fail or timeout | pass | fixed failure |
| absent or skipped | any | missing evidence |
| unavailable | any | unavailable evidence |
| not applicable | not applicable (optional check) | not applicable |

Timeout is a non-pass failure. Missing, skipped, unavailable, and required not-applicable evidence cannot clear the gate. The comparison gate also remains closed for a required pre-existing failure or new regression. A fixed failure counts as passing in the post-change snapshot. There is no aggregate score or model assessment.

## Local use

Rust 1.89 is pinned in `rust-toolchain.toml`; the container base images are digest-pinned, direct Cargo dependency versions are exact, and `Cargo.lock` pins the full graph. After dependencies are available in an approved Cargo cache, all verification below is offline:

```sh
cargo fetch --locked --offline
cargo test --locked --offline
cargo run --locked --offline -- run --snapshot examples/baseline --repository fixture/demo
cargo run --locked --offline -- run --snapshot examples/post-change --repository fixture/demo
cargo run --locked --offline -- compare --baseline examples/evidence/baseline.json --post examples/evidence/post-change.json
```

If a package is missing from the cache, perform one reviewed `cargo fetch --locked` on an approved networked host, then return to the offline commands. The runner prints a complete JSON result even when validation is not green. Exit code `2` means the run or comparison contains a required non-pass result; `64` means invalid arguments or an invalid report. This is intentional so callers cannot mistake a test failure or unavailable check for a clean validation. `scripts/demo.sh` writes actual run results and comparison JSON under `examples/evidence/` and expects the nonzero validation-gate result.

The included snapshots prove one unchanged pass, one pre-existing failure, one new regression, one fixed failure, one optional not-applicable check, one unavailable dependency install, and an actual killed timeout probe. They are synthetic and contain no credentials or real repository data.

## Container boundary

`Dockerfile` has a separate dependency-fetch stage and build stage. `scripts/build-image-offline.sh` checks the lock against the host Cargo cache, exposes that cache to BuildKit only as a temporary external build context, and removes it when the build ends. No third-party source or cache is committed. The helper refuses an implicit Docker target and never unsets Docker settings or selects `/var/run/docker.sock`. Select an already-configured disposable builder explicitly with `VALIDATION_DOCKER_CONTEXT` or `VALIDATION_DOCKER_HOST`; the helper passes that selection to Docker but cannot establish or verify that the target is isolated. For example:

```sh
builder_context=validation-disposable
VALIDATION_DOCKER_CONTEXT="$builder_context" ./scripts/build-image-offline.sh
./scripts/test-build-image-target.sh
stage=$(mktemp -d)
cp examples/baseline/* "$stage/"
chmod 755 "$stage"
chmod 644 "$stage"/*
docker --context "$builder_context" run --rm --network=none --read-only --cpus=1 --memory=256m --memory-swap=256m --pids-limit=32 --cap-drop=ALL --security-opt=no-new-privileges --tmpfs /tmp:rw,noexec,nosuid,nodev,size=16m --user 65532:65532 --mount "type=bind,src=$stage,dst=/snapshot,readonly" independent-validation-prototype:local run --snapshot /snapshot --repository fixture/demo
rm -rf "$stage"
```

The target-selection check mocks Cargo and Docker, rejects missing or conflicting target selections, and does not contact a Docker daemon. A host socket can be selected explicitly with `VALIDATION_DOCKER_HOST=unix:///path/to/disposable.sock`.

The snapshot is staged outside the repository and mounted read-only; the image has no publish credentials, network, writable root, elevated capabilities, or service loop. The timeout probe needs one child process, hence the small PID allowance. The 256 MiB / 1 CPU / 32 PID limits are prototype smoke defaults, not measurements for dependency builds. A real npm/Bun install, compile, lint, typecheck, and test workload has not been implemented here.

## Deliberate follow-up

Do not add npm/Bun install execution to this fixture profile. A future package profile must first use a dedicated Linux Docker worker with a nonroot user, read-only source mount, private bounded writable build/cache mounts, no credentials, an explicit network policy, exact npm or Bun version, one unambiguous supported lockfile, frozen lockfile install, and profile identity containing the toolchain plus lock strategy/digest. Never run install scripts from an untrusted snapshot outside that sandbox. Baseline and post-change requests must resolve the same approved profile and toolchain before either run begins.

## Staged integration plan

1. Review this contract and inspect the local results. Measure one explicitly approved package-profile workload in isolated Docker, including wall time, peak RSS, disk/cache growth, cancellation, and report size. Keep current fixture qualification and issue #138 separate.
2. After Rusty Fossil commissioning gates pass, define a Soyuz validation-stage request containing run/stage IDs, immutable baseline and post snapshot references, the approved profile digest, and bounded resource limits. Soyuz remains authoritative for orchestration and gate decisions. The worker receives no model, publication, or production-control credentials.
3. Add a separately reviewed, default-off validation workload image pinned by digest. Prove nonroot execution, no network/secret exposure unless a reviewed dependency policy specifically allows it, one-host lifecycle, timeout cancellation, cleanup, idempotent evidence delivery, and recovery before any fleet qualification.
4. Keep comparison as a portable pure library in the control plane. Persist only versioned bounded evidence under existing access/retention rules. Senku may advise from evidence but cannot override mandatory failures; human review and a separate publication gate remain before Kirisame.
5. Only after isolated host tests pass, qualify the image on physical ARM64 and any separate validation host. Any supervisor profile, release pin, production dispatch, or publication change requires its own reviewed approval.

## Current limitations

- Only the synthetic fixture profile runs checks. npm and Bun are deliberately deferred; no package manager is selected or run.
- The 120 ms timeout probe tests process cancellation. File comparisons are bounded to small regular files and do not constitute a general compiler/test process supervisor.
- The prototype does not integrate with Soyuz, Senku, Kirisame, physical Agentlab/Rurilab, Rusty Fossil dispatch, release workflows, or current fixture qualification.
- JSON reports have no signature or authenticated transport; their deterministic request ID is correlation/integrity metadata only. The prototype requires trusted read-only staging and does not eliminate path races on a mutable host source.
- Docker resource numbers are an initial isolation example and have not been tuned for real workloads.
