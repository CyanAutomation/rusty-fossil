#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
if [ -n "${CARGO_HOME:-}" ]; then
    cargo_home=$CARGO_HOME
elif [ -d /workspace/.cargo/registry ]; then
    cargo_home=/workspace/.cargo
else
    cargo_home="$HOME/.cargo"
fi
if [ -n "${RUSTUP_HOME:-}" ]; then
    rustup_home=$RUSTUP_HOME
elif [ -d /workspace/.rustup ]; then
    rustup_home=/workspace/.rustup
else
    rustup_home="$HOME/.rustup"
fi

cargo_bin=$(command -v cargo || true)
if [ -z "$cargo_bin" ] && [ -x "$cargo_home/bin/cargo" ]; then
    cargo_bin="$cargo_home/bin/cargo"
fi
if [ -z "$cargo_bin" ] || [ ! -x "$cargo_bin" ]; then
    echo "Cargo is unavailable; prefetch the locked toolchain dependencies first." >&2
    exit 1
fi

CARGO_HOME="$cargo_home" RUSTUP_HOME="$rustup_home" \
    "$cargo_bin" fetch --locked --offline --manifest-path "$root/Cargo.toml"

cache_context=$(mktemp -d "${TMPDIR:-/tmp}/validation-prototype-cargo-cache.XXXXXX")
trap 'rm -rf "$cache_context"' EXIT HUP INT TERM
CARGO_HOME="$cargo_home" RUSTUP_HOME="$rustup_home" \
    "$cargo_bin" vendor --locked --offline --manifest-path "$root/Cargo.toml" \
    "$cache_context/vendor" > "$cache_context/cargo-config.toml"

env -u DOCKER_HOST -u DOCKER_CONTEXT -u DOCKER_TLS -u DOCKER_TLS_VERIFY -u DOCKER_CERT_PATH \
    docker --host=unix:///var/run/docker.sock buildx build --pull=false --network=none --load \
    --build-context "dependency-cache=$cache_context" \
    --tag independent-validation-prototype:local "$root"
