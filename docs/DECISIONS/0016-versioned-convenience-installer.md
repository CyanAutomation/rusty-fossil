# ADR 0016: Versioned convenience installer for Docker hosts

**Status:** Accepted direction. Local implementation and tests are under review. Release publication and clean-host bootstrap qualification remain pending.

## Context

The self-contained versioned Compose bundle already has a `fossil-release.sh` helper for preflight, installation, status and compatible upgrade/rollback. Operators must still find the correct bundle, download and verify it, extract it and invoke the helper with host-specific inputs. The deployment goal is to remove avoidable steps without weakening the explicit opt-in or image trust boundaries.

## Decision

Use an inspectable, versioned convenience bootstrap as the eventual front door for Rusty-Fossil installation. It wraps the existing Compose release helper; the versioned archive remains the source of runtime configuration and reviewed image pins.

- Target a supported Linux AMD64 or ARM64 host with Docker Engine, Compose and the approved host account already configured. Check prerequisites and return a clear remedy; do not silently install or upgrade Docker, add users to the Docker group, request broad sudo, modify host firewall/routing or touch unrelated Compose projects.
- Download an explicit reviewed release version from an official project release location over HTTPS, verify the authenticated release manifest and expected archive SHA-256, and validate archive paths before extraction. The release manifest binds bundle version, digest, compatible state format and reviewed runtime/worker indexes. Validate the manifest's provenance independently of the archive, using a documented trusted signing key or equivalent verified release provenance. Fail closed on missing or mismatched evidence, unsupported architecture or unqualified release; candidate testing is an explicit, separately approved opt-in. Do not deploy mutable image tags or silently select a newer version.
- Expose a read-only `--dry-run` / preflight mode: report host prerequisites, selected version, planned bundle and state paths, required input names and missing checks without installation, container starts, Queue calls or secret contents.
- Use small operator-supplied inputs: approved Soyuz HTTPS endpoint, worker ID and absolute credential-file path. Use ordinary nonsecret environment configuration for paths only; preserve existing secrets, keep each file narrowly permissioned and mount it only into the authorized service. Never prompt for API keys as command-line values, print or log them, commit them, generate replacement credentials on rerun, or grant reusable credentials or Docker access to disposable workers. Do not inspect unnecessary secret content.
- Extract into a unique staging directory, invoke the authenticated bundle's existing preflight and install helper, and report separate installed, service-ready and execution-ready states. Leave Queue intake paused, execution and publication disabled. Validate Compose, host CA/workspace bind paths, supervisor-only Docker socket, correct service identity and broker-only worker isolation; a successful installation does not qualify a real workload.
- Keep regular upgrade and rollback separate, explicit and compatible with the state format; preserve durable state, secrets, prior immutable bundles and logs. Rerun safely for the same version; do not delete existing files, overwrite state, silently switch versions, or restart unrelated services. A failed preflight must leave an existing installation unchanged; a partial install must identify exactly what changed and offer scoped recovery.
- Change only new release tooling and documentation; do not modify historical versioned bundle archives in place. Ship the bootstrap only after reviewing and verifying the corresponding release. **Recommend `curl` as the ordinary download tool**, following Docker's documented download-then-run model. For example, download the release-specific installer over HTTPS into a local file using `curl -fsSL "$INSTALLER_URL" -o install-rusty-fossil.sh`, where the URL is the reviewed official installer location. Verify its release provenance, allow inspection and dry-run, then run the local file. The concern is executing unaudited network content immediately (such as piping `curl` directly into `sh`), not using curl to fetch the installer. Do not advertise an installer URL or command as supported until it exists.

## Eventual operator journey

Illustrative interface, not an existing command: download the verified release-specific installer, run `./install-rusty-fossil.sh --version <reviewed-version> --dry-run`, then invoke it with the approved endpoint, worker ID and existing token-file path. The bootstrap calls the release helper and prints the exact status command. Keep the existing archive/manual method available for offline or controlled environments.

## Acceptance

1. One download, one install command and one status check on a clean ARM64 Linux Docker host; no source checkout, local build or hand-edited Compose. Track hands-on operator time, target below ten minutes excluding image downloads.
2. Tests cover unsupported host/architecture, absent Docker/Compose, missing or invalid input, wrong checksum/manifest/platform, malformed archive, existing-state conflict, idempotent install and interruption. Dry-run, failed preflight, and rerun cannot trigger unintended workload execution or affect unrelated projects.
3. Verify clean host installation and subsequent explicit upgrade/rollback with state/credential continuity and runtime isolation. Record output with no secrets; ensure a novice can diagnose missing prerequisites from the reported status.
4. Keep worker execution, real Queue qualification, Soyuz/Senku workload and Kirisame publication gates independent. This ADR does not authorize activation or production change.

See [ADR 0015](0015-cloudflared-egress-path.md) for the trusted-LAN network policy and the [versioned Compose candidate](../../deploy/compose/v1.0.6/README.md) for the current manual install.

## Local implementation

Keep the existing versioned helper as the installer. Publish a small,
reviewed release-specific shell file and authenticated manifest only after
release qualification. Download with `curl -fsSL "$INSTALLER_URL" -o
install-rusty-fossil.sh`, using an HTTPS URL from the reviewed release.
Obtain the expected digest and provenance through an independent trusted
channel, verify the local file, inspect it, and run its dry-run before
installation. Do not pipe network content into a shell. The bootstrap should
verify the bundle manifest and archive, reject unsafe archive paths, extract
to a unique staging directory, and delegate preflight, install and status to
the helper. Pass only the approved endpoint, worker ID and credential-file
path. Keep execution disabled. The [local bootstrap](../../deploy/bootstrap/README.md)
implements this interface with an independently supplied manifest digest,
explicit candidate opt-in, a dry-run and a read-only recovery journal.
Its release assets have not shipped. The
[qualification record](../RELEASE-1.0.9-QUALIFICATION.md) separates package
tests from the scoped Linux host checks.
