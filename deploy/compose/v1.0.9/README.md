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

State format is rusty-fossil-sqlite-v8. The unchanged v1.0.7 bundle is the
rollback target. Back up and check state compatibility, pause intake and stop
work before invoking `./fossil-release.sh rollback --bundle /absolute/path/to/v1.0.7`.
The helper checks matching state-format values and preserves the host configuration.
Service health and execution readiness are separate. Installation does not
authorize Queue intake, inference or publication.
