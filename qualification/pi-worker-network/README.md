# Disposable Pi worker network probes

This is a qualification-only harness. It does not change the production Compose
profile, start the Rusty Fossil supervisor, enable dispatch, or authorize worker
activation. `inhibit-ipv4` is a candidate probe for upstream Docker Engine
26.1.5; the legacy profile is not enabled in runtime configuration. A full
probe result is reported as `PROBES-PASSED-NO-ACTIVATION`, never as production
qualification.

The harness accepts only two release pairs: Engine 26.1.5 with Compose 2.26.1
for `inhibit-ipv4`, or Engine 29.9.2 with Compose 2.40.3 for
`native-isolated`. A Debian Engine build suffix is accepted only when the
operator supplies the exact observed server version and package IDs. An
upstream OCI image must be labeled `not-applicable`, never described as a
Debian package.

## Test topology

The harness builds one small Python canary image, then uses the exact installed
Compose CLI to create a unique disposable project on an explicitly selected
loopback Docker endpoint. It creates a broker on the worker and provider
networks, a fake provider, separate LAN and unrelated-network canaries, a
normal-bridge direct-egress canary, a controlled DNS server, and host IPv4/IPv6
listeners in the test daemon's host network namespace. No worker request is
sent to a public site or inference service.

The synthetic worker is non-root with a read-only root filesystem, all
capabilities dropped, `no-new-privileges`, CPU/memory/PID limits, no published
ports, no Docker socket, and no host bind or volume mounts. Its only credential
is a random disposable broker token. It receives the public test CA in an
environment value so the broker HTTPS check verifies TLS without a host mount.
The certificate is a one-day self-signed synthetic certificate, intentionally
used as its own trust anchor. The broker forwards one local synthetic health
request to the fake provider. These values exist only in disposable test
containers. They do not replace or change the normal runtime's run-scoped
bearer token and broker CA file boundary; that runtime boundary is outside this
qualification harness and was not refactored here.

Before and after worker probes, positive controls must reach each canary from
the network where that canary is intended to be reachable. The worker then
checks broker HTTPS and attempts bounded connections to provider, host IPv4,
host IPv6 link-local, LAN, unrelated-network, direct-egress, and DNS canaries.
Its configured Docker resolver and a direct UDP query both target the local
DNS canary, whose A answer is checked against the actual randomly selected
canary address. A separate control container on `dns_net` samples the DNS
server's request counter immediately before and after worker execution; a
changed counter is a network failure even if the worker did not receive a DNS
reply. No in-container placeholder values participate in that comparison.
Every connection and DNS probe has a 1.5 second timeout. An absent or
unreachable positive control, unverified worker-bridge link-local address
absence, missing per-address probe/comparator, unexpected membership, network
address/default route, or reachable denied canary produces `NO-GO`; it is never
treated as a skip or a pass.
The CI outcome gate requires all nine positive controls, all eight attempted
probes, valid per-query DNS timeouts, and verified cleanup before it accepts a
completed candidate `NO-GO` as a test result.

The default-bridge IPv6 link-local comparator is independently executed from
the `host-control` container. It records that container's real `eth0`
link-local address, the target's link-local status, the interface index used
as the socket scope, and a successful HTTP response over that scoped
connection. Separately, the harness records link-local addresses on the
effective worker bridge (`br-*` or its configured bridge name) before and
after the worker probe. When that bridge has one or more host-side link-local
addresses, the worker probes every address through its own `eth0`, recording
its source link-local addresses and using its actual interface index as the
socket scope. A temporary unprivileged, read-only comparator on the same
worker bridge must
prove each target reachable through its own scoped `eth0`. That comparator
drops all capabilities and has no host mounts, secrets, or published ports.
Missing or changed addresses, any missing worker probe, or a missing same-link comparator is
`infrastructure-no-go`; a successful worker connection is
`measured-network-no-go`, including an HTTP error response. If the worker
bridge has no host-side link-local address, the harness records and verifies
that absence in both host-namespace observations and records the worker probe
as not applicable. The independent default-bridge comparator is still
required; the evidence does not claim that the worker tested an address that
does not exist on its bridge.

The harness records Docker Engine and Compose versions, the caller-supplied
engine origin and package IDs, architecture, cgroup/resource/seccomp reports,
network inspect JSON and IPAM, host bridge addresses and routes, worker
IPv4/IPv6 routes and link-local interfaces, resolver configuration, canary
controls/results, network membership, worker security settings, restart
identity, retained-network rejection, and scoped cleanup. The retained-network
check creates one unique deliberately mismatched network, verifies that the
qualification preflight rejects it, then removes only that network. Compose
cleanup removes only this run's project and image.

The entrypoint exits 0 for a complete probe pass, 2 for preflight,
infrastructure, incomplete evidence, or cleanup failure, and 3 only for a
complete measured network `NO-GO` with every positive control and probe
verified.

## Hosted CI and native engine boundary

Pull request CI runs the parser/probe regressions and renders both Compose
profiles with exact Compose 2.26.1 and 2.40.3 binaries after checking each
release's published checksum. Rendering verifies the effective network driver
options and that the synthetic worker has only its worker-network attachment.
This CI does not start Docker or report network qualification.

An earlier four-cell hosted run used pinned DIND images on AMD64 and ARM64.
These were upstream OCI images, not Debian `docker.io` package tests. The two
Engine 26.1.5 cells stopped at worker creation because the nested DIND cgroup
parent was threaded. The two Engine 29.9.2 cells ran eight probes but failed to
prove the required host IPv6 link-local positive control. Those cells are
infrastructure-incomplete `NO-GO`, not a measured verdict on either gateway
profile and not proof of link-local denial. The current workflow avoids
repeating that known-incomplete matrix. Native rootful Engine qualification
still requires an authorized disposable test VM or host with the exact
version, Compose, architecture, and resource controls recorded.

## Local execution on an approved disposable engine

Do not point this harness at a shared, production, rootless, physical-host, or
default Docker daemon. Use a separately provisioned disposable Docker Engine
exposed only on loopback, with the expected Compose CLI installed as a Docker
CLI plugin. The `--dedicated-engine` flag is an operator assertion; the script
also requires an explicit loopback `DOCKER_HOST`, rejects `DOCKER_CONTEXT`,
checks exact Engine and Compose versions, rejects rootless engines, and checks
resource and seccomp capabilities before creating the project.

Capture the actual package identity separately. For Debian, inspect the exact
installed package versions with `dpkg-query`; do not infer a Debian package
version from an upstream Docker image or server version. Supply the observed
Engine and Compose versions and provenance explicitly:

```sh
unset DOCKER_CONTEXT
export DOCKER_HOST=tcp://127.0.0.1:2375 # must be the separately provisioned disposable engine
docker_version="$(docker version --format '{{.Server.Version}}')"
compose_version="$(docker compose version --short)"
python3 qualification/pi-worker-network/run_network_qualification.py \
  --profile inhibit-ipv4 \
  --docker-host tcp://127.0.0.1:2375 \
  --expected-engine-version "$docker_version" \
  --expected-compose-version "$compose_version" \
  --engine-origin 'operator-recorded disposable Debian docker.io engine' \
  --engine-package-id 'paste the exact package identity recorded from the approved test environment' \
  --compose-package-id 'paste the exact package identity recorded from the approved test environment' \
  --arch arm64 \
  --dedicated-engine \
  --output /tmp/pi-worker-network-evidence.json
```

The loopback endpoint above must belong to the disposable test engine, not a
shared host daemon. The command exits `0` only for `PROBES-PASSED-NO-ACTIVATION`,
`3` for a completed probe run with `NO-GO`, and `2` for preflight or harness
failure. Read the evidence JSON in all cases; a post-preflight execution
failure includes a JSON record with zero probes. A `NO-GO` does not weaken
runtime settings and does not authorize a fallback to a normal internal
bridge.

Run the parser and fail-closed regression suite without Docker with:

```sh
python3 -m unittest discover -s qualification/pi-worker-network -p 'test_*.py' -v
```

This suite tests the evidence decision rules and preflight, not actual network
isolation. Physical Debian package qualification still requires a separately
approved disposable engine on the target architecture. It does not authorize
changing a user host or a shared daemon.
