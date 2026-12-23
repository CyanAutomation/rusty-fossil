# Rusty Fossil Compose candidate 1.0.5

This versioned candidate installs the published Rusty Fossil controller and supervisor image plus the worker image whose digest is embedded in that runtime. Queue intake remains paused and supervisor execution remains disabled. The candidate does not include credentials and does not enable coding execution.

The runtime OCI index is `cyanautomation/rusty-fossil@sha256:ff4850ee37fd9807ca1ce71d54d9f9da6d7339170f8d2ae4157c783c1fe1b96c`; its ARM64 child is `sha256:f6ee9a0303f5c397e54b838a5c4ef08c06d9e919e4e7c84736358a2a4ee29104`. This runtime was published from main commit `28d5f1dbc00670c94e9c944d2666bf9a62a83540` and trusts worker index `cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`; that worker's ARM64 child is `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45`. Both image publications and child digests are recorded in `bundle.lock.json`.

Download the [versioned archive](../releases/rusty-fossil-compose-v1.0.5.tar.gz) and its adjacent `.sha256` file into the same directory. Verify it with `sha256sum -c rusty-fossil-compose-v1.0.5.tar.gz.sha256`, then extract it and install with the approved Soyuz endpoint, worker ID and host token file:

```sh
./fossil-release.sh install \
  --soyuz-endpoint https://soyuz.example.net \
  --worker-id worker-123 \
  --credential-file /absolute/path/to/soyuz-worker-token
```

The helper verifies the Docker Engine architecture, pulls the pinned runtime and worker images, checks the worker platform, and starts both services with Queue intake paused and supervisor execution disabled. It creates or secures the host state and supervisor socket directories with mode `0700`, which the runtime requires. The Docker socket is mounted only into the supervisor. Check service health and execution readiness separately with `./fossil-release.sh status`.

This candidate preserves the `rusty-fossil-sqlite-v8` state format and rolls back to v1.0.4. A fresh isolated Compose installation on native Agentlab ARM64 was verified on 2026-12-23 using the exact image indexes above. Both services started, `/health` returned `ok`, and `/ready` reported `executionReady: false` and `queueIntakeActive: false`. The helper enforced mode `0700` on state and supervisor socket directories. No live Queue message or Soyuz request was made. Genuine Cloudflare Queue qualification and real Soyuz integration remain separate approval gates.
