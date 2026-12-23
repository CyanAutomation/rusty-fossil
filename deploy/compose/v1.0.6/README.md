# Rusty Fossil Compose candidate 1.0.6

This versioned candidate pins the published Rusty Fossil controller/supervisor image and the Pi worker image whose exact canonical reference is embedded in that runtime. Queue intake remains paused, supervisor execution remains disabled, and no credentials are included.

The runtime OCI index is `cyanautomation/rusty-fossil@sha256:248e13fda6193554ddf6054d808bcecd0c5e897b726db100309441159f613b3b`. Its AMD64 child is `sha256:1d36ce2bd5108fb82a0366f31561455f6e7a1150e6f595ef2801198f42ffb89a`; its ARM64 child is `sha256:bc3fe8e9e37ab7b01c23eefba99f5472401a6539af5fed2d7dc9405a171319af`. The runtime was published from main merge commit `2c39763d527f7e9f60fa33cf7413072f1d32927a`.

The trusted worker index is `docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597`. Its ARM64 child is `sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45`. The runtime trust pin, `bundle.lock.json`, and `pi-worker-image` use the same full `docker.io/` reference. Both image indexes include AMD64 and ARM64 manifests; publication evidence is in `bundle.lock.json`.

Download the [versioned archive](../releases/rusty-fossil-compose-v1.0.6.tar.gz) and its adjacent `.sha256` file into the same directory. Verify it with `sha256sum -c rusty-fossil-compose-v1.0.6.tar.gz.sha256`, then extract and install with the approved Soyuz endpoint, worker ID and host token file:

```sh
./fossil-release.sh install \
  --soyuz-endpoint https://soyuz.example.net \
  --worker-id worker-123 \
  --credential-file /absolute/path/to/soyuz-worker-token
```

The helper verifies the Docker Engine architecture, pulls the pinned runtime and worker images, checks the worker platform, and starts both services with Queue intake paused and supervisor execution disabled. It creates or secures the host state and supervisor socket directories with mode `0700`, which the runtime requires. The Docker socket is mounted only into the supervisor. Check service health and execution readiness separately with `./fossil-release.sh status`.

This candidate preserves the `rusty-fossil-sqlite-v8` state format and rolls back to v1.0.5. A fresh isolated Compose installation was verified on Agentlab ARM64 using this archive and these exact image pins. Service health returned `ok`; readiness was true while execution readiness was false and Queue intake was inactive. The Docker socket was mounted only into the supervisor, and its effective user and Docker-group permissions passed read/write checks. Both services had zero restarts. The install used a non-live placeholder Soyuz token and example.invalid endpoint. No Queue message, task, worker launch, Soyuz request or publication occurred. A genuine Queue qualification still needs separate approval; real Soyuz is a later phase.
