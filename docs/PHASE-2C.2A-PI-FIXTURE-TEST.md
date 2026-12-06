# Phase 2C.2a: isolated Pi fixture run

This is a Docker-backed coding-runtime test. It is not enabled by production
configuration and does not call live inference, poll Queue, fetch a repository,
or publish an artifact. The explicit test-support Rust feature gates the local
fixture path and the broker's one fixed internal mock endpoint.

## Reproduction

From the repository root, with Docker Engine, OpenSSL, Git, Node/npm, and the
pinned Rust toolchain available, run:

    bash worker/pi/test/run-docker-pilot.sh

The script builds the Pi 1.6.0 worker, the test-only gateway, and a deterministic
mock provider; starts them on two internal Compose networks; runs the Docker
integration cases; and removes the Compose stack and generated credentials on
exit. Set DOCKER_SOCKET_PATH or CARGO_BIN when the local defaults differ. The
Pi worker joins only rustyfossilpilot_pi_worker_internal, which contains the
gateway. The gateway joins a second internal network containing only the mock
provider.

The Pi image uses the pinned Node 26 Bookworm slim base digest from
worker/pi/Dockerfile.pi-worker and the lockfile-pinned
@earendil-works/pi-coding-agent 1.6.0 package. The broker build uses pinned Rust
1.89 and Debian Bookworm image digests, and builds from Cargo.lock. The script
prints the resulting local Docker image IDs for the worker, gateway and mock
provider.

## Fixture and result

Trusted preparation Git creates the source fixture from
worker/pi/test/fixture/README.md using fixed author, committer and timestamps.
The Soyuz request and persisted repository fence use the exact URL
`https://github.com/CyanAutomation/rusty-fossil`. The pinned commit
`13af0760607eb9a898ea4951515df3c10b93d138` belongs to the local one-file test
fixture; the test never fetches the remote repository or treats this synthetic
fixture commit as a commit from its `main` branch.

The mock sends a real OpenAI-compatible streamed write tool call to Pi. It only
returns the tool arguments; it has no filesystem access. The expected diff is
exactly:

    # Pi fixture

    -Original text.
    +Changed by the real Pi tool call.

The supervisor requires the existing Pi stream seal and tool execution event,
then checks the checkout against the pinned Git tree and exact file bytes
before it can persist pi_completed. The integration test separately inspects
that workspace. It exercises callback response loss after Soyuz commits,
replays the durable outbox result with the same callback ID, restarts the
supervisor IPC service, and redelivers the Queue message to check that execution
is not repeated.

The no-tool case must fail closed as execution_uncertain; the cancellation case
must end cancelled; denied authorization must not claim or start a run. The
broker outage and one-request budget exhaustion cases must end in failure and
must not become pi_completed. The budget is test-support-only; normal broker
builds remain uncapped and do not include the fixture token-revocation route.

The successful case independently checks the changed file bytes and exact Git
change list, then checks that a tampered run fence is rejected, a revoked token
is rejected, the worker can reach the broker but not the mock provider, and
the worker is attached only to the internal broker network. It simulates a
lost response after Soyuz commits a terminal callback, retries the same
durable callback, restarts the supervisor IPC service, and redelivers the
Queue message. It asserts one logical terminal callback and no additional
model requests or worker container on replay. Every terminal case checks that
the worker container, checkout, staged prompt, and run token are removed. The
Compose trap removes the broker, mock provider, internal networks, and
generated fixture credentials.

## Repeatable CI

The dedicated `pi-docker-fixture` job in `.github/workflows/ci.yml` invokes the
same script above on a Docker Engine runner. It builds the test-only broker and
mock provider plus the pinned Pi image, then runs success, no-tool,
cancellation, broker-outage, budget-exhaustion, and denied-authorization
cases. It records the three local image IDs, outcomes, resource limits, and
network boundaries in the GitHub Actions step summary. The summary is
allowlisted and redaction-checked; it contains no task prompt, provider
credential, run token, signing key, or TLS key. The CI host is AMD64, so this is
repeatable Docker fixture evidence, not a native ARM64 run.

For an operator-approved native ARM64 run and its rollback procedure, see the
[native ARM64 runbook](PHASE-2C.2B-NATIVE-ARM64-RUNBOOK.md).
