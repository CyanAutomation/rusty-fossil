# Phase 2C-A.3 integration map

**Updated:** 2026-11-29
**Status:** Integration gaps remain; no canary has run. Queue workloads now select Pi by trusted local policy and fail closed at the supervisor.

This map traces the requested authorized execution path against the current branch. It is a code review aid, not evidence that a component has been exercised end to end.

| Path stage | Existing component | Missing connection or proof |
| --- | --- | --- |
| Soyuz authorization and durable run identity | `AuthorizationCoordinator`, `SoyuzApi`, SQLite descriptor/claim/start records, and optional supervisor IPC | The durable descriptor now records a trusted workload selection. Queue data cannot select `Synthetic`; normal Queue deliveries select `PiCodingV1`. The controller pauses new Queue intake while Pi is unsupported, even if controlled Queue settings are present. |
| Repository and immutable workspace | `fossil-workspace` restricts Git transport and commit-pinned checkout; schema v8 stores repository/ref/commit/workspace identity | No controller lifecycle persists preparation intent/result or calls the library; no prepared workspace has been created. |
| Durable task prompt | Pi wrapper reads `/run/fossil/task-prompt.txt` with bounded read-only validation | No trusted path atomically stages, hashes, permissions, mounts, recovers, or cleans a per-run payload. |
| Trusted Pi execution | Supervisor has durable Docker launch/recovery for `Synthetic`; descriptor-to-profile workload mismatch is rejected | The supervisor explicitly rejects `PiCodingV1` until a Pi image/profile and the repository, prompt, broker, and result paths are integrated. It cannot fall through to synthetic success. |
| Restricted inference | Broker validates a fixed model and run-fenced signed token; ledger records request/log IDs and estimated Cloudflare cost | No supervisor capability issuer, active-run revocation service, worker attachment, or real Pi-to-broker test exists. No per-run spending, request-count/rate, or inference-token budget is applied. |
| Cloudflare egress path | The deployment intent is one operator-managed `cloudflared` container per host, with explicit service/port mappings and Cloudflare One Gateway policy | The current Compose egress bridges still allow direct outbound access and are not connected to those mappings. No runtime egress route/policy or no-bypass test has been demonstrated. Rusty-Fossil does not implement a host firewall. |
| Pi worker network boundary | Dormant Compose overlay declares an internal worker network and broker egress network | The Pi worker-only-to-broker path, IPv4/IPv6/DNS/metadata/Engine denial, and restart persistence have not been demonstrated. |
| Pi result and callback | Pi JSONL parser, stream seal, outcome types, and durable callback outbox exist | Supervisor launch path cannot produce these Pi results. No real Pi structured stream, callback delivery, or trusted file diff verification has been observed. |
| Cancellation, restart, cleanup, retention | Synthetic supervisor/coordinator lifecycle has tests and durable records | Pi-specific preparation, broker revocation, prompt/workspace cleanup, cancellation races, recovery, and retention remain unimplemented or untested. |
| Agentlab canary | Read-only ARM64/Compose preflight completed; listener was confirmed expected by operator | No software deploy, repository fetch, provider inference, canary task, native lifecycle test, or resource measurement was performed. |

The broker change in this branch records request IDs and Cloudflare log IDs, and exposes observed estimated cost from the Cloudflare log API. It does not impose a per-run cost, request-count, rate, or inference-token budget. The cost report is intended for Soyuz's `progress.updated` event path and cost-per-PR accounting. The coordinator now supports durable, idempotent event enqueue; no supervisor runtime fetches the report or calls it yet. The ledger has no 100,000-run admission ceiling. A data-handling route approved for repository content and task prompts remains to be established.

## Live canary disposition

The 29 November read-only Agentlab inspection found an ARM64 host with about 3.3 GiB RAM available, 2 GiB swap, and 34 GiB free root storage; running application containers were Somaris and Senku, with no Rusty-Fossil container or checkout. The Docker Engine TCP listener is expected per operator confirmation; its reachability and authentication were not probed. Cloudflare service configuration was read-only. No inference request, deployment, or configuration change was made. Rusty-Fossil will report observed cost; Soyuz will own cost-per-PR accounting and the operator will manage cost per run there.

The primary blockers are the software integration gaps listed above, the missing approved data-handling/egress route, and the outstanding authenticated Soyuz-to-Kirisame preflight. Focused local tests passed for Rusty-Fossil storage, supervisor, and coordinator packages, but they do not exercise Docker Pi execution. Production Queue intake remains disabled. See [Agentlab validation](AGENTLAB-VALIDATION.md) and [Phase 2C-A operations](PHASE-2C-A-OPERATIONS.md) for the point-in-time host and operational record.
