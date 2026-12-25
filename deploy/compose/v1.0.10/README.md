# Rusty Fossil Compose candidate 1.0.10

This is a local Linux ARM64 candidate. Its runtime pin is a local Docker image
ID, not a published registry reference. The [lock](bundle.lock.json) records
the build and worker pins. The bootstrap requires an offline archive, an
independently authenticated manifest digest and explicit candidate opt-in.
The exact runtime and worker must already be present on the selected engine.
The helper never pulls images in local candidate mode. This is not a
qualified release or a production installation instruction.

Default installation pauses Queue intake and disables supervisor execution.
Use the separately scoped [qualification record](../../../docs/RELEASE-1.0.10-QUALIFICATION.md)
before any approved installation. Use a fresh project name, private data
directory and free loopback port. Existing projects and daemon settings are
outside this helper's scope.

The bootstrap accepts `--host-port` and an optional
`--network-subnets-file` containing four distinct RFC1918 IPv4 networks:
`controller_internal`, `controller_egress`, `supervisor_egress` and
`pi_worker`. The read-only preflight checks host routes and Docker networks
before creating the project. A collision or missing `ip` command stops the
install. The chosen subnets are recorded in the new project's private
configuration. They cannot be changed on rerun. This check cannot reserve
capacity against a concurrent operator; a Docker allocation failure leaves
the bootstrap recovery journal for inspection.

For a separately approved Pi overlay, provision the fixed host paths
described in v1.0.9 and a unique project scoped worker network name. Supply
distinct private files for `FOSSIL_GATEWAY_SIGNING_KEY_HOST_FILE` and
`FOSSIL_SUPERVISOR_SIGNING_KEY_HOST_FILE`, owned and readable by their
respective service identities. Never broaden permissions. An authorized
operator able to read both copies can run
`python3 network-preflight.py --signing-keys SUPERVISOR_FILE BROKER_FILE`
to check equality without printing key material. The overlay mounts only the
corresponding copy into each service. Actual service startup remains a
separate qualification gate.

State format is rusty-fossil-sqlite-v8. The compatible v1.0.7 rollback bundle
remains frozen. Installation does not authorize an upgrade, rollback,
inference, Queue activation or publication.
