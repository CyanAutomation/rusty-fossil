# Bounded Testacoda PR handoff

The PR profile is a separate, default-off operator opt-in. The existing
publication-off pilot and frozen Compose bundles remain unchanged.

The controller requires `RUSTY_FOSSIL_TESTACODA_PR=true` and the supervisor
requires `FOSSIL_SUPERVISOR_EXECUTION_MODE=testacoda_pr`. Do not enable the
publication-off pilot at the same time. The supervisor uses the same pinned
worker, scoped token, broker CA and isolated workspace configuration as the
pilot. The controller and supervisor require their existing Soyuz worker
credentials. Neither receives GitHub write credentials.

The profile accepts only the fixed Testacoda repository, `main`, patch mode,
the compiled-in README prompt, `publishMode=pr`, the single-file
`changedFilesAllowlist` of `README.md`, and a positive `maxDiffBytes` no
greater than 8192. Queue-supplied validation commands, alternative allowlists
and lint cleanup are rejected. The trusted host independently checks the
exact replacement against the pinned base, file mode and complete worktree.

After the worker exits successfully, the supervisor binds the canonical
manifest to the validated README bytes. It reserves an artifact and validation
event in SQLite, uploads the immutable manifest to Soyuz, delivers the
claim-fenced validation event, and registers the PR intent with Soyuz. Only
Soyuz may dispatch to Kirisame. The supervisor completes the run after the
handoff. Retries reuse the stored artifact and event IDs, canonical bytes and
intent fields. A failed validation produces no manifest or intent. A lost
response leaves the durable state available for reconciliation.

Run the offline test with

```sh
cargo test -p rusty-fossil --features test-support --test testacoda_pr_handoff --locked
```

It uses a local Git repository and loopback Soyuz simulator. It checks rejected
edits and request scopes, lost manifest, validation and intent responses, and
reopening the durable store for duplicate handoff. The Docker and live Queue
qualification remain separate. This change does not enable Soyuz dispatch,
publish images or authorize a live Testacoda task.
