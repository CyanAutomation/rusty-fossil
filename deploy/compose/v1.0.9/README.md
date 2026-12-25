# Rusty Fossil Compose candidate 1.0.9

The default installation pauses Queue intake and disables supervisor execution.
The runtime is pinned to the published index from main at `ecd1727a5b4da2da6c13e0932fc306a4092f829a`.
The worker is the exact reference embedded in that runtime. The newer worker
published from main is incompatible with this pin and must not be substituted.
See [bundle.lock.json](bundle.lock.json) for platform digests and workflow provenance.

Verify the archive against an independently authenticated checksum before extraction.
For a reviewed local archive and checksum file:

    sha256sum -c rusty-fossil-compose-v1.0.9.tar.gz.sha256
    tar -xzf rusty-fossil-compose-v1.0.9.tar.gz
    cd v1.0.9
    ./fossil-release.sh preflight
    ./fossil-release.sh install --soyuz-endpoint https://soyuz.example.net --worker-id worker-123 --credential-file /absolute/path/to/soyuz-worker-token
    ./fossil-release.sh status

The first preflight may report missing inputs on a fresh host. Install validates
the supplied inputs before creating the host configuration. Use an existing
regular credential file with mode 0400 or 0600. The helper creates the
host-only IPC secret once with mode 0400 under ~/secrets. Keep credentials out
of command arguments and logs. Only the supervisor mounts the Docker socket.
The Pi overlay is optional and does not enable execution on its own.

For a separately approved Pi qualification, the Docker host must provision
`/srv/rusty-fossil-pi/workspaces` as a private directory owned by the supervisor
account and `/srv/rusty-fossil-pi/gateway-ca.pem` as the read-only public TLS
certificate for `fossil-gateway`. Keep the parent directory root-owned and
unwritable by the service accounts. The certificate must be readable by the
gateway and supervisor and have no write bits set. The other gateway credentials
remain file-based secrets at operator-selected host paths.

The fixed paths are identical on the Docker host and in the supervisor because
the supervisor passes canonical paths to the host Docker daemon when creating
sibling workers. Do not replace only the container targets with `/workspace` or
`/run/secrets`: the daemon would resolve those paths on the host. The earlier
`FOSSIL_SUPERVISOR_WORKSPACES_HOST_DIR` and `FOSSIL_GATEWAY_TLS_CERT_HOST_FILE`
settings do not select these paths in v1.0.9. Render the overlay and verify the
host ownership, permissions and paths before any separately approved launch.

State format is rusty-fossil-sqlite-v8. The unchanged v1.0.7 bundle is the
rollback target. Back up and check state compatibility, pause intake and stop
work before invoking `./fossil-release.sh rollback --bundle /absolute/path/to/v1.0.7`.
The helper checks matching state-format values and preserves the host configuration.
Service health and execution readiness are separate. Installation does not
authorize Queue intake, inference or publication.
