#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
evidence="$root/examples/evidence"
mkdir -p "$evidence"

run_expected_blocked() {
    snapshot=$1
    output=$2
    set +e
    cargo run --locked --offline --quiet --manifest-path "$root/Cargo.toml" -- run \
        --snapshot "$root/examples/$snapshot" --repository fixture/demo > "$output"
    status=$?
    set -e
    if [ "$status" -ne 2 ]; then
        echo "expected validation gate exit 2, received $status" >&2
        exit 1
    fi
}

run_expected_blocked baseline "$evidence/baseline.json"
run_expected_blocked post-change "$evidence/post-change.json"

set +e
cargo run --locked --offline --quiet --manifest-path "$root/Cargo.toml" -- compare \
    --baseline "$evidence/baseline.json" --post "$evidence/post-change.json" > "$evidence/comparison.json"
status=$?
set -e
if [ "$status" -ne 2 ]; then
    echo "expected comparison gate exit 2, received $status" >&2
    exit 1
fi
