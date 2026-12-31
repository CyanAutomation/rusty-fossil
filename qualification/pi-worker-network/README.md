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
complete measured network `NO-GO` with every mode-required positive control
and probe verified. The default native profile runs eight probes and retains
the IPv6 link-local comparator requirements below.

## Explicit IPv4-only qualification mode

Pass `--ipv4-only` with `--profile native-isolated` to qualify the native
profile using a worker network whose effective Compose config explicitly sets
`enable_ipv6: false`. This is an opt-in harness policy; it does not change the
runtime Compose profile, enable the Pi worker network, or authorize worker
activation. The `inhibit-ipv4` profile cannot use this mode and is not enabled
as a compatibility fallback.

The harness records actual network inspect flags and IPv4-only IPAM before,
during, and after the worker probe, with stable network identity, options, and
expected membership at every phase. It records the effective host bridge's
addresses and routes and the same worker container namespace's IPv4/IPv6
addresses and routes before, during, and after the probe. The worker's default
bridge `EnableIPv6=false` value alone is not proof. Missing or malformed data,
identity/address/route drift, any IPv6 IPAM, a usable non-loopback IPv6 address
or route, or any IPv6 connection attempt fails closed. The IPv6 link-local
case is recorded separately as verified not applicable; no IPv6 client
connection or host IPv6 canary listener is started in this mode.

IPv4-only mode requires seven genuinely executed probes and eight positive
control entries: broker HTTPS and broker-to-synthetic-provider, plus provider,
host IPv4, LAN, unrelated-network, direct-egress, and DNS controls. DNS denial
still includes both the configured resolver and direct query, plus an
independent before/after server counter. The expected counts are mode-aware;
the IPv6 non-applicable record is not included as an attempted probe. The
dual-stack mode remains unchanged and still requires all eight probes and its
independent IPv6 comparators.

The qualification-only Compose overlay is
[`compose.native-ipv4-only.yaml`](compose.native-ipv4-only.yaml). The current
`docker-compose.pi.yml` and `deploy/compose/v1.0.13/compose.networks.yaml`
declare the worker network internal and set both native gateway modes to
`isolated`, but do not explicitly set `enable_ipv6: false`. The mutable
bootstrap's `deploy/compose/v1.0.13/network-preflight.py` checks IPv4 subnet
overlap and signing-key files; it does not verify worker namespace IPv6
addresses or routes. Do not interpret this harness mode as runtime IPv4-only
support. Runtime Compose, mutable bootstrap, frozen signed v1.0.14 installer,
images, and assets are unchanged. Any later runtime policy or release support
needs its own review and release process.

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

Do not point this harness at a shared, production, or rootless Docker daemon.
For `--dedicated-engine`, use a separately provisioned disposable Docker Engine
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

The loopback endpoint above must belong to the disposable test engine. The command
exits `0` only for `PROBES-PASSED-NO-ACTIVATION`,
`3` for a completed probe run with `NO-GO`, and `2` for preflight or harness
failure. Read the evidence JSON in all cases; a post-preflight execution
failure includes a JSON record with zero probes. A `NO-GO` does not weaken
runtime settings and does not authorize a fallback to a normal internal
bridge.

## Dedicated physical Linux host

`--dedicated-physical-host` is a separate operator assertion for a physical Linux
host reserved exclusively for this qualification. Run the harness directly on
that host against `unix:///var/run/docker.sock` or `unix:///run/docker.sock`.
Do not use this mode on a shared or production host, or while another operator
or service may use Docker. The script cannot establish physical ownership or
prevent concurrent Docker use. Reserve the host for the entire run. The Docker
socket grants root-equivalent access.

This mode supports only `native-isolated` and requires the exact Engine 29.9.2
and Compose 2.40.3 release pair. The same architecture, rootful, cgroup resource
and seccomp checks apply. Record the actual package identities or explicitly use
`not-applicable` for an upstream installation. `DOCKER_CONTEXT` must be unset.
The preflight refuses any existing containers, including stopped containers,
and any networks except the local built-in `bridge`, `host`, and `none`.
Existing volumes are allowed and are never removed. A newer Compose version
fails preflight. A separately installed, checksum-verified Compose 2.40.3 CLI
plugin can be selected using a dedicated `DOCKER_CONFIG` directory.

The host inspection uses a bounded `docker run` deadline of 30 seconds by
default. Set `--startup-timeout-seconds` to an integer from 8 to 120 to adjust
the deadline for container creation, startup and interface collection. Network
control and probe deadlines remain unchanged. The evidence records the selected
value. A timeout remains an infrastructure failure and cannot pass qualification.

After reserving the host and verifying the versions and provenance, an operator
can run the following command. Replace the provenance placeholders with the
recorded values before use.

```sh
unset DOCKER_CONTEXT
export DOCKER_HOST=unix:///var/run/docker.sock
python3 qualification/pi-worker-network/run_network_qualification.py \
  --profile native-isolated \
  --docker-host "$DOCKER_HOST" \
  --expected-engine-version 29.9.2 \
  --expected-compose-version 2.40.3 \
  --engine-origin 'record the exact installed Engine provenance' \
  --engine-package-id 'record the exact Engine package identity or not-applicable' \
  --compose-package-id 'record the exact Compose package identity or not-applicable' \
  --arch arm64 \
  --dedicated-physical-host \
  --startup-timeout-seconds 30 \
  --output /tmp/pi-worker-physical-evidence.json
```

### Agentlab ARM64 Pi procedure (separate operator approval required)

The parser correction is pinned to source commit
`955ae64088d4fce9ba8d5e967a68431fbe6a1255`, based on reviewed main commit
`846894745ae682b707cff2035d66e07a96ebfcaa`. Stage that exact source commit on
Agentlab and verify `git rev-parse HEAD` before using this procedure. The prior
Agentlab attempt exited 2 before worker probes: 0/7 probes, 0/8 controls, IPv6
unverified. Cleanup removed only its project resources and image, removed its
temporary Compose config, preserved all six retained volumes, and performed no
activation. That result remains an infrastructure `NO-GO`.

This procedure is not authorization to use the physical host. Before invoking
the harness, the Agentlab owner/operator must separately approve exclusive
reservation of the Pi and the live Docker qualification run. If that approval
is absent, stop after source and package verification. Do not use a VM, QEMU,
DIND, a remote Docker host, or the normal shared daemon. Do not change the
installed Docker service, host firewall, or global IPv6 settings.

Before the run, record `uname -m`, `/etc/os-release`, Docker's server version,
Compose's version, and exact package provenance. The required pair is Engine
29.9.2 and Compose 2.40.3. Use the separately staged, checksum-verified Compose
plugin through a temporary isolated `DOCKER_CONFIG` directory; do not install
or replace it in the normal Docker configuration. Verify the staged ARM64
Compose 2.40.3 plugin against SHA-256
`d26373b19e89160546d15407516cc59f453030d9bc5b43ba7faf16f7b4980137`. Set
`DOCKER_CONTEXT` unset and use the local system Unix socket. The harness
preflight must report an idle daemon with only built-in `bridge`, `host`, and
`none` networks; it refuses all existing containers, including stopped ones.
If any are present, stop and resolve the ownership/reservation issue before
running. Do not remove unrelated resources to make preflight pass.

Replace the two package provenance strings below with exact locally observed
package IDs, or `not-applicable` only when the corresponding component is an
upstream/manual installation rather than a Debian package. The command creates
one uniquely named Compose project, its labeled networks and containers, and a
uniquely tagged canary image. It binds the random IPv4 host listener only to
the default Docker bridge address. It makes no IPv6 connection and starts no
IPv6 canary listener. Cleanup removes only that project and its unique image;
it never prunes Docker or deletes volumes, base images, or build cache.

```sh
unset DOCKER_CONTEXT
export RF_NETQUAL_CONFIG="$(mktemp -d /tmp/rf-netqual-compose-config.XXXXXX)"
trap 'rm -rf "$RF_NETQUAL_CONFIG"' EXIT
mkdir -p "$RF_NETQUAL_CONFIG/cli-plugins"
COMPOSE_PLUGIN_SOURCE='/path/to/checksum-verified/docker-compose'
COMPOSE_PLUGIN_SHA256='d26373b19e89160546d15407516cc59f453030d9bc5b43ba7faf16f7b4980137'
printf '%s  %s\n' "$COMPOSE_PLUGIN_SHA256" "$COMPOSE_PLUGIN_SOURCE" | sha256sum --check -
install -m 0755 "$COMPOSE_PLUGIN_SOURCE" "$RF_NETQUAL_CONFIG/cli-plugins/docker-compose"
printf '%s  %s\n' "$COMPOSE_PLUGIN_SHA256" "$RF_NETQUAL_CONFIG/cli-plugins/docker-compose" | sha256sum --check -
export DOCKER_CONFIG="$RF_NETQUAL_CONFIG"
export DOCKER_HOST=unix:///var/run/docker.sock
test "$(uname -m)" = aarch64
test "$(docker version --format '{{.Server.Version}}')" = 29.9.2
test "$(docker compose version --short)" = 2.40.3
python3 qualification/pi-worker-network/run_network_qualification.py \
  --profile native-isolated \
  --ipv4-only \
  --docker-host "$DOCKER_HOST" \
  --expected-engine-version 29.9.2 \
  --expected-compose-version 2.40.3 \
  --engine-origin 'Agentlab Debian 13 ARM64 docker-ce package' \
  --engine-package-id 'docker-ce=5:29.9.2-1~debian.13~trixie' \
  --compose-package-id 'not-applicable' \
  --arch arm64 \
  --dedicated-physical-host \
  --startup-timeout-seconds 30 \
  --output /tmp/pi-worker-ipv4-only-evidence.json
```

The harness result remains `PROBES-PASSED-NO-ACTIVATION`; it does not qualify
the production Pi worker runtime or authorize dispatch. Review the exact host,
package, network, control, and cleanup evidence. Offline parser, unit, or
Compose-render checks cannot substitute for this physical run. Previous
Agentlab startup and IPv4 comparator evidence is not worker isolation evidence.

The run creates Docker networks and containers and starts synthetic host-network
listeners on random ports. In dual-stack mode it binds IPv4/IPv6 listeners to
host interfaces; in IPv4-only mode it binds only IPv4 to the Docker bridge
address. Review host firewall exposure before authorizing a dual-stack run.
The image build may pull the Python base image and Alpine packages and retain
build cache. Cleanup targets only the random project’s labeled containers and
networks and its unique image tag. It does not prune Docker or delete volumes,
base images, or build cache. Cleanup failures produce `NO-GO`; inspect the
evidence and resolve only the named project resources before another run.
Passing probes never authorizes worker activation.

Run the parser and fail-closed regression suite without Docker with:

```sh
python3 -m unittest discover -s qualification/pi-worker-network -p 'test_*.py' -v
```

This suite tests the evidence decision rules and preflight, not actual network
isolation. Physical-host qualification requires a separately approved live run
on the target architecture. The suite does not authorize changing a user host
or a shared daemon.
