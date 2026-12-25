# Rusty Fossil Compose candidate 1.0.11

This local Linux ARM64 candidate contains the separately opted-in
`testacoda-pr-v3` policy. The runtime pin is a local Docker image ID.
The [lock](bundle.lock.json) records build inputs and the reviewed worker pin.
The bootstrap requires offline files, an independently authenticated manifest
digest and explicit candidate opt-in. The exact runtime and worker must
already be present on the selected engine.

Default installation pauses Queue intake and disables supervisor execution.
Use the [qualification record](../../../docs/RELEASE-1.0.11-QUALIFICATION.md)
for evidence and remaining gates. Use a fresh project name, private data
directory and free loopback port. Existing projects and daemon settings are
outside this helper's scope.

The v1.0.10 subnet preflight and separate Pi signing-key copies remain in
place. The v1.0.7 rollback bundle and all older releases remain frozen.
The candidate does not create an operator approval, activate Queue intake,
start a worker, or authorize publication.

For a separately authorized v3 task, mount a private operator-owned approval
directory read-only into the controller and supervisor only. Set
`RUSTY_FOSSIL_TESTACODA_APPROVAL_FILE` and
`FOSSIL_SUPERVISOR_TESTACODA_APPROVAL_FILE` to the same absolute container
file path. Both services must run as the file owner.
Set the supervisor mode to `testacoda_pr_v3` and controller opt-in to
`RUSTY_FOSSIL_TESTACODA_PR_V3=true` only under the separate activation gate.
See the qualification record for the approval schema. The default Compose
files intentionally do not mount an approval or enable this profile.
