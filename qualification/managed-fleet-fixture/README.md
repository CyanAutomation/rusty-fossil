# Managed-fleet synthetic fixture qualification

This is Cloud preparation for a new test-only runtime path. It creates no
remote resource and does not authorize enrollment or host execution. The
existing v1.0.13 runtime and Pi worker digest pair, release archive, and
manifest remain unchanged. The v1.0.13 runtime does not contain this
feature. A separately reviewed feature-enabled runtime publication and signed
release pin are required before physical qualification. The existing trusted
Pi worker pin is retained and must pass the platform-manifest check below.

## Signed candidate preparation

The [v1.0.14 publisher](../../.github/workflows/publish-v1014-candidate.yml)
is manual and defaults to no publication. After review and merge, a separately
approved dispatch must name the exact current main commit and a successful
Rust CI push run for that commit. The source replay test checks two repetitions
of each crash checkpoint and records typed Retry reasons if one occurs.
Successful source CI does not establish released-image or physical proof.

The publisher builds the qualification Dockerfile on native AMD64 and ARM64
runners, checks the feature guards and embedded worker pin on the exact
registry children, verifies the combined index, and signs the index and
installer, manifest, and archive. It uses the prerelease tag
`managed-fleet-v1.0.14` so the ordinary `v*` image publisher is not
triggered. The archive starts with intake paused and execution disabled.
Inspect any partial publication before authorizing a new attempt.

The packaging tests use synthetic digests in temporary directories only. No
signed candidate or registry digests exist until the approved workflow
completes and its attestations are independently verified. Retain the pinned
worker index and its native child manifests shown below.

Qualify Rurilab first after separate provisioning and execution approvals.
Recheck both hosts before their windows, including address-pool headroom.
Use a separately reviewed private HTTPS fixture configuration with the CA
scoped to controller and supervisor. Keep publication off and use one slot
per node with a global maximum of two. Agentlab and the final two-node proof
require their own approvals. Preserve state during v10-safe paused rollback
and obtain scoped cleanup approval.

## Managed-fleet candidate build and pins

[`Dockerfile.managed-fleet-qualification`](../../Dockerfile.managed-fleet-qualification)
is the separate build path. It compiles `rusty-fossil` and
`fossil-supervisord` with the non-default `managed-fleet-qualification` Cargo
feature. It builds the gateway daemon with its existing `test-support`
feature, which allows only the fixed internal mock inference endpoint used by
the synthetic fixture. The ordinary `Dockerfile` remains feature-off. This
path does not change the v1.0.13 Compose bundle, bootstrap manifest, release
workflow, or published image.

The PR-only
[`managed-fleet-qualification-image` workflow](../../.github/workflows/managed-fleet-qualification-image.yml)
builds on native AMD64 and ARM64 runners with `push: false`. It verifies the
controller-only `--fixture-ca-file` option, checks that the supervisor reaches
the managed-fixture guard without identity material, and verifies the exact
child manifest for the embedded worker index. It exports each runtime as a
short-lived GitHub Actions OCI artifact, verifies every referenced layer,
records its OCI manifest/config/layer digests and archive SHA-256, then compares
the exported config digest with the Docker-loaded image ID. These are
workflow-run artifacts, not registry references, signatures, or installable
release pins.

The worker pairing used by this source remains the immutable, already reviewed
index and its platform manifests:

| Artifact | Immutable identity | Compatibility evidence |
| --- | --- | --- |
| Pi worker index | `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597` | Existing compile-time trusted runtime pin and provenance from source `923ebebcd56431d8ab9116fb82149b503727d479` |
| Pi worker AMD64 | `sha256:90d5f5c8203a858fdb256c26d61659d71362a07474039865b006ca4015c7b37f` | Verified registry child manifest |
| Pi worker ARM64 | `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45` | Verified registry child manifest |

The feature-enabled runtime registry index and its AMD64/ARM64 child digests
remain pending normal reviewed publication. Do not turn a local OCI manifest
or archive SHA into a registry pin. Do not substitute the newer main worker
index `sha256:da2ddf5288f9f6db0d7ca67f512882ddea15825399d733efbe31c25b159ddcb1`;
it is not the source's trusted pin and has not been paired with this runtime.

For a local non-publishing build, run:

```sh
python3 -m unittest -v qualification/managed-fleet-fixture/test_candidate_build.py
docker build --platform linux/arm64 \
  -f Dockerfile.managed-fleet-qualification \
  -t rusty-fossil-managed-fleet-qualification:local .
```

Use the workflow's isolated CLI checks to prove the feature is in the
container. Never copy a local or workflow OCI artifact to Agentlab or Rurilab;
only a reviewed signed registry release with exact platform pins can be used
for that window.

Soyuz #201's merged offline acceptance record is pinned at
`39d6a6b`. It defines the exact README-only Testacoda assignment, typed
`main` ref, `README.md` allowlist, 1024-byte diff limit, and local fixture
evidence. It explicitly says a base SHA in the prompt does not prove that a
runtime checked out that commit, and it does not prove a physical host,
production Queue, or real publication. Keep those constraints separate from
the Pi fixture below; do not broaden this fixture into Testacoda or a live
publication path.

## Fixed fixture path

The non-default Cargo feature `managed-fleet-qualification` enables a strict
configuration switch in both binaries. Normal builds reject
`RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE=true`. Feature builds require
managed signed identity, paused Queue intake, no Testacoda v1-v4 mode, and an
absolute `SOYUZ_FLEET_FIXTURE_CA_FILE`. The supervisor independently checks
the same switch, requires synthetic/success mode, caps all launch resources,
and rejects any worker image other than the existing trusted Pi worker pin.
No control-plane fallback, bearer credential, arbitrary task, image override,
or publication mode is enabled by this fixture.

The controller accepts only a managed assignment whose full normalized
request matches the fixed local Pi README task. It sends that assignment
through the existing durable managed-claim outbox and coordinator checks. The
supervisor reloads the durable assignment and proof, performs its canonical
Soyuz checks, and invokes the pinned disposable worker. The host validates the
exact README change and records the usual trusted completion callback. The
fixture uses mock inference, `PublishMode::None`, a local temporary repository,
and a dedicated internal worker-to-gateway network. The worker gets no host
identity, Docker socket, Queue secret, Soyuz credential, or general host path.

The CA override is available only in this compiled qualification feature. It
is a per-client root for the validated configured Soyuz HTTPS origin; the
client has no proxy and follows no redirects. It does not change system,
container, or worker trust stores. The CA file reader rejects symlinks,
non-regular files, group/other-writable files, empty files, and files larger
than 64 KiB. Normal production builds retain the system certificate store.

## Safe fixture trust setup for a later host window

Do not perform these steps during Cloud preparation. After the follow-up
runtime is reviewed and a separate host window is approved:

1. On the isolated fake-Soyuz fixture host, make a new private directory with
   mode `0700`. Generate a dedicated root and server leaf there. Keep the root
   private key only on the fixture host with mode `0600`; never copy it to
   Agentlab or Rurilab.
2. Give the leaf `CA:FALSE`, `serverAuth`, and the DNS SAN
   `soyuz-fixture.test`. Map that reserved name to the private fixture address
   through isolated DNS or host-local entries. The qualification CA client
   accepts only `localhost` or a hostname ending in reserved `.test`; IP
   literals and public Soyuz hostnames are rejected.
3. Copy only the root certificate to a dedicated file on each host, owned by
   the service account and not group/other-writable. Mount it read-only at
   `/run/rusty-fossil-fixture/ca.pem` into controller and supervisor. Set
   `SOYUZ_FLEET_FIXTURE_CA_FILE` to that path in both services. Do not install
   the CA into the host OS, Docker daemon, or Pi worker.
4. Keep both services paused until the fixture origin, certificate chain,
   matching SAN, local D1/Queue state, and exact two-host route have been
   checked. TLS verification stays enabled. If either host cannot resolve and
   reach the isolated fixture by the exact origin, stop before enrollment.

An operator on the fixture host with the Mac-only control token can use the
token-gated `GET /__rf/registry/{nodeId}` control to verify a specific node's
fingerprint, generation, state, capacity, pending enrollment expiry, last
heartbeat time, and remote active-assignment count. It does not return key
material or run IDs and does not mutate D1. The one-slot overlay
does not depend on `/__rf/combined/status`; that endpoint belongs to the
separate hosted combined wrapper. A fixture update can therefore add the
read-only registry preflight without changing the signed runtime or worker
image pins. Keep the overlay paused and treat a changed fixture source or
entry point as a separate provisioning review.

For local-only tests, create all CA/private keys inside a `mktemp` directory
with `umask 077`; the existing `qualification/fleet-conformance/run.sh` uses
this pattern for loopback conformance. The physical route and any name mapping
must be separately reviewed. Do not create DNS, D1, Queue, service, or
credential resources from Cloud preparation.

## Expected two-host isolation

The [paused configuration renderer](PAUSED-RENDER.md) prepares a reviewable
configuration for the signed v1.0.14 candidate. Its tests use synthetic inputs
and never start containers. The rendered configuration does not establish
control-plane pause, private route reachability, or execution qualification.

Qualify Rurilab first after the replay gate is resolved and a reviewed, signed
feature-enabled candidate is published and verified. Obtain separate approval
for provisioning and execution. Start with its single slot and verify paused
readiness, signed lifecycle, replay and cleanup. Agentlab follows under its
own approval after a fresh capacity and network check. The final two-node
window must still prove independent identities and a global concurrency cap
of two. Preserve both projects and identities during any pause or rollback.

The current host plan remains:

| Host | Compose project | State directory | Worker ID | Controller port |
| --- | --- | --- | --- | --- |
| Agentlab | `rf-fleet-v1013-agentlab` | `$HOME/.local/share/rusty-fossil-v1.0.13-agentlab` | `lab_arm_1` | `18081` |
| Rurilab | `rf-fleet-v1013-rurilab` | `$HOME/.local/share/rusty-fossil-v1.0.13-rurilab` | `lab_arm_2` | `18082` |

The new qualification image must be used only with these exact isolated
projects and state paths. Require two independent signed identities, one
approved worker slot on each node, and Soyuz global concurrency cap two. Both
controllers and supervisors use the same fixture origin and trust root; only
the fake-Soyuz route is reachable by those trusted services. The disposable
workers attach only to the private inference gateway network. Keep the
controller disabled until the fake has exact test-only route behavior and
state is ready. No production D1, native Queue, real inference, or live
publication is in scope.

The v1.0.13 release handoff remains authoritative for preflight, rollback,
drain, revoke, cleanup, disk, port, and state-v10 safeguards. Its immutable
runtime index is `sha256:22a58021a2752de87588f24844793e3f01aa012feea393e9ac3837341ab0b3e6`,
and its compatible Pi worker index is
`sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`.
Those are preserved historical candidate pins; neither contains the new
qualification feature. Do not substitute latest main images. A later reviewed
publication must report exact SHA, source commit, normal CI, signed runtime
and worker digests, and AMD64/ARM64 manifests before the handoff is revised.

## Evidence and limits

The Rust integration test added to `pi_pilot_docker.rs` enters
`ManagedFleetRuntime::run`, then exercises durable claim retry, the fixed
coordinator policy, authenticated supervisor IPC, actual `DockerSupervisor`
launch, disposable Pi worker execution, exact host validation, and one trusted
completion with zero publication intents. It injects a lost claim response
and retries with the same durable logical request ID. The local assignment
adapter is intentionally a test fake; it does not exercise the signed HTTPS
assignment route. The existing signed cross-repository conformance harness
owns that HTTP/signature contract and local D1/Queue evidence. The current
integration constructs the supervisor server in-process; the standalone
`fossil-supervisord` executable is feature-compiled, but not launched as a
container by this harness.

The following are separate acceptance gates and must not be inferred from one
node's Docker fixture: two independently signed identities in the same
end-to-end run, aggregate cap two across physical hosts, real supervisor
process startup, stale claim fence/revocation/drain/rotation with live
containers, and state-v10 binary rollback rehearsal. Use the signed control
plane conformance harness for contract cases and add a reviewed disposable
two-node entry-point run before asking for physical execution approval.

The Cloud `run-docker-pilot.sh` entry point is deliberately isolated and uses
temporary projects, fake inference, and a pinned Pi worker. It may be skipped
when its Docker daemon cannot fit the pinned Rust build base and fixture image.
Report that as a resource skip, not a passing integration. Never use global
Docker prune to make room. Cleanup only this harness's tagged images, exact
project, generated credentials, and its temp directories.
