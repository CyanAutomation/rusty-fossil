# ADR 0015: Trusted-LAN deployment and broker-only worker egress

**Status:** Accepted — revised 23 December 2026; supersedes the former Cloudflare-managed egress decision. Runtime enforcement remains subject to target-host qualification.

## Context

Rusty-Fossil runs on a known, operator-managed Docker host on a trusted LAN behind standard LAN firewalls. The controller, supervisor, repository preparation and inference broker require outbound connectivity to perform their assigned duties. Disposable coding workers execute untrusted repository code and prompts, so they must have a different network boundary from trusted components.

The earlier proposal to route host traffic through Cloudflare One is withdrawn. The filename and ADR number are retained for stable links and Git history.

## Decision

- Use the host's ordinary LAN routing and existing operator-managed firewall. No WARP, Cloudflare One, Gateway egress policy, per-host `cloudflared` connector, or Tunnel traffic steering is required, provisioned, or part of Rusty-Fossil qualification.
- No internet-initiated inbound access to Rusty-Fossil is required. Keep diagnostics on host loopback; use existing trusted administrative access. Do not expose Docker Engine, SSH, supervisor IPC, or administrative services to the internet or disposable worker network.
- Trusted controller, supervisor, repository-preparation and broker components may make outbound HTTPS connections for their approved duties (Soyuz, the dedicated Queue, approved Git origin and configured inference upstream as applicable). Enforce application-level endpoint and credential restrictions; a normal Compose egress bridge is not a destination allowlist. Do not claim the LAN firewall provides per-component destination filtering unless independently evidenced.
- The disposable Pi worker may reach only its run-scoped local broker on the isolated worker network. It must not join an egress network, have direct LAN/host/internet/metadata connectivity, or gain access to external DNS, Docker Engine, SSH, supervisor IPC, reusable credentials or other workloads as a bypass. Only the supervisor receives the Docker socket; the broker retains reusable inference credentials.
- Rusty-Fossil does not install or manage host firewalls, routing agents, or network infrastructure. Existing operator-managed LAN controls and container isolation remain distinct responsibilities. Cloudflare Queues, Workers and AI Gateway used as application services are unaffected.

## Consequences and verification

Ordinary outbound access from trusted components is expected. A healthy controller or supervisor, or a Compose network marked internal, is not proof that the worker is confined. Keep Queue intake paused and coding execution disabled until the approved target-host checks pass.

Use an isolated test-only Compose project, exact reviewed image pins, fresh scoped state and dedicated Queue credentials mounted only into the controller. Verify the worker can reach its mock broker and cannot connect to host services (including the bridge gateway), LAN, internet, metadata, Docker or administrative endpoints. Check IPv4 and IPv6 where present, DNS and alternate routes for bypass; verify no worker port is published and no Docker socket or reusable credentials are mounted into it. Record positive and negative probes, and recheck after restart or relevant topology changes. Verify trusted component connectivity only to the extent needed by the approved test; no Cloudflare routing or Gateway logs are required.

After those boundaries pass, a separately approved, dedicated Queue qualification may run one bounded workload with fake Soyuz, mocked inference, publication disabled and scoped cleanup. Real Soyuz/Senku and publication remain separate approval gates. Do not change existing projects, versioned release bundles, host networking or Cloudflare settings as part of this decision. See [Phase 2C-A operations](../PHASE-2C-A-OPERATIONS.md) for rollout context.
