# v1.0.13 physical-host handoff

**Cloud preparation only.** No host was contacted, provisioned, enrolled or
started from this environment. The candidate is not signed or released yet.
The version is free in the checked-out Git tags; confirm again in the
`publish-v1013-candidate` workflow immediately before any release action.

## Candidate identity

Source is main commit
`4461d1d253c4aeaaec08988f80905d5881db64ac`. Successful post-merge runs are
Rust CI `52174111555`, runtime publish `52174111476`, and Pi worker publish
`52174111506`.

| Artifact | Immutable identity | Signature status |
| --- | --- | --- |
| Runtime index | `cyanautomation/rusty-fossil@sha256:22a58021a2752de87588f24844793e3f01aa012feea393e9ac3837341ab0b3e6` | Registry BuildKit SLSA v1 provenance and SPDX SBOM verified; source 4461d1d |
| Runtime AMD64 | `sha256:6bae79725c16a2b32cd14672ef6b2f6a9558e0e9e0f9e58b370d6469853a896a` | SLSA source 4461d1d |
| Runtime ARM64 | `sha256:52a69f59f0dbdb1d02e40d68241bff8d48add7e2f125f552873de27a4fc18f79` | SLSA source 4461d1d |
| Compatible Pi worker index | `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597` | Existing runtime trust pin; provenance source `923ebebcd56431d8ab9116fb82149b503727d479` |
| Compatible Pi worker AMD64 | `sha256:90d5f5c8203a858fdb256c26d61659d71362a07474039865b006ca4015c7b37f` | Registry manifest inspected |
| Compatible Pi worker ARM64 | `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45` | Registry manifest inspected |
| Newer main worker, not paired | `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:c46bc66a28cd5ab63f00fe8b39cf6cc59fbe1b08013f2376d927f599bff4550e` | Run `52174111506`, source 4461d1d; do not substitute without a reviewed runtime pin and publication |

The deterministic archive is
`deploy/compose/releases/rusty-fossil-compose-v1.0.13.tar.gz`; its SHA-256
and the installer/manifest digests are in the adjacent checksum file and
release manifest after packaging. The archive and manifest do not have a
Sigstore signature yet. The manual release workflow must be separately
approved, run from main with `publish_release=true`, then its installer,
manifest and archive attestations must verify before host work.

Candidate artifact digests at this revision:

| Artifact | SHA-256 |
| --- | --- |
| `install-rusty-fossil.sh` | `6581d6f17902dfe73699310068bf568154f6614160f40358fff7b752f1c4d7aa` |
| `rusty-fossil-release-manifest-v1.0.13.json` | `50c38ec71ab45d5ed6b71793b3e8b3a4abc3998a05047ae93eea535da92cfcb2` |
| `rusty-fossil-compose-v1.0.13.tar.gz` | `7144a7ee0d958a1f3c2203697a59ebfcab605d59dd6984bc80e326b40e4bd95b` |

These are unsigned candidate hashes, not signatures or official release
identities. Compare them again to the attested assets after the separately
approved release workflow succeeds.

## Scope and proposed isolation

Use a Marc-coordinated, separately approved local qualification window. The
prior inventory is only a snapshot: Agentlab is ARM64/Docker 29.9.2, 4 CPUs,
about 3.98 GB RAM and 9.6 GB free (83% used), with 61 containers, 48 networks,
6 volumes and an exited v1.0.12 project. Rurilab is ARM64/Docker
26.1.5+dfsg1, 4 CPUs, about 3.98 GB RAM and 51 GB free (10% used), with one
unrelated container, four networks and one volume. Do not clean or reuse any
of them by count alone.

| Host | Compose project | Data directory | Worker ID | Port |
| --- | --- | --- | --- | --- |
| Agentlab | `rf-fleet-v1013-agentlab` | `$HOME/.local/share/rusty-fossil-v1.0.13-agentlab` | `lab_arm_1` | `18081` |
| Rurilab | `rf-fleet-v1013-rurilab` | `$HOME/.local/share/rusty-fossil-v1.0.13-rurilab` | `lab_arm_2` | `18082` |

The approval scope must name these exact projects, paths, ports, two worker
IDs, candidate digests, and the fixture origin. Use only a local fake Soyuz
with local D1/Queue bindings and mock inference. Managed fleet itself uses
signed HTTPS assignments and no Queue credential; no bearer/direct-pull
fallback is allowed. The controller and supervisor remain paused/disabled
until a separate execution approval. No external model or real repository
write is permitted.

The fixture origin must resolve to the isolated fake from both hosts and its
leaf certificate SAN must match the exact HTTPS origin. The stock v1.0.13
runtime does not include the source changes described below. This branch adds
an explicitly compiled, default-off qualification feature with a fixture CA
override scoped to the configured Soyuz origin. Do not use that feature with
the stock v1.0.13 pins. It needs a separately reviewed feature-enabled runtime
candidate and exact new runtime registry digest pair. The existing trusted Pi
worker pin can remain only if the two platform manifests and source
compatibility are reverified; a new worker publication is needed only after a
reviewed trust-pin change.

For that follow-up only, place a dedicated fixture root certificate at
`/run/rusty-fossil-fixture/ca.pem`, read-only in both controller and supervisor.
Create the root and its server leaf on the isolated fixture host under a new
0700 directory, retain the root private key there at 0600, and issue the leaf
with serverAuth and `DNS:soyuz-fixture.test`. Map that reserved `.test` name to the private fixture address only
on the two hosts or their isolated test DNS. Copy just the root certificate
to each host. Never install it into the OS or Docker trust stores. TLS
verification remains enabled; the fixture client is HTTPS-only, has no proxy,
does not follow redirects, and adds that CA only to its bounded client. The
worker receives no Soyuz CA or identity. Do not create these keys, DNS records,
or services during Cloud preparation.

The opt-in requires a build with
`--features managed-fleet-qualification`,
`RUSTY_FOSSIL_MANAGED_FLEET_ENABLED=true`,
`RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE=true`, and
`SOYUZ_FLEET_FIXTURE_CA_FILE=/run/rusty-fossil-fixture/ca.pem` in both
controller and supervisor. Queue intake must stay paused. The supervisor must
use `FOSSIL_SUPERVISOR_EXECUTION_MODE=synthetic` and
`FOSSIL_SUPERVISOR_SCENARIO=success`. The fixture pins the Pi worker to the
existing trusted v1.0.13 Pi worker image, the exact local Pi README fixture,
mock inference, no publication, and fixed resource ceilings. It rejects all
other assignments before claim/start and rejects a different worker pin.
Runtime limits are at most 500 mCPU, 256 MiB memory, 32 PIDs, 16 MiB temporary
storage, 300 seconds, 10 seconds cancellation grace, and 64 KiB captured
output. The disposable worker must use only the dedicated internal inference
gateway network; it must not join the fake Soyuz network.

See [managed-fleet fixture qualification](../managed-fleet-fixture/README.md)
for the exact source-level path, locally observed evidence, fixture-trust
setup, and the separate release/host gate. The branch code does not rewrite
the v1.0.13 compose archive, manifest, installer, or their recorded hashes.

## Marc's preflight and install sequence

Do not run the following until the signed release identities and a scoped
provisioning approval are available. Run from a local checkout of the
reviewed release on each host, as the approved non-root service account.

1. Recheck host and daemon architecture, UTC clock, disk/image headroom,
   project collisions, Docker network capacity, routes and selected loopback
   port. Record redacted output only:

   ```sh
   date -u
   uname -m
   docker info --format '{{.Architecture}} {{.ServerVersion}}'
   docker compose version
   df -h "$HOME"
   docker system df
   docker ps --all --format '{{.Names}} {{.Status}} {{.Label "com.docker.compose.project"}}'
   docker network ls
   docker volume ls
   ip route
   ss -ltnp
   ```

   Stop if host and daemon are not ARM64, clock is not synchronized, the
   proposed port is occupied, any same-name project exists, the selected
   fixture route is not isolated, or available disk cannot cover the exact
   pinned images plus measured state/log growth. Rurilab's unrelated resources
   stay untouched. Agentlab's v1.0.12 project stays stopped and preserved.

2. Verify the official release's Sigstore attestations and the independently
   delivered installer digest before running it. The workflow identity is
   `.github/workflows/publish-v1013-candidate.yml`; use its exact main source
   commit from the approved release record:

   ```sh
   gh attestation verify install-rusty-fossil.sh --repo CyanAutomation/rusty-fossil \
     --signer-workflow CyanAutomation/rusty-fossil/.github/workflows/publish-v1013-candidate.yml \
     --source-ref refs/heads/main --source-digest "$APPROVED_RELEASE_COMMIT" --deny-self-hosted-runners
   gh attestation verify rusty-fossil-release-manifest-v1.0.13.json \
     --repo CyanAutomation/rusty-fossil \
     --signer-workflow CyanAutomation/rusty-fossil/.github/workflows/publish-v1013-candidate.yml \
     --source-ref refs/heads/main --source-digest "$APPROVED_RELEASE_COMMIT" --deny-self-hosted-runners
   gh attestation verify rusty-fossil-compose-v1.0.13.tar.gz \
     --repo CyanAutomation/rusty-fossil \
     --signer-workflow CyanAutomation/rusty-fossil/.github/workflows/publish-v1013-candidate.yml \
     --source-ref refs/heads/main --source-digest "$APPROVED_RELEASE_COMMIT" --deny-self-hosted-runners
   sha256sum --check --strict SHA256SUMS
   ```

3. After a distinct provisioning approval, create only the named private
   paths and pull the exact pins. Compare the reported child platform digests
   with this handoff before proceeding:

   ```sh
   install -d -m 0700 "$DATA_DIR/state/fleet-identity" "$DATA_DIR/run"
   docker pull --platform linux/arm64 \
     cyanautomation/rusty-fossil@sha256:22a58021a2752de87588f24844793e3f01aa012feea393e9ac3837341ab0b3e6
   docker pull --platform linux/arm64 \
     docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597
   docker image inspect --format '{{.Id}} {{.Os}}/{{.Architecture}}' \
     cyanautomation/rusty-fossil@sha256:22a58021a2752de87588f24844793e3f01aa012feea393e9ac3837341ab0b3e6
   docker image inspect --format '{{.Id}} {{.Os}}/{{.Architecture}}' \
     docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597
   ```

4. After a separate enrollment approval naming the local fake Soyuz origin,
   create a pending generation-1 identity. This one-shot pinned controller
   has only the private state bind; it receives no Docker socket, bearer,
   Queue credential or inference secret. Compare the printed public key with
   the local fake Soyuz record out of band before enabling the node:

   ```sh
   docker run --rm --pull never --user "$(id -u):$(id -g)" \
     --mount "type=bind,source=$DATA_DIR/state,target=/var/lib/rusty-fossil" \
     cyanautomation/rusty-fossil@sha256:22a58021a2752de87588f24844793e3f01aa012feea393e9ac3837341ab0b3e6 \
     enroll --origin "$SOYUZ_API_ORIGIN" --worker-id "$SOYUZ_WORKER_ID" \
     --generation 1 --directory /var/lib/rusty-fossil/fleet-identity
   chmod 0600 "$DATA_DIR/state/fleet-identity/$SOYUZ_WORKER_ID-1.pk8"
   ```

5. Run the real installer entry point in dry-run first, then inspect its
   output. Only after a distinct install approval, repeat with `--install`:

   ```sh
   ./install-rusty-fossil.sh --version 1.0.13 \
     --manifest-sha256 "$APPROVED_MANIFEST_SHA256" \
     --manifest-file ./rusty-fossil-release-manifest-v1.0.13.json \
     --archive-file ./rusty-fossil-compose-v1.0.13.tar.gz \
     --project-name "$PROJECT_NAME" --data-dir "$DATA_DIR" --host-port "$HOST_PORT" \
     --soyuz-endpoint "$SOYUZ_API_ORIGIN" --worker-id "$SOYUZ_WORKER_ID" \
     --transport managed-fleet --fleet-generation 1 --allow-candidate --dry-run
   ```

   Dry-run must report the exact digest, project, data path and managed
   identity, with no bearer or Queue credential, and must not create files or
   containers. The install remains paused and execution-disabled. Verify
   `fossil-release.sh status`, `preflight`, rendered Compose, health/readiness,
   container labels, and that only the supervisor has the Docker socket.

## Execution acceptance and stop conditions

The signed cross-repository HTTPS conformance harness is a control-plane
contract check against the pinned Soyuz #197 source with local D1/Queue; it
does not prove Docker execution. This branch adds a feature-gated
`ManagedFleetRuntime` → coordinator → supervisor → disposable pinned Pi worker
fixture, and a Docker-backed test is wired through the existing isolated Pi
pilot runner. That test uses the actual lifecycle components and worker, but
the assignment API is an in-process fixture adapter and the supervisor main
process was not launched in that fixture. The separate PR-only image workflow
starts the feature-enabled supervisor binary only far enough to prove its
managed-fixture guard; it does not qualify supervisor lifecycle or a signed
HTTP assignment round trip. Do not count either result as proof of the
physical two-host runtime entry points. Stock v1.0.13 still cannot run the new
mode: it lacks these source changes. A new reviewed runtime release pin and
verified compatible worker pin are required before any host execution window.
No manual Compose edit or `testacoda_pr_v4` enablement substitutes for that
gate.

The local instrumented harness run observed 80 Worker invocations, 470 ms
aggregate handler elapsed time, a 68 ms maximum handler elapsed time, and
0.06 CPU seconds for the Wrangler/Miniflare process. Local D1 recorded 3
`run.admitting`, 4 `run.claimed`, 3 `run.started`, 3 `run.completed`, 4
`run.queued`, and 1 `run.claim_expired` event across 3 intake receipts. This
is a request-shape and local process-cost estimate. Handler time includes
awaited D1 work, and Wrangler CPU includes runtime overhead. The fixture uses
local bindings only; actual account quotas, billed Worker CPU, and account
headroom were not measured.

The follow-up candidate must pass the acceptance checks below in a scoped
disposable environment before the two-host approval is considered:

- A denied worker/generation and stale signature are rejected with zero
  launches. Replay the exact same logical request after lost reply/restart;
  preserve the outbox ID and prove at most one launch.
- Admit two synthetic jobs concurrently, one per node; prove global active
  count never exceeds two and no host identity, Docker socket, bearer, Queue
  credential, or unrelated host path enters a worker. The current Cloud
  component integration is one node/one job; two independently signed
  identities and the global cap are covered only by the separate signed
  Soyuz conformance harness until a combined real-entry-point run is added.
- Drain one node during its active job; it finishes once and takes no new
  claim. Revoke the other; all new signed requests fail. Stage generation 2,
  reject replay of its proof, approve rotation while paused, switch both
  services together, then verify the new signed heartbeat and stale-key
  rejection.
- Preserve SQLite and identity evidence. A v1.0.12/v1.0.11 binary rollback
  after v10 migration is blocked unless restoring a verified matching v8 DB.
  With no prior v10 candidate, keep v1.0.13 installed but disabled; test the
  helper's same-format rollback guard with fixtures only.
- The managed-fleet qualification build keeps SQLite user_version 10 and
  writes a bound `managedAssignmentProvenance` field to active run descriptors.
  The frozen v1.0.13 decoder rejects active qualification records and stops
  recovery before launch. Do not downgrade while a fixture run is active; drain
  to terminal state and keep the matching database backup. This follow-up does
  not alter any frozen v1.0.13 release pins or assets.
- Stop only the two named projects. Keep state, keys and logs until evidence
  review; remove only approved project containers/networks, then reconcile
  local Soyuz/D1/Queue/mock resources under a separate cleanup approval. Never
  prune Docker globally.

Capture timestamped redacted command output, manifest/installer/archive
attestation results, image IDs/platforms, compose render, readiness, request
IDs, audit transitions, counters, launch/replay/drain/revocation/rotation
evidence, resource headroom and cleanup inventory. Do not record private keys,
token values, prompt contents or full sensitive logs. Live v4 canary, native
Queue cutover, production fleet assignment/publication and real inference
remain separate approvals.

## Follow-up feature-enabled qualification build

The current handoff above remains the frozen v1.0.13 evidence. This follow-up
does not modify its signed/unsigned assets, Compose bundle, bootstrap manifest,
or image pins. The source base for the separate build path is merged Rusty
Fossil `831f0f90c272389be25b240bd610ad49e41cee6b` (PR #114). Soyuz #200 and
#201 are merged at `71867ec` and `39d6a6b`; the #201 offline acceptance record
is the task and contract reference. It preserves the exact typed `main` ref,
README-only allowlist, 1024-byte bound, and warns that a base SHA in a prompt
does not prove the runtime checkout fence.

`Dockerfile.managed-fleet-qualification` explicitly compiles the controller
and standalone supervisor with `managed-fleet-qualification`. The ordinary
`Dockerfile` and production defaults remain feature-off. The PR-only
`managed-fleet-qualification-image` workflow validates both native
architectures, proves the feature-enabled controller and supervisor startup
guards in disposable containers, and verifies the gateway's fixed mock
endpoint using the gateway crate's existing `test-support` feature. It checks
the embedded Pi worker's exact platform manifests and exports non-published
OCI artifacts. The OCI inspector hashes every referenced layer and the
workflow compares the exported config digest with the Docker-loaded image ID.
Artifact manifest/config/layer digests and archive hash are local to that run;
none is a registry pin or signing evidence.

The embedded compatible Pi worker remains the already reviewed index
`docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`,
AMD64 `sha256:90d5f5c8203a858fdb256c26d61659d71362a07474039865b006ca4015c7b37f`,
and ARM64 `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45`.
The feature source's compile-time trust pin remains this worker. The later main
worker index `sha256:da2ddf5288f9f6db0d7ca67f512882ddea15825399d733efbe31c25b159ddcb1`
is not used. The feature-enabled runtime has no new immutable registry index
or child manifests yet. Do not use the v1.0.13 runtime digest, the unpublished
workflow artifact, or any floating tag on either host.

### Release pin and installer plan

Before a host window, a separately approved release PR must add the
feature-enabled Dockerfile to the normal reviewed publication path, retain the
existing worker pin unless a compatibility review authorizes a change, and
produce a versioned manifest/bundle with the exact runtime registry index and
both platform child digests. Verify image provenance and SBOM against the
release source, verify the pinned worker index and both child manifests, then
update only the new versioned installer/Compose candidate. The signing step
must use the normal reviewed release signer and carry the exact manifest and
archive hashes. No release version, signature, registry digest, installer
hash, or host command is assigned by this Cloud build PR. The normal release
and signing gate is pending separate approval; this document must not be used
as an install manifest.

### Physical window reminder

The current qualification order is Rurilab first, then Agentlab after a fresh
capacity and network check. Resolve the bounded replay diagnostic on the
isolated GitHub Actions Linux runner before preparing the signed feature-enabled
release. Verify the signed release and obtain separate host approvals before
any provisioning or execution. The final two-node proof remains required.

Keep projects `rf-fleet-v1013-agentlab` and `rf-fleet-v1013-rurilab`, state
directories `$HOME/.local/share/rusty-fossil-v1.0.13-agentlab` and
`$HOME/.local/share/rusty-fossil-v1.0.13-rurilab`, controller ports `18081`
and `18082`, and worker IDs `lab_arm_1` and `lab_arm_2`. Use a dedicated
`https://soyuz-fixture.test` leaf with that exact DNS SAN and a scoped CA root
mounted read-only only in the trusted controller and supervisor. The CA root
private key stays on the isolated fixture host; do not install the root in the
host OS, Docker daemon, or worker. Keep both identities independently signed,
one worker slot each, and the Soyuz aggregate cap at two. Keep the controller
paused until the bounded fixture routes and state are checked.

State remains SQLite v10. The v1.0.13 decoder rejects active fixture
`managedAssignmentProvenance` records, and v1.0.11/v1.0.12 binaries cannot
open v10 without a verified matching v8 database restore. On any mismatch,
stop admission, drain and reconcile the exact claims, preserve both state and
identity evidence, and do not downgrade while an active fixture run exists.
After evidence review, remove only the two named projects and their approved
temporary fixture resources. Never use global Docker prune. Stop before
enrollment if either route, certificate SAN, exact image digest, manifest
architecture, identity approval, capacity, state backup, or cleanup scope
differs from this handoff. No production D1/Queue, real inference, external
write, workload PR, or live publication is part of the window.
