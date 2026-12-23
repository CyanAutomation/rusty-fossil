# ARM64 host compatibility reference

**Updated:** 2026-11-27
**Scope:** Representative Raspberry Pi host profile and generalized deployment boundary; host identity and access details are omitted
**Disposition:** Pi coding-worker deployment remains gated

## Representative platform

The following characteristics describe a representative Raspberry Pi 4-class test host. They are useful for planning the ARM64 worker, but do not certify any particular deployment or establish safe sustained workload limits.

| Property | Representative observation |
| --- | --- |
| Hardware | Raspberry Pi 4 Model B class; ARM64 (`aarch64`), four Cortex-A72 cores |
| Operating system | Debian 13 class Linux |
| Container runtime | Docker Engine 29.x; rootful daemon; cgroup v2; `overlayfs`; built-in seccomp support reported |
| Memory | Approximately 4 GiB |
| Storage | Approximately 60 GiB SD-backed root storage |
| Existing workloads | Other host workloads may be present; reserve capacity before a pilot |
| Clock | Synchronized during the inventory |

Exact kernel, daemon patch, capacity readings, host/account identifiers, access method, network details, and provider-account configuration are intentionally excluded. These values are indicative and must be rechecked on the target host before deployment.

## Security and readiness

A read-only remote session was established for the inventory, but its authentication method and effective SSH policy were not established. No credentials were requested or accessed. Host-specific account membership and Docker socket permissions are omitted from this repository report.

The observed Docker daemon is rootful. Treat Docker access as host-level authority. The supervisor receives the Docker Unix socket; the controller and Pi worker do not. Keep any Docker TCP API unavailable from the worker network and inaccessible from the internet. Verify listener exposure and socket permissions; this project does not implement host firewall rules.

The earlier read-only reference connector inspection is historical; no Cloudflare routing was verified. The current deployment decision is ordinary trusted-LAN outbound HTTPS for trusted components and broker-only worker confinement, with existing operator-managed LAN firewall controls. No new connector or routing configuration is required. See [ADR 0015](DECISIONS/0015-cloudflared-egress-path.md).

No repository checkout or model inference was performed. The broker records cost telemetry without per-run gateway or inference-token budgets, and the coordinator can durably enqueue it to Soyuz. The supervisor does not yet fetch the report or invoke the event path.

## Deployment gate

Keep Pi execution disabled until the supervisor integration, repository and workspace isolation, broker token lifecycle, target-host listener and broker-only worker isolation/no-bypass tests, and cancellation/recovery tests are complete. The representative hardware profile and ARM64 builds are not native task validation. No host configuration or unrelated workload was changed during the read-only inventory.
