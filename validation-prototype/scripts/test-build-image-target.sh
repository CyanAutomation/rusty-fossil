#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
temporary_root=$(mktemp -d "${TMPDIR:-/tmp}/validation-prototype-target-test.XXXXXX")
trap 'rm -rf "$temporary_root"' EXIT HUP INT TERM
mkdir -p "$temporary_root/bin" "$temporary_root/tmp"

cat > "$temporary_root/bin/cargo" <<'MOCK_CARGO'
#!/bin/sh
set -eu
if [ "${1:-}" = vendor ]; then
    vendor_dir=
    for argument do
        vendor_dir=$argument
    done
    mkdir -p "$vendor_dir"
    printf '[source.crates-io]\nreplace-with = "vendored-sources"\n'
elif [ "${1:-}" != fetch ]; then
    exit 99
fi
MOCK_CARGO

cat > "$temporary_root/bin/docker" <<'MOCK_DOCKER'
#!/bin/sh
set -eu
printf '%s\n' "$@" > "${VALIDATION_TEST_DOCKER_ARGS:?}"
MOCK_DOCKER

chmod 755 "$temporary_root/bin/cargo" "$temporary_root/bin/docker"
PATH="$temporary_root/bin:$PATH"
TMPDIR="$temporary_root/tmp"
CARGO_HOME="$temporary_root/cargo-home"
RUSTUP_HOME="$temporary_root/rustup-home"
VALIDATION_TEST_DOCKER_ARGS="$temporary_root/docker-args"
export PATH TMPDIR CARGO_HOME RUSTUP_HOME VALIDATION_TEST_DOCKER_ARGS
unset VALIDATION_DOCKER_CONTEXT VALIDATION_DOCKER_HOST

fail() {
    echo "$*" >&2
    exit 1
}

expect_rejected_without_docker() {
    rm -f "$VALIDATION_TEST_DOCKER_ARGS"
    status=0
    "$root/scripts/build-image-offline.sh" > "$temporary_root/stdout" 2> "$temporary_root/stderr" || status=$?
    [ "$status" -eq 64 ] || fail "expected implicit Docker target rejection, got $status"
    [ ! -e "$VALIDATION_TEST_DOCKER_ARGS" ] || fail "Docker was invoked without an explicit target"
}

expect_first_target_args() {
    expected=$(printf '%s\n%s' "$1" "$2")
    actual=$(sed -n '1,2p' "$VALIDATION_TEST_DOCKER_ARGS")
    [ "$actual" = "$expected" ] || fail "unexpected Docker target args: $actual"
}

expect_rejected_without_docker

VALIDATION_DOCKER_CONTEXT=isolated-test-builder \
    "$root/scripts/build-image-offline.sh" > "$temporary_root/stdout" 2> "$temporary_root/stderr"
expect_first_target_args --context isolated-test-builder
if grep -Fx -- --host "$VALIDATION_TEST_DOCKER_ARGS" >/dev/null; then
    fail "context selection also supplied a host"
fi
if grep -F -- /var/run/docker.sock "$VALIDATION_TEST_DOCKER_ARGS" >/dev/null; then
    fail "context selection forced the shared local socket"
fi

VALIDATION_DOCKER_HOST=unix:///tmp/isolated-builder.sock \
    "$root/scripts/build-image-offline.sh" > "$temporary_root/stdout" 2> "$temporary_root/stderr"
expect_first_target_args --host unix:///tmp/isolated-builder.sock
if grep -Fx -- --context "$VALIDATION_TEST_DOCKER_ARGS" >/dev/null; then
    fail "host selection also supplied a context"
fi

status=0
VALIDATION_DOCKER_CONTEXT=isolated-test-builder \
    VALIDATION_DOCKER_HOST=unix:///tmp/isolated-builder.sock \
    "$root/scripts/build-image-offline.sh" > "$temporary_root/stdout" 2> "$temporary_root/stderr" || status=$?
[ "$status" -eq 64 ] || fail "expected conflicting Docker targets to be rejected, got $status"

echo "Docker target selection checks passed; no Docker daemon was contacted."
