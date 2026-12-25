# Rusty Fossil Compose candidate 1.0.11

This candidate pins the published runtime index and the compatible worker
embedded in both runtime platform binaries. The newly published worker has a
different digest and must not be substituted. The [lock](bundle.lock.json)
records source and publication evidence. Installation and released-image
execution on Agentlab remain unqualified.
See the [qualification plan](../../../qualification/agentlab-v1.0.11/README.md)
for the remaining gates.

The bootstrap requires an independently verified manifest and installer.
Verify the files with the repository's signed GitHub Actions attestation
before executing the installer. See the [bootstrap instructions](../../bootstrap/README.md).
Candidate use requires explicit `--allow-candidate`. Installation pauses Queue
intake and disables supervisor execution. Use a fresh project and private data
directory, a free loopback port and reviewed nonoverlapping subnets.

The v1.0.10 subnet preflight and separate Pi signing-key copies remain in
place. The v1.0.7 rollback bundle and all older releases remain frozen.
Preserve a consistent state backup before a separately approved rollback.

For a separately authorized v3 task, mount a private operator-owned approval
directory read-only into the controller and supervisor only. Set
`RUSTY_FOSSIL_TESTACODA_APPROVAL_FILE` and
`FOSSIL_SUPERVISOR_TESTACODA_APPROVAL_FILE` to the same absolute container
file path. Both services must run as the file owner. Set the supervisor mode
to `testacoda_pr_v3` and controller opt-in
`RUSTY_FOSSIL_TESTACODA_PR_V3=true` only under the activation gate.
See the qualification record for the approval schema. Default Compose files
omit the approval and leave execution disabled. No task is authorized here.
