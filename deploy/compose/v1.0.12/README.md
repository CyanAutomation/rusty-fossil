# Rusty Fossil Compose candidate 1.0.12

The runtime includes the default-off Testacoda PR v4 profile. The
[lock](bundle.lock.json) records the published runtime, compatible worker,
platform digests and workflow evidence. The worker pin is unchanged from
v1.0.11. Native released-image qualification and isolated publication remain
pending. See the [qualification record](../../../qualification/agentlab-v1.0.12/README.md)
and [operational pilot](../../../qualification/operational-pilot/README.md).

The base installation keeps intake paused and execution disabled. Verify the
signed installer, manifest and archive using the release workflow identity
and source commit before installation. Candidate use requires
`--allow-candidate`. Use a new project, private data directory, loopback port
and reviewed nonoverlapping subnets. The v1.0.11 and older bundles remain
unchanged.

The optional Pi overlay requires an absolute, project-specific
`FOSSIL_PI_HOST_ROOT` containing the worker workspace and gateway CA.
The v4 overlay is a separate activation gate. It requires the private
operator-owned approval directory and must never be applied before the
exact-run approval. No approval file is distributed in this bundle.
