# Rusty Fossil Compose candidate 1.0.7

The default installation keeps Queue intake paused and supervisor execution disabled. The bundle contains no credentials. The optional `compose.pi.yaml` overlay supplies the broker and host-path mounts for a separately approved Pi qualification. The release helper starts only the default services.

The runtime index is `cyanautomation/rusty-fossil@sha256:cfb39bcf1306e92e24380f1298ef971087fe2be506661a80549a07e2262be6ea`, built from main commit `3fbd7a4d698a330c82a833d9c12089cd22d0613b`. Its ARM64 child is `sha256:aed9fae078337d9404cb0bde3eb2f4a84dabe0f0a24713ca17e6dd0aaf7b72a8`.

The runtime trusts the exact worker reference in `pi-worker-image`. The worker ARM64 child is `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45`. Both platforms and the publication evidence are recorded in `bundle.lock.json`. The newer worker build from main is intentionally unused because its digest differs from the runtime trust pin.

Download the [archive](../releases/rusty-fossil-compose-v1.0.7.tar.gz) and its adjacent checksum. Verify and extract them with

```sh
sha256sum -c rusty-fossil-compose-v1.0.7.tar.gz.sha256
tar -xzf rusty-fossil-compose-v1.0.7.tar.gz
cd v1.0.7
./fossil-release.sh install \
  --soyuz-endpoint https://soyuz.example.net \
  --worker-id worker-123 \
  --credential-file /absolute/path/to/soyuz-worker-token
./fossil-release.sh status
```

Use a private token file and the intended endpoint and identity. The installer requires a Unix Docker socket with a non-root group and fails before saving configuration if it cannot determine that group. The installer verifies the host architecture and pulls the pinned images. Service health and execution readiness are separate checks. The Docker socket is mounted only into the supervisor.

For a separately approved Pi configuration, render `compose.yaml` together with `compose.pi.yaml` using an isolated project and an explicit environment file. The overlay requires the gateway settings and host files named in that file. Set `FOSSIL_SUPERVISOR_WORKSPACES_HOST_DIR` and `FOSSIL_GATEWAY_TLS_CERT_HOST_FILE` to absolute host paths. The supervisor sees both at those same paths so the Docker daemon can bind them into the worker. Use a project-specific `FOSSIL_SUPERVISOR_PI_WORKER_NETWORK` and verify its internal, isolated bridge and broker membership. Loading the overlay alone leaves execution disabled. Do not enable intake or execution before the qualification gates are satisfied.

## Offline verification

On Agentlab ARM64, a fresh isolated Compose project started with the pinned images. The controller returned healthy and ready, with execution readiness false and Queue intake paused. The supervisor remained disabled and was the only service with Docker socket access. Both services had zero restarts.

The Pi overlay rendered the CA and workspace host paths correctly. A separate offline probe used the published broker and worker images, with the broker attached only to the internal network. The worker verified the broker TLS health response and could not connect to an external TCP endpoint. No inference or task was submitted.

The host's default Docker address pools were exhausted. The installer generated its isolated configuration, and the services were started using a test-only Compose override with checked, non-overlapping subnets. No existing Docker networks were removed. This verifies startup and network isolation only. Live task execution and callback delivery remain unqualified.

State format is `rusty-fossil-sqlite-v8`. The rollback bundle is v1.0.6, which remains unchanged. Offline checks and live qualification evidence are recorded separately in the lock file.
