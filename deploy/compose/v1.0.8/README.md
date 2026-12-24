# Rusty Fossil Compose candidate 1.0.8

The default installation pauses Queue intake and disables supervisor execution.
No credentials are included. The optional Pi overlay supplies the broker and
host paths; loading it alone does not enable execution.

The runtime is built from 8d2a0aca1f7fa6b7549f35731d20a4f420f2e93f and pinned to
cyanautomation/rusty-fossil@sha256:5b4920148befba1e691f9aae1f055af3cf26728385842bc7ae827dc91386125f.
The worker is the exact reference embedded in that runtime:
docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597.
The newer worker published from main is intentionally unused. See
bundle.lock.json for platform digests, source labels and workflow evidence.

Verify the adjacent archive checksum before extraction:

    sha256sum -c rusty-fossil-compose-v1.0.8.tar.gz.sha256
    tar -xzf rusty-fossil-compose-v1.0.8.tar.gz
    cd v1.0.8
    ./fossil-release.sh install --soyuz-endpoint https://soyuz.example.net --worker-id worker-123 --credential-file /absolute/path/to/soyuz-worker-token
    ./fossil-release.sh status

The helper checks the Docker socket group and architecture. Only the supervisor
mounts the Docker socket. For an isolated Pi configuration, use absolute host
paths for the workspace root and TLS certificate; the supervisor sees those
same paths. The worker network is internal and isolated; only the broker joins
it alongside disposable workers. No public listener or execution is enabled
by the overlay.

State format: rusty-fossil-sqlite-v8. Rollback bundle: v1.0.7, unchanged.
Use the versioned helper's rollback command only after reviewing state and
stopping the candidate. Offline qualification and live canary approval are
recorded separately from this immutable archive.
