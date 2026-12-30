# Paused fixture configuration

`render_paused.py` transforms the canonical JSON rendering of the signed
v1.0.14 managed-fleet Compose bundle. It writes a reviewable Compose JSON
document to stdout. It never invokes Docker, reads credential files, creates
directories, or starts services. Authenticate the installer, manifest, archive
and image identities independently before using any rendered configuration.

The input must be the unmodified managed-fleet profile rendered with the
isolated project's environment and project name. The renderer deliberately
rejects network overrides, alternate secret references, unexpected service
options, images, mounts, ports and execution settings. A separately reviewed
subnet configuration needs its own review and tests. Compose versions may
normalize fields differently. Investigate a rejection rather than bypassing
the checks.

For an offline review, supply canonical JSON on stdin and explicit values for
the service account home, host and reviewed private fixture IPv4 address.
The following uses illustrative values only.

```sh
python3 qualification/managed-fleet-fixture/render_paused.py \
  --home /home/pi --host rurilab --fixture-address 192.168.88.10 < base.json
```

For the separately approved private fixture on port 8443, add
`--fixture-port 8443`. The default is 443. The renderer rejects other ports.

The output maps `soyuz-fixture.test` only inside the two trusted services,
mounts the public CA read-only, and configures the controller's scoped CA.
The supervisor remains disabled with no worker image. Its fixture switch and
CA environment are intentionally absent until a separately approved synthetic
execution configuration is reviewed. The public CA path is
`$DATA_DIR/fixture/soyuz-ca.pem`. No private CA key belongs on either
physical node.

**The managed assignment loop follows Soyuz node state.** The paused Queue
setting alone does not disable managed assignments. Before starting even this
configuration, independently verify the exact fake Soyuz origin, certificate
chain and SAN, and that the node is pending or paused with no active claims.
Do not start if the private route or node state is unverified. The existing
trusted-service egress networks are retained; this renderer does not prove
route isolation, available Docker subnets, or worker egress restrictions.

Run the renderer regression tests with

```sh
python3 -m unittest -v qualification/managed-fleet-fixture/test_paused_render.py
```

These tests render a synthetic copy of the bundle template and validate
Compose syntax without a daemon. They do not prove signed-image startup,
HTTPS reachability, native worker launches or two-node qualification. Obtain
separate provisioning, execution and rollback approvals after the combined
entry-point test and route review.
