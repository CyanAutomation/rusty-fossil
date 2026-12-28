# Rusty Fossil Compose candidate 1.0.13

This candidate uses the v1.0.13 signed-fleet runtime from main commit
`4461d1d253c4aeaaec08988f80905d5881db64ac`. The archive is not a released or
host-qualified asset. Use it only after verifying the separately authenticated
manifest and installer and obtaining the scoped qualification approval.

The default `compose.yaml` keeps legacy direct-pull transport, Queue intake
paused and supervisor execution disabled. Managed nodes must select
`compose.managed-fleet.yaml` through the release helper's explicit
`--transport managed-fleet` option. That file enables signed HTTPS fleet v1,
mounts the local IPC token only, and contains no bearer token or Cloudflare
Queue credential and has no transport fallback. Its identity file is stored
under the trusted host state directory, shared only by the controller and
supervisor, and is outside every disposable worker mount.

The Pi profile fixes the supervisor's gateway CA path to the absolute host
path used as the Docker bind source. The broker signing-key setting names the
secret mounted only into the broker; the supervisor signing key remains a
separate secret mounted only into the supervisor. The Pi profile is not
enabled by the default install. Preflight its host CA and secret files before
rendering or starting it.

The compatible worker is the exact index embedded by the runtime:
`docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`.
The newer main worker publication `c46bc66a…` is recorded in the lock but is
not paired with this runtime. Changing the worker identity requires a reviewed
runtime source-pin change and a later normal main publication.

This runtime uses SQLite state format v10. Frozen v1.0.11 and v1.0.12 bundles
use v8; do not start their older binaries against a migrated v10 database.
For a failed qualification, pause and drain the Soyuz node, preserve the
database and identity, and keep the v10-capable runtime with execution
disabled. A binary downgrade needs a separately verified v8 database restore.

The v1.0.13 manifest, archive and installer are candidate assets only. The
manual GitHub Actions release workflow is disabled by default and requires a
separate explicit `publish_release` confirmation after merge. It will attest
the installer, manifest and archive and publish the signed assets. Do not
infer a signature or official release from the checked-in digest or checksum.

The unqualified candidate requires a unique Compose project name and an unused
loopback port. The default `rusty-fossil` project name is rejected so candidate
preflight cannot overlap an existing installation; use the isolated names in
the physical-host handoff. Qualified release installs follow their own status
and project checks.
