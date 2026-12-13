# Phase 2C.2b native ARM64 fixture runbook

This procedure runs the isolated Pi fixture on a native ARM64 Docker host. It
does not deploy Rusty-Fossil, enable Queue polling, change Cloudflare settings,
use a remote Git repository, contact a real model provider, or publish an
artifact. The Rust test uses an in-process Soyuz simulator and a local Git
fixture. The only model endpoint is the fixed mock service on an internal
Docker network.

The CI `pi-docker-fixture` job runs on AMD64. Its result is repeatable Docker
fixture evidence, not a native ARM64 execution. Run this procedure only after
an operator approves use of the selected ARM64 host. Agentlab deployment is
outside this procedure and must remain disabled.

## Preconditions

- Native ARM64 Linux host and Docker Engine with the Compose v2 plugin.
- Rust 1.89 or newer, Cargo, Git, OpenSSL, Bash, and permission to access the
  selected Docker socket.
- Network access for Docker to retrieve the digest-pinned base images and
  pinned Rust/npm build dependencies. The task repository itself is never
  fetched by Git; the fixture creates its one-file repository locally.
- No other run of this fixture is active on the same Docker Engine. The
  harness uses shared local image tags and a fresh random Compose project name
  with a per-run instance label.

Before running, record the checkout SHA and verify both host and Engine
architectures. `uname -m` must report `aarch64`/`arm64`, and Docker must report
`aarch64`/`arm64` as its server architecture.

```sh
git rev-parse HEAD
uname -m
docker info --format '{{.Architecture}}'
docker compose version
```

Stop if the host or Docker Engine is not ARM64. QEMU and a cross-architecture
image build do not count as a native run.

## Run

From the repository root, with the approved Docker socket available, select
only the publication-off README fixture. Set the exact Docker Hub Pi worker
index digest; the runner pulls its ARM64 child and gives each temporary local
image a per-run tag:

```sh
FOSSIL_PI_PILOT_WORKER_IMAGE=docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:830ff8c9b552c953d852ca428eab5cc00c124e6d2d2ad95ce2b65dde603ccb86 \
PI_PILOT_REQUIRE_NATIVE_ARM64=1 \
PI_PILOT_TEST_CASE=approved_pi_fixture_edit_is_validated_and_cleaned_up_with_publication_off \
bash worker/pi/test/run-docker-pilot.sh
```

The selected run executes one Docker-backed success case and its
denied-authorization guard. It uses the bounded local Git fixture and fixed mock
inference service. The README edit is checked by trusted inspection and the
exact `fixture:readme-exact-v1` validation; the simulator must observe one
completion and zero publication evidence, intents, and manifests. The runner
creates short-lived credentials under a fresh temporary directory. The test
removes its workspace, staged prompt, run token, and worker container; the exit
trap removes only its labeled containers, unique Compose project, generated
credentials, and the exact per-run local image tags. It leaves existing cached
images and unrelated containers alone. The digest-pinned worker remains cached.

Record only:

- git commit SHA, host `uname -m`, and Docker Engine architecture;
- the worker, broker, and mock-provider image IDs;
- pass/fail for each named fixture case and whether teardown completed;
- the enforced CPU, memory, PID, temporary storage, runtime, output, request,
  and network limits from the CI summary or fixture documentation.

Do not copy task prompts, provider credentials, run tokens, signing material,
or TLS private keys into run notes or CI summaries. A successful fixture case
proves the bounded local mock integration. It does not prove production Queue
execution, live inference, remote repository access, or publication.

## Rollback and interrupted runs

A successful run removes its containers, networks, workspace, run token, and
generated credentials automatically. If the process is interrupted before the
trap completes, use the fixture instance ID and temporary credential directory
printed by the script. First confirm that no other fixture run is active on
the Engine, then remove only that run's resources:

```sh
FIXTURE_INSTANCE_ID=REPLACE_WITH_PRINTED_INSTANCE_ID
docker ps -aq \
  --filter "label=io.rusty-fossil.test-pilot-instance=${FIXTURE_INSTANCE_ID}" \
  | xargs -r docker rm -f
export PI_PILOT_SECRET_DIR=/tmp/rusty-fossil-pi-pilot.EXACT_DIRECTORY
image_suffix="${FIXTURE_INSTANCE_ID:0:12}"
docker compose \
  --project-name "rustyfossilpilot-${image_suffix}" \
  --project-directory "$PWD" \
  -f docker-compose.pi-pilot-test.yml \
  down --volumes --remove-orphans
rm -rf -- "$PI_PILOT_SECRET_DIR"
for image in \
  "rusty-fossil/pi-pilot-gateway:test-${image_suffix}" \
  "rusty-fossil/pi-mock-inference:test-${image_suffix}"; do
  if docker image inspect "$image" >/dev/null 2>&1; then docker image rm "$image"; fi
done
```

Replace both placeholders with values printed for that run. Confirm that no
fixture containers or Compose networks remain and that the exact temporary
credential directory is gone. If the selected `TMPDIR` is not `/tmp`, use the
printed directory as-is. Do not use Docker-wide prune commands.

The test images are local only and are not pushed. This procedure leaves the
shared local image tags in place for other fixture users; it never runs Docker
prune or removes those images.

No production configuration or cloud setting is changed by this run, so there
is no production rollback step. If this code change itself must be reverted,
revert the Phase 2C.2b commit through the normal repository review process.
