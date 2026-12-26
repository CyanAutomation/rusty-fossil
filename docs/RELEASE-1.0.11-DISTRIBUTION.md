# v1.0.11 installer distribution

The [GitHub release](https://github.com/CyanAutomation/rusty-fossil/releases/tag/v1.0.11)
is published at tag `14219375c8a447c8209589802722a5d2a8e696b1`.
The release is durable and signed, but GitHub reports `immutable=false`.
Verify the authenticated digests before use. Never replace these assets or
substitute images under this version.

## Published assets

| Asset | SHA-256 |
| --- | --- |
| `install-rusty-fossil.sh` | `78f3bb5dd7b74deaba1bc4d8a538318f04e2e983744e4b125a74faf74a3c0671` |
| `rusty-fossil-release-manifest-v1.0.11.json` | `7877f5fa934ff1d2b569f3f4db22e5b82bae1f55d569339e8aa1c60291fb6c83` |
| `rusty-fossil-compose-v1.0.11.tar.gz` | `3767bb97e4536d635ee073a8a6fc20ed0a5a8b98035cc2a2adfc66fec68ebe00` |
| `v1.0.11-original-signed-assets.tar.gz` | `0a942892d6b49e8d5f3bfb0d015b4ca8b1bea95bc75209cca5947544f6f4902e` |

The release also contains `SHA256SUMS` and Sigstore bundles for the installer
and manifest. The archive preserves the original installer with SHA-256
`e62e0d0d369b26e630a00c40d82303c2d9fba9e1b46af4f172962537e831d6a5`.
The repaired installer was attested separately by
[the main workflow](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51951935432).
The [frozen lock](../deploy/compose/v1.0.11/bundle.lock.json) retains runtime
`sha256:bf8e4d97b95eedc21536fd34af349d03c7b35f72cc5130e55eb1375a51bd217d`
and compatible worker
`sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`.

## Verify and install

Download the release assets to a new private directory. Authenticate the
expected commit through the release review channel, then verify both
attestations with GitHub CLI. The manifest asset is attested under the name
`v1.0.11.json`.

```sh
APPROVED_RELEASE_COMMIT=14219375c8a447c8209589802722a5d2a8e696b1
gh attestation verify install-rusty-fossil.sh \
  --bundle install-rusty-fossil.sh.sigstore.json \
  --repo CyanAutomation/rusty-fossil \
  --signer-workflow CyanAutomation/rusty-fossil/.github/workflows/attest-v1011-installer.yml \
  --source-ref refs/heads/main --source-digest "$APPROVED_RELEASE_COMMIT" --deny-self-hosted-runners
gh attestation verify rusty-fossil-release-manifest-v1.0.11.json \
  --bundle rusty-fossil-release-manifest-v1.0.11.json.sigstore.json \
  --repo CyanAutomation/rusty-fossil \
  --signer-workflow CyanAutomation/rusty-fossil/.github/workflows/attest-v1011-installer.yml \
  --source-ref refs/heads/main --source-digest "$APPROVED_RELEASE_COMMIT" --deny-self-hosted-runners
sha256sum --check --strict SHA256SUMS
```

Stop if verification fails. Review the installer and use the
[bootstrap instructions](../deploy/bootstrap/README.md). The frozen manifest
retains candidate status, so the reviewed installation requires
`--allow-candidate`. Start with `--dry-run`, a fresh `--project-name` and
`--data-dir`, a free `--host-port` and a reviewed four-subnet
`--network-subnets-file`. Supply a file-backed Soyuz credential and the
approved endpoint and worker ID. Use `--install` only after approval.
Check health, paused intake and disabled execution. An identical rerun should
leave the service identities unchanged.

For rollback, stop the scoped services, retain a consistent private state
backup and verify the compatible frozen v1.0.7 bundle before the separately
approved rollback. Preserve other projects and shared image caches.

## Verification record

On 26 December 2026, the GitHub release and tag were read back. All seven
assets were downloaded, `SHA256SUMS` passed, the installer, manifest and
Compose archive matched the checkout, and the original installer hash was
verified inside the archive. The Sigstore payloads contained the expected
installer and manifest digests. This check did not independently verify the
Sigstore signatures. The earlier attestation verification and native
qualification are recorded on the [Rusty Fossil page](https://chatgpt.com/space/page_a825c76aa40c81919f55845c1001a895).
No release assets were changed.
