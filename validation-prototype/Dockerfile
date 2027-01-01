FROM rust:1.89.0-slim-bookworm@sha256:d7fc7de78bb8c1469933aeecbf801314d30d7d6e9f0578bba4cfa285bfa37fe6 AS fetch
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY --from=dependency-cache /vendor ./vendor
COPY --from=dependency-cache /cargo-config.toml .cargo/config.toml
RUN cargo fetch --locked --offline

FROM fetch AS build
COPY src ./src
RUN cargo build --locked --offline --release --bin validator

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
RUN useradd --system --uid 65532 --no-create-home --shell /usr/sbin/nologin validator
COPY --from=build /src/target/release/validator /usr/local/bin/validator
USER 65532:65532
WORKDIR /work
ENTRYPOINT ["/usr/local/bin/validator"]
