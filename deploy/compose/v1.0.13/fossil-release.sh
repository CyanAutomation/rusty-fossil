#!/usr/bin/env bash
set -euo pipefail

BUNDLE_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
DATA_DIR="${RUSTY_FOSSIL_RELEASE_DATA_DIR:-${HOME:?HOME must be set}/.local/share/rusty-fossil}"
ENV_FILE="${DATA_DIR%/}/.env"
ACTIVE_RELEASE_FILE="${DATA_DIR%/}/active-release"
DEFAULT_IPC_SECRET="${HOME:?HOME must be set}/secrets/fossil_supervisor_ipc_token"
PROJECT_NAME="${RUSTY_FOSSIL_COMPOSE_PROJECT_NAME:-rusty-fossil}"

[[ "$PROJECT_NAME" =~ ^[a-z0-9][a-z0-9_-]*$ ]] || {
  printf 'ERROR: RUSTY_FOSSIL_COMPOSE_PROJECT_NAME must start with a lowercase letter or digit and contain only lowercase letters, digits, hyphens, or underscores\n' >&2
  exit 1
}

fail() {
  printf 'ERROR: %s\n' "$*" >&2
  exit 1
}

usage() {
  cat <<'USAGE'
Usage:
  fossil-release.sh preflight [--pi-profile] [--data-dir PATH]
  fossil-release.sh render [--data-dir PATH]
  fossil-release.sh activation-preflight [--data-dir PATH]
  fossil-release.sh install [--data-dir PATH] [--transport direct-pull|managed-fleet]
                            [--soyuz-endpoint URL --worker-id ID]
                            [--credential-file PATH | --fleet-generation N]
                            [--network-subnets JSON] [--allow-candidate]
  fossil-release.sh status|restart [--data-dir PATH]
  fossil-release.sh upgrade|rollback --bundle DIR [--data-dir PATH]

The optional subnet map applies only to a fresh project. A local candidate
requires the exact preloaded ARM64 images and never pulls them.
USAGE
}

compose_unquote() {
  local value="$1" result="" character
  while ((${#value})); do
    character="${value:0:1}"
    value="${value:1}"
    if [[ "$character" == $'\\' && "${value:0:1}" == "'" ]]; then
      value="${value:1}"
      result+="'"
    else
      result+="$character"
    fi
  done
  printf '%s' "$result"
}

env_value() {
  local wanted="$1" line value
  [[ -f "$ENV_FILE" ]] || return 0
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ "$line" == "$wanted="* ]] || continue
    value="${line#*=}"
    if [[ "$value" == \'*\' && "$value" == *\' ]]; then
      value="${value:1:${#value}-2}"
      value="$(compose_unquote "$value")"
    elif [[ "$value" == \"*\" && "$value" == *\" ]]; then
      value="${value:1:${#value}-2}"
    fi
    printf '%s' "$value"
    return 0
  done < "$ENV_FILE"
}

compose_quote() {
  local value="$1" result="'" character
  while ((${#value})); do
    character="${value:0:1}"
    value="${value:1}"
    [[ "$character" == "'" ]] && result+=$'\\'
    result+="$character"
  done
  result+="'"
  printf '%s' "$result"
}

file_mode() {
  local path="$1"
  stat -c '%a' "$path" 2>/dev/null || stat -f '%Lp' "$path" 2>/dev/null
}

private_regular_file() {
  local path="$1" label="$2" mode
  if [[ ! -f "$path" || -L "$path" ]]; then
    printf 'MISSING %s: referenced regular file does not exist or is a symlink\n' "$label"
    return 1
  fi
  mode="$(file_mode "$path" || true)"
  case "$mode" in
    400|600) return 0 ;;
    *)
      printf 'INVALID %s: file permissions must be 0400 or 0600\n' "$label"
      return 1
      ;;
  esac
}

valid_runtime_secret_file() {
  local path="$1" label="$2"

  # Mirror crates/rusty-fossil/src/config.rs without placing secret contents in
  # shell output: bounded UTF-8, trim Unicode whitespace at the edges, require
  # a non-empty value, and reject whitespace inside the resulting token.
  if ! od -An -v -tu1 -N 4097 "$path" 2>/dev/null | awk '
    function is_whitespace(cp) {
      return (cp >= 9 && cp <= 13) || cp == 32 || cp == 133 || cp == 160 || cp == 5760 ||
        (cp >= 8192 && cp <= 8202) || cp == 8232 || cp == 8233 || cp == 8239 ||
        cp == 8287 || cp == 12288
    }
    function accept_codepoint(cp) {
      if (is_whitespace(cp)) {
        if (seen_token) trailing_whitespace = 1
      } else {
        if (trailing_whitespace) valid = 0
        seen_token = 1
      }
    }
    BEGIN { valid = 1; byte_count = 0; remaining = 0 }
    {
      for (i = 1; i <= NF; i++) {
        byte = $i + 0
        byte_count++
        if (byte_count > 4096) { valid = 0; continue }

        if (remaining == 0) {
          if (byte <= 127) {
            accept_codepoint(byte)
          } else if (byte >= 194 && byte <= 223) {
            codepoint = byte % 32
            remaining = 1
            first_min = 128
            first_max = 191
            first_continuation = 1
          } else if (byte >= 224 && byte <= 239) {
            codepoint = byte % 16
            remaining = 2
            first_min = byte == 224 ? 160 : 128
            first_max = byte == 237 ? 159 : 191
            first_continuation = 1
          } else if (byte >= 240 && byte <= 244) {
            codepoint = byte % 8
            remaining = 3
            first_min = byte == 240 ? 144 : 128
            first_max = byte == 244 ? 143 : 191
            first_continuation = 1
          } else {
            valid = 0
          }
        } else {
          if (first_continuation) {
            if (byte < first_min || byte > first_max) valid = 0
            first_continuation = 0
          } else if (byte < 128 || byte > 191) {
            valid = 0
          }
          codepoint = codepoint * 64 + (byte % 64)
          remaining--
          if (remaining == 0) accept_codepoint(codepoint)
        }
      }
    }
    END { if (!valid || byte_count == 0 || byte_count > 4096 || remaining != 0 || !seen_token) exit 1 }
  '; then
    printf 'INVALID %s: contents must be valid UTF-8, at most 4096 bytes, non-empty after trimming, and contain no internal whitespace\n' "$label"
    return 1
  fi
  return 0
}

valid_endpoint() {
  [[ "$1" =~ ^https://[^/@?#[:space:]]+/?$ && "$1" != *\'* && "$1" != *$'\n'* && "$1" != *$'\r'* ]]
}

valid_worker_id() {
  [[ ${#1} -le 64 && "$1" =~ ^[A-Za-z0-9_-]+$ ]]
}

regular_non_symlink_file() {
  local path="$1" label="$2"
  if [[ ! -f "$path" || -L "$path" ]]; then
    printf 'MISSING or INVALID %s: expected a regular non-symlink file\n' "$label"
    return 1
  fi
}

private_directory() {
  local path="$1" label="$2" mode
  if [[ ! -d "$path" || -L "$path" ]]; then
    printf 'MISSING or INVALID %s: expected a real directory\n' "$label"
    return 1
  fi
  mode="$(file_mode "$path" || true)"
  if [[ "$mode" != 700 ]]; then
    printf 'INVALID %s: directory permissions must be 0700\n' "$label"
    return 1
  fi
}

managed_identity_path() {
  local worker="$1" generation="$2" state_dir="$3"
  printf '%s/fleet-identity/%s-%s.pk8' "${state_dir%/}" "$worker" "$generation"
}

preflight_pi_profile() {
  local root gateway_state path setting missing=0
  root="$(env_value FOSSIL_PI_HOST_ROOT)"
  gateway_state="$(env_value FOSSIL_GATEWAY_HOST_STATE_DIR)"
  if [[ "$root" != /* ]]; then
    printf 'INVALID FOSSIL_PI_HOST_ROOT: use an absolute host path\n'
    missing=$((missing + 1))
  elif ! private_directory "$root" FOSSIL_PI_HOST_ROOT; then
    missing=$((missing + 1))
  else
    if ! regular_non_symlink_file "${root%/}/gateway-ca.pem" FOSSIL_GATEWAY_CA_HOST_FILE; then
      missing=$((missing + 1))
    fi
  fi
  if [[ "$gateway_state" != /* ]] || ! private_directory "$gateway_state" FOSSIL_GATEWAY_HOST_STATE_DIR; then
    missing=$((missing + 1))
  fi
  for setting in FOSSIL_GATEWAY_AUTH_TOKEN_HOST_FILE FOSSIL_GATEWAY_SIGNING_KEY_HOST_FILE \
      FOSSIL_SUPERVISOR_SIGNING_KEY_HOST_FILE FOSSIL_GATEWAY_TLS_KEY_HOST_FILE; do
    path="$(env_value "$setting")"
    if [[ "$path" != /* ]]; then
      printf 'INVALID %s: use an absolute file path\n' "$setting"
      missing=$((missing + 1))
    elif ! private_regular_file "$path" "$setting"; then
      missing=$((missing + 1))
    fi
  done
  if ((missing != 0)); then
    printf 'Pi profile preflight found %s missing or invalid item(s). No files or containers changed.\n' "$missing"
    return 2
  fi
  return 0
}

preflight() {
  local require_pi="${1:-0}" missing=0 endpoint worker transport token_file ipc_file docker_bin docker_arch
  local setting generation state_dir identity_file pi_profile
  if [[ "$DATA_DIR" != /* ]]; then
    printf 'INVALID RUSTY_FOSSIL_RELEASE_DATA_DIR: use an absolute path\n'
    missing=$((missing + 1))
  fi

  endpoint="$(env_value SOYUZ_API_ORIGIN)"
  worker="$(env_value SOYUZ_WORKER_ID)"
  transport="$(env_value RUSTY_FOSSIL_TRANSPORT)"
  transport="${transport:-direct-pull}"
  token_file="$(env_value SOYUZ_WORKER_API_TOKEN_HOST_FILE)"
  ipc_file="$(env_value FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE)"

  for setting in SOYUZ_API_ORIGIN SOYUZ_WORKER_ID; do
    case "$setting" in
      SOYUZ_API_ORIGIN) [[ -n "$endpoint" ]] || { printf 'MISSING %s\n' "$setting"; missing=$((missing + 1)); } ;;
      SOYUZ_WORKER_ID) [[ -n "$worker" ]] || { printf 'MISSING %s\n' "$setting"; missing=$((missing + 1)); } ;;
    esac
  done

  if [[ -n "$endpoint" ]] && ! valid_endpoint "$endpoint"; then
    printf 'INVALID SOYUZ_API_ORIGIN: expected an HTTPS origin without credentials, path, query, fragment, or whitespace\n'
    missing=$((missing + 1))
  fi
  if [[ -n "$worker" ]] && ! valid_worker_id "$worker"; then
    printf 'INVALID SOYUZ_WORKER_ID: use 1-64 letters, digits, hyphens, or underscores\n'
    missing=$((missing + 1))
  fi
  case "$transport" in
    direct-pull)
      [[ -n "$token_file" ]] || { printf 'MISSING SOYUZ_WORKER_API_TOKEN_HOST_FILE\n'; missing=$((missing + 1)); }
      if [[ -n "$token_file" ]]; then
        if [[ "$token_file" != /* ]]; then
          printf 'INVALID SOYUZ_WORKER_API_TOKEN_HOST_FILE: use an absolute file path\n'
          missing=$((missing + 1))
        elif ! private_regular_file "$token_file" SOYUZ_WORKER_API_TOKEN_HOST_FILE; then
          missing=$((missing + 1))
        elif ! valid_runtime_secret_file "$token_file" SOYUZ_WORKER_API_TOKEN_HOST_FILE; then
          missing=$((missing + 1))
        fi
      fi
      ;;
    managed-fleet)
      generation="$(env_value SOYUZ_FLEET_GENERATION)"
      state_dir="$(env_value RUSTY_FOSSIL_HOST_STATE_DIR)"
      if [[ ! "$generation" =~ ^[1-9][0-9]{0,8}$ ]]; then
        printf 'INVALID SOYUZ_FLEET_GENERATION\n'
        missing=$((missing + 1))
      fi
      if [[ -n "$token_file" || -n "$(env_value CLOUDFLARE_QUEUE_TOKEN_HOST_FILE)" \
            || -n "$(env_value SOYUZ_WORKER_API_TOKEN_FILE)" || -n "$(env_value CLOUDFLARE_QUEUE_TOKEN_FILE)" ]]; then
        printf 'INVALID managed transport: bearer and Queue credential settings are forbidden\n'
        missing=$((missing + 1))
      fi
      if [[ "$state_dir" != /* || ! -d "$state_dir" || -L "$state_dir" ]]; then
        printf 'MISSING RUSTY_FOSSIL_HOST_STATE_DIR for managed identity\n'
        missing=$((missing + 1))
      elif [[ "$generation" =~ ^[1-9][0-9]{0,8}$ && -n "$worker" ]]; then
        if ! private_directory "$state_dir" RUSTY_FOSSIL_HOST_STATE_DIR; then
          missing=$((missing + 1))
        fi
        identity_file="$(managed_identity_path "$worker" "$generation" "$state_dir")"
        if ! private_directory "${state_dir%/}/fleet-identity" SOYUZ_FLEET_IDENTITY_DIRECTORY; then
          missing=$((missing + 1))
        fi
        if ! private_regular_file "$identity_file" SOYUZ_FLEET_IDENTITY_FILE; then
          missing=$((missing + 1))
        fi
      fi
      ;;
    *)
      printf 'INVALID RUSTY_FOSSIL_TRANSPORT: use direct-pull or managed-fleet\n'
      missing=$((missing + 1))
      ;;
  esac

  # A fresh install creates this host-only secret after the three operator
  # inputs have passed validation. Existing installs must retain the same file.
  if [[ -n "$ipc_file" ]]; then
    if ! private_regular_file "$ipc_file" FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE; then
      missing=$((missing + 1))
    fi
  fi

  docker_bin="${DOCKER_BIN:-docker}"
  if ! command -v "$docker_bin" >/dev/null 2>&1; then
    printf 'MISSING host dependency: Docker CLI\n'
    missing=$((missing + 1))
  elif ! "$docker_bin" compose version >/dev/null 2>&1; then
    printf 'MISSING host dependency: Docker Compose plugin\n'
    missing=$((missing + 1))
  elif ! docker_arch="$("$docker_bin" info --format '{{.Architecture}}' 2>/dev/null)"; then
    printf 'MISSING host dependency: reachable Docker Engine\n'
    missing=$((missing + 1))
  else
    printf 'Docker Engine reachable; daemon architecture: %s\n' "$docker_arch"
    case "$docker_arch" in
      arm64|aarch64|amd64|x86_64) ;;
      *) printf 'UNSUPPORTED Docker Engine architecture: %s\n' "$docker_arch"; missing=$((missing + 1)) ;;
    esac
  fi

  pi_profile="$(env_value RUSTY_FOSSIL_PI_PROFILE)"
  if [[ "$pi_profile" == enabled || "$require_pi" == 1 ]]; then
    preflight_pi_profile || missing=$((missing + 1))
  elif [[ -n "$pi_profile" && "$pi_profile" != disabled ]]; then
    printf 'INVALID RUSTY_FOSSIL_PI_PROFILE: use enabled or disabled\n'
    missing=$((missing + 1))
  fi

  if ((missing == 0)); then
    printf 'Preflight passed. No files or containers changed.\n'
    return 0
  fi
  printf 'Preflight found %s missing or invalid item(s). No files or containers changed.\n' "$missing"
  return 2
}

engine_platform() {
  local docker_arch
  docker_arch="$("${DOCKER_BIN:-docker}" info --format '{{.Architecture}}')" || fail "Docker Engine architecture is unavailable"
  case "$docker_arch" in
    arm64|aarch64) printf 'linux/arm64' ;;
    amd64|x86_64) printf 'linux/amd64' ;;
    *) fail "unsupported Docker Engine architecture: $docker_arch" ;;
  esac
}

pull_bundle_images() {
  local bundle="$1" docker_bin platform worker_image worker_arch
  docker_bin="${DOCKER_BIN:-docker}"
  platform="$(engine_platform)"
  compose "$bundle" pull rusty-fossil fossil-supervisord
  if [[ -f "$bundle/pi-worker-image" ]]; then
    worker_image="$(tr -d '\r\n' < "$bundle/pi-worker-image")"
    [[ "$worker_image" =~ ^docker\.io/cyanautomation/rusty-fossil-pi-worker@sha256:[a-f0-9]{64}$ ]] || fail "bundle Pi worker image pin is invalid"
    "$docker_bin" pull --platform "$platform" "$worker_image"
    worker_arch="$("$docker_bin" image inspect "$worker_image" --format '{{.Os}}/{{.Architecture}}')" || fail "could not inspect the pinned Pi worker image"
    [[ "$worker_arch" == "$platform" ]] || fail "pinned Pi worker platform mismatch: expected $platform, got $worker_arch"
  fi
}

check_local_candidate() {
  local bundle="$1" release_status runtime_pin worker_pin runtime_actual worker_platform
  release_status="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["releaseStatus"])' "$bundle/bundle.lock.json")"
  [[ "$release_status" == candidate_local_arm64 ]] || fail "--local-candidate requires releaseStatus candidate_local_arm64"
  runtime_pin="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d["releaseStatus"] == "candidate_local_arm64"; print(d["images"]["runtime"]["reference"])' "$bundle/bundle.lock.json")"
  [[ "$runtime_pin" =~ ^sha256:[a-f0-9]{64}$ ]] || fail "invalid local runtime pin"
  [[ "$(engine_platform)" == linux/arm64 ]] || fail "local candidate requires Linux ARM64"
  runtime_actual="$("${DOCKER_BIN:-docker}" image inspect "$runtime_pin" --format '{{.Id}} {{.Os}}/{{.Architecture}}')" || fail "local runtime is missing"
  [[ "$runtime_actual" == "$runtime_pin linux/arm64" ]] || fail "local runtime identity mismatch"
  worker_pin="$(cat "$bundle/pi-worker-image")"
  [[ "$worker_pin" =~ ^docker\.io/cyanautomation/rusty-fossil-pi-worker@sha256:[a-f0-9]{64}$ ]] || fail "invalid worker pin"
  worker_platform="$("${DOCKER_BIN:-docker}" image inspect "$worker_pin" --format '{{.Os}}/{{.Architecture}}')" || fail "pinned worker is not preloaded"
  [[ "$worker_platform" == linux/arm64 ]] || fail "local worker platform mismatch"
}

check_fresh_candidate_project() {
  local kind found
  [[ "$PROJECT_NAME" != rusty-fossil ]] || fail "choose a unique candidate project name"
  for kind in containers networks volumes; do
    case "$kind" in
      containers) found="$("${DOCKER_BIN:-docker}" ps --all --quiet --filter "label=com.docker.compose.project=$PROJECT_NAME")" ;;
      networks) found="$("${DOCKER_BIN:-docker}" network ls --quiet --filter "label=com.docker.compose.project=$PROJECT_NAME")" ;;
      volumes) found="$("${DOCKER_BIN:-docker}" volume ls --quiet --filter "label=com.docker.compose.project=$PROJECT_NAME")" ;;
    esac
    [[ -z "$found" ]] || fail "candidate project already has $kind; choose a fresh project"
  done
  python3 -c 'import socket,sys; s=socket.socket(); s.bind(("127.0.0.1", int(sys.argv[1]))); s.close()' \
    "${RUSTY_FOSSIL_HOST_PORT:-8080}" || fail "candidate loopback port is unavailable"
}

activation_preflight() {
  local bundle platform worker_image worker_arch
  preflight || return $?
  bundle="$(active_bundle)"
  platform="$(engine_platform)"
  printf 'Release bundle: %s\n' "$(cat "$bundle/release.version")"
  printf 'Docker Engine platform: %s\n' "$platform"
  if [[ -f "$bundle/pi-worker-image" ]]; then
    worker_image="$(tr -d '\r\n' < "$bundle/pi-worker-image")"
    worker_arch="$("${DOCKER_BIN:-docker}" image inspect "$worker_image" --format '{{.Os}}/{{.Architecture}}' 2>/dev/null || true)"
    if [[ "$worker_arch" == "$platform" ]]; then
      printf 'Pinned Pi worker: cached for %s\n' "$platform"
    else
      printf 'Pinned Pi worker: NOT READY (expected %s; cached image is %s)\n' "$platform" "${worker_arch:-missing}"
    fi
  else
    printf 'Pinned Pi worker: not included in the active bundle\n'
  fi
  printf 'Queue intake: paused; supervisor execution: disabled. This command is read-only.\n'
  printf 'Activation remains blocked until the dedicated Queue, empty backlog, single poller, visibility/timeout match, live isolation, and separate run approval are independently verified.\n'
  return 2
}

write_env_entry() {
  printf '%s=%s\n' "$1" "$(compose_quote "$2")"
}

write_initial_env() {
  local endpoint="$1" worker="$2" token_file="$3" subnets="${4:-}" transport="${5:-direct-pull}"
  local generation="${6:-}" socket path_tmp docker_gid uid gid
  uid="$(id -u)"
  gid="$(id -g)"
  socket="${DOCKER_SOCKET_PATH:-}"
  if [[ -z "$socket" && "${DOCKER_HOST:-}" == unix://* ]]; then
    socket="${DOCKER_HOST#unix://}"
  fi
  socket="${socket:-/var/run/docker.sock}"
  [[ -S "$socket" ]] || fail "Docker socket is unavailable or is not a Unix socket: $socket"
  docker_gid="$(stat -L -c '%g' "$socket" 2>/dev/null || stat -L -f '%g' "$socket" 2>/dev/null)" ||
    fail "could not determine the Docker socket group: $socket"
  [[ "$docker_gid" =~ ^[0-9]+$ && "$docker_gid" != 0 ]] ||
    fail "Docker socket must have a non-root group: $socket"

  (umask 077; mkdir -p "$DATA_DIR/state" "$DATA_DIR/run")
  path_tmp="$(mktemp "${DATA_DIR%/}/.env.XXXXXX")"
  {
    write_env_entry RUSTY_FOSSIL_UID "$uid"
    write_env_entry RUSTY_FOSSIL_GID "$gid"
    write_env_entry DOCKER_GID "$docker_gid"
    write_env_entry DOCKER_SOCKET_PATH "$socket"
    write_env_entry RUSTY_FOSSIL_HOST_STATE_DIR "${DATA_DIR%/}/state"
    write_env_entry RUSTY_FOSSIL_RUNTIME_DIR "${DATA_DIR%/}/run"
    write_env_entry RUSTY_FOSSIL_HOST_PORT 8080
    write_env_entry SOYUZ_API_ORIGIN "$endpoint"
    write_env_entry SOYUZ_WORKER_ID "$worker"
    write_env_entry RUSTY_FOSSIL_TRANSPORT "$transport"
    if [[ "$transport" == managed-fleet ]]; then
      write_env_entry SOYUZ_FLEET_GENERATION "$generation"
    else
      write_env_entry SOYUZ_WORKER_API_TOKEN_HOST_FILE "$token_file"
    fi
    write_env_entry FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE "$DEFAULT_IPC_SECRET"
    if [[ -n "$subnets" ]]; then
      write_env_entry RUSTY_FOSSIL_NETWORK_OVERRIDE 1
      local key value
      for key in controller_internal controller_egress supervisor_egress pi_worker; do
        value="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])[sys.argv[2]])' "$subnets" "$key")"
        write_env_entry "RUSTY_FOSSIL_$(printf '%s' "$key" | tr '[:lower:]' '[:upper:]')_SUBNET" "$value"
      done
    fi
  } > "$path_tmp"
  chmod 0600 "$path_tmp"
  if ! ln "$path_tmp" "$ENV_FILE" 2>/dev/null; then
    rm -f "$path_tmp"
    [[ -f "$ENV_FILE" ]] || fail "could not create host configuration at $ENV_FILE"
  else
    rm -f "$path_tmp"
  fi
}

ensure_private_directory() {
  local path="$1" label="$2"
  [[ "$path" == /* ]] || fail "$label directory must be an absolute path"
  if [[ -e "$path" || -L "$path" ]]; then
    [[ -d "$path" && ! -L "$path" ]] || fail "$label directory must be a real directory"
  else
    (umask 077; mkdir -p "$path")
  fi
  chmod 0700 "$path" || fail "could not secure $label directory permissions"
}

ensure_ipc_secret() {
  local path="$1" allow_create="$2" directory temporary
  directory="$(dirname -- "$path")"
  [[ "$path" == /* ]] || fail "IPC token reference must be an absolute path"
  [[ "$path" != *$'\n'* && "$path" != *$'\r'* ]] || fail "IPC token path contains a line break"
  if [[ -e "$path" || -L "$path" ]]; then
    private_regular_file "$path" FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE || fail "repair the existing IPC secret; it was not replaced"
    return 0
  fi
  [[ "$allow_create" == 1 ]] || fail "IPC secret is missing from an existing install; restore the original file, refusing to generate a replacement"
  if [[ ! -d "$directory" ]]; then
    (umask 077; mkdir -p "$directory")
  fi
  [[ -d "$directory" && ! -L "$directory" ]] || fail "IPC secret directory must be a real directory"
  temporary="$(umask 077; mktemp "${directory%/}/.fossil-ipc.XXXXXX")"
  if ! (umask 077; head -c 32 /dev/urandom | base64 | tr -d '\r\n' > "$temporary"); then
    rm -f "$temporary"
    fail "could not generate the host-only IPC secret"
  fi
  chmod 0400 "$temporary"
  if ! ln "$temporary" "$path" 2>/dev/null; then
    rm -f "$temporary"
    if [[ -e "$path" && ! -L "$path" ]]; then
      private_regular_file "$path" FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE || fail "invalid IPC secret"
      return 0
    fi
    fail "could not create the host-only IPC secret"
  fi
  rm -f "$temporary"
}

check_existing_values() {
  local endpoint="$1" worker="$2" token_file="$3" transport="${4:-direct-pull}" generation="${5:-}" value
  local -a expected=("SOYUZ_API_ORIGIN:$endpoint" "SOYUZ_WORKER_ID:$worker" "RUSTY_FOSSIL_TRANSPORT:$transport")
  if [[ "$transport" == managed-fleet ]]; then
    expected+=("SOYUZ_FLEET_GENERATION:$generation")
  else
    expected+=("SOYUZ_WORKER_API_TOKEN_HOST_FILE:$token_file")
  fi
  for pair in "${expected[@]}"; do
    local key="${pair%%:*}" requested="${pair#*:}"
    [[ -n "$requested" ]] || continue
    value="$(env_value "$key")"
    [[ "$key" != RUSTY_FOSSIL_TRANSPORT || -n "$value" ]] || value=direct-pull
    [[ "$value" == "$requested" ]] || fail "$key is already configured; refusing to replace it during install"
  done
  if [[ "$transport" == managed-fleet ]]; then
    value="$(env_value SOYUZ_WORKER_API_TOKEN_HOST_FILE)"
    [[ -z "$value" ]] || fail "managed transport cannot retain a bearer token file reference"
    value="$(env_value CLOUDFLARE_QUEUE_TOKEN_HOST_FILE)"
    [[ -z "$value" ]] || fail "managed transport cannot retain a Queue credential reference"
  fi
}

canonical_bundle() {
  local path="$1"
  [[ -d "$path" && -f "$path/compose.yaml" && -f "$path/release.version" && -f "$path/state-format" ]] || fail "bundle directory is incomplete: $path"
  (cd -- "$path" && pwd -P)
}

compose() {
  local bundle="$1" transport compose_file
  shift
  local -a overlays=() profile_args=()
  transport="$(env_value RUSTY_FOSSIL_TRANSPORT)"
  transport="${transport:-direct-pull}"
  case "$transport" in
    direct-pull) compose_file="$bundle/compose.yaml" ;;
    managed-fleet) compose_file="$bundle/compose.managed-fleet.yaml" ;;
    *) fail "unsupported transport in host configuration: $transport" ;;
  esac
  if [[ "$(env_value RUSTY_FOSSIL_NETWORK_OVERRIDE)" == 1 ]]; then
    overlays=(-f "$bundle/compose.networks.yaml")
  fi
  if [[ "$(env_value RUSTY_FOSSIL_PI_PROFILE)" == enabled ]]; then
    overlays=(-f "$bundle/compose.pi.yaml" "${overlays[@]}")
    profile_args=(--profile pi-pilot)
  fi
  "${DOCKER_BIN:-docker}" compose \
    --project-name "$PROJECT_NAME" \
    --project-directory "$bundle" \
    --env-file "$ENV_FILE" \
    "${profile_args[@]}" \
    -f "$compose_file" \
    "${overlays[@]}" \
    "$@"
}

set_active_bundle() {
  local bundle="$1" temporary
  temporary="$(mktemp "${DATA_DIR%/}/.active-release.XXXXXX")"
  printf '%s\n' "$bundle" > "$temporary"
  chmod 0600 "$temporary"
  mv -f "$temporary" "$ACTIVE_RELEASE_FILE"
}

active_bundle() {
  local current
  current="$(cat "$ACTIVE_RELEASE_FILE" 2>/dev/null || true)"
  if [[ -n "$current" ]]; then
    canonical_bundle "$current"
  else
    canonical_bundle "$BUNDLE_DIR"
  fi
}

install_bundle() {
  local endpoint="" worker="" token_file="" subnets="" transport=direct-pull generation=""
  local local_candidate=0 allow_candidate=0 fresh_install=0 release_status identity_file state_dir
  while (($#)); do
    case "$1" in
      --soyuz-endpoint) (($# >= 2)) || fail "missing value for --soyuz-endpoint"; endpoint="$2"; shift 2 ;;
      --worker-id) (($# >= 2)) || fail "missing value for --worker-id"; worker="$2"; shift 2 ;;
      --credential-file) (($# >= 2)) || fail "missing value for --credential-file"; token_file="$2"; shift 2 ;;
      --transport) (($# >= 2)) || fail "missing value for --transport"; transport="$2"; shift 2 ;;
      --fleet-generation) (($# >= 2)) || fail "missing value for --fleet-generation"; generation="$2"; shift 2 ;;
      --network-subnets) (($# >= 2)) || fail "missing value for --network-subnets"; subnets="$2"; shift 2 ;;
      --local-candidate) local_candidate=1; shift ;;
      --allow-candidate) allow_candidate=1; shift ;;
      *) fail "unknown install option: $1" ;;
    esac
  done

  [[ "$transport" == direct-pull || "$transport" == managed-fleet ]] || fail "--transport must be direct-pull or managed-fleet"
  release_status="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["releaseStatus"])' "$BUNDLE_DIR/bundle.lock.json")"
  [[ "$release_status" == qualified || "$allow_candidate" == 1 ]] || fail "candidate install requires explicit --allow-candidate"
  if ((local_candidate)); then
    check_local_candidate "$BUNDLE_DIR"
  fi
  if [[ "$transport" == managed-fleet ]]; then
    [[ "$generation" =~ ^[1-9][0-9]{0,8}$ ]] || fail "--fleet-generation must be between 1 and 999999999"
    [[ -z "$token_file" ]] || fail "managed-fleet transport does not accept --credential-file"
  else
    [[ -z "$generation" ]] || fail "--fleet-generation is only valid with --transport managed-fleet"
  fi

  if [[ -f "$ENV_FILE" ]]; then
    [[ -z "$subnets" ]] || fail "network overrides cannot change an existing installation"
    [[ ! -L "$ENV_FILE" ]] || fail "host configuration must not be a symlink"
    check_existing_values "$endpoint" "$worker" "$token_file" "$transport" "$generation"
  else
    fresh_install=1
    if ((local_candidate)) || [[ "$release_status" != qualified ]]; then
      check_fresh_candidate_project
    fi
    if [[ -n "$subnets" ]]; then
      python3 "$BUNDLE_DIR/network-preflight.py" --subnets "$subnets" || fail "project network preflight failed"
    fi
    if [[ -z "$endpoint" || -z "$worker" ]] || { [[ "$transport" == direct-pull ]] && [[ -z "$token_file" ]]; } || \
       { [[ "$transport" == managed-fleet ]] && [[ -z "$generation" ]]; }; then
      preflight || true
      return 2
    fi
    valid_endpoint "$endpoint" || fail "--soyuz-endpoint must be an HTTPS origin without credentials, path, query, fragment, or whitespace"
    valid_worker_id "$worker" || fail "--worker-id must be 1-64 letters, digits, hyphens, or underscores"
    if [[ "$transport" == direct-pull ]]; then
      [[ "$token_file" == /* ]] || fail "--credential-file must be an absolute file path"
      [[ "$token_file" != *\'* && "$token_file" != *$'\n'* && "$token_file" != *$'\r'* ]] || fail "--credential-file contains unsupported quote or line-break characters"
      private_regular_file "$token_file" SOYUZ_WORKER_API_TOKEN_HOST_FILE || fail "provide a private Soyuz token file with mode 0400 or 0600"
      valid_runtime_secret_file "$token_file" SOYUZ_WORKER_API_TOKEN_HOST_FILE || fail "provide a usable Soyuz token file"
    else
      state_dir="${DATA_DIR%/}/state"
      identity_file="$(managed_identity_path "$worker" "$generation" "$state_dir")"
      private_directory "$state_dir" RUSTY_FOSSIL_HOST_STATE_DIR || fail "enroll into the private host state directory before installing"
      private_directory "${state_dir%/}/fleet-identity" SOYUZ_FLEET_IDENTITY_DIRECTORY || fail "enroll into a private fleet identity directory before installing"
      private_regular_file "$identity_file" SOYUZ_FLEET_IDENTITY_FILE || fail "enroll the exact worker and generation before installing"
    fi
    (umask 077; mkdir -p "$DATA_DIR")
    DATA_DIR="$(cd -- "$DATA_DIR" && pwd -P)"
    ENV_FILE="${DATA_DIR%/}/.env"
    ACTIVE_RELEASE_FILE="${DATA_DIR%/}/active-release"
    write_initial_env "$endpoint" "$worker" "$token_file" "$subnets" "$transport" "$generation"
  fi

  endpoint="$(env_value SOYUZ_API_ORIGIN)"
  transport="$(env_value RUSTY_FOSSIL_TRANSPORT)"
  transport="${transport:-direct-pull}"
  token_file="$(env_value SOYUZ_WORKER_API_TOKEN_HOST_FILE)"
  local ipc_file
  ipc_file="$(env_value FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE)"
  [[ -n "$ipc_file" ]] || ipc_file="$DEFAULT_IPC_SECRET"
  ensure_ipc_secret "$ipc_file" "$fresh_install"
  ensure_private_directory "$(env_value RUSTY_FOSSIL_HOST_STATE_DIR)" "state"
  ensure_private_directory "$(env_value RUSTY_FOSSIL_RUNTIME_DIR)" "runtime socket"

  preflight || return $?
  local bundle
  bundle="$(canonical_bundle "$BUNDLE_DIR")"
  if ((local_candidate)); then
    compose "$bundle" up -d --no-build --pull never rusty-fossil fossil-supervisord
  else
    pull_bundle_images "$bundle"
    compose "$bundle" up -d --no-build rusty-fossil fossil-supervisord
  fi
  set_active_bundle "$bundle"
  if [[ "$transport" == managed-fleet ]]; then
    printf 'Installed Compose bundle %s with signed managed-fleet transport. No bearer or Queue credential is mounted; execution remains disabled.\n' "$(cat "$bundle/release.version")"
  else
    printf 'Installed Compose bundle %s. Queue intake is paused and supervisor execution is disabled.\n' "$(cat "$bundle/release.version")"
  fi
}

activate_bundle() {
  local operation="$1" target="$2" current target_format current_format
  target="$(canonical_bundle "$target")"
  current="$(active_bundle)"
  current_format="$(cat "$current/state-format")"
  target_format="$(cat "$target/state-format")"
  [[ -n "$current_format" && "$current_format" == "$target_format" ]] || fail "${operation} requires matching state-format values; preserve or restore a compatible database backup first"
  preflight || return $?
  pull_bundle_images "$target"
  compose "$target" up -d --no-build rusty-fossil fossil-supervisord
  set_active_bundle "$target"
  printf '%s bundle %s using compatible state at %s.\n' "$operation" "$(cat "$target/release.version")" "$(env_value RUSTY_FOSSIL_HOST_STATE_DIR)"
}

status() {
  local bundle port health ready failed=0
  preflight >/dev/null || return $?
  bundle="$(active_bundle)"
  port="$(env_value RUSTY_FOSSIL_HOST_PORT)"
  port="${port:-8080}"
  compose "$bundle" ps

  printf 'Service health (/health):\n'
  if health="$(curl --silent --show-error --fail --max-time 5 "http://127.0.0.1:${port}/health" 2>&1)"; then
    printf '%s\n' "$health"
  else
    printf 'unavailable: %s\n' "$health"
    failed=1
  fi

  printf 'Execution readiness (/ready):\n'
  if ready="$(curl --silent --show-error --fail --max-time 5 "http://127.0.0.1:${port}/ready" 2>&1)"; then
    printf '%s\n' "$ready"
  else
    printf 'unavailable: %s\n' "$ready"
    failed=1
  fi
  return "$failed"
}

main() {
  local command="${1:-}" target=""
  [[ -n "$command" ]] || { usage; return 2; }
  shift
  while (($#)); do
    case "$1" in
      --data-dir) (($# >= 2)) || fail "missing value for --data-dir"; DATA_DIR="$2"; shift 2 ;;
      --bundle)
        case "$command" in
          upgrade|rollback) (($# >= 2)) || fail "missing value for --bundle"; target="$2"; shift 2 ;;
          *) break ;;
        esac
        ;;
      *) break ;;
    esac
  done
  ENV_FILE="${DATA_DIR%/}/.env"
  ACTIVE_RELEASE_FILE="${DATA_DIR%/}/active-release"

  case "$command" in
    preflight)
      if (($# == 0)); then
        preflight
      elif (($# == 1)) && [[ "$1" == --pi-profile || "$1" == --pi ]]; then
        preflight 1
      else
        fail "preflight accepts only --pi-profile"
      fi
      ;;
    render) (($# == 0)) || fail "render takes no additional options"; compose "$(active_bundle)" config --format json ;;
    activation-preflight) (($# == 0)) || fail "activation-preflight takes no additional options"; activation_preflight ;;
    install) install_bundle "$@" ;;
    status) (($# == 0)) || fail "status takes no additional options"; status ;;
    restart)
      (($# == 0)) || fail "restart takes no additional options"
      preflight || return $?
      compose "$(active_bundle)" restart rusty-fossil fossil-supervisord
      ;;
    upgrade|rollback)
      (($# == 0)) || fail "$command takes only --bundle and --data-dir"
      [[ -n "$target" ]] || fail "$command requires --bundle DIR"
      activate_bundle "$command" "$target"
      ;;
    -h|--help|help) usage ;;
    *) usage; fail "unknown command: $command" ;;
  esac
}

main "$@"
