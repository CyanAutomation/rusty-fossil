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
  harness uses fixed local image tags and a fixed Compose project name.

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

From the repository root, with the approved Docker socket available:

```sh
bash worker/pi/test/run-docker-pilot.sh
```

The script builds and runs the local gateway, mock provider, and pinned Pi
worker images, reports their Docker image IDs and the fixture instance ID,
then runs the same success and failure cases used by CI. It creates short-lived
fixture credentials under a fresh temporary directory and removes them in its
exit trap. It also removes the per-run worker containers, Compose containers,
and internal networks. The Rust integration cases assert removal of each
workspace, staged prompt, and run token.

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
docker ps -aq \
  --filter 'label=io.rusty-fossil.test-pilot-instance=FIXTURE_INSTANCE_ID' \
  | xargs -r docker rm -f
export PI_PILOT_SECRET_DIR=/tmp/rusty-fossil-pi-pilot.EXACT_DIRECTORY
docker compose \
  --project-name rustyfossilpilot \
  --project-directory "$PWD" \
  -f docker-compose.pi-pilot-test.yml \
  down --volumes --remove-orphans
rm -rf -- "$PI_PILOT_SECRET_DIR"
```

Replace both placeholders with values printed for that run. Confirm that no
fixture containers or Compose networks remain and that the exact temporary
credential directory is gone. If the selected `TMPDIR` is not `/tmp`, use the
printed directory as-is. Do not use Docker-wide prune commands.

The test images are local only and are not pushed. After confirming no other
fixture user needs the tags, they can be removed with:

```sh
docker image rm \
  rusty-fossil/pi-worker:pilot \
  rusty-fossil/pi-pilot-gateway:test \
  rusty-fossil/pi-mock-inference:test
```

No production configuration or cloud setting is changed by this run, so there
is no production rollback step. If this code change itself must be reverted,
revert the Phase 2C.2b commit through the normal repository review process.
