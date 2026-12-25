# ADR 0016 bootstrap

**Implementation under review.** The v1.0.11 published-image bundle remains
an unqualified candidate. No release assets or signed installer attestation
are published by this change alone. Earlier frozen releases remain unchanged.

The single downloaded shell file uses Python 3's standard library for bounded
archive parsing. Linux, Python 3, curl, Docker Engine and Compose are required.
Run as the approved non-root host account with access to the local Docker
Unix socket. The daemon must match the host architecture and expose the
resource controls and seccomp required by the supervisor.

## Trust and download

Obtain the installer URL, installer SHA-256, explicit version and manifest
SHA-256 from an independently authenticated release record. The release
operator must authenticate that record through the approved release channel.
A checksum fetched beside an untrusted download does not establish
provenance. Do not run the installer if that record is unavailable. This
repository's candidate manifest is a test input and is not an independently
authenticated release record.

For v1.0.11, the `Attest v1.0.11 installer manifest` workflow signs the
installer and manifest on a reviewed push to main. After that workflow succeeds,
obtain its exact source commit through the approved release review channel.
Verify both downloaded files against the expected workflow and commit before
running the installer. The manifest digest may then be calculated from the
verified file. A failed or unavailable attestation blocks installation.

    gh attestation verify install-rusty-fossil.sh --repo CyanAutomation/rusty-fossil \
      --signer-workflow CyanAutomation/rusty-fossil/.github/workflows/attest-v1011-installer.yml \
      --source-ref refs/heads/main --source-digest "$APPROVED_RELEASE_COMMIT" --deny-self-hosted-runners
    gh attestation verify v1.0.11.json --repo CyanAutomation/rusty-fossil \
      --signer-workflow CyanAutomation/rusty-fossil/.github/workflows/attest-v1011-installer.yml \
      --source-ref refs/heads/main --source-digest "$APPROVED_RELEASE_COMMIT" --deny-self-hosted-runners
    sha256sum v1.0.11.json

The workflow attests the repository files. It does not publish GitHub Release
assets or qualify the candidate. An authorized release operator must publish
the identical bytes at the documented locations or use the offline file flags.

Download the installer to a new local file, check the independently supplied
digest, and inspect the file before running it.

    curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' "$INSTALLER_URL" -o install-rusty-fossil.sh
    printf '%s  %s\n' "$TRUSTED_INSTALLER_SHA256" install-rusty-fossil.sh | sha256sum --check --strict -
    less install-rusty-fossil.sh

The installer downloads the version-specific manifest and archive to a private
temporary directory. It authenticates the manifest against the independently
supplied digest, verifies the archive hash and checks the archive's version,
state format, runtime and worker pins against the lock. It rejects unexpected,
duplicate, linked, traversing and oversized archive entries. HTTPS redirects
are restricted to HTTPS. There is no network-to-shell execution.

The intended release locations are
`https://github.com/CyanAutomation/rusty-fossil/releases/download/vVERSION/`
with `rusty-fossil-release-manifest-vVERSION.json` and
`rusty-fossil-compose-vVERSION.tar.gz`. These assets must be published and
authenticated before using the online path. For a controlled offline check,
supply both `--manifest-file` and `--archive-file` with the same independent
manifest digest.

## Preflight and installation

    bash install-rusty-fossil.sh --version "$VERSION" --manifest-sha256 "$TRUSTED_MANIFEST_SHA256" \
      --soyuz-endpoint "$SOYUZ_HTTPS_ORIGIN" --worker-id "$WORKER_ID" \
      --credential-file "$ABSOLUTE_TOKEN_FILE" --dry-run

Dry-run checks the manifest, archive, host, input names and credential file
metadata, project collisions and the loopback port. It does not install,
start containers, read credential contents, or contact Soyuz. The credential
must be an existing non-symlink file with mode 0400 or 0600. Never pass a
credential value as an argument.

Only after approval, replace `--dry-run` with `--install` in the local
command. The authenticated bundle's existing helper performs preflight,
installation and status checks. The default controller and supervisor remain
paused and disabled. Installation pulls the pinned images and starts only
the named default services. The helper generates its IPC secret in a private
installer-specific HOME under the data directory. It retains the provided
credential file reference. The default data directory is
`~/.local/share/rusty-fossil`; `--data-dir` and `--project-name` select an
explicit isolated destination. Port 8080 must be free unless
`--host-port` selects another unprivileged loopback port. The selected port
is recorded in the new helper configuration. An existing unrelated
project or nonempty directory blocks installation. An identical rerun checks
status without restarting services. Upgrade and rollback remain separate
reviewed helper operations.

Read-only preflight cannot reserve Docker address pools. An exhausted daemon
pool can prevent Compose network creation during installation. The bootstrap
leaves a recovery journal on failure and never changes daemon network settings.
Inspect available capacity before installing.

An unqualified candidate is rejected unless `--allow-candidate` is explicitly
provided for a separately approved qualification. This flag does not enable
execution or authorize a production deployment.

## Recovery

An interrupted install leaves `install-pending.json` in the selected data
directory. Use the same version, manifest digest, data directory and project
with `--recover` to read the pending scope. It performs no recovery actions.
Inspect the scoped Compose status and the authenticated bundle, preserve
state, credentials and logs, and obtain approval before restarting or
rolling back. Use the helper with the installer-specific HOME and matching
`RUSTY_FOSSIL_COMPOSE_PROJECT_NAME` printed on successful installation.
For a partial install, determine these values from the selected data
directory and journal. Never remove an existing project or regenerate its
IPC secret to clear the journal. After reviewing and resolving the partial
state, an operator can reconcile the journal manually. Rollback requires a
compatible state format and a reviewed backup.

## Tests

    bash -n deploy/bootstrap/install-rusty-fossil.sh
    python3 -m unittest discover -s deploy/bootstrap -p 'test_*.py' -v

The tests use the real candidate archive with a mocked host and helper for
installation paths. They cover authentication, unsafe archives, host
capabilities, collision checks, idempotency and interruption. They do not
establish a clean Linux install or released-image execution. Those remain
separate host qualification gates.
