#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
if [ -n "${VALIDATION_DOCKER_CONTEXT:-}" ] && [ -n "${VALIDATION_DOCKER_HOST:-}" ]; then
    echo "Set only one of VALIDATION_DOCKER_CONTEXT or VALIDATION_DOCKER_HOST." >&2
    exit 64
elif [ -n "${VALIDATION_DOCKER_CONTEXT:-}" ]; then
    docker_target_option=--context
    docker_target=$VALIDATION_DOCKER_CONTEXT
elif [ -n "${VALIDATION_DOCKER_HOST:-}" ]; then
    docker_target_option=--host
    docker_target=$VALIDATION_DOCKER_HOST
else
    echo "Refusing an implicit Docker target; set VALIDATION_DOCKER_CONTEXT or VALIDATION_DOCKER_HOST to an isolated builder." >&2
    exit 64
fi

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

docker "$docker_target_option" "$docker_target" buildx build --pull=false --network=none --load \
    --build-context "dependency-cache=$cache_context" \
    --tag independent-validation-prototype:local "$root"
