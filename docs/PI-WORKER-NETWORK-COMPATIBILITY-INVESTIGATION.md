# Pi worker network compatibility investigation

## Outcome

No Docker 26 compatibility profile is qualified for worker execution. Keep the
Pi worker profile disabled and do not use `com.docker.network.bridge.inhibit_ipv4`
as a drop-in replacement for Docker's native `gateway_mode=isolated`. No
deployment code, release bundle, tag, image, or signed asset was changed. This
report records the investigation and the evidence needed before a profile can
be proposed for activation.

The worktree started from `7ae3a207c07a92dfb3ff4494ff136735d56e97a9`, the
fetched `origin/main` tip. The branch is `codex/debian13-worker-network-profile`.

## Current path and trust boundary

The source Pi Compose profile is in [`docker-compose.pi.yml`](../docker-compose.pi.yml).
The broker joins `pi_worker_internal` and `supervisor_egress`; the supervisor
joins only the latter. A worker is launched with `HostConfig.NetworkMode` set
to the configured worker network in
[`crates/fossil-supervisor/src/docker.rs`](../crates/fossil-supervisor/src/docker.rs).
The Compose network is declared `internal: true` with Docker 28+ IPv4 and IPv6
`gateway_mode=isolated` options. The versioned v1.0.13 profile has the same
network definition in [`deploy/compose/v1.0.13/compose.pi.yaml`](../deploy/compose/v1.0.13/compose.pi.yaml).

The intended trust path is:

```text
worker ──TLS/HTTP──> broker ──fixed upstream──> approved inference provider
                         │
supervisor ──────────────┘  (separate supervisor_egress network)
```

The current worker container configuration has the expected non-root UID,
read-only root filesystem, dropped capabilities, `no-new-privileges`, resource
limits, and no published ports. It also currently mounts the workspace, Git
metadata, task prompt, **run-scoped bearer token**, and **broker CA file** into
the worker (`docker.rs`, `pi_worker_container_config` setup). Therefore the
current path does not meet the requested no-secret/no-extra-host-mount worker
boundary, even if its IP network were qualified. An `inhibit_ipv4` profile
would not fix that independent issue.

The supervisor validates the worker's configured `network_mode` string and
other container settings in
[`crates/fossil-supervisor/src/docker_service.rs`](../crates/fossil-supervisor/src/docker_service.rs),
but does not validate the existing Docker network object's effective driver,
`Internal` flag, options, IPAM, bridge addresses, routes, or member set before
launch. A network retained from an older profile or created with different
options can therefore not be treated as qualified based on the requested name
or Compose YAML alone.

## Docker 26 comparison

Moby v26.1.5 parses
`com.docker.network.bridge.inhibit_ipv4` (`InhibitIPv4`) in the bridge driver
source. That switch suppresses IPv4 bridge address assignment. The v26.1.5
bridge configuration parser has no `gateway_mode_ipv4` or
`gateway_mode_ipv6` equivalent. Compose may send those options, but their
presence in Compose output is not evidence that Docker 26 implements native
isolated semantics.

Docker documents `inhibit_ipv4` as skipping bridge IPv4 address configuration.
It is not documented as a complete replacement for native isolated gateway
mode. Native `isolated` mode requires an internal network and removes the
bridge gateway address as part of the gateway-mode behavior. The v26 source
does not establish that stale addresses on an already existing bridge are
removed when `inhibit_ipv4` is enabled; that transition must be tested on a
rootful Linux bridge. A fresh bridge is not evidence about a retained bridge.

The IPv4-only option does not prove IPv6 or link-local isolation. It does not
by itself prove the absence of a default route, host-interface reachability,
inter-network forwarding, or external DNS forwarding. Docker's v26 DNS behavior
includes fixes for internal-network DNS forwarding, but the effective behavior
still needs canary tests on the target daemon and Compose versions. Neither an
`internal: true` declaration nor the daemon version alone proves that the
worker cannot reach host/LAN addresses or unrelated containers.

Primary references:

- [Moby v26.1.5 bridge driver](https://github.com/moby/moby/blob/v26.1.5/libnetwork/drivers/bridge/bridge_linux.go)
- [Docker bridge driver: skip bridge IP configuration](https://docs.docker.com/engine/network/drivers/bridge/#skip-bridge-ip-address-configuration)
- [Docker gateway modes, including native isolated mode](https://docs.docker.com/engine/network/port-publishing/#gateway-modes)
- [Moby advisory GHSA-mq39-4gv4-mvpx](https://github.com/moby/moby/security/advisories/GHSA-mq39-4gv4-mvpx)

## Evidence collected and limits

The Cloud Docker daemon was Docker Engine 29.9.2, AMD64, rootless, with
Docker Compose v2.40.3, cgroup v2, `vfs` storage, and `MemoryLimit=false`.
Disposable rootless networks were created and removed for both
`internal: true` + `inhibit_ipv4=true` and native isolated options. `docker
network inspect` showed `Internal=true`, an IPAM subnet with no gateway, and
the selected options. A cached local test image showed only a connected IPv4
route and loopback in `/proc/net/if_inet6` on these rootless networks.

Those observations are only limited rootless inspection. No controlled host,
LAN, unrelated-network, external, or DNS canary was run; no broker HTTPS probe
was run in this investigation; and no physical Linux bridge was exercised.
Rootless Docker and `MemoryLimit=false` cannot qualify the target worker
runtime. Docker 26.1.5 and Compose 2.26.1-4 were not available in this Cloud
environment. The reported Rurilab versions and memory capability came from the
request context and were not independently inspected.

Existing repository checks were run on the starting checkout before this
qualification-only increment; no Rust source changed in this increment:

- `cargo fmt --all -- --check` passed.
- `cargo test --workspace --locked --quiet`: 306 passed, 0 failed, 4 ignored.
  The ignored Docker tests are not network qualification.
- `cargo clippy --workspace --all-targets --locked -- -D warnings` passed.
- Compose Node regression suite: 49 passed, 0 failed, 0 skipped.
- Bootstrap Python tests: 52 passed.
- Network preflight Python tests: 3 passed.
- Managed fleet fixture Python tests: 21 passed.
- `npm run fallow:audit` and `npm run fallow:legacy-audit` reported no issues
  against `7ae3a20`.
- New qualification preflight/evidence parser suite: 24 passed, including the
  real operator CLI's fail-closed path, exact profile/version matching,
  positive-control gating, DNS resolver parsing, and cleanup rejection.
- New canary Compose files rendered with both Compose 2.40.3 and the downloaded
  Compose 2.26.1 x86_64 binary after verifying its published SHA-256; native
  and `inhibit_ipv4` overlays both parsed without creating a network.
- New qualification Python modules passed `py_compile`.

The full Rust pass above is the earlier baseline. A rerun in this Cloud
executor could not complete: Cargo was absent, and after installing the
workspace's ambient `stable` toolchain temporarily in `/tmp`, linking failed
with a bus error and the executor ran out of disk space. The temporary toolchain
was removed. The added qualification files do not change Rust code; the PR's
normal CI remains the current-branch Rust check.

Commands used for the repository checks:

```sh
cargo fmt --all -- --check
cargo test --workspace --locked --quiet
cargo clippy --workspace --all-targets --locked -- -D warnings
node --test deploy/compose.test.mjs deploy/compose-v107.test.mjs \
  deploy/compose-v108.test.mjs deploy/compose-v109.test.mjs \
  deploy/compose-v110.test.mjs deploy/compose-v111.test.mjs \
  deploy/compose-release.test.mjs
python3 -m unittest discover -s deploy/bootstrap -p 'test_*.py' -v
python3 -m unittest discover -s deploy/compose -p 'test_network_preflight.py' -v
python3 -m unittest -v \
  qualification/managed-fleet-fixture/test_candidate_build.py \
  qualification/managed-fleet-fixture/test_signed_candidate.py \
  qualification/managed-fleet-fixture/test_paused_render.py
npm run fallow:audit
npm run fallow:legacy-audit
```

These checks validate repository code and Compose rendering, not Docker 26
worker isolation. The existing `pi_pilot_docker` fixture's network probe covers
broker health over TLS and denial of direct access to its fake provider; it
does not cover host/LAN/Internet/DNS/IPv6-link-local denial. That Docker
integration probe was not run in this investigation. No production runtime or
release asset changed.

## Executable qualification harness

[`qualification/pi-worker-network`](../qualification/pi-worker-network/README.md)
now contains a test-only Compose project, local HTTPS broker and synthetic
canaries, an exact-version/rootful/cgroup/seccomp preflight, a bounded probe
runner, evidence parser, and 23 fail-closed unit regressions. The synthetic
worker is non-root, read-only, has all capabilities dropped and resource caps,
receives only a dummy broker token and public CA data, and has no host mounts,
Docker socket, or published ports. Positive controls surround the denial
probes; DNS is tested through the configured resolver and by direct UDP to a
controlled resolver. The harness records actual network inspect/IPAM,
bridge/interface addresses, worker IPv4/IPv6 routes and link-local state,
resolver configuration, memberships, and scoped cleanup. Network profile
preflight rejects mismatched retained networks before this harness starts a
probe container. The operator entrypoint has an exercised fail-closed
preflight; it stops before connecting to a daemon when the disposable-engine
assertion or exact package provenance is missing. CI accepts a completed
`NO-GO` only after all positive controls, all probes, per-query DNS timeouts,
and scoped cleanup are verified.

The PR workflow has four fresh hosted cells: Docker Engine 26.1.5 / Compose
2.26.1 and Docker Engine 29.9.2 / Compose 2.40.3 on AMD64 and ARM64. It pulls
digest-pinned multi-architecture DIND images: Earthly's Alpine-based image for
Engine 26.1.5 and Docker's official DIND image for Engine 29.9.2. Each daemon
API is bound to runner loopback only, and its qualification label is checked
before any network is created. These upstream OCI images are not Debian
`docker.io` packages. Compose binaries are checksum-verified. This tests upstream Engine
behavior and the Compose versions, not Debian package-specific patches or a
Raspberry Pi kernel. The local rootless daemon is not used by the harness. A
synthetic non-internal bridge canary tests direct reachability to a controlled
external-network endpoint; it does not contact or prove denial to arbitrary
public Internet addresses. No public site request is made.

The first two workflow attempts found infrastructure issues before probes:
Docker Hub had no `docker:26.1.5-dind` tag, and Docker's static archive endpoint
returned 404 for Engine 26.1.5. The workflow now uses a digest-pinned Earthly
Alpine DIND image containing Engine 26.1.5. It also installs the exact Compose
binary into an isolated `DOCKER_CONFIG` in the same step that checks it. A
second attempt with Engine 29.9.2 hit a nested BuildKit overlay mount error;
the current disposable daemons use VFS storage for image layers. VFS is a CI
storage choice and does not change the bridge profile or worker restrictions.

The completed hosted run for commit `aa27f880597007c622f2850cbf4888f68c00cc99`
([Actions run 52802192980](https://github.com/CyanAutomation/rusty-fossil/actions/runs/52802192980))
still has no passing profile. All four cells uploaded a raw evidence artifact:

- AMD64 and ARM64, upstream Engine 26.1.5 / Compose 2.26.1: daemon/version
  preflights completed, then both runs failed to start a Compose container.
  The runtime reported `cannot enter cgroupv2 "/sys/fs/cgroup/docker" with
  domain controllers -- it is in threaded mode`. The new regression path wrote
  `decision: NO-GO`, `run_completed: false`, and `probe_count: 0`, retained the
  exact startup error, and uploaded each record. Worker probes did not start;
  these are harness execution failures, not network results.
- AMD64 and ARM64, upstream Engine 29.9.2 / Compose 2.40.3: daemon, rootful,
  cgroup v2, memory/CPU/PID limits and built-in seccomp checks passed. Each run
  recorded `probe_count: 8`, but the host IPv6 link-local positive control did
  not prove reachability. The complete-run gate rejected both with exit status
  2. These are incomplete `NO-GO` results, not completed candidate failures or
  passes. Their raw records are uploaded. No profile has all nine positive
  controls and the complete eight-probe set accepted by the gate.

The matrix uses upstream OCI images, not Debian packages. In particular, the
Engine 26 image is Alpine-based and is not evidence about Debian's
`docker.io=26.1.5+dfsg1-9+deb13u1+b1` package or its Raspberry Pi kernel. The
hosted runner's threaded cgroup parent prevents this DIND setup from exercising
the resource-limited Engine 26 worker. We will not remove worker resource
limits or change the runner's cgroup hierarchy to bypass that blocker. The
Docker 29 runs establish that the IPv6 link-local canary control is unavailable
in this hosted DIND context; no link-local denial claim can be made from it.

This is qualification tooling, not a production supervisor network validator.
It does not exercise the Rust supervisor's real worker creation path and does
not prove Debian package-specific behavior. The harness's retained-network
case proves its own preflight/parser rejection. A physical review must still
run the separately approved supervisor fixture and verify its effective
network/mount policy on the exact Debian package and host kernel. Any missing
positive control, unavailable IPv6 link-local canary, incomplete probe count,
or accessible denied canary records `NO-GO`; it cannot become activation
authorization.

## Candidate direction

Treat native isolated mode as supported only when the effective daemon and
network capability is inspected and qualified. Do not select it by a version
string alone. For a Docker 26 profile, first prove a fresh `internal` bridge
with `inhibit_ipv4=true` has equally restrictive effective IPv4 and IPv6
behavior, then prove that stale or mismatched retained networks are rejected
before worker creation. If any route, bridge address, DNS path, or probe result
is ambiguous, reject the profile; do not fall back to an ordinary internal
bridge.

The current secret mounts are a separate blocker. A bounded alternative to
evaluate is a per-run broker Unix socket shared only between the worker and
broker while the worker uses `network_mode: none`. The broker would retain
upstream access and credentials; the worker would get a scoped socket endpoint
without the Docker socket or a bearer-token file. This requires a reviewed
protocol/lifecycle design and tests for per-run authorization, revocation,
cleanup, and restart before it can replace the current mounts. It is a design
candidate, not an implemented or qualified path.

## Bounded operator qualification plan

Physical qualification requires separate approval and must be run by an
operator on a disposable nonproduction host. Do not change host-wide firewall
rules, daemon settings, boot configuration, or existing networks automatically.

1. Record exact `docker version`, `docker compose version`, kernel, OS,
   architecture, `docker info`, cgroup controllers, and actual container
   memory/PID/seccomp limits. Stop if the required controls are absent.
2. Use a fresh, unique project and network name. Record `docker network inspect`
   JSON, network membership, bridge interface addresses, IPv4/IPv6 routes and
   interfaces before launch. Do not reuse or mutate a retained network.
3. Use only the synthetic fixture and locally available pinned images. Keep
   enrollment, dispatch, model inference, publication, and live credentials
   disabled. Start controlled canary listeners and verify positive controls
   from the expected source before each denial assertion; fail if a canary did
   not start or cannot be reached in its positive-control setup.
4. Run the disposable harness and require a completed, nonzero probe count.
   Then, only after separate approval, run the synthetic supervisor fixture
   through the actual Rust supervisor worker launch path. Prove HTTPS broker
   health succeeds and bounded denial to host IPv4/IPv6-link-local, LAN,
   unrelated-network, external-network, and DNS canaries. Use strict timeouts
   and collect exact network/container membership and routes. Do not send
   requests to public websites or a real inference API.
5. Exercise create/restart/reuse cases. A retained network whose effective
   properties differ from the selected profile must be rejected before a
   worker starts. Verify no automatic firewall/network repair, no extra worker
   mount or secret, no Docker socket, and the existing resource restrictions.
6. Clean up only the uniquely named fixture project and its canaries. Preserve
   redacted logs and exact engine/Compose versions. Repeat on the other
   architecture only when a separate isolated native runner is available.

The hosted DIND environment cannot complete the Engine 26 worker start and
cannot establish the required IPv6 link-local positive control for Engine 29.
The next physical step is a separately approved, operator-run Rurilab
qualification using the exact Debian package and kernel; Agentlab or any other
host also requires separate approval. Until those results exist, the Pi worker
profile remains unqualified and disabled.
