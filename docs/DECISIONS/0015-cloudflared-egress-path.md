# ADR 0015: Use a per-host Cloudflare connector for approved egress

**Status:** Accepted intent; runtime routing and policy are not yet implemented or verified

## Context

Rusty-Fossil controller, supervisor, repository preparation, and broker services need outbound access to a small set of approved services. The project should not implement or maintain host operating-system firewall rules. The deployment intent is to run one `cloudflared` container per host and control permitted egress with explicit service and port mappings in Cloudflare.

Cloudflare Tunnel's ordinary published-application routes map a public hostname to a local origin service. They do not automatically proxy server-initiated requests from that service. Cloudflare documents a separate egress-through-Tunnel path: connect the private network with `cloudflared`, add public hostname routes for approved destinations, route the initial-resolved IPs and private network through Cloudflare One, and apply Gateway network policies. See [Tunnel routing](https://developers.cloudflare.com/tunnel/concepts/routing/), [Egress through Cloudflare Tunnel](https://developers.cloudflare.com/cloudflare-one/traffic-controls/egress-policies/egress-cloudflared/), and [Gateway proxying](https://developers.cloudflare.com/cloudflare-one/traffic-controls/proxy/).

## Decision

- The deployment provides one operator-managed `cloudflared` container per host as the Cloudflare connector.
- Cloudflare configuration maps each approved destination service and port explicitly. Do not use catch-all or wildcard destinations for Rusty-Fossil runtime traffic.
- The host's outbound service traffic must be routed through the configured Cloudflare One egress path and Gateway policy. A route that merely publishes a local application is not an egress policy.
- The controller and supervisor may reach only their reviewed service/port mappings. Repository preparation may reach only the approved Git origin. A Pi worker may reach only the local broker; the broker uses its own approved upstream mapping.
- Unmapped destinations, alternate IPv4/IPv6 routes, direct DNS resolution, metadata services, Docker Engine, SSH, supervisor IPC, and host administration must not become reachable through a direct fallback.
- Rusty-Fossil does not implement a host firewall ruleset. The Cloudflare connector, routes, policies, and any host traffic-steering configuration are operator-managed infrastructure.

## Consequences and verification

The current Compose egress bridges are scaffolding and allow direct outbound connectivity. They are not yet connected to or constrained by the per-host Cloudflare egress path. Keep Pi execution disabled until that path is configured and tested.

Before enabling coding execution, verify from each relevant service network that an explicitly mapped destination and port succeeds through Cloudflare, while unmapped destinations, direct public access, IPv4/IPv6 bypasses, metadata, Docker Engine, and administrative services fail. Confirm Gateway and Tunnel logs show the approved path. Repeat the checks after connector restart and host reboot. Do not treat a healthy Tunnel or a published hostname route as proof that runtime egress is filtered.

No host firewall changes, Cloudflare account changes, deployment, or production Queue activity are authorized by this decision. See [Phase 2C-A operations](../PHASE-2C-A-OPERATIONS.md) for the rollout gate.
