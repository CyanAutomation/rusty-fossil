#!/usr/bin/env bash
set -euo pipefail
# This file must be downloaded to disk and authenticated before execution.
command -v python3 >/dev/null || { echo "ERROR: python3 is required" >&2; exit 2; }
exec python3 - "$@" <<'PYTHON'
import argparse
import gzip
import hashlib
import io
import json
import os
import platform
import re
import shutil
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
from pathlib import Path

RELEASES = "https://github.com/CyanAutomation/rusty-fossil/releases/download"
FILES = {
    "README.md", "bundle.lock.json", "compose.pi.yaml", "compose.yaml",
    "fossil-release.sh", "pi-worker-image", "release.version", "state-format",
}
NETWORK_FILES = {"compose.networks.yaml", "network-preflight.py"}
V4_FILES = {"compose.testacoda-v4.yaml"}
MANAGED_FLEET_FILES = {"compose.managed-fleet.yaml"}
MAX_ARCHIVE = 16 * 1024 * 1024
MAX_FILE = 4 * 1024 * 1024
MAX_MANIFEST = 64 * 1024


def fail(message):
    raise ValueError(message)


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(65536), b""):
            result.update(chunk)
    return result.hexdigest()


def write_private_json(path, value):
    # Create metadata privately even when main() is called with a permissive umask.
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "w", encoding="utf-8") as output:
        json.dump(value, output)


def regular(path, limit):
    if not path.is_file() or path.is_symlink() or path.stat().st_size > limit:
        fail("expected a bounded regular file")


def fetch(url, local, target, limit):
    if local:
        regular(local, limit)
        shutil.copyfile(local, target)
    else:
        subprocess.run([
            "curl", "--fail", "--silent", "--show-error", "--location",
            "--proto", "=https", "--proto-redir", "=https", "--tlsv1.2",
            "--max-filesize", str(limit), "--output", str(target), "--", url,
        ], check=True)
    regular(target, limit)


def release_tag(version):
    # The qualification tag must not trigger the ordinary v* image publisher.
    return "managed-fleet-v1.0.14" if version == "1.0.14" else f"v{version}"


def validate_manifest(path, version, expected):
    if digest(path) != expected:
        fail("manifest SHA-256 does not match the independently supplied value")
    manifest = json.loads(path.read_text(encoding="utf-8"))
    keys = {"schemaVersion", "bundleVersion", "archive", "archiveSha256",
            "stateFormat", "runtime", "piWorker", "releaseStatus"}
    if set(manifest) != keys or manifest["schemaVersion"] != 1:
        fail("unsupported manifest schema")
    if manifest["bundleVersion"] != version or manifest["archive"] != f"rusty-fossil-compose-v{version}.tar.gz":
        fail("manifest version or archive name mismatch")
    if not re.fullmatch(r"[a-f0-9]{64}", manifest["archiveSha256"]):
        fail("invalid archive digest")
    if not re.fullmatch(r"rusty-fossil-sqlite-v[0-9]+", manifest["stateFormat"]):
        fail("invalid state format")
    local_candidate = version in ("1.0.10", "1.0.11") and manifest["releaseStatus"] == "candidate_local_arm64"
    runtime_pattern = r"sha256:[a-f0-9]{64}" if local_candidate else r"cyanautomation/rusty-fossil@sha256:[a-f0-9]{64}"
    if not re.fullmatch(runtime_pattern, manifest["runtime"]):
        fail("invalid runtime pin")
    if not re.fullmatch(r"docker\.io/cyanautomation/rusty-fossil-pi-worker@sha256:[a-f0-9]{64}", manifest["piWorker"]):
        fail("invalid worker pin")
    candidate_statuses = {"candidate_published_qualification_pending"}
    if version in ("1.0.13", "1.0.14"):
        candidate_statuses = {"candidate_qualification_pending"}
    if not local_candidate and manifest["releaseStatus"] not in candidate_statuses | {"qualified"}:
        fail("unsupported release status")
    return manifest


def extract(archive, directory, manifest):
    if digest(archive) != manifest["archiveSha256"]:
        fail("archive SHA-256 mismatch")
    prefix = "v" + manifest["bundleVersion"]
    files = FILES | NETWORK_FILES if (manifest["bundleVersion"] in ("1.0.10", "1.0.11", "1.0.12", "1.0.13", "1.0.14")) else FILES
    if manifest["bundleVersion"] == "1.0.12":
        files = files | V4_FILES
    if manifest["bundleVersion"] in ("1.0.13", "1.0.14"):
        files = files | MANAGED_FLEET_FILES
    target = directory / prefix
    target.mkdir(mode=0o700)
    seen = set()
    # Bound decompression before tarfile processes extended headers.
    with gzip.open(archive, "rb") as compressed:
        unpacked = compressed.read(len(files) * MAX_FILE + 65537)
    if len(unpacked) > len(files) * MAX_FILE + 65536:
        fail("archive exceeds the expanded size limit")
    with tarfile.open(fileobj=io.BytesIO(unpacked), mode="r:") as bundle:
        for member in bundle:
            name = member.name
            if not member.isfile() or not name.startswith(prefix + "/"):
                fail("archive contains an unsafe entry")
            leaf = name[len(prefix) + 1:]
            if leaf not in files or leaf in seen or member.size > MAX_FILE or member.size < 0:
                fail("archive contains an unexpected, duplicate or oversized entry")
            seen.add(leaf)
            source = bundle.extractfile(member)
            if source is None:
                fail("archive entry cannot be read")
            with source, (target / leaf).open("xb") as output:
                shutil.copyfileobj(source, output)
            (target / leaf).chmod(0o700 if leaf == "fossil-release.sh" else 0o600)
    if seen != files:
        fail("archive is missing required files")
    lock = json.loads((target / "bundle.lock.json").read_text(encoding="utf-8"))
    if (lock["bundleVersion"] != manifest["bundleVersion"]
            or lock["stateFormat"] != manifest["stateFormat"]
            or lock["releaseStatus"] != manifest["releaseStatus"]
            or lock["images"]["runtime"]["reference"] != manifest["runtime"]
            or lock["images"]["runtime"]["trustedPiWorkerReference"] != manifest["piWorker"]
            or lock["images"]["piWorker"]["reference"] != manifest["piWorker"]
            or (target / "pi-worker-image").read_text().strip() != manifest["piWorker"]
            or (target / "release.version").read_text().strip() != manifest["bundleVersion"]
            or (target / "state-format").read_text().strip() != manifest["stateFormat"]):
        fail("archive contents do not match the authenticated manifest")
    return target


def command(args, env=None):
    return subprocess.run(args, check=True, text=True, capture_output=True, env=env).stdout.strip()


def validate_engine(info, expected):
    if not isinstance(info, dict):
        fail("Docker Engine info is malformed; expected a JSON object")

    invalid = []
    if info.get("OSType") != "linux":
        invalid.append("OSType=linux")
    architecture = info.get("Architecture")
    if not isinstance(architecture, str) or architecture not in expected:
        invalid.append("Architecture matching this host")

    for field in ("MemoryLimit", "CpuCfsPeriod", "CpuCfsQuota", "PidsLimit"):
        if info.get(field) is not True:
            value = info.get(field, "missing")
            invalid.append(f"{field}=true (reported {value!r})")

    options = info.get("SecurityOptions")
    if not isinstance(options, list) or not all(isinstance(option, str) for option in options):
        invalid.append("SecurityOptions containing seccomp")
    elif (not any(option == "seccomp" or option.startswith("name=seccomp") for option in options)
          or any("profile=unconfined" in option or "seccomp=unconfined" in option for option in options)):
        invalid.append("SecurityOptions containing an enabled seccomp profile")

    if invalid:
        fail("Docker daemon has missing, false, or invalid required capabilities: " + "; ".join(invalid))


def validate_local_socket(path, access=os.access):
    if not path.is_absolute():
        fail("local Docker Unix socket path must be absolute")
    try:
        metadata = path.lstat()
    except OSError:
        fail("local Docker Unix socket is missing, invalid, root-group-owned, or inaccessible; check Docker daemon and socket permission")
    if (not stat.S_ISSOCK(metadata.st_mode) or metadata.st_gid == 0
            or stat.S_IMODE(metadata.st_mode) & 0o007 or not access(path, os.R_OK | os.W_OK)):
        fail("local Docker Unix socket is missing, invalid, root-group-owned, or inaccessible; check Docker daemon and socket permission")
    return metadata.st_gid


def selected_docker_endpoint():
    path_env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": str(Path.home())}
    if os.environ.get("DOCKER_CONFIG"):
        path_env["DOCKER_CONFIG"] = os.environ["DOCKER_CONFIG"]
    selected_context = os.environ.get("DOCKER_CONTEXT")
    selected_host = os.environ.get("DOCKER_HOST")
    if selected_context and selected_host:
        fail("DOCKER_CONTEXT and DOCKER_HOST are both set; clear the ambiguity and select the local Docker daemon")

    if selected_host:
        endpoint = selected_host
    else:
        try:
            context = selected_context or command(["docker", "context", "show"], path_env)
            if not context:
                fail("Docker CLI selected an empty context; select the local Docker daemon")
            endpoint = command([
                "docker", "context", "inspect", context,
                "--format", "{{.Endpoints.docker.Host}}",
            ], path_env)
        except subprocess.CalledProcessError:
            fail("selected Docker context could not be resolved; no downloads or installation were attempted")

    if not endpoint.startswith("unix://") or not endpoint[len("unix://"):].startswith("/"):
        fail("remote or non-Unix Docker contexts are unsupported; run the installer on the local daemon host")
    socket_path = Path(endpoint[len("unix://"):])
    if not socket_path.is_absolute() or "?" in str(socket_path) or "#" in str(socket_path):
        fail("selected Docker endpoint is not a valid local Unix socket")
    return endpoint, socket_path


def memory_controller_state(cgroup_root=Path("/sys/fs/cgroup"), proc_cgroups=Path("/proc/cgroups")):
    controllers = cgroup_root / "cgroup.controllers"
    try:
        contents = controllers.read_text(encoding="ascii")
    except FileNotFoundError:
        pass
    except (OSError, UnicodeError):
        return "unknown", None
    else:
        names = contents.split()
        if not all(re.fullmatch(r"[a-z][a-z0-9_]*", name) for name in names):
            return "v2", None
        return "v2", "memory" in names

    try:
        lines = proc_cgroups.read_text(encoding="ascii").splitlines()
    except (OSError, UnicodeError):
        return "unknown", None
    rows = [line.split() for line in lines if line and not line.startswith("#")]
    memory_rows = [row for row in rows if row and row[0] == "memory"]
    if len(memory_rows) != 1 or len(memory_rows[0]) != 4 or memory_rows[0][3] not in ("0", "1"):
        return "v1", None
    return "v1", memory_rows[0][3] == "1"


def memory_limit_remediation(memory_limit, cgroup_root=Path("/sys/fs/cgroup"), proc_cgroups=Path("/proc/cgroups")):
    if memory_limit is not False:
        return None
    version, enabled = memory_controller_state(cgroup_root, proc_cgroups)
    if version == "v2" and enabled is False:
        observed = "The local cgroup v2 controller list does not include memory."
    elif version == "v1" and enabled is False:
        observed = "The local cgroup v1 memory controller is absent or disabled in /proc/cgroups."
    elif enabled is True:
        observed = f"The local kernel reports the cgroup {version} memory controller, so do not change boot arguments without further diagnosis."
    else:
        observed = "The local cgroup memory state could not be determined from the standard kernel files."
    return (
        "\nOne-time operator remediation (only for a local Raspberry Pi OS host):\n"
        f"  {observed}\n"
        "  Check the actual distro, kernel, and boot arguments: cat /etc/os-release; uname -r; cat /proc/cmdline.\n"
        "  Confirm the active boot partition and cmdline.txt for that OS. Raspberry Pi OS commonly uses\n"
        "  /boot/firmware/cmdline.txt on newer images and /boot/cmdline.txt on older images; do not\n"
        "  assume either path on other distributions or when the Docker daemon is remote. Back up the\n"
        "  existing file with cp -a, preserve its existing single line, and append cgroup_enable=memory\n"
        "  only when appropriate. An operator schedules the reboot. Afterwards verify\n"
        "  /sys/fs/cgroup/cgroup.controllers on cgroup v2 (or /proc/cgroups on v1), confirm docker info reports\n"
        "  MemoryLimit=true, then rerun the installer. Stop and investigate if it remains false or\n"
        "  /proc/cmdline contains cgroup_disable=memory. See https://github.com/raspberrypi/linux/issues/6980\n"
        "  and https://www.raspberrypi.com/documentation/computers/configuration.html."
    )


def host_check(project):
    if platform.system() != "Linux" or platform.machine().lower() not in ("aarch64", "arm64", "x86_64", "amd64"):
        fail("requires Linux ARM64 or AMD64")
    if not shutil.which("docker"):
        fail("Docker CLI is missing")
    if os.getuid() == 0:
        fail("run as the approved non-root service account")
    endpoint, sock = selected_docker_endpoint()
    socket_gid = validate_local_socket(sock)
    socket_path = endpoint[len("unix://"):]
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"),
           "HOME": str(Path.home()), "DOCKER_HOST": endpoint,
           # The signed Compose template binds DOCKER_SOCKET_PATH and adds the
           # same socket's group. Pin both values from the exact endpoint that
           # was validated and queried above, regardless of caller overrides.
           "DOCKER_SOCKET_PATH": socket_path, "DOCKER_GID": str(socket_gid),
           "RUSTY_FOSSIL_COMPOSE_PROJECT_NAME": project}
    try:
        command(["docker", "compose", "version"], env)
    except subprocess.CalledProcessError:
        fail("Docker Compose plugin is missing or unavailable; no downloads or installation were attempted")
    try:
        raw_info = command(["docker", "info", "--format", "{{json .}}"], env)
    except subprocess.CalledProcessError:
        fail("Docker Engine is unreachable or inaccessible through the selected local socket; check daemon status and socket permission")
    try:
        info = json.loads(raw_info)
    except (json.JSONDecodeError, TypeError):
        fail("Docker Engine info is malformed; expected JSON from docker info --format '{{json .}}'")
    expected = ("arm64", "aarch64") if platform.machine().lower() in ("aarch64", "arm64") else ("amd64", "x86_64")
    try:
        validate_engine(info, expected)
    except ValueError as error:
        remediation = memory_limit_remediation(info.get("MemoryLimit") if isinstance(info, dict) else None)
        if remediation:
            raise ValueError(f"{error}{remediation}") from error
        raise
    print("Docker host capability preflight passed: local daemon reports CPU, memory, PIDs, and seccomp support.")
    return env


def check_inputs(args):
    errors = []
    if not args.soyuz_endpoint or not re.fullmatch(r"https://[A-Za-z0-9.:-]+/?", args.soyuz_endpoint):
        errors.append("provide an HTTPS Soyuz origin without credentials, path, query or fragment")
    if not args.worker_id or not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", args.worker_id):
        errors.append("provide a valid worker ID")
    if args.transport == "direct-pull":
        path = args.credential_file
        if not path or not path.is_absolute() or path.is_symlink() or not path.is_file():
            errors.append("provide an absolute regular credential file")
        elif stat.S_IMODE(path.stat().st_mode) not in (0o400, 0o600):
            errors.append("credential file must have mode 0400 or 0600")
        if path and any(c in str(path) for c in ("'", "\n", "\r")):
            errors.append("credential path contains unsupported characters")
        if args.fleet_generation is not None:
            errors.append("--fleet-generation is only valid with managed-fleet transport")
    elif args.transport == "managed-fleet":
        if args.credential_file is not None:
            errors.append("managed-fleet transport does not accept a bearer credential file")
        generation = args.fleet_generation
        if generation is None or not 1 <= generation <= 999_999_999:
            errors.append("provide a valid fleet generation from 1 to 999999999")
        if generation is not None and args.worker_id:
            state = args.data_dir / "state"
            identity_dir = state / "fleet-identity"
            identity = identity_dir / f"{args.worker_id}-{generation}.pk8"
            for directory, label in ((state, "state directory"), (identity_dir, "fleet identity directory")):
                if not directory.is_dir() or directory.is_symlink():
                    errors.append(f"managed-fleet {label} must already exist and cannot be a symlink")
                elif stat.S_IMODE(directory.stat().st_mode) != 0o700:
                    errors.append(f"managed-fleet {label} must have mode 0700")
            if identity.is_symlink() or not identity.is_file():
                errors.append("the exact enrolled fleet identity file must already exist")
            elif stat.S_IMODE(identity.stat().st_mode) not in (0o400, 0o600):
                errors.append("fleet identity file must have mode 0400 or 0600")
    else:
        errors.append("transport must be direct-pull or managed-fleet")
    if errors:
        fail("; ".join(errors))


def project_exists(env, project):
    label = "label=com.docker.compose.project=" + project
    return any(command(["docker", *args, "--filter", label, "--quiet"], env)
               for args in (["ps", "--all"], ["network", "ls"], ["volume", "ls"]))


def existing_installation(data, identity, staged):
    journal = data / "install-pending.json"
    marker = data / "bootstrap-install.json"
    if journal.exists() or journal.is_symlink():
        fail("an interrupted install requires --recover and operator review")
    if not marker.exists() and not marker.is_symlink():
        if data.exists() and not data.is_dir():
            fail("data path is not a directory; refusing to overwrite an existing installation")
        if data.exists() and (data.stat().st_uid != os.getuid()
                              or stat.S_IMODE(data.stat().st_mode) & 0o077):
            fail("existing data directory must be private and owned by the current user")
        if data.exists() and any(data.iterdir()):
            if identity.get("transport") != "managed-fleet":
                fail("data directory is not empty; refusing to overwrite an existing installation")
            expected = Path("state/fleet-identity") / f"{identity['workerId']}-{identity['fleetGeneration']}.pk8"
            allowed_directories = {data, data / "state", data / "state" / "fleet-identity"}
            all_paths = list(data.rglob("*"))
            if any(path.is_symlink() for path in all_paths):
                fail("pre-enrolled data directory cannot contain symlinks")
            observed_directories = {path for path in all_paths if path.is_dir()}
            observed_files = {path.relative_to(data) for path in all_paths if path.is_file()}
            if observed_directories != (allowed_directories - {data}) or observed_files != {expected}:
                fail("pre-enrolled data directory contains unexpected files; refusing to overwrite it")
            for directory in observed_directories:
                if (directory.stat().st_uid != os.getuid()
                        or stat.S_IMODE(directory.stat().st_mode) != 0o700):
                    fail("pre-enrolled identity directories must be private and owned by the current user")
            identity_path = data / expected
            if (identity_path.stat().st_uid != os.getuid()
                    or stat.S_IMODE(identity_path.stat().st_mode) not in (0o400, 0o600)):
                fail("pre-enrolled identity must be private and owned by the current user")
        return False
    if data.stat().st_uid != os.getuid() or stat.S_IMODE(data.stat().st_mode) & 0o077:
        fail("existing data directory must be private and owned by the current user")
    regular(marker, MAX_MANIFEST)
    if json.loads(marker.read_text(encoding="utf-8")) != identity:
        fail("existing installation differs; use an explicit reviewed upgrade or rollback")
    destination = data / "bundles" / ("v" + identity["version"])
    if not destination.is_dir() or destination.is_symlink() or (data / "bundles").is_symlink():
        fail("installed bundle is missing or unsafe")
    files = FILES | NETWORK_FILES if identity["version"] in ("1.0.10", "1.0.11", "1.0.12", "1.0.13", "1.0.14") else FILES
    if identity["version"] == "1.0.12":
        files = files | V4_FILES
    if identity["version"] in ("1.0.13", "1.0.14"):
        files = files | MANAGED_FLEET_FILES
    for name in files:
        path = destination / name
        regular(path, MAX_FILE)
        if path.stat().st_uid != os.getuid() or stat.S_IMODE(path.stat().st_mode) & 0o022:
            fail("installed bundle permissions are unsafe")
        if digest(path) != digest(staged / name):
            fail("installed bundle differs from authenticated archive")
    active = data / "active-release"
    regular(active, MAX_MANIFEST)
    if active.read_text(encoding="utf-8").strip() != str(destination):
        fail("active release differs; refusing to change it")
    return True


def check_fresh_project(env, project, port):
    if project_exists(env, project):
        fail("Compose project already exists; choose a separate project name")
    try:
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", port))
    except OSError:
        fail(f"loopback port {port} is in use; refusing to interfere")


def local_candidate_check(staged, env, manifest):
    if manifest["releaseStatus"] != "candidate_local_arm64":
        return
    for image, expected_id in ((manifest["runtime"], manifest["runtime"]), (manifest["piWorker"], None)):
        result = command(["docker", "image", "inspect", "--format",
                          "{{.Id}} {{.Os}}/{{.Architecture}}", image], env).split()
        if len(result) != 2 or result[1] != "linux/arm64" or (expected_id and result[0] != expected_id):
            fail("local candidate requires the exact preloaded ARM64 images")


def install_identity(args, subnets):
    identity = {"version": args.version, "manifestSha256": args.manifest_sha256,
                "project": args.project_name, "endpoint": args.soyuz_endpoint,
                "workerId": args.worker_id, "transport": args.transport,
                "hostPort": args.host_port}
    if args.transport == "managed-fleet":
        identity["fleetGeneration"] = args.fleet_generation
    else:
        identity["credentialFile"] = str(args.credential_file)
    if subnets is not None:
        identity["networkSubnets"] = subnets
    return identity


def persist_host_port(data, port):
    # Only the new installation's helper-generated file may be changed.
    path = data / ".env"
    regular(path, MAX_MANIFEST)
    if path.stat().st_uid != os.getuid() or stat.S_IMODE(path.stat().st_mode) & 0o077:
        fail("generated configuration must be private and owned by the current user")
    text = path.read_text(encoding="utf-8")
    original = "RUSTY_FOSSIL_HOST_PORT='8080'"
    if text.count(original) != 1:
        fail("generated configuration has an unexpected port entry")
    if port != 8080:
        with tempfile.NamedTemporaryFile(mode="w", dir=data, delete=False, encoding="utf-8") as output:
            temporary = Path(output.name)
            output.write(text.replace(original, f"RUSTY_FOSSIL_HOST_PORT='{port}'", 1))
        os.replace(temporary, path)


def service_snapshot(env, project):
    ids = command(["docker", "ps", "--all", "--quiet", "--filter",
                   "label=com.docker.compose.project=" + project], env).split()
    services = {}
    for container_id in ids:
        if not re.fullmatch(r"[a-f0-9]{12,64}", container_id):
            fail("unexpected service container ID")
        row = command(["docker", "inspect", "--format",
                       '{{printf "%s|%t|%s|%s" .Id .State.Running .RestartCount (index .Config.Labels "com.docker.compose.service")}}',
                       container_id], env).split("|")
        if len(row) != 4 or row[3] in services:
            fail("unexpected service containers")
        if not re.fullmatch(r"[0-9]+", row[2]):
            fail("unexpected service container data")
        try:
            restart_count = int(row[2])
        except ValueError:
            fail("unexpected service container data")
        services[row[3]] = (row[0], row[1] == "true", restart_count)
    return services


def validate_services(before, after):
    if (set(before) != {"rusty-fossil", "fossil-supervisord"} or before != after
            or not all(running for _, running, _ in after.values())):
        fail("services are missing, stopped or restarting")


def verify_services(env, project):
    before = service_snapshot(env, project)
    time.sleep(5)
    validate_services(before, service_snapshot(env, project))


def main():
    parser = argparse.ArgumentParser(description="Install an explicitly authenticated Rusty Fossil bundle")
    parser.add_argument("--version", required=True)
    parser.add_argument("--manifest-sha256", required=True, help="independently authenticated manifest digest")
    parser.add_argument("--manifest-file", type=Path, help="offline manifest file")
    parser.add_argument("--archive-file", type=Path, help="offline archive file")
    parser.add_argument("--allow-candidate", action="store_true", help="explicit candidate qualification only")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--dry-run", action="store_true")
    mode.add_argument("--install", action="store_true")
    mode.add_argument("--recover", action="store_true", help="read the interrupted-install journal")
    parser.add_argument("--data-dir", type=Path, default=Path.home() / ".local/share/rusty-fossil")
    parser.add_argument("--project-name", default="rusty-fossil")
    parser.add_argument("--host-port", type=int, default=8080)
    parser.add_argument("--network-subnets-file", type=Path, help="four project scoped IPv4 subnets as JSON")
    parser.add_argument("--soyuz-endpoint")
    parser.add_argument("--worker-id")
    parser.add_argument("--credential-file", type=Path)
    parser.add_argument("--transport", choices=("direct-pull", "managed-fleet"), default="direct-pull")
    parser.add_argument("--fleet-generation", type=int)
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.version):
        fail("version must be an explicit numeric release version")
    if args.version != "1.0.14":
        fail("this installer supports only v1.0.14")
    if not re.fullmatch(r"[a-f0-9]{64}", args.manifest_sha256):
        fail("manifest SHA-256 must be 64 lowercase hexadecimal characters")
    if not re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,62}", args.project_name):
        fail("invalid Compose project name")
    if args.version == "1.0.14" and not args.recover and args.transport != "managed-fleet":
        fail("v1.0.14 candidate requires managed-fleet transport")
    if args.version in ("1.0.10", "1.0.11", "1.0.12", "1.0.13", "1.0.14") and args.project_name == "rusty-fossil":
        fail("candidate qualification requires a unique Compose project name")
    if not 1024 <= args.host_port <= 65535:
        fail("host port must be between 1024 and 65535")
    if not args.data_dir.is_absolute() or args.data_dir.is_symlink():
        fail("data directory must be an absolute non-symlink path")
    if bool(args.manifest_file) != bool(args.archive_file):
        fail("offline mode requires both manifest and archive files")
    subnets = None
    if args.network_subnets_file:
        if args.version not in ("1.0.10", "1.0.11", "1.0.12", "1.0.13", "1.0.14"):
            fail("network overrides require a supported local candidate")
        regular(args.network_subnets_file, MAX_MANIFEST)
        subnets = json.loads(args.network_subnets_file.read_text(encoding="utf-8"))
        if not isinstance(subnets, dict) or not all(isinstance(k, str) and isinstance(v, str) for k, v in subnets.items()):
            fail("network subnet file must contain a JSON object of strings")
    data = args.data_dir.resolve()
    journal = data / "install-pending.json"
    marker = data / "bootstrap-install.json"
    if args.recover:
        if not journal.is_file() or journal.is_symlink():
            fail("no safe pending-install journal found")
        regular(journal, MAX_MANIFEST)
        pending = json.loads(journal.read_text(encoding="utf-8"))
        if (pending.get("version") != args.version
                or pending.get("manifestSha256") != args.manifest_sha256
                or pending.get("project") != args.project_name):
            fail("pending install does not match the selected version, digest and project")
        print(f"Pending version {args.version}, project {args.project_name}, directory {data}.")
        print(f"Inspect {data / 'bundles' / ('v' + args.version)} and the scoped Compose project.")
        print("Preserve state and credentials. Use the authenticated bundle helper status or an explicitly reviewed rollback.")
        print("No recovery actions were performed.")
        return

    # Validate local inputs and the selected local Docker daemon before any
    # manifest or image-bundle download, project inspection, or host writes.
    check_inputs(args)
    env = host_check(args.project_name)

    with tempfile.TemporaryDirectory(prefix="rusty-fossil-download-") as temporary:
        temp = Path(temporary)
        manifest_file = temp / "manifest.json"
        archive_file = temp / "bundle.tar.gz"
        name = f"rusty-fossil-release-manifest-v{args.version}.json"
        archive_name = f"rusty-fossil-compose-v{args.version}.tar.gz"
        base = f"{RELEASES}/{release_tag(args.version)}"
        fetch(f"{base}/{name}", args.manifest_file, manifest_file, MAX_MANIFEST)
        manifest = validate_manifest(manifest_file, args.version, args.manifest_sha256)
        if manifest["releaseStatus"] == "candidate_local_arm64" and not (args.manifest_file and args.allow_candidate):
            fail("local candidate requires offline files and explicit --allow-candidate")
        if manifest["releaseStatus"] != "qualified" and not args.allow_candidate:
            fail("release is unqualified; candidate use requires explicit --allow-candidate")
        fetch(f"{base}/{archive_name}", args.archive_file, archive_file, MAX_ARCHIVE)
        staged = extract(archive_file, temp, manifest)
        print(f"Verified release {args.version}, archive and pinned images.")
        print(f"Plan: {data}; Compose project {args.project_name}; state format {manifest['stateFormat']}.")
        if args.transport == "managed-fleet":
            print("Required inputs: Soyuz HTTPS origin, worker ID, fleet generation, private enrolled identity file.")
        else:
            print("Required inputs: Soyuz HTTPS origin, worker ID, private credential file.")
        if args.dry_run:
            local_candidate_check(staged, env, manifest)
            identity = install_identity(args, subnets)
            if not existing_installation(data, identity, staged):
                check_fresh_project(env, args.project_name, args.host_port)
                if subnets is not None:
                    command(["python3", str(staged / "network-preflight.py"), "--subnets",
                             json.dumps(subnets)], env)
            print("Dry-run passed. No installation or containers were started.")
            return
        local_candidate_check(staged, env, manifest)

        identity = install_identity(args, subnets)
        destination = data / "bundles" / ("v" + args.version)
        env["RUSTY_FOSSIL_HOST_PORT"] = str(args.host_port)
        if existing_installation(data, identity, staged):
            env.update(HOME=str(data / "installer-home"), RUSTY_FOSSIL_RELEASE_DATA_DIR=str(data))
            subprocess.run([str(destination / "fossil-release.sh"), "status"], env=env, check=True)
            verify_services(env, args.project_name)
            print("Existing installation checked without restarting services.")
            return
        check_fresh_project(env, args.project_name, args.host_port)
        if subnets is not None:
            command(["python3", str(staged / "network-preflight.py"), "--subnets", json.dumps(subnets)], env)
        data.mkdir(mode=0o700, parents=True, exist_ok=True)
        write_private_json(journal, identity)
        destination.parent.mkdir(mode=0o700)
        shutil.copytree(staged, destination)
        home = data / "installer-home"
        home.mkdir(mode=0o700)
        env.update(HOME=str(home), RUSTY_FOSSIL_RELEASE_DATA_DIR=str(data))
        helper = str(destination / "fossil-release.sh")
        # Fresh helper preflight reports the not-yet-created host configuration.
        subprocess.run([helper, "preflight"], env=env, check=False)
        options = ["--local-candidate"] if manifest["releaseStatus"] == "candidate_local_arm64" else []
        if args.allow_candidate:
            options.append("--allow-candidate")
        options += ["--transport", args.transport]
        if args.transport == "managed-fleet":
            options += ["--fleet-generation", str(args.fleet_generation)]
        else:
            options += ["--credential-file", str(args.credential_file)]
        if subnets is not None:
            options += ["--network-subnets", json.dumps(subnets)]
        subprocess.run([helper, "install", "--soyuz-endpoint", args.soyuz_endpoint,
                        "--worker-id", args.worker_id, *options],
                       env=env, check=True)
        persist_host_port(data, args.host_port)
        for attempt in range(15):
            if subprocess.run([helper, "status"], env=env, check=False).returncode == 0:
                break
            if attempt == 14:
                fail("services did not become ready; inspect the pending install")
            time.sleep(2)
        verify_services(env, args.project_name)
        write_private_json(marker, identity)
        journal.unlink()
        print("Installed with intake paused and execution disabled.")
        print(f"Status: {helper} status --data-dir {data}")
        print(f"Use HOME={home} and RUSTY_FOSSIL_COMPOSE_PROJECT_NAME={args.project_name} for helper recovery.")


if __name__ == "__main__":
    os.umask(0o077)
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, EOFError, tarfile.TarError, subprocess.CalledProcessError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        print("No automatic cleanup or rollback was attempted. If installation began, inspect --recover before retrying.", file=sys.stderr)
        sys.exit(2)
PYTHON
