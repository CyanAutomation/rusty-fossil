# Rusty Fossil Compose bundle 1.0.4

This single versioned bundle installs the published Rusty Fossil runtime and its trusted Pi worker from pinned Docker Hub digests. Download the bundle archive [`rusty-fossil-compose-v1.0.4.tar.gz`](../releases/rusty-fossil-compose-v1.0.4.tar.gz), extract it, and run the included helper. The target host needs no source checkout, language toolchain, local image build, or Queue credential.

The runtime OCI index is `cyanautomation/rusty-fossil@sha256:d6471fd605284beb4138ce914f7f4fef15438e4a6714530d9510c2bfdd22bf01`; its ARM64 child is `sha256:43342c6359f74ec93a00c1496f242ce6746a29f967aa6b481b5029c06ba9027a`. The Pi worker OCI index is `cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`; its ARM64 child is `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45`. Both multi-platform images were published from main commit `923ebebcd56431d8ab9116fb82149b503727d479`; source runs and child digests are recorded in `bundle.lock.json`.

## Install

1. Download and extract the one bundle archive, then enter its `v1.0.4` directory.
2. Install with the approved Soyuz endpoint, registered worker ID, and host token file:

   ```sh
   ./fossil-release.sh install \
     --soyuz-endpoint https://soyuz.example.net \
     --worker-id worker-123 \
     --credential-file /absolute/path/to/soyuz-worker-token
   ```

The helper checks the host and Docker architecture, pulls the pinned runtime/supervisor index and the Pi worker for that architecture, verifies the worker's local platform, and starts the services with Queue intake paused and supervisor execution disabled. It does not pull a Queue credential into the bundle or mount one into any service. Only the supervisor receives the Docker socket; only the controller receives the Soyuz worker credential.

Check service health separately from execution readiness:

```sh
./fossil-release.sh status
```

A healthy service with `executionReady:false` and `queueIntakeActive:false` is the expected install state.

## Read-only activation preflight

Run this before any separately authorized activation review:

```sh
./fossil-release.sh activation-preflight
```

It reports the local Engine architecture and whether the pinned worker is cached for it. It never starts, restarts, or configures Queue intake or execution. It returns `2` while live gates remain unverified. The operator must independently verify the dedicated Queue identity and empty backlog, one pull consumer, the Queue visibility/controller timeout match, worker-to-broker-only reachability with host/LAN/internet/metadata denied, and the supervisor's exclusive Docker socket access. A passing local image check is not approval to enable intake or execution.

## Upgrade and rollback

Keep v1.0.3 beside this bundle. Both use `rusty-fossil-sqlite-v8`:

```sh
./fossil-release.sh rollback --bundle /opt/rusty-fossil/bundles/v1.0.3
```

Upgrade and rollback pull the selected pinned runtime and supervisor images. A bundle with `pi-worker-image` also pulls and verifies that exact worker index. State and an existing IPC secret are preserved.

## Qualification boundary

The runtime and worker registry pins were published from main and pulled as ARM64 images. The native ARM64 local Git fixture lifecycle suite passed with the exact worker index, fake Soyuz, mock inference and publication disabled. That suite runs the source-built coordinator and `DockerSupervisor` through the test-support harness; it does not dispatch the task through the published controller and supervisor images. Exact released-runtime task execution remains unproven, so this bundle is still a default-off candidate. No live Queue, Agentlab deployment, live inference, or GitHub publication is part of the local fixture.
