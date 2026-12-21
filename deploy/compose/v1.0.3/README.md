# Workerless Compose bundle 1.0.3

This directory is a complete, versioned install bundle. Copy the directory to the host; no Rusty Fossil source checkout, compiler, Node.js project, or local image build is needed. Compose pulls the controller and supervisor from Docker Hub using the pinned multi-platform OCI index in `bundle.lock.json`. The lock file records the ARM64 and AMD64 child digests and the trusted Pi worker digest.

The bundle starts the controller with Queue intake paused and the supervisor with execution disabled. It does not include a Queue credential or start a worker. The Docker socket is mounted only into `fossil-supervisord`.

## Host requirements

Use Linux on AMD64 or ARM64 with Docker Engine and its Compose plugin, Bash, `curl`, and standard Unix tools. Provide the Soyuz HTTPS origin, registered worker ID, and a host credential file with mode `0400` or `0600`. The bundle does not support or relabel an SELinux-enforcing Docker socket.

## Install in three steps

1. Copy this entire directory to a versioned path such as `/opt/rusty-fossil/bundles/v1.0.3`. Keep the previous bundle directory beside it.
2. Run the install command from this directory:

   ```sh
   ./fossil-release.sh install \
     --soyuz-endpoint https://soyuz.example.net \
     --worker-id worker-123 \
     --credential-file /absolute/path/to/soyuz-worker-token
   ```

   The helper validates the host and credential file without printing the credential, creates the state and IPC locations, pulls the pinned images, then starts the services without a local build. Queue intake remains paused and supervisor execution remains disabled.
3. Check service health and execution readiness separately:

   ```sh
   ./fossil-release.sh status
   ```

   A healthy service with `executionReady:false` and `queueIntakeActive:false` is the expected workerless setup.

The API is published on host loopback at port 8080 by default. Set `RUSTY_FOSSIL_RELEASE_DATA_DIR` to another absolute directory before running the helper to relocate state and runtime files.

## Upgrade and rollback

Keep v1.0.2 installed alongside this bundle. Back up the state directory before changing images. Both bundles use state format `rusty-fossil-sqlite-v8`, so rollback can reuse the state:

```sh
./fossil-release.sh rollback --bundle /opt/rusty-fossil/bundles/v1.0.2
```

Upgrade and rollback pull the selected pinned image and run `docker compose up --no-build`. They do not remove the durable state directory or replace an existing IPC secret.

## Qualification boundary

The image and CI publication evidence in `bundle.lock.json` verifies the published runtime artifacts; it does not approve worker execution. The first native ARM64 qualification still requires an isolated broker, corrected fake Soyuz and mock inference, a fresh state directory, the exact approved README diff, one correlated completion and ACK, and no publication. Real Soyuz work and GitHub publication remain separate gates.
