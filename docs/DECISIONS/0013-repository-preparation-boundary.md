# ADR 0013: Keep repository preparation behind a trusted host boundary

**Status:** Accepted; integrated only for the default-off Testacoda README pilot
**Date:** 2026-11-26

## Context

Pi execution needs a repository checkout, but Queue input must not choose arbitrary Git hosts, checkout paths, Docker mounts, helpers, or Git behavior. The task prompt is untrusted content and must not select repository policy. A coding worker must not receive provider, Soyuz, GitHub, Cloudflare, Senku, SSH, or Docker credentials.

The durable launch identity records the run repository URL, authorized Git ref, resolved commit and opaque workspace identity. The normal runtime now integrates repository preparation only behind explicit operator configuration for the Testacoda pilot. The pilot never uses the frozen Somatic repository.

The 2026-11-27 Agentlab preflight observed a Docker Engine TCP listener bound beyond loopback. The operator confirmed that listener is expected. No connection or reachability test was made, so this confirmation does not establish its effective security boundary.

## Decision

`fossil-workspace` remains a separate Rust library with no Docker dependency. Its trusted caller supplies the exact operator-owned Testacoda HTTPS URL, fixed task prompt, and private workspace root. The default-off profile rejects any other repository, prompt, task mode, or publication mode. Queue fields are request data and do not grant repository, image, prompt, model, or publication authority.

The library:

- Authorizes only canonical patch requests with `publishMode: none` and a non-empty persisted prompt; it inspects prompt presence only.
- Accepts branch refs only, resolves one exact advertised commit, and requires recovery identities to match the canonical Soyuz request.
- Runs Git with system/global config, helper, hooks, redirects, submodules, LFS smudge and non-HTTPS protocols disabled.
- Routes Git HTTPS through a short-lived CONNECT proxy that permits only the approved hostname on port 443 and dials filtered public addresses.
- Checks the fetched SHA against the persisted SHA before checkout, validates tree modes and paths, rejects symlinks and gitlinks, and bounds object/tree/checkout sizes.
- Uses a unique opaque workspace identity and limits preparation and cleanup to a direct child of a private configured root.

Integration persists the resolved commit and workspace identity durably before checkout or any Docker side effect. The operator-configured supervisor and controller may share their existing service UID/GID; this is process confinement rather than a distinct-account boundary. The controller has no Docker socket mount, Docker group or alternate Docker API endpoint. Only the exact prepared workspace is mounted writable into the bounded worker. Cleanup is scoped to the run's workspace, prompt and token paths.

The profile is default-off and does not change Queue defaults. It only permits one exact README link edit, which trusted host validation compares against the immutable base blob before terminal success. There is no publication path. The local normal-runtime Docker integration uses fake Soyuz and mock inference; it is not production host qualification.

## Consequences and remaining gates

- Policy and parsing remain testable without production credentials. The normal-runtime test verifies both authorization failures and the exact successful patch.
- A branch moving between resolution and fetch fails closed rather than silently changing the task input.
- Repository size and path features are deliberately restricted; repositories requiring symlinks, submodules, Git LFS, large files, or non-UTF-8 paths are unsupported.
- Native ARM64 Agentlab execution and recovery, deployed Docker socket/UID boundaries, and target-host worker confinement remain unverified. Trusted-component Compose bridges permit ordinary outbound connectivity under [ADR 0015](0015-cloudflared-egress-path.md).
- A successful runtime release built from the merged feature commit must be paired with the unchanged trusted Pi worker digest and exercised in a separately approved ARM64 Agentlab run. See [the pilot record](../TESTACODA-NORMAL-RUNTIME-PILOT.md).
- No host-level account or permission changes and no Testacoda write were performed.
