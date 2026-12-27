# Signed fleet conformance

This harness runs the Rust signed client against the actual Soyuz Worker at
`e6daaf795155542f81176ac816e599db070e16bf`. It uses loopback HTTPS with a
temporary CA, local Wrangler D1 and Queue bindings, and fresh synthetic keys.
No deployed Worker, external Queue, provider or Docker executor is used.

## Run

Use Node 26 or newer, Rust, Git, OpenSSL and curl. Prepare a clean checkout of
the pinned Soyuz revision with its locked dependencies installed using
`npm ci`. Set `SOYUZ_SOURCE_DIR` to that checkout and run

```sh
bash qualification/fleet-conformance/run.sh
```

The script checks the source revision and tracked cleanliness, copies the
fixture into a temporary checkout, applies migrations locally and removes
its own server and temporary files on exit. The test-only Worker control
routes require a random local secret and are never deployed. The optional
Rust `conformance-test` feature trusts the temporary CA only for loopback
HTTPS. Normal builds retain standard certificate validation.

The test exercises signed enrollment and approval, idempotent assignment
replay, a global cap of two and one slot per node, fenced reads and callbacks,
duplicate completion, expired-claim readmission, rotation proof expiry, key
rotation, drain, revocation and forward key rollback. Event counts are checked
in local D1. A started event is a control-plane event and does not prove a
Docker launch. Native two-host execution, crash recovery and binary rollback
remain separate qualification gates. Native Queue cutover remains disabled.

The fixture reports its local Worker invocation count, handler elapsed-time
sum/max, D1 run-event counts and intake receipt count. `run.sh` also samples
the Wrangler/Miniflare process CPU-tick delta while the conformance run is
active. Those are local workload-shape observations: handler elapsed time
includes awaited D1 work, and process CPU includes Wrangler and Miniflare
overhead. Neither is Cloudflare billed Worker CPU or evidence of actual
account quota/headroom. Use the counts and CPU seconds only as a fixture
estimate when sizing a separately approved account check.
