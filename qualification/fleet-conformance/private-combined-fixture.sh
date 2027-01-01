#!/usr/bin/env bash
set -euo pipefail
umask 077

# Disposable, local-only test fixture. This script has no deploy or cleanup command.
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
revision=39d6a6b989f686f76efd04e839a1687ad1d4c84a
port=18443
state="$HOME/.local/share/rf-fleet-v1014-soyuz-private-combined-18443"
config=wrangler.rf-private-combined.jsonc

usage() {
  echo "Usage: $0 prepare CLEAN_PINNED_SOYUZ_CHECKOUT | serve"
  echo "prepare creates only $state; serve binds only 127.0.0.1:$port."
}

[[ "${1:-}" != "--help" ]] || { usage; exit 0; }
[[ "${1:-}" == prepare && $# == 2 || "${1:-}" == serve && $# == 1 ]] || { usage >&2; exit 2; }
[[ "$(node -p 'Number(process.versions.node.split(".")[0]) >= 26')" == true ]] || {
  echo "Node 26 or newer is required." >&2; exit 2;
}

private_env() {
  env -i PATH="$PATH" HOME="$state/home" TMPDIR="${TMPDIR:-/tmp}" \
    CI=true WRANGLER_SEND_METRICS=false CLOUDFLARE_SEND_METRICS=false "$@"
}

check_certificate_expiry() {
  local certificate="$1"
  local label="$2"
  if ! openssl x509 -in "$certificate" -noout -checkend 0 >/dev/null 2>&1; then
    echo "Private combined fixture $label certificate has expired; prepare a fresh isolated fixture." >&2
    exit 2
  fi
}

verify_lock() {
  python3 - "$root" "${1:-}" "$revision" <<'PY'
import hashlib, json, pathlib, sys
root = pathlib.Path(sys.argv[1])
stage = pathlib.Path(sys.argv[2]) if sys.argv[2] else None
revision = sys.argv[3]
lock = json.loads((root / "qualification/fleet-conformance/private-combined-source.lock.json").read_text())
if lock.get("soyuzRevision") != revision:
    sys.exit("Private combined fixture source lock has an unexpected Soyuz revision")
mapping = {
    "src/rf-loopback-fixture.ts": "qualification/fleet-conformance/worker.fixture.ts.in",
    "src/rf-combined.ts": "qualification/managed-fleet-combined/combined-worker.ts.in",
    "src/private-registry-readback.mjs": "qualification/fleet-conformance/private-registry-readback.mjs",
    "src/private-registry-readback.d.mts": "qualification/fleet-conformance/private-registry-readback.d.mts",
    "src/private-combined-route.mjs": "qualification/fleet-conformance/private-combined-route.mjs",
    "src/private-combined-handler.mjs": "qualification/fleet-conformance/private-combined-handler.mjs",
    "src/private-combined-handler.d.mts": "qualification/fleet-conformance/private-combined-handler.d.mts",
    "src/rf-private-combined-fixture.ts": "qualification/fleet-conformance/private-combined-worker.fixture.ts.in",
    "wrangler.rf-private-combined.jsonc": "qualification/fleet-conformance/wrangler.rf-private-combined.jsonc",
    "fixture/fault-state.sql": "qualification/managed-fleet-combined/fault-state.sql",
    "fixture/registry-seed.sql": "qualification/fleet-conformance/private-combined-registry-seed.sql",
    "fixture/event-seed.sql": "qualification/fleet-conformance/private-combined-event-seed.sql",
}
if set(mapping) != set(lock.get("files", {})):
    sys.exit("Private combined fixture source lock paths do not match the staged file list")
for destination, source in mapping.items():
    actual_path = (stage / destination) if stage else (root / source)
    if not actual_path.is_file():
        sys.exit("Private combined fixture file is missing: " + destination)
    digest = hashlib.sha256(actual_path.read_bytes()).hexdigest()
    if digest != lock["files"][destination]:
        sys.exit("Private combined fixture digest mismatch: " + destination)
PY
}

if [[ "$1" == prepare ]]; then
  source_dir="$(cd "$2" && pwd)"
  [[ "$(git -C "$source_dir" rev-parse HEAD)" == "$revision" ]] || {
    echo "Unexpected pinned Soyuz revision." >&2; exit 2;
  }
  [[ -z "$(git -C "$source_dir" status --porcelain --untracked-files=no)" ]] || {
    echo "Soyuz tracked files are modified." >&2; exit 2;
  }
  verify_lock
  mkdir -p "$(dirname "$state")"
  [[ ! -e "$state" && ! -L "$state" ]] || {
    echo "Private combined state already exists; it will not be replaced." >&2; exit 2;
  }
  mkdir -m 0700 "$state"
  mkdir -m 0700 "$state/home"
  python3 - "$state" "$HOME" <<'PY'
import json, pathlib, sys
state, home = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
manifest = {
    "schemaVersion": 1,
    "fixture": "rf-fleet-v1014-soyuz-private-combined-18443",
    "entrypoint": "src/rf-private-combined-fixture.ts",
    "config": "wrangler.rf-private-combined.jsonc",
    "soyuzRevision": "39d6a6b989f686f76efd04e839a1687ad1d4c84a",
    "listener": {"scheme": "https", "bind": "127.0.0.1", "port": 18443},
    "isolatedStateDirectory": str(state),
    "preservation": {
        "existingFixtureDirectories": [
            str(home / ".local/share/rf-fleet-v1014-soyuz-fixture"),
            str(home / ".local/share/rf-fleet-v1014-soyuz-fixture-8443"),
        ],
        "action": "preserve in place; do not read, copy, migrate, replace, or delete",
    },
    "backupPlan": {
        "existingFixtureBackup": "not created because the existing fixture is never opened or modified",
        "ifExistingFixtureChangeBecomesNecessary": "stop and require a separately approved protected backup and rollback plan",
    },
    "rollback": [
        "stop only this Wrangler process with Ctrl-C",
        "verify 127.0.0.1:18443 has no listener owned by this fixture",
        "retain this manifest and local evidence for review",
        "delete only isolatedStateDirectory after explicit cleanup approval",
        "never delete or restore over existingFixtureDirectories",
    ],
    "cleanupRequiresExplicitApproval": True,
}
(state / "preservation-and-rollback.json").write_text(json.dumps(manifest, indent=2) + "\n")
PY
  git clone --quiet --no-hardlinks --no-checkout "$source_dir" "$state/soyuz"
  git -C "$state/soyuz" checkout --quiet --detach "$revision"
  mkdir -p "$state/soyuz/src" "$state/soyuz/fixture"
  cp "$root/qualification/fleet-conformance/worker.fixture.ts.in" "$state/soyuz/src/rf-loopback-fixture.ts"
  cp "$root/qualification/managed-fleet-combined/combined-worker.ts.in" "$state/soyuz/src/rf-combined.ts"
  cp "$root/qualification/fleet-conformance/private-registry-readback.mjs" "$state/soyuz/src/private-registry-readback.mjs"
  cp "$root/qualification/fleet-conformance/private-registry-readback.d.mts" "$state/soyuz/src/private-registry-readback.d.mts"
  cp "$root/qualification/fleet-conformance/private-combined-route.mjs" "$state/soyuz/src/private-combined-route.mjs"
  cp "$root/qualification/fleet-conformance/private-combined-handler.mjs" "$state/soyuz/src/private-combined-handler.mjs"
  cp "$root/qualification/fleet-conformance/private-combined-handler.d.mts" "$state/soyuz/src/private-combined-handler.d.mts"
  cp "$root/qualification/fleet-conformance/private-combined-worker.fixture.ts.in" "$state/soyuz/src/rf-private-combined-fixture.ts"
  cp "$root/qualification/fleet-conformance/wrangler.rf-private-combined.jsonc" "$state/soyuz/$config"
  cp "$root/qualification/managed-fleet-combined/fault-state.sql" "$state/soyuz/fixture/fault-state.sql"
  cp "$root/qualification/fleet-conformance/private-combined-registry-seed.sql" "$state/soyuz/fixture/registry-seed.sql"
  cp "$root/qualification/fleet-conformance/private-combined-event-seed.sql" "$state/soyuz/fixture/event-seed.sql"
  [[ -z "$(git -C "$state/soyuz" status --porcelain --untracked-files=no)" ]] || {
    echo "Staged fixture unexpectedly changed a tracked Soyuz file." >&2; exit 2;
  }
  verify_lock "$state/soyuz"
  cp "$root/qualification/fleet-conformance/private-combined-source.lock.json" \
    "$state/soyuz/fixture/source.lock.json"
  openssl rand -hex 32 | awk '{print "RF_FIXTURE_CONTROL=" $0}' > "$state/soyuz/.dev.vars"
  chmod 0600 "$state/soyuz/.dev.vars"
  cat > "$state/ca.cnf" <<'EOF'
[req]
distinguished_name=dn
x509_extensions=ca
prompt=no
[dn]
CN=rusty-fossil-private-combined-fixture-ca
[ca]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
EOF
  cat > "$state/leaf.cnf" <<'EOF'
[leaf]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:soyuz-fixture.test
EOF
  openssl req -x509 -newkey rsa:2048 -nodes -days 1 -sha256 -config "$state/ca.cnf" \
    -keyout "$state/ca.key" -out "$state/ca.pem" >/dev/null 2>&1
  openssl req -new -newkey rsa:2048 -nodes -subj /CN=soyuz-fixture.test \
    -keyout "$state/tls.key" -out "$state/tls.csr" >/dev/null 2>&1
  openssl x509 -req -in "$state/tls.csr" -CA "$state/ca.pem" -CAkey "$state/ca.key" \
    -CAcreateserial -days 1 -sha256 -extfile "$state/leaf.cnf" -extensions leaf \
    -out "$state/server.pem" >/dev/null 2>&1
  check_certificate_expiry "$state/ca.pem" "TLS CA"
  check_certificate_expiry "$state/server.pem" "TLS leaf"
  openssl verify -CAfile "$state/ca.pem" "$state/server.pem" >/dev/null
  openssl x509 -in "$state/server.pem" -noout -checkhost soyuz-fixture.test >/dev/null
  chmod 0600 "$state/ca.key" "$state/tls.key"
  chmod 0444 "$state/ca.pem"
  cd "$state/soyuz"
  private_env npm ci --no-audit --no-fund
  private_env ./node_modules/.bin/wrangler d1 migrations apply DB --local \
    --config "$config" --persist-to "$state/d1-state"
  private_env ./node_modules/.bin/wrangler d1 execute DB --local \
    --config "$config" --persist-to "$state/d1-state" --file "$state/soyuz/fixture/fault-state.sql" >/dev/null
  [[ -z "$(git -C "$state/soyuz" status --porcelain --untracked-files=no)" ]] || {
    echo "Fixture preparation changed a tracked Soyuz file." >&2; exit 2;
  }
  python3 - "$state" <<'PY'
import pathlib, sys
state = pathlib.Path(sys.argv[1])
(state / "READY").write_text("source and configuration lock verified\n")
PY
  echo "Private combined fixture prepared in its isolated state directory; no listener started."
  exit 0
fi

[[ -f "$state/READY" && -f "$state/soyuz/$config" && -f "$state/server.pem" ]] || {
  echo "Prepared private combined fixture not found." >&2; exit 2;
}
[[ "$(git -C "$state/soyuz" rev-parse HEAD)" == "$revision" ]] || {
  echo "Prepared Soyuz revision changed." >&2; exit 2;
}
[[ -z "$(git -C "$state/soyuz" status --porcelain --untracked-files=no)" ]] || {
  echo "Prepared fixture contains a tracked Soyuz change." >&2; exit 2;
}
verify_lock "$state/soyuz"
python3 - "$state" <<'PY'
import os, pathlib, stat, sys
state = pathlib.Path(sys.argv[1])
for relative in ("soyuz/.dev.vars", "ca.key", "tls.key"):
    path = state / relative
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o600:
        sys.exit("Private fixture secret-file ownership or mode check failed")
PY
check_certificate_expiry "$state/ca.pem" "TLS CA"
check_certificate_expiry "$state/server.pem" "TLS leaf"
openssl verify -CAfile "$state/ca.pem" "$state/server.pem" >/dev/null
openssl x509 -in "$state/server.pem" -noout -checkhost soyuz-fixture.test >/dev/null
python3 - "$port" <<'PY'
import socket, sys
sock = socket.socket()
try:
    sock.bind(("127.0.0.1", int(sys.argv[1])))
except OSError:
    sys.exit("127.0.0.1:18443 is already occupied")
finally:
    sock.close()
PY
cd "$state/soyuz"
exec env -i PATH="$PATH" HOME="$state/home" TMPDIR="${TMPDIR:-/tmp}" \
  CI=true WRANGLER_SEND_METRICS=false CLOUDFLARE_SEND_METRICS=false \
  ./node_modules/.bin/wrangler dev --local --config "$config" \
  --persist-to "$state/d1-state" --ip 127.0.0.1 --port "$port" --local-protocol https \
  --https-key-path "$state/tls.key" --https-cert-path "$state/server.pem" \
  --infer-origin-from-routes=false --show-interactive-dev-session=false
