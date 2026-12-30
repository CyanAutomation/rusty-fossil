# Private managed-fleet Soyuz fixture

This is source preparation for an operator-reviewed Mac mini window. It has
not been used to provision either physical node. The local-only Wrangler
worker is never deployed. Its D1 and Queue bindings use the private local
state directory. It exposes the reserved HTTPS origin
`https://soyuz-fixture.test` on one explicitly supplied RFC1918 address.
The separately selected port 8443 provides an unprivileged alternative.

The wrapper permits only signed fleet worker routes, health, and a small
set of control routes protected by a random Mac-only control token. The
existing Soyuz handler verifies signatures and fences. No publication,
client API, dashboard, or legacy bearer route is exposed. Worker URLs are
preserved for signature verification. Control requests are translated to
loopback only after the token check.

## Prepare and serve

Both steps require the separately approved provisioning window. Use a
clean Soyuz checkout at
`39d6a6b989f686f76efd04e839a1687ad1d4c84a`, Node 26 or newer, Git,
Python 3, npm and OpenSSL. Confirm the selected private IP belongs to the
Mac mini and the route and port 443 are appropriate. The script never uses
sudo or changes system DNS, trust, firewall, or Docker configuration.

```sh
bash qualification/fleet-conformance/private-fixture.sh prepare "$SOYUZ_CHECKOUT" "$MAC_PRIVATE_IPV4"
# Inspect the prepared scope and obtain approval to start the private listener.
bash qualification/fleet-conformance/private-fixture.sh serve
```

If separately reviewed and approved, append `8443` to both commands to
select `https://soyuz-fixture.test:8443`. The selected port must also be
passed to the paused renderer. The route rejects every other origin.

Preparation creates only
`$HOME/.local/share/rf-fleet-v1014-soyuz-fixture`. It clones the pinned
source, installs its locked dependencies in that directory, applies local
D1 migrations and generates a one-day CA and matching TLS leaf. Before
serving, the script verifies the chain and requires at least one hour of
remaining validity on both certificates. If this check fails, preserve the
existing state and obtain scoped approval to re-prepare. Any replacement CA
must be copied to approved node paths through the separately approved process.
The CA
private key, TLS key and control token stay on the Mac. Copy only `ca.pem`
to each approved node's scoped CA path. No host is enrolled by this script.
The listener requires port 443 to be available to the non-root account.
If it cannot bind, stop and review the route. Do not use sudo or change
the host trust store as a workaround.

Verify the certificate chain and SAN against the exact origin from each
trusted controller/supervisor route before enrollment or service startup.
The container-local mapping is supplied by the reviewed paused renderer.
The node must remain pending or paused with no claims before paused service
startup. Operator control requests require the Mac-only token in
`soyuz/.dev.vars`; never copy or print that file.

Port 8443 uses the separate directory
`$HOME/.local/share/rf-fleet-v1014-soyuz-fixture-8443`. Existing state is
never overwritten. Selecting a port does not authorize starting a listener.

Stop the foreground listener with Ctrl-C and verify only its listener and
processes stopped. Preserve the fixture directory, keys, D1 state and
node identities. Deletion, rollback and any restart require the separately
scoped operator approval. The script deliberately refuses to overwrite
an existing fixture.

## Evidence

The CI smoke runs preparation for both ports on an isolated Linux runner and tests TLS on
loopback using the reserved hostname and generated CA. It checks route
denial and authenticated local metrics. It cannot establish Mac port
availability, cross-subnet reachability, native ARM64 execution or the
two standalone entrypoints' full lifecycle. Those require separate
evidence. Run the unit tests with

```sh
node --test qualification/fleet-conformance/private-route.test.mjs
```
