FROM rust:1-bookworm@sha256:48b7f435b8fc6378ce43b44f15e3a47fd8919b2825f835c39bd4bd3da50af5b8 AS build
WORKDIR /workspace
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
RUN cargo build --locked --release --workspace

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates git \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 nonroot \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin nonroot \
    && mkdir -p /var/lib/rusty-fossil /var/lib/fossil-gateway \
    && chown 65532:65532 /var/lib/rusty-fossil /var/lib/fossil-gateway

COPY --from=build /workspace/target/release/rusty-fossil /usr/local/bin/rusty-fossil
COPY --from=build /workspace/target/release/fossil-supervisord /usr/local/bin/fossil-supervisord
COPY --from=build /workspace/target/release/fossil-gatewayd /usr/local/bin/fossil-gatewayd
ENV RUSTY_FOSSIL_STATE_DIR=/var/lib/rusty-fossil
EXPOSE 8080
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/rusty-fossil"]
