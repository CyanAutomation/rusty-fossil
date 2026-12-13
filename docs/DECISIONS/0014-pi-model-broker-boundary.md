# ADR 0014: Keep Pi model credentials behind a run-scoped broker

**Status:** Broker and supervisor integration implemented for the default-off Testacoda pilot; production egress remains unqualified

## Context

Pi is a shell-capable coding worker. A provider credential placed in its environment or filesystem is available to Pi tools, and Docker bridge networking does not restrict the worker to one destination. Cloudflare AI Gateway logging and retention remain operator-managed account policy. Zero data retention is not configured by Rusty-Fossil.

## Decision

The intended design keeps the reusable Cloudflare AI Gateway credential in a separate Rust broker. The worker receives only a short-lived signed bearer capability bound to the canonical run ID, worker ID, claim callback ID, and start event ID. The broker forwards to one configured Cloudflare AI Gateway compatibility URL and model. It refuses redirects, validates TLS, applies transport safety bounds, and records request/log correlation. The broker strips `max_tokens` and `max_completion_tokens` so Pi's default output-token ceiling does not restrict provider requests; the provider/model still applies its own technical limits.

Rusty-Fossil does not impose a per-run monetary budget, inference-count limit, request-rate quota, or inference-token ceiling. The broker records Cloudflare's reported estimated cost and exposes it through an authenticated cost-report endpoint. The coordinator can durably enqueue this data to Soyuz as a `progress.updated` event with a stable per-run event ID. The supervisor still needs to fetch `/v1/cost` and call that method. Cost data is observational and does not gate inference. Cloudflare's estimate is not a guaranteed invoice total.

The pilot gives the worker an internal-only Docker network connection to the broker, without joining the supervisor egress network. The broker uses its fixed configured upstream. The isolated local test verifies this network topology with a mock inference service, but does not establish the production host destination boundary. Egress intent is updated by [ADR 0015](0015-cloudflared-egress-path.md): each host uses an operator-managed `cloudflared` container with explicit Cloudflare service/port mappings and Cloudflare One egress policy; Rusty-Fossil does not implement host firewall rules. Ordinary Tunnel application routes are not a generic proxy for server-initiated requests, so runtime traffic must use the configured Cloudflare One egress route with no direct fallback.

## Consequences and remaining gates

- Pi can read its run-scoped token from the mounted file and its generated Pi configuration; the token is not secret from Pi's shell tools. Its signature and expiry limit authorization lifetime, not inference tokens or model usage. The prototype has no cancellation/completion revocation path.
- The default-off Testacoda profile stages its fixed prompt and run-fenced token before Docker create, then attaches the worker to the broker-only network. These lifecycle guarantees have local fake-Soyuz/mock-inference Docker integration coverage.
- The coordinator now validates and durably enqueues a complete cost report as a `progress.updated` event with a stable per-run event ID. The supervisor does not yet fetch `/v1/cost` or invoke the method; that runtime connection remains open.
- The internal network and broker fixed endpoint still need end-to-end destination tests on the target ARM64 host, including host and metadata addresses, DNS/IPv6 behavior, and provider redirects. Cloudflare One routes and direct-route denial are not qualified.
- No production Queue, GitHub publication, or host-level configuration change is authorized by this ADR.

The normal runtime exposes this profile only when both the controller opt-in and explicit supervisor mode are configured. Queue intake remains paused by default and Queue data cannot select the repository, image, prompt, model, or publication mode. Do not enable it on an operational host until the separately approved runtime/worker pair passes ARM64 Agentlab qualification and the egress/host-boundary gates are reviewed. See [the Testacoda pilot record](../TESTACODA-NORMAL-RUNTIME-PILOT.md).
