# Testacoda producer bundle

Soyuz #167 uses a hand-built manifest. Rusty Fossil #55 proved native Pi
execution with a different repository fixture, not Testacoda. This
additional test-only exporter bridges that gap without relaxing the existing
Pi fixture's fixed target. It creates the approved edit deterministically
(no Pi, Docker or inference), then runs the same trusted workspace inspection,
publication manifest builder, SQLite reservation/outbox and validation callback
against the loopback Soyuz simulator. It does not prove real Pi execution on
Testacoda, real Soyuz acceptance, or publication. No runtime configuration or
production allowlist changes.

## One isolated run after review

Use the reviewed Rusty Fossil revision on the authorised idle Agentlab host.
Use the existing Rust toolchain and locked Cargo dependencies. Stage any
missing dependencies and the public Testacoda Git checkout separately, subject
to host approval; the export itself requires no network beyond loopback.
Do not bring production credentials into the session, start deployed services,
connect to a Queue, or use GitHub publish permissions.

Stage a **local** Testacoda checkout at detached commit
`4b744aa54afb1d5acfc9436b8b9865febcb48127`; its `HEAD:README.md` must be
`98b66347ab5b709095e62e5d827e3ae9b901f7ac`. The exporter checks both pins
and clones only from the local checkout into disposable state. It uses the
repository identity in the manifest but does not contact the remote.
Use a private parent directory outside both checkouts and an unused child path:

```sh
umask 077
out="$(mktemp -d)"
FOSSIL_TESTACODA_SOURCE=/absolute/path/to/local/testacoda \
FOSSIL_TESTACODA_BUNDLE="$out/bundle" \
cargo test --locked --offline -p rusty-fossil --features test-support \
  --test testacoda_producer_bundle export_verified_testacoda_producer_bundle \
  -- --ignored --exact
```

The bundle is only complete when the test passes and `index.json` exists:

- `manifest.json`: exact canonical Kirisame v1 bytes returned by the Rust
  producer and accepted by the simulator's local upload route.
- `change.diff`: exact local Git diff of the one approved README edit.
- `validation-evidence.json`: original validation payload from the producer
  outbox, verified against the callback received by the simulator. This is
  the payload, not the HTTP envelope; the envelope uses the worker, run,
  claim and event IDs in the index.
- `index.json`: producer revision and architecture, Testacoda pins, synthetic
  run/claim IDs, validation result, artifact digest and SHA-256 for each file.

Verify hashes and the exact pins before using the files in the isolated Soyuz
test. Transfer only these four files to an approved private location. Do
not export the simulator token, the temporary SQLite database, the checkout or
logs. Retain the raw manifest without reformatting. If any pin, validation,
hash or callback assertion fails, stop and report the result; do not rerun
without direction. The earlier native Pi fixture and the eventual Testacoda
canary remain distinct milestones.
