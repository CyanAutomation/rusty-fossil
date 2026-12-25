# Agentlab qualification preparation for v1.0.10

**NO-GO for activation or the next canary.** The published image pair is
verified. The isolated install and released-image offline execution have not
run. No Agentlab project or Docker daemon was accessed during this preparation.

## Verified images

PR [#100](https://github.com/CyanAutomation/rusty-fossil/pull/100) merged as
[`2c29c5f`](https://github.com/CyanAutomation/rusty-fossil/commit/2c29c5ff535a98e13ac00cffe6f5bee476123a4d).
[Runtime publication](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51827174595),
[worker publication](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51827174166)
and [Rust CI](https://github.com/CyanAutomation/rusty-fossil/actions/runs/51827174178)
passed. Registry content hashes, platform manifests and source labels were
checked. The supervisor binary in each runtime platform layer contains the
worker pin below. The complete results are in [registry-evidence.json](registry-evidence.json).

| Image | Registry index |
| --- | --- |
| Runtime | `cyanautomation/rusty-fossil@sha256:d1c087f505edb865c4fc53d47e1df3a3cab50ba2d355c2b2b6f81aba29cfb3ac` |
| Embedded Pi worker | `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597` |
| Compatible rollback runtime v1.0.7 | `cyanautomation/rusty-fossil@sha256:cfb39bcf1306e92e24380f1298ef971087fe2be506661a80549a07e2262be6ea` |

The newer worker index from the merge is `sha256:3368e5c85e4b72a374e667fc7420b4f7a4900f03f32b26d74a0a81896149ef76`.
The runtime and rollback binaries embed the earlier index. Do not substitute
the newer one. Both runtimes use the same embedded worker and state format
`rusty-fossil-sqlite-v8`. Registry verification does not prove rollback on a
host.

## Prepared installer

The merged v1.0.10 bundle contains a local image ID. The qualification builder
replaces that ID with the published index and adds a separate installer.
Generate the files into a new directory before use with
`python3 prepare.py --output NEW_DIRECTORY`. The generated files are omitted
from version control. The builder leaves all frozen bundles untouched. The installer
requires explicit candidate opt-in, offline manifest and archive files, a
fresh project and preloaded ARM64 images. It checks the local image digest
metadata and uses `--pull never` for installation. It does not enable the Queue
or execution. The Pi overlay uses an explicit isolated root instead of the
fixed host path. Its actual startup remains unverified.

Run the offline tests with `python3 -m unittest discover -s . -p 'test_*.py' -v`
from this directory. `verify-registry.py` performs read-only public registry
requests and reads the supervisor layers without using a Docker host.
The generated `manifest.sha256` is a checksum. Authenticate the manifest,
installer and archive through an independent approved channel before use.
The generated manifest checksum is `2376e6dbf897316673971b5a9231abba84a95b8bbae8bfeab9f609940052d0e7`.

## Install qualification

Obtain approval for one fresh Agentlab project before any host operation that
changes state. Record the host and engine architecture, project name, private
data directory, free loopback port, four nonoverlapping private subnets,
available capacity and the approved time window. Confirm the project has no
containers, networks or volumes. Verify the network choices against host routes
and Docker networks. Never change daemon address pools or existing projects.
Use a dedicated synthetic worker credential and an isolated HTTPS Soyuz
fixture with a trusted certificate. Establish the fixture and egress controls
before installing. Do not use production credentials or endpoints.

After approval, preload the exact two published indexes on the approved
ARM64 engine. Use the independently authenticated manifest digest for the
commands below. The paths, project, port, fixture origin and worker ID must
come from the approved scope. Run the dry run first.

```bash
installer="$QUAL_ARTIFACTS/install-rusty-fossil-qualification.sh"
args=(--version 1.0.10 --allow-candidate
  --manifest-file "$QUAL_ARTIFACTS/manifest.json"
  --archive-file "$QUAL_ARTIFACTS/rusty-fossil-compose-v1.0.10.tar.gz"
  --manifest-sha256 "$APPROVED_MANIFEST_SHA256"
  --project-name "$QUAL_PROJECT" --data-dir "$QUAL_DATA"
  --host-port "$QUAL_PORT" --network-subnets-file "$QUAL_SUBNETS"
  --soyuz-endpoint "$FIXTURE_HTTPS_ORIGIN" --worker-id "$FIXTURE_WORKER_ID"
  --credential-file "$FIXTURE_CREDENTIAL_FILE")
bash "$installer" "${args[@]}" --dry-run
# Run only after the scoped install is approved.
bash "$installer" "${args[@]}" --install
```

The subnet file contains `controller_internal`, `controller_egress`,
`supervisor_egress` and `pi_worker` as distinct private IPv4 CIDRs.
Verify service health and restart counts separately from execution readiness.
Check IPC ownership, supervisor-only socket access, exact network membership,
paused intake and disabled execution. Repeat the identical install and verify
no restart or credential replacement. Exercise interrupted-install recovery
with a synthetic journal using the read-only `--recover` path. Stop on any
unexpected identity, state or resource.

## Offline positive execution and restart

The production Queue client uses Cloudflare's API. The offline origin override
requires the `offline-queue-fixture` feature. A separately approved, dedicated
Cloudflare test Queue can exercise the published Queue client without that
override. Fake Soyuz can be isolated behind a trusted HTTPS origin. The
published gateway still requires the Cloudflare AI Gateway HTTPS hostname, and
its local mock endpoint requires a test-support build. A test Queue alone does
not establish a mocked inference route for the published gateway. The production
Git proxy also rejects private destinations. The CI fixture therefore does not
establish positive execution by these published images.

Before authorizing execution, establish an isolated mocked inference and Git
route that preserves the exact released binaries and proves no live inference
or production egress. Review the route and trust model independently. If no such
route can be established, record the blocker. A different image cannot qualify
the current image. Do not enable a production Queue or live inference.

For an approved route, bound the run to one task and one concurrent worker
within 30 minutes, with zero paid inference requests. Require the exact API
README change, trusted validation, one completion and one mock publication
intent. Record launch, claim and intent identities. Restart only the isolated
services and redeliver the same fixture envelope. Require the same durable
identities, no second launch or intent, and confirmed acknowledgement. Check
worker UID/GID, mounts, credential isolation, broker-only networking and
denial of direct egress. Stop on unexpected traffic, duplicate work or timeout.
No workload PR or historical callback replay is authorized.

## Rollback and cleanup

Under the same approved isolated scope, pause intake and disable execution.
Take a consistent private state backup with services stopped. Verify the
frozen v1.0.7 bundle and exact pins, then use the candidate helper's
`rollback --bundle` operation with the isolated project and data directory.
Verify the matching state format, service health and no execution. The helper
may pull the pinned rollback images, so include that cache access in approval.
Do not apply rollback to an existing project.

Stop the unique qualification project using its explicit Compose project name,
directory, env file and bundle files. Verify ownership labels before removing
its containers and networks. Preserve redacted evidence and the approved state
backup, then remove only the qualification data and temporary credentials
covered by the cleanup approval. Confirm no scoped resources remain. Never
prune shared resources or change daemon settings.

## Kirisame operator credential

The Soyuz Worker lists `SOYUZ_OPERATOR_API_TOKEN` as a `secret_text` binding.
That verifies the server binding only. The deployment documentation requires
the separate approved secret manager. The credential inventory still lists
its owner and source as unknown. No matching local environment variable,
standard secret file or named Keychain item was found, and the exact-name
Gmail search returned no messages. No secret values were read.

The historical authenticated preflight returned HTTP 403. No new request was
made. Locate the approved caller-side source with its owner, then use it for
one separately scoped read-only `POST /v1/operator/kirisame/preflight` on the
verified Soyuz origin. The only successful response is HTTP 200 with
`{"status":"verified","repository":"CyanAutomation/testacoda"}`. Stop on any
other result. Never substitute a client, worker, Kaseki or Kirisame caller
credential. Keep dispatch off.

The one-PR canary brief remains deferred until the preceding gates pass.

See [the test Queue plan](TEST-QUEUE-PLAN.md) for the proposed Cloudflare
custom-provider mock route and [credential recovery](KIRISAME-OPERATOR-ROTATION.md)
for the conditional operator rotation plan. Neither has been executed.
