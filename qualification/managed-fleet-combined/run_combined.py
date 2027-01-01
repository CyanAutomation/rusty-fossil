#!/usr/bin/env python3
"""Native ARM64 hosted-only combined managed-fleet qualification."""
import argparse
import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import socket
import sqlite3
import ssl
import stat
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
SOYUZ = "39d6a6b989f686f76efd04e839a1687ad1d4c84a"
RUNTIME = "cyanautomation/rusty-fossil@sha256:e6d66207473a2e05b5edeb4baa23934100cbd3f7bea08551576f332b14c39929"
WORKER = "docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597"
RUNTIME_CHILD = "sha256:e7d69210df2b5dd9fff76fea2c08d0fc9a526e274f5bd4864b4c033e1b0b197d"
WORKER_CHILD = "sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45"
COMMIT = "13af0760607eb9a898ea4951515df3c10b93d138"
SOURCE_COMMIT = "834e582517fdc7909e32077471791d3f6ce22dcf"
MIN_RUNNER_CPUS = 4
MIN_RUNNER_MEMORY_BYTES = 3 * 1024**3
MIN_RUNNER_FREE_BYTES = 8 * 1024**3
CONTROLLER_PORT = 39183
PROMPT = ("Read README.md and use the write tool once to replace its entire contents with exactly: "
          "# Pi fixture\n\nChanged by the real Pi tool call.\n . Do not change any other file.")
REQUEST = {
    "repoUrl": "https://github.com/CyanAutomation/rusty-fossil", "ref": "main",
    "taskPrompt": PROMPT, "taskMode": "patch", "publishMode": "none",
    "changedFilesAllowlist": ["README.md"], "maxDiffBytes": 4096,
    "validationCommands": ["fixture:readme-exact-v1"],
}
LABEL = "io.rusty-fossil.combined-instance"
LOCAL_DOCKER = "unix:///var/run/docker.sock"
PRIVATE_SIDECAR_PORT = 18443
PRIVATE_SIDECAR_STATE = ".local/share/rf-fleet-v1014-soyuz-private-combined-18443"


class GateError(RuntimeError):
    """A safe, non-secret diagnostic."""


def require(condition, message):
    if not condition:
        raise GateError(message)


def command(args, *, env=None, cwd=None, timeout=120, check=True, data=None):
    try:
        result = subprocess.run([str(a) for a in args], cwd=cwd, env=env, input=data,
                                text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                timeout=timeout, check=False)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise GateError("command unavailable or timed out: " + str(args[0])) from error
    if check and result.returncode:
        # Subprocess output can contain credentials or request bodies.
        raise GateError("command failed: " + str(args[0]) + " (exit " + str(result.returncode) + ")")
    return result


def docker(*args, **kwargs):
    return command(["docker", "--host", LOCAL_DOCKER, *args], **kwargs).stdout.strip()


def guard_host(environ, machine, system):
    require(environ.get("GITHUB_ACTIONS") == "true" and
            environ.get("RUNNER_ENVIRONMENT") == "github-hosted" and
            environ.get("RUNNER_ARCH") == "ARM64" and
            environ.get("RUNNER_OS") == "Linux" and
            machine == "aarch64" and system == "Linux",
            "execution requires a GitHub-hosted native ARM64 Linux runner")
    require(not any(environ.get(key) for key in ("DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_TLS_VERIFY",
                                                 "DOCKER_CERT_PATH")),
            "custom Docker endpoints are forbidden")


def platform_child(manifest):
    matches = [m.get("digest", "") for m in manifest.get("manifests", [])
               if m.get("platform", {}).get("os") == "linux"
               and m.get("platform", {}).get("architecture") == "arm64"
               and m.get("platform", {}).get("variant", "v8") == "v8"]
    require(len(matches) == 1 and re.fullmatch(r"sha256:[0-9a-f]{64}", matches[0]),
            "expected exactly one Linux ARM64 image manifest")
    return matches[0]


def require_frozen_children(runtime_manifest, worker_manifest):
    require(platform_child(runtime_manifest) == RUNTIME_CHILD,
            "unexpected ARM64 runtime manifest")
    require(platform_child(worker_manifest) == WORKER_CHILD,
            "unexpected ARM64 worker manifest")


def require_runner_resources(*, cpus, memory_bytes, docker_free_bytes, scratch_free_bytes):
    values = (cpus, memory_bytes, docker_free_bytes, scratch_free_bytes)
    require(all(type(value) is int and value > 0 for value in values),
            "runner resource inventory is invalid")
    require(cpus >= MIN_RUNNER_CPUS, "runner CPU capacity is below the qualification minimum")
    require(memory_bytes >= MIN_RUNNER_MEMORY_BYTES,
            "runner memory is below the qualification minimum")
    require(docker_free_bytes >= MIN_RUNNER_FREE_BYTES,
            "Docker storage free space is below the qualification minimum")
    require(scratch_free_bytes >= MIN_RUNNER_FREE_BYTES,
            "runner scratch free space is below the qualification minimum")
    return {"cpus": cpus, "memory_bytes": memory_bytes,
            "docker_free_bytes": docker_free_bytes, "scratch_free_bytes": scratch_free_bytes}


def private_network_matches(item, instance_id):
    labels = item.get("Labels") if isinstance(item, dict) else None
    return (isinstance(item, dict) and item.get("Driver") == "bridge"
            and item.get("Internal") is True and item.get("EnableIPv6") is False
            and isinstance(labels, dict) and labels.get(LABEL) == instance_id
            and item.get("Containers") == {})


def trusted_service_network_matches(item, network, gateway):
    host = item.get("HostConfig") if isinstance(item, dict) else None
    settings = item.get("NetworkSettings") if isinstance(item, dict) else None
    networks = settings.get("Networks") if isinstance(settings, dict) else None
    return (isinstance(host, dict) and host.get("NetworkMode") == network
            and host.get("PublishAllPorts") is not True
            and host.get("ExtraHosts") == ["soyuz-fixture.test:" + gateway]
            and isinstance(networks, dict) and set(networks) == {network})


def has_no_published_ports(item):
    host = item.get("HostConfig") if isinstance(item, dict) else None
    settings = item.get("NetworkSettings") if isinstance(item, dict) else None
    if not isinstance(host, dict) or not isinstance(settings, dict):
        return False
    configured = host.get("PortBindings")
    published = settings.get("Ports")
    return (host.get("PublishAllPorts") is not True
            and all(port_map is None or (isinstance(port_map, dict)
                                         and all(value is None or value == []
                                                 for value in port_map.values()))
                    for port_map in (configured, published)))


def private_service_address(item, network, subnet, gateway):
    settings = item.get("NetworkSettings") if isinstance(item, dict) else None
    networks = settings.get("Networks") if isinstance(settings, dict) else None
    require(isinstance(networks, dict) and set(networks) == {network},
            "controller readiness target is not attached only to the scoped network")
    attachment = networks.get(network)
    require(isinstance(attachment, dict), "controller readiness target attachment is invalid")
    try:
        address = ipaddress.ip_address(attachment.get("IPAddress", ""))
        gateway_address = ipaddress.ip_address(gateway)
    except ValueError as error:
        raise GateError("controller readiness target address is invalid") from error
    require(isinstance(subnet, ipaddress.IPv4Network) and address.version == 4
            and gateway_address.version == 4 and gateway_address in subnet
            and address in subnet and address != gateway_address
            and address != subnet.network_address and address != subnet.broadcast_address
            and address.is_private,
            "controller readiness target is outside the scoped private network")
    return str(address)


def check_replay(events, run_id):
    claims = [e for e in events if e["kind"] == "claim"]
    completions = [e for e in events if e["kind"] == "completed"]
    require(len(claims) == 2 and len(completions) == 2,
            "claim or callback replay count differs")
    require(all(e["run_id"] == run_id for e in events), "unexpected run identity")
    require(len({e["request_id"] for e in claims}) == 1, "claim identity changed")
    require(len({e["request_id"] for e in completions}) == 1, "callback identity changed")
    return len(claims), len(completions)


def check_redacted_replay(events):
    require(isinstance(events, list) and len(events) == 2,
            "redacted sidecar event kinds differ")
    observed = {}
    for event in events:
        require(isinstance(event, dict)
                and set(event) == {"kind", "attempts", "logicalRequests", "logicalRuns"}
                and event.get("kind") in {"claim", "completed"}
                and event["kind"] not in observed,
                "redacted sidecar event schema differs")
        counts = (event["attempts"], event["logicalRequests"], event["logicalRuns"])
        require(all(type(value) is int and value >= 0 for value in counts),
                "redacted sidecar event counts are invalid")
        observed[event["kind"]] = counts
    require(observed == {"claim": (2, 1, 1), "completed": (2, 1, 1)},
            "redacted sidecar replay did not preserve one logical request and run")
    return observed["claim"][0], observed["completed"][0]


def negative_control_attempt_count(evidence):
    require(isinstance(evidence, dict), "negative control evidence is invalid")
    controls = evidence.get("negative_controls")
    signed = evidence.get("signed_admission_controls", {})
    require(isinstance(controls, list) and all(isinstance(item, str) for item in controls),
            "negative control list is invalid")
    require(isinstance(signed, dict)
            and all(type(value) is int and value >= 0 for value in signed.values()),
            "signed admission control counts are invalid")
    return len(controls) + sum(signed.values())


def valid_workspace_identity(value):
    return isinstance(value, str) and re.fullmatch(
        r"wsp_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", value) is not None


def launch_workspace_identity(path):
    # Read the trusted, durable launch rather than deriving an allowlist from
    # the container being audited.
    with sqlite3.connect(path.as_uri() + "?mode=ro", uri=True) as db:
        rows = db.execute("SELECT workspace_identity FROM container_launches").fetchall()
    require(len(rows) == 1 and valid_workspace_identity(rows[0][0]),
            "missing or ambiguous workspace identity")
    return rows[0][0]


def worker_mounts_match(item, workspace_root, gateway_ca, identity):
    if not valid_workspace_identity(identity):
        return False
    expected = [
        (str(workspace_root / identity), "/workspace", True),
        (str(workspace_root / identity / ".git"), "/workspace/.git", False),
        (str(workspace_root / (identity + ".task-prompt")), "/run/fossil/task-prompt.txt", False),
        (str(workspace_root / (identity + ".gateway-token")), "/run/fossil/gateway-token", False),
        (str(gateway_ca), "/run/fossil/gateway-ca.pem", False),
    ]
    host = item.get("HostConfig")
    mounts = item.get("Mounts")
    if not isinstance(host, dict) or not isinstance(mounts, list):
        return False
    binds = host.get("Binds")
    expected_binds = [src + ":" + dst + (":rw" if rw else ":ro") for src, dst, rw in expected]
    if (not isinstance(binds, list) or not all(isinstance(b, str) for b in binds)
            or len(binds) != len(expected_binds) or set(binds) != set(expected_binds)
            or host.get("Mounts") or host.get("VolumesFrom")):
        return False
    tmpfs = host.get("Tmpfs")
    if not isinstance(tmpfs, dict) or set(tmpfs) != {"/tmp"}:
        return False
    observed = []
    tmpfs_seen = False
    for mount in mounts:
        if not isinstance(mount, dict):
            return False
        if mount.get("Type") == "tmpfs":
            # Docker may include the configured /tmp tmpfs in Mounts.
            if (tmpfs_seen or mount.get("Destination") != "/tmp"
                    or mount.get("Source") or mount.get("RW") is not True):
                return False
            tmpfs_seen = True
        elif mount.get("Type") == "bind":
            observed.append((mount.get("Source"), mount.get("Destination"), mount.get("RW")))
        else:
            return False
    return len(observed) == len(expected) and all(entry in observed for entry in expected)


def verify_db(path, run_id):
    with sqlite3.connect(path.as_uri() + "?mode=ro", uri=True) as db:
        launches = db.execute("SELECT run_id, state, outcome_class FROM container_launches").fetchall()
        records = db.execute("SELECT run_id, callback_delivery FROM run_records").fetchall()
        slots = db.execute("SELECT COUNT(*) FROM execution_slot").fetchone()[0]
        pending = db.execute("SELECT COUNT(*) FROM callback_outbox WHERE delivery_state != 'delivered'").fetchone()[0]
    require(launches == [(run_id, "cleanup_completed", "pi_completed")], "launch was not unique and cleaned")
    require(len(records) == 1 and records[0][0] == run_id and records[0][1] == "delivered",
            "local completion was not delivered")
    require(slots == 0 and pending == 0, "local slot or callback remains")
    return {"launches": 1, "slots_remaining": slots, "undelivered_callbacks": pending}


def wait_for(description, fn, seconds=90):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        result = fn()
        if result:
            return result
        time.sleep(1)
    raise GateError("timed out waiting for " + description)


def free_port(host="127.0.0.1"):
    with socket.socket() as sock:
        sock.bind((host, 0))
        return sock.getsockname()[1]


def private_file(path, value, mode=0o600):
    # Never follow or overwrite an existing evidence or credential file.
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode)
    with os.fdopen(fd, "w") as output:
        os.fchmod(output.fileno(), mode)
        output.write(value)


def freeze_gateway_ca(path):
    # The supervisor requires a regular, non-writable CA file for worker mounts.
    require(not path.is_symlink() and path.is_file(), "invalid gateway CA file")
    path.chmod(0o444)


def launch_requires_review(path):
    try:
        with sqlite3.connect(path.as_uri() + "?mode=ro", uri=True) as db:
            return bool(db.execute(
                "SELECT COUNT(*) FROM container_launches WHERE state = 'manual_review_required'"
            ).fetchone()[0])
    except sqlite3.Error:
        return False


def certs(directory, gateway):
    ca, key, leaf = (directory / n for n in ("ca.pem", "tls.key", "server.pem"))
    ca_key = directory / "ca.key"
    command(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
             "-keyout", ca_key, "-out", ca, "-subj", "/CN=rf-combined-local-ca",
             "-addext", "basicConstraints=critical,CA:TRUE",
             "-addext", "keyUsage=critical,keyCertSign,cRLSign",
             "-addext", "subjectKeyIdentifier=hash"])
    ca_key.chmod(0o600)
    command(["openssl", "req", "-newkey", "rsa:2048", "-nodes", "-keyout", key,
             "-out", directory / "tls.csr", "-subj", "/CN=localhost"])
    key.chmod(0o600)
    ext = directory / "tls.ext"
    private_file(ext, "basicConstraints=critical,CA:FALSE\n"
                 "keyUsage=critical,digitalSignature,keyEncipherment\n"
                 "extendedKeyUsage=serverAuth\n"
                 "subjectAltName=DNS:localhost,DNS:soyuz-fixture.test,IP:127.0.0.1,IP:" + gateway + "\n"
                 "subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid,issuer\n")
    command(["openssl", "x509", "-req", "-in", directory / "tls.csr", "-CA", ca,
             "-CAkey", ca_key, "-CAcreateserial", "-out", leaf, "-days", "1",
             "-sha256", "-extfile", ext])
    command(["openssl", "verify", "-x509_strict", "-CAfile", ca, "-purpose", "sslserver", leaf])
    ca_key.unlink()
    return ca, key, leaf


class ConnectHostHTTPSConnection(http.client.HTTPSConnection):
    """Connect to a scoped local address while keeping the exact fixture TLS host."""

    def __init__(self, host, connect_host, **kwargs):
        self.connect_host = connect_host
        super().__init__(host, **kwargs)

    def connect(self):
        self.sock = socket.create_connection((self.connect_host, self.port), self.timeout,
                                             self.source_address)
        if self._tunnel_host:
            self._tunnel()
        self.sock = self._context.wrap_socket(self.sock, server_hostname=self.host)


class ConnectHostHTTPSHandler(urllib.request.HTTPSHandler):
    def __init__(self, context, connect_host):
        super().__init__(context=context)
        self.connect_host = connect_host

    def https_open(self, request):
        return self.do_open(
            lambda host, **kwargs: ConnectHostHTTPSConnection(
                host, self.connect_host, **kwargs),
            request,
            context=self._context,
        )


def control(origin, ca, token, path, body=None, *, authorized=True, connect_host=None):
    context = ssl.create_default_context(cafile=str(ca))
    headers = {"Content-Type": "application/json"}
    if authorized:
        headers["x-rf-fixture-control"] = token
    req = urllib.request.Request(origin + path, data=None if body is None else json.dumps(body).encode(),
                                 headers=headers, method="GET" if body is None else "POST")
    https_handler = (ConnectHostHTTPSHandler(context, connect_host) if connect_host else
                     urllib.request.HTTPSHandler(context=context))
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), https_handler)
    with opener.open(req, timeout=10) as response:
        return json.load(response)


class TcpRelay:
    """Forward traffic between two explicitly scoped private endpoints."""

    def __init__(self, bind_host, bind_port, target_host, target_port):
        self.bind_host = bind_host
        self.bind_port = bind_port
        self.target_host = target_host
        self.target_port = target_port
        self.stop_event = threading.Event()
        self.listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.listener.bind((bind_host, bind_port))
        self.listener.listen(8)
        self.listener.settimeout(0.5)
        self.port = self.listener.getsockname()[1]
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.thread.start()

    @staticmethod
    def _copy(source, destination):
        try:
            while True:
                data = source.recv(65536)
                if not data:
                    break
                destination.sendall(data)
        except OSError:
            pass
        finally:
            try:
                destination.shutdown(socket.SHUT_WR)
            except OSError:
                pass

    def _connection(self, client):
        upstream = None
        try:
            client.settimeout(15)
            upstream = socket.create_connection((self.target_host, self.target_port), timeout=5)
            upstream.settimeout(15)
            reverse = threading.Thread(target=self._copy, args=(upstream, client), daemon=True)
            reverse.start()
            self._copy(client, upstream)
            reverse.join(timeout=15)
        except OSError:
            pass
        finally:
            for connection in (client, upstream):
                if connection is not None:
                    try:
                        connection.close()
                    except OSError:
                        pass

    def _serve(self):
        while not self.stop_event.is_set():
            try:
                client, _ = self.listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self._connection, args=(client,), daemon=True).start()

    def close(self):
        self.stop_event.set()
        self.listener.close()
        self.thread.join(timeout=2)


class LoopbackProxy(TcpRelay):
    """Forward localhost-only control traffic to a fixture's private bridge listener."""

    def __init__(self, gateway, target_port):
        super().__init__("127.0.0.1", 0, gateway, target_port)


# Only these fixed labels may be derived from service logs. Never retain a
# message, request body, credential, path, or arbitrary error string.
LOG_MARKERS = {
    "managed assignment claim failed": "claim_failed",
    "managed assignment failed local contract validation": "assignment_invalid",
    "managed assignment is durably held": "assignment_held",
    "managed assignment response could not be durably persisted": "claim_persist_failed",
    "Managed assignment reached a local lifecycle disposition": "assignment_disposition",
    "Docker start request returned an error": "docker_start_failed",
    "execution stopped after Soyuz became unavailable": "soyuz_unavailable",
    "optional supervisor heartbeat could not be persisted": "heartbeat_persist_failed",
}
DISPOSITION_REASONS = {
    "managed_fleet_fixture_scope_mismatch", "soyuz_run_lookup_failed",
    "supervisor_launch_failed", "supervisor_launch_accepted", "execution_gate_verification_failed",
    "managed_assignment_provenance_hash_failed", "execution_descriptor_persist_failed",
    "intake_slot_reservation_failed", "managed_claim_intent_persist_failed",
    "start_authorization_persist_failed", "execution_slot_reservation_failed",
    "soyuz_start_and_reconciliation_failed", "canonical_run_terminal",
}


def classify_logs(raw):
    counts = {label: raw.count(marker) for marker, label in LOG_MARKERS.items() if marker in raw}
    for reason in DISPOSITION_REASONS:
        count = len(re.findall(r"\bdisposition_reason[=:]\s*\"?" + re.escape(reason) + r"\b", raw))
        if count:
            counts[reason] = count
    return counts


def remove_scratch(root):
    # Workspace preparation deliberately makes some directories read-only.
    # Restore access only to directories owned by this process, without
    # following links or changing any path outside the unique scratch tree.
    root = Path(root)
    require(root.is_dir() and not root.is_symlink(), "invalid scratch directory")
    root.chmod(root.stat().st_mode | 0o700)
    for parent, dirs, _ in os.walk(root, topdown=True, followlinks=False):
        for name in dirs:
            child = Path(parent) / name
            info = child.lstat()
            if not child.is_symlink() and child.is_dir() and info.st_uid == os.geteuid():
                child.chmod(info.st_mode | 0o700)
    shutil.rmtree(root)


def safe_states(rows, allowed):
    counts = {}
    for value, count in rows:
        label = value if value in allowed else "other"
        counts[label] = counts.get(label, 0) + count
    return counts


def create_source(repo, env):
    shutil.copy(ROOT / "worker/pi/test/fixture/README.md", repo / "README.md")
    git_env = dict(env, GIT_AUTHOR_NAME="Rusty Fossil Test",
                   GIT_AUTHOR_EMAIL="fixture@example.invalid", GIT_COMMITTER_NAME="Rusty Fossil Test",
                   GIT_COMMITTER_EMAIL="fixture@example.invalid",
                   GIT_AUTHOR_DATE="2001-01-01T00:00:00Z", GIT_COMMITTER_DATE="2001-01-01T00:00:00Z")
    for args in (["init", "--quiet", "--initial-branch=main"], ["add", "README.md"],
                 ["-c", "core.hooksPath=/dev/null", "commit", "--quiet", "-m", "Pi pilot fixture"]):
        command(["git", "-C", repo, *args], env=git_env)
    require(command(["git", "-C", repo, "rev-parse", "HEAD"]).stdout.strip() == COMMIT,
            "fixture repository commit differs")


class Fixture:
    def __init__(self, scratch, source, *, private_sidecar=False):
        self.tmp = scratch
        self.source = source
        self.private_sidecar = private_sidecar
        self.id = secrets.token_hex(16)
        self.project = "rf-combined-" + self.id
        self.soyuz_network = self.project + "_soyuz_internal"
        self.soyuz_network_owned = False
        self.soyuz_subnet = None
        self.gateway = None
        self.proxy = None
        self.controller_proxy = None
        self.sidecar_relay = None
        self.control_connect_host = None
        self.names = []
        self.compose_owned = False
        self.services_owned = False
        self.worker = None
        self.log = None
        self.env = os.environ.copy()
        # Do not let credentials, proxies or user Docker settings reach the fixture.
        self.env = {"PATH": self.env["PATH"], "HOME": str(scratch / "home"),
                    "CI": "true", "WRANGLER_SEND_METRICS": "false",
                    "CLOUDFLARE_SEND_METRICS": "false", "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_CONFIG_GLOBAL": "/dev/null", "DOCKER_HOST": LOCAL_DOCKER}
        self.cargo_env = dict(
            self.env,
            CARGO_HOME=os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
            RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
        )
        (scratch / "home").mkdir(mode=0o700)
        self.evidence = {"profile": "hosted-native-arm64", "runtime": RUNTIME, "worker": WORKER,
                         "soyuz_revision": SOYUZ, "production_activation": False}

    def compose(self, *args, **kwargs):
        return docker("compose", "--project-name", self.project, "--project-directory", ROOT,
                      "-f", ROOT / "docker-compose.pi-pilot-test.yml", *args, env=self.env, **kwargs)

    def preflight(self):
        info = json.loads(docker("info", "--format", "{{json .}}"))
        require(info.get("Architecture") in ("aarch64", "arm64") and info.get("OSType") == "linux",
                "native ARM64 Linux Docker Engine required")
        require(not any("rootless" in str(x) for x in info.get("SecurityOptions", [])),
                "rootful Docker Engine required")
        docker_root = Path(info.get("DockerRootDir", ""))
        require(docker_root.is_dir(), "Docker storage root is unavailable")
        resources = require_runner_resources(
            cpus=info.get("NCPU"), memory_bytes=info.get("MemTotal"),
            docker_free_bytes=shutil.disk_usage(docker_root).free,
            scratch_free_bytes=shutil.disk_usage(self.tmp).free,
        )
        require(not docker("ps", "-aq"), "runner contains existing containers")
        networks = set(docker("network", "ls", "--format", "{{.Name}}").splitlines())
        require(networks <= {"bridge", "host", "none"}, "runner contains non-default Docker networks")
        require(command(["git", "-C", self.source, "rev-parse", "HEAD"]).stdout.strip() == SOYUZ,
                "unexpected Soyuz revision")
        require(not command(["git", "-C", self.source, "status", "--porcelain",
                             "--untracked-files=no"]).stdout.strip(), "Soyuz source is modified")
        require((self.source / "node_modules/.bin/wrangler").is_file(), "locked Wrangler not installed")
        require(int(command(["node", "-p", 'process.versions.node.split(".")[0]']).stdout) >= 26,
                "Node 26 required")
        cargo = command(["cargo", "--version"], env=self.cargo_env).stdout.strip()
        command(["rustc", "--version"], env=self.cargo_env)
        self.evidence["docker_version"] = info.get("ServerVersion")
        self.evidence["cargo_version"] = cargo
        self.evidence["runtime_source_commit"] = SOURCE_COMMIT
        self.evidence["runner_resources"] = resources
        manifests = {}
        image_ids = {}
        for image in (RUNTIME, WORKER):
            manifests[image] = json.loads(docker("manifest", "inspect", image, timeout=180))
            child = platform_child(manifests[image])
            docker("pull", "--platform", "linux/arm64", image, timeout=600)
            inspected = json.loads(docker("image", "inspect", image))[0]
            require(inspected["Os"] == "linux" and inspected["Architecture"] == "arm64",
                    "pulled image is not native ARM64")
            require(re.fullmatch(r"sha256:[0-9a-f]{64}", inspected.get("Id", "")) is not None,
                    "pulled image identity is invalid")
            image_ids[image] = inspected["Id"]
            self.evidence["runtime_child" if image == RUNTIME else "worker_child"] = child
        require_frozen_children(manifests[RUNTIME], manifests[WORKER])
        self.runtime_image_id = image_ids[RUNTIME]
        self.worker_image_id = image_ids[WORKER]
        self.evidence["runtime_image_id"] = self.runtime_image_id
        self.evidence["worker_image_id"] = self.worker_image_id

    def start_soyuz(self):
        docker("network", "create", "--driver", "bridge", "--internal",
               "--label", LABEL + "=" + self.id, self.soyuz_network)
        self.soyuz_network_owned = True
        network = json.loads(docker("network", "inspect", self.soyuz_network))[0]
        require(private_network_matches(network, self.id),
                "scoped Soyuz fixture network is not private and empty")
        configs = network.get("IPAM", {}).get("Config", [])
        gateways = [item.get("Gateway") for item in configs
                    if isinstance(item, dict) and item.get("Gateway")]
        subnets = [ipaddress.ip_network(item.get("Subnet", ""), strict=True)
                   for item in configs if isinstance(item, dict) and item.get("Subnet")]
        require(len(gateways) == 1 and len(subnets) == 1,
                "scoped Soyuz fixture gateway or subnet is ambiguous")
        gateway = ipaddress.ip_address(gateways[0])
        self.soyuz_subnet = subnets[0]
        require(gateway.version == 4 and isinstance(self.soyuz_subnet, ipaddress.IPv4Network)
                and gateway in self.soyuz_subnet and gateway.is_private
                and not gateway.is_loopback and not gateway.is_link_local,
                "scoped Soyuz fixture gateway is invalid")
        self.gateway = str(gateway)
        if self.private_sidecar:
            self.start_private_sidecar()
            return
        ca, key, leaf = certs(self.tmp, self.gateway)
        self.ca = ca
        soyuz = self.tmp / "soyuz"
        command(["git", "clone", "--quiet", "--shared", "--no-checkout", self.source, soyuz])
        command(["git", "-C", soyuz, "checkout", "--quiet", "--detach", SOYUZ])
        (soyuz / "node_modules").symlink_to(self.source / "node_modules", target_is_directory=True)
        shutil.copy(HERE.parent / "fleet-conformance/worker.fixture.ts.in", soyuz / "src/rf-loopback-fixture.ts")
        shutil.copy(HERE.parent / "fleet-conformance/private-registry-readback.mjs",
                    soyuz / "src/private-registry-readback.mjs")
        shutil.copy(HERE.parent / "fleet-conformance/private-registry-readback.d.mts",
                    soyuz / "src/private-registry-readback.d.mts")
        shutil.copy(HERE / "combined-worker.ts.in", soyuz / "src/rf-combined.ts")
        self.control_token = secrets.token_hex(32)
        private_file(soyuz / ".dev.vars", "RF_FIXTURE_CONTROL=" + self.control_token + "\n")
        config = json.loads((HERE.parent / "fleet-conformance/wrangler.rf-private.jsonc").read_text())
        config["name"] = self.project
        config["main"] = "src/rf-combined.ts"
        config["vars"]["RUN_QUEUE_NAME"] = self.project
        config["vars"]["RF_FIXTURE_HOSTNAME"] = "soyuz-fixture.test"
        config["vars"]["FLEET_GLOBAL_CONCURRENCY_CAP"] = "1"
        config["d1_databases"][0]["database_name"] = self.project
        config["queues"]["producers"][0]["queue"] = self.project
        config["queues"]["consumers"][0]["queue"] = self.project
        private_file(soyuz / "wrangler.rf.jsonc", json.dumps(config))
        wrangler = self.source / "node_modules/.bin/wrangler"
        common = ["--local", "--config", "wrangler.rf.jsonc", "--persist-to", self.tmp / "d1"]
        command([wrangler, "d1", "migrations", "apply", "DB", *common],
                env=self.env, cwd=soyuz, timeout=180)
        command([wrangler, "d1", "execute", "DB", "--file", HERE / "fault-state.sql", *common],
                env=self.env, cwd=soyuz, timeout=180)
        self.fixture_port = free_port(self.gateway)
        self.service_origin = "https://soyuz-fixture.test:" + str(self.fixture_port)
        self.log = open(self.tmp / "wrangler.log", "w", opener=lambda p, f: os.open(p, f, 0o600))
        self.worker = subprocess.Popen([str(wrangler), "dev", *map(str, common), "--ip", self.gateway,
                                        "--port", str(self.fixture_port), "--local-protocol", "https",
                                        "--https-key-path", str(key), "--https-cert-path", str(leaf),
                                        "--infer-origin-from-routes=false",
                                        "--show-interactive-dev-session=false"],
                                       cwd=soyuz, env=self.env, stdout=self.log, stderr=self.log,
                                       start_new_session=True)
        self.proxy = LoopbackProxy(self.gateway, self.fixture_port)
        self.origin = "https://localhost:" + str(self.proxy.port)
        def healthy():
            require(self.worker.poll() is None, "local Soyuz exited")
            try:
                self.api("/__rf/combined/status")
                return True
            except (OSError, urllib.error.URLError):
                return False
        wait_for("local HTTPS fixture", healthy, 90)
        self.evidence["fixture_route"] = {
            "driver": "bridge", "internal": True,
            "trusted_service_host": "soyuz-fixture.test",
            "host_control_listener": "loopback_proxy_to_private_gateway",
            "controller_readiness_binding": "127.0.0.1",
        }

    def start_private_sidecar(self):
        script = HERE.parent / "fleet-conformance/private-combined-fixture.sh"
        command(["bash", script, "prepare", self.source], env=self.env, cwd=ROOT, timeout=1800)
        self.private_sidecar_state = Path(self.env["HOME"]) / PRIVATE_SIDECAR_STATE
        self.ca = self.private_sidecar_state / "ca.pem"
        variables = self.private_sidecar_state / "soyuz/.dev.vars"
        fd = os.open(variables, os.O_RDONLY | os.O_NOFOLLOW)
        with os.fdopen(fd, "r", encoding="ascii") as token_file:
            info = os.fstat(token_file.fileno())
            require(stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid()
                    and stat.S_IMODE(info.st_mode) == 0o600,
                    "private sidecar control token file ownership or mode differs")
            token_data = token_file.read(128)
        match = re.fullmatch(r"RF_FIXTURE_CONTROL=([0-9a-f]{64})\n", token_data)
        require(match is not None, "private sidecar control token file schema differs")
        self.control_token = match.group(1)
        self.fixture_port = PRIVATE_SIDECAR_PORT
        self.service_origin = f"https://soyuz-fixture.test:{PRIVATE_SIDECAR_PORT}"
        self.origin = self.service_origin
        self.control_connect_host = "127.0.0.1"
        self.log = open(self.tmp / "private-sidecar.log", "w",
                        opener=lambda p, f: os.open(p, f, 0o600))
        self.worker = subprocess.Popen(["bash", script, "serve"], cwd=ROOT, env=self.env,
                                       stdout=self.log, stderr=self.log, start_new_session=True)

        def healthy():
            require(self.worker.poll() is None, "private combined sidecar exited")
            try:
                self.api("/__rf/combined/status")
                return True
            except (OSError, urllib.error.URLError):
                return False

        wait_for("loopback private combined sidecar", healthy, 120)
        self.sidecar_relay = TcpRelay(self.gateway, PRIVATE_SIDECAR_PORT,
                                      "127.0.0.1", PRIVATE_SIDECAR_PORT)
        network = json.loads(docker("network", "inspect", self.soyuz_network))[0]
        require(private_network_matches(network, self.id),
                "private sidecar bridge changed before service startup")
        self.evidence["fixture_route"] = {
            "driver": "private_sidecar_with_scoped_bridge_relay",
            "sidecar_entrypoint": "src/rf-private-combined-fixture.ts",
            "sidecar_listener": "127.0.0.1:18443",
            "source_lock_verified": True,
            "controller_origin": "https://soyuz-fixture.test:18443",
            "controller_relay_bind": "isolated_bridge_gateway:18443",
            "controller_relay_target": "127.0.0.1:18443",
            "private_network_internal": True,
            "host_port_publication": False,
        }

    def api(self, path, body=None, authorized=True):
        if path.startswith("/__rf/receipt/"):
            route = "receipt"
        elif path.startswith("/__rf/combined/result/"):
            route = "result"
        elif path.startswith("/__rf/registry/"):
            route = "registry"
        elif path.startswith("/__rf/operator/"):
            route = "operator"
        else:
            route = path
        self.evidence["last_control_route"] = route
        return control(self.origin, self.ca, self.control_token, path, body,
                       authorized=authorized, connect_host=self.control_connect_host)

    def registry_readback(self, expected_assignments):
        snapshot = self.api("/__rf/registry/lab_arm_1")
        require(type(snapshot) is dict and set(snapshot) == {"schemaVersion", "node"}
                and snapshot["schemaVersion"] == 1,
                "private fixture registry readback schema mismatch")
        node = snapshot["node"]
        required = {"nodeId", "generation", "state", "fingerprint", "capacity", "enrollment",
                    "lastHeartbeatAt", "reportedActive", "remoteAssignments"}
        require(type(node) is dict and set(node) == required,
                "private fixture registry node schema mismatch")
        require(node["nodeId"] == "lab_arm_1" and node["generation"] == 1
                and node["state"] == "enabled" and node["fingerprint"] == self.fingerprint
                and node["capacity"] == 1,
                "private fixture registry identity or capacity mismatch")
        require(node["enrollment"] == {"status": "not_pending", "expiresAt": None},
                "private fixture enrollment is unexpectedly pending or expired")
        require(type(node["remoteAssignments"]) is int
                and node["remoteAssignments"] == expected_assignments,
                "private fixture remote assignment count mismatch")
        return node["remoteAssignments"]

    def signed_controls(self, mode):
        identity = self.state / "fleet-identity/lab_arm_1-1.pk8"
        env = dict(self.cargo_env, RF_FIXTURE_ORIGIN=self.origin,
                   RF_FIXTURE_CA=str(self.ca), RF_FIXTURE_IDENTITY=str(identity))
        result = command([
            "cargo", "run", "--quiet", "--locked", "--manifest-path", ROOT / "Cargo.toml",
            "-p", "fossil-soyuz", "--example", "combined_claim_controls",
            "--features", "conformance-test", "--", mode,
        ], env=env, cwd=ROOT, timeout=600)
        lines = [line for line in result.stdout.splitlines() if line.strip()]
        require(bool(lines), "signed admission control returned no evidence")
        try:
            evidence = json.loads(lines[-1])
        except json.JSONDecodeError as error:
            raise GateError("signed admission control returned invalid evidence") from error
        expected = {
            "pending": {"signed_pending_admission_denied": 1,
                        "signed_stale_generation_denied": 1},
            "invalid": {"signed_invalid_claim_denied": 1,
                        "signed_tampered_claim_denied": 1},
            "busy": {"signed_busy_slot_denied": 1},
        }.get(mode)
        require(expected is not None, "signed admission control mode is invalid")
        require(evidence == expected, "signed admission control evidence differs")
        self.evidence.setdefault("signed_admission_controls", {}).update(evidence)

    def prepare_broker(self):
        self.state = self.tmp / "state"
        self.ipc = self.tmp / "ipc"
        self.workspace = self.tmp / "workspaces"
        self.repo = self.tmp / "source"
        self.keys = self.tmp / "keys"
        for path in (self.state, self.ipc, self.workspace, self.repo, self.keys, self.state / "fleet-identity"):
            path.mkdir(mode=0o700)
        create_source(self.repo, self.env)
        private_file(self.keys / "ipc", secrets.token_hex(32))
        gateway_keys = self.keys / "gateway"
        gateway_keys.mkdir(mode=0o700)
        for name in ("auth-token", "signing-key"):
            private_file(self.keys / name, secrets.token_hex(32))
            private_file(gateway_keys / name, (self.keys / name).read_text(), 0o444)
        command(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                 "-keyout", gateway_keys / "tls-key.pem", "-out", gateway_keys / "ca.pem",
                 "-subj", "/CN=fossil-gateway", "-addext", "subjectAltName=DNS:fossil-gateway"])
        (gateway_keys / "tls-key.pem").chmod(0o444)
        freeze_gateway_ca(gateway_keys / "ca.pem")
        private_file(self.tmp / "expected-readme", "# Pi fixture\n\nChanged by the real Pi tool call.\n", 0o444)
        self.env.update({
            "PI_PILOT_SECRET_DIR": str(gateway_keys),
            "FOSSIL_PI_PILOT_GATEWAY_IMAGE": self.project + "-gateway:fixture",
            "FOSSIL_PI_PILOT_MOCK_IMAGE": self.project + "-mock:fixture",
            "FOSSIL_PI_PILOT_EXPECTED_README_FILE": str(self.tmp / "expected-readme"),
            "PI_PILOT_TEST_MAX_REQUESTS": "32", "PI_PILOT_MOCK_MODE": "write",
        })
        for image in (self.env["FOSSIL_PI_PILOT_GATEWAY_IMAGE"], self.env["FOSSIL_PI_PILOT_MOCK_IMAGE"]):
            require(command(["docker", "--host", LOCAL_DOCKER, "image", "inspect", image],
                            check=False).returncode != 0, "fixture image tag already exists")
        self.compose_owned = True
        self.compose("build", timeout=1800)
        self.compose("up", "-d", "--wait", "--wait-timeout", "120", "--no-build", timeout=180)

    def mount(self, path, readonly=False):
        return ["--mount", "type=bind,src=" + str(path) + ",dst=" + str(path) +
                (",readonly" if readonly else "")]

    def base(self, role):
        return ["create", "--name", self.project + "-" + role, "--label", LABEL + "=" + self.id,
                "--network", self.soyuz_network, "--add-host", "soyuz-fixture.test:" + self.gateway,
                "--read-only", "--tmpfs", "/tmp:rw,nosuid,nodev,size=16m",
                "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
                "--user", str(os.getuid()) + ":" + str(os.getgid())]

    @staticmethod
    def env_args(values):
        result = []
        for key, value in values.items():
            result.extend(["--env", key + "=" + str(value)])
        return result

    def enroll(self):
        self.services_owned = True
        result = docker("run", "--rm", "--network", self.soyuz_network,
                        "--label", LABEL + "=" + self.id,
                        "--add-host", "soyuz-fixture.test:" + self.gateway,
                        "--read-only", "--cap-drop", "ALL",
                        "--security-opt", "no-new-privileges", "--user",
                        str(os.getuid()) + ":" + str(os.getgid()),
                        *self.mount(self.state / "fleet-identity"), *self.mount(self.ca, True), RUNTIME,
                        "enroll", "--origin", self.service_origin, "--worker-id", "lab_arm_1",
                        "--directory", self.state / "fleet-identity", "--generation", "1",
                        "--fixture-ca-file", self.ca, timeout=90)
        match = re.search(r"Compare this public key in Soyuz Fleet before approval: ([0-9a-f]{64})", result)
        require(match and "Enrollment state: pending" in result, "enrollment was not pending")
        self.fingerprint = hashlib.sha256(bytes.fromhex(match.group(1))).hexdigest()
        network = json.loads(docker("network", "inspect", self.soyuz_network))[0]
        require(private_network_matches(network, self.id),
                "enrollment left an unexpected fixture network attachment")

    def create_services(self):
        identity = self.state / "fleet-identity/lab_arm_1-1.pk8"
        common = {
            "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED": "true",
            "RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE": "true",
            "SOYUZ_API_ORIGIN": self.service_origin, "SOYUZ_WORKER_ID": "lab_arm_1",
            "SOYUZ_FLEET_GENERATION": "1", "SOYUZ_FLEET_IDENTITY_FILE": identity,
            "SOYUZ_FLEET_FIXTURE_CA_FILE": self.ca,
        }
        controller = dict(common, RUSTY_FOSSIL_ENV="production", RUSTY_FOSSIL_QUEUE_INTAKE="paused",
                          RUSTY_FOSSIL_BIND="0.0.0.0:" + str(CONTROLLER_PORT), RUSTY_FOSSIL_STATE_DIR=self.state,
                          RUSTY_FOSSIL_SUPERVISOR_SOCKET=self.ipc / "supervisor.sock",
                          RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE=self.keys / "ipc")
        supervisor = dict(common, FOSSIL_SUPERVISOR_EXECUTION_MODE="synthetic",
                          FOSSIL_SUPERVISOR_SCENARIO="success", FOSSIL_SUPERVISOR_IMAGE=WORKER,
                          FOSSIL_SUPERVISOR_SOCKET=self.ipc / "supervisor.sock",
                          FOSSIL_SUPERVISOR_STATE_DB=self.state / "fossil.sqlite3",
                          FOSSIL_SUPERVISOR_IPC_TOKEN_FILE=self.keys / "ipc",
                          FOSSIL_SUPERVISOR_PI_WORKSPACE_ROOT=self.workspace,
                          FOSSIL_SUPERVISOR_PI_FIXTURE_SOURCE=self.repo,
                          FOSSIL_SUPERVISOR_PI_WORKER_NETWORK=self.project + "_pi_worker_internal",
                          FOSSIL_SUPERVISOR_GATEWAY_CA_FILE=self.keys / "gateway/ca.pem",
                          FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE=self.keys / "signing-key",
                          FOSSIL_SUPERVISOR_GATEWAY_AUTH_TOKEN_FILE=self.keys / "auth-token",
                          FOSSIL_SUPERVISOR_TEST_INSTANCE_ID=self.id)
        shared = [*self.mount(self.state), *self.mount(self.ipc), *self.mount(self.ca, True),
                  *self.mount(self.keys / "ipc", True)]
        sock = Path("/var/run/docker.sock")
        require(sock.is_socket(), "local Docker Unix socket missing")
        self.services_owned = True
        for role, env, extra, entry in (
            ("supervisor", supervisor, ["--group-add", str(sock.stat().st_gid),
                *self.mount(sock), *self.mount(self.workspace), *self.mount(self.repo, True),
                *self.mount(self.keys / "gateway/ca.pem", True), *self.mount(self.keys / "signing-key", True),
                *self.mount(self.keys / "auth-token", True)], ["--entrypoint", "/usr/local/bin/fossil-supervisord"]),
            ("controller", controller, [], []),
        ):
            name = self.project + "-" + role
            docker(*self.base(role), *shared, *extra, *self.env_args(env), *entry, RUNTIME)
            self.names.append(name)
            docker("start", name)
            item = json.loads(docker("container", "inspect", name))[0]
            require(item.get("Image") == self.runtime_image_id,
                    "trusted service image identity differs from frozen runtime")
            require(trusted_service_network_matches(item, self.soyuz_network, self.gateway),
                    "trusted service network attachment or fixture route differs")
            if role == "controller":
                require(has_no_published_ports(item),
                        "controller unexpectedly published a host port")
                target = private_service_address(item, self.soyuz_network,
                                                 self.soyuz_subnet, self.gateway)
                self.controller_proxy = LoopbackProxy(target, CONTROLLER_PORT)
            else:
                require(has_no_published_ports(item),
                        "supervisor published an unexpected host port")
            if role == "supervisor":
                wait_for("supervisor IPC socket", lambda: (self.ipc / "supervisor.sock").is_socket(), 60)
        self.controller = self.project + "-controller"
        require(self.controller_proxy is not None, "controller readiness proxy was not created")
        self.ready_url = "http://127.0.0.1:" + str(self.controller_proxy.port) + "/ready"
        wait_for("controller readiness", self.ready, 120)

    def ready(self):
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        try:
            with opener.open(self.ready_url, timeout=3) as response:
                data = json.load(response)
            return (data.get("ready") is True and data.get("queueIntakeActive") is False
                    and data.get("runtimeCoordinatorActive") is True
                    and data.get("supervisorIpcConfigured") is True
                    and data.get("productionCodingExecutionReady") is False)
        except (OSError, urllib.error.URLError):
            return False

    def negative_controls(self):
        try:
            self.api("/__rf/combined/status", authorized=False)
        except urllib.error.HTTPError as error:
            require(error.code == 403, "unauthorized fixture control returned unexpected status")
        else:
            raise GateError("unauthorized fixture control was accepted")
        try:
            self.api("/__rf/registry/lab_arm_1", authorized=False)
        except urllib.error.HTTPError as error:
            require(error.code == 403, "unauthorized registry readback returned unexpected status")
        else:
            raise GateError("unauthorized registry readback was accepted")
        try:
            control(self.origin, self.ca, "", "/v1/worker/fleet/heartbeat", {"active": 0},
                    authorized=False, connect_host=self.control_connect_host)
        except urllib.error.HTTPError as error:
            require(error.code == 401, "unsigned heartbeat returned unexpected status")
        else:
            raise GateError("unsigned heartbeat was accepted")
        forged = urllib.request.Request(
            self.origin + "/v1/worker/fleet/heartbeat",
            data=json.dumps({"active": 0}).encode(),
            headers={
                "Content-Type": "application/json",
                "x-soyuz-worker-id": "lab_arm_1",
                "x-fleet-generation": "1",
                "x-fleet-time": str(int(time.time() * 1000)),
                "x-fleet-nonce": secrets.token_hex(16),
                "x-fleet-signature": "0" * 128,
            },
            method="POST",
        )
        context = ssl.create_default_context(cafile=str(self.ca))
        https_handler = (ConnectHostHTTPSHandler(context, self.control_connect_host)
                         if self.control_connect_host else
                         urllib.request.HTTPSHandler(context=context))
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), https_handler)
        try:
            with opener.open(forged, timeout=10) as response:
                forged_status = response.status
        except urllib.error.HTTPError as error:
            forged_status = error.code
        require(forged_status == 401, "forged signed worker request was accepted")
        port = int(self.origin.rsplit(":", 1)[1])
        for context, hostname in ((ssl.create_default_context(), "localhost"),
                                  (ssl.create_default_context(cafile=str(self.ca)), "wrong.test")):
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=5) as connection:
                    with context.wrap_socket(connection, server_hostname=hostname):
                        pass
            except ssl.SSLCertVerificationError:
                continue
            raise GateError("invalid TLS trust or hostname was accepted")
        self.evidence["negative_controls"] = ["unauthorized_control", "unauthorized_registry_readback",
                                               "unsigned_heartbeat", "forged_signature",
                                               "wrong_ca", "wrong_hostname"]

    def start_audit(self):
        self.audit = {"creates": 0, "starts": 0, "valid": False}
        args = ["docker", "--host", LOCAL_DOCKER, "events", "--since", str(int(time.time()) - 1),
                "--filter", "type=container", "--filter",
                "label=io.rusty-fossil.test-pilot-instance=" + self.id, "--format", "{{json .}}"]
        self.events = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                       text=True, start_new_session=True)
        def audit():
            try:
                for line in self.events.stdout:
                    event = json.loads(line)
                    action = event.get("Action")
                    if action == "create":
                        self.audit["creates"] += 1
                    elif action == "start":
                        self.audit["starts"] += 1
                        identifier = event["Actor"]["ID"]
                        item = json.loads(docker("container", "inspect", identifier, timeout=10))[0]
                        host = item["HostConfig"]
                        identity = launch_workspace_identity(self.state / "fossil.sqlite3")
                        self.audit["valid"] = (
                            item["Image"] == self.worker_image_id
                            and set(item["NetworkSettings"]["Networks"]) ==
                                {self.project + "_pi_worker_internal"}
                            and host["ReadonlyRootfs"] is True and host["Privileged"] is False
                            and "ALL" in (host.get("CapDrop") or [])
                            and any("no-new-privileges" in opt for opt in (host.get("SecurityOpt") or []))
                            and host["Memory"] > 0 and host["PidsLimit"] > 0
                            and worker_mounts_match(item, self.workspace, self.keys / "gateway/ca.pem", identity)
                            and item["Config"]["User"] == "65532:65532")
            except (ValueError, KeyError, GateError, OSError, sqlite3.Error):
                self.audit["valid"] = False
        self.audit_thread = threading.Thread(target=audit, daemon=True)
        self.audit_thread.start()

    def exercise(self):
        self.negative_controls()
        self.evidence["lifecycle_checkpoint"] = "negative_controls_passed"
        action = "/__rf/operator/lab_arm_1"
        self.api(action, {"action": "approve", "expectedFingerprint": self.fingerprint,
                          "capacity": 1, "capabilities": ["task:patch"]})
        self.evidence["lifecycle_checkpoint"] = "node_approved"
        self.api(action, {"action": "enable", "expectedFingerprint": self.fingerprint})
        self.evidence["lifecycle_checkpoint"] = "node_enabled"
        readback_counts = [self.registry_readback(0)]
        self.evidence["lifecycle_checkpoint"] = "initial_registry_readback"
        if not self.private_sidecar:
            self.signed_controls("invalid")
        self.start_audit()
        submitted = self.api("/__rf/submit", REQUEST)
        run_id = submitted.get("data", {}).get("id", "")
        require(re.fullmatch(r"[0-9a-f-]{36}", run_id), "missing run identity")
        self.evidence["lifecycle_checkpoint"] = "synthetic_run_submitted"
        wait_for("local queue receipt", lambda: self.api("/__rf/receipt/" + run_id)["received"], 120)
        self.evidence["lifecycle_checkpoint"] = "queue_receipt_confirmed"
        def held_claim():
            events = self.api("/__rf/combined/status")["events"]
            return any(e["kind"] == "claim" for e in events)
        wait_for("committed claim with lost response", held_claim, 240)
        self.evidence["lifecycle_checkpoint"] = "claim_committed_response_lost"
        readback_counts.append(self.registry_readback(1))
        docker("stop", "--time", "20", self.controller, timeout=40)
        self.evidence["lifecycle_checkpoint"] = "controller_stopped_during_held_claim"
        if not self.private_sidecar:
            self.signed_controls("busy")
        self.api("/__rf/combined/release", {})
        self.evidence["lifecycle_checkpoint"] = "claim_response_released"
        docker("start", self.controller)
        wait_for("restarted controller readiness", self.ready, 120)
        self.evidence["lifecycle_checkpoint"] = "controller_restarted"
        def completed():
            require(not launch_requires_review(self.state / "fossil.sqlite3"),
                    "supervisor marked the launch for manual review")
            status = self.api("/__rf/combined/status")
            events = status["events"]
            completed_attempts = sum(
                e.get("attempts", 1) for e in events if e["kind"] == "completed")
            return status if completed_attempts >= 2 else None
        status = wait_for("trusted completion replay", completed, 420)
        self.evidence["lifecycle_checkpoint"] = "completion_replay_observed"
        if self.private_sidecar:
            claims, completions = check_redacted_replay(status["events"])
            completion_lost = status["control"]["completionResponseLost"]
        else:
            claims, completions = check_replay(status["events"], run_id)
            completion_lost = status["control"]["completion_lost"]
        require(completion_lost is True or completion_lost == 1,
                "completion loss was not injected")
        def terminal():
            result = self.api("/__rf/combined/result/" + run_id)
            counts = {e["type"]: e["count"] for e in result["events"]}
            run_status = result.get("runStatus") if self.private_sidecar else \
                (result.get("run") or {}).get("status")
            return result if run_status == "completed" and \
                counts.get("run.completed") == 1 else None
        result = wait_for("single terminal event", terminal, 120)
        self.evidence["lifecycle_checkpoint"] = "single_terminal_event_observed"
        readback_counts.append(self.registry_readback(0))
        counts = {e["type"]: e["count"] for e in result["events"]}
        require(counts.get("run.claimed") == 1 and counts.get("run.started") == 1,
                "duplicate or missing lifecycle events")
        publication_count = result.get("publicationCount") if self.private_sidecar else \
            result.get("publications")
        require(publication_count == 0, "publication was created")
        if not self.private_sidecar:
            require(result["nodes"] == [{"node_id": "lab_arm_1", "generation": 1,
                                          "state": "enabled", "capacity": 1}],
                    "unexpected node or capacity")
        db_evidence = wait_for("local slot release and callback delivery",
                              lambda: self.local_complete(run_id), 120)
        wait_for("worker audit", lambda: self.audit["valid"], 30)
        require(self.audit == {"creates": 1, "starts": 1, "valid": True},
                "worker count, network or security policy mismatch")
        self.evidence.update(db_evidence)
        self.evidence["lifecycle_checkpoint"] = "cleanup_and_worker_audit_verified"
        self.evidence.update({"claim_attempts": claims, "completion_attempts": completions,
                              "registry_remote_assignment_counts": readback_counts,
                              "registry_fingerprint_match": True,
                              "registry_generation": 1,
                              "registry_state": "enabled",
                              "registry_capacity": 1,
                              "lifecycle_events": {k: counts[k] for k in
                                  ("run.claimed", "run.started", "run.completed")},
                              "worker_audit": dict(self.audit), "publications": 0,
                              "negative_control_attempts": negative_control_attempt_count(self.evidence),
                              "controller_restarted": True})
        if self.private_sidecar:
            self.evidence["sidecar_signed_negative_controls"] = {
                "forged_signature_denied": True,
                "valid_signed_enrollment_claim_and_completion": True,
                "manual_pending_invalid_busy_claim_vectors": "covered by existing combined entrypoint qualification",
            }

    def capture_diagnostics(self):
        """Capture bounded, allowlisted state before scoped teardown."""
        diagnostics = {}
        for role in ("controller", "supervisor"):
            name = self.project + "-" + role
            try:
                item = json.loads(docker("container", "inspect", name))[0]
                if item["Config"]["Labels"].get(LABEL) != self.id:
                    continue
                # Docker places container stderr on stderr.
                result = command(["docker", "--host", LOCAL_DOCKER, "logs", "--tail", "300", name],
                                 check=False)
                diagnostics[role] = {"running": bool(item["State"]["Running"]),
                                     "exit_code": int(item["State"]["ExitCode"]),
                                     "markers": classify_logs(result.stdout + result.stderr)}
            except (GateError, ValueError, KeyError, IndexError):
                diagnostics[role] = {"unavailable": True}
        try:
            with sqlite3.connect((self.state / "fossil.sqlite3").as_uri() + "?mode=ro", uri=True) as db:
                diagnostics["claim_outbox"] = safe_states(
                    db.execute("SELECT state, COUNT(*) FROM managed_claim_outbox GROUP BY state"),
                    {"pending", "empty", "assigned", "held"})
                diagnostics["runs"] = safe_states(
                    db.execute("SELECT lifecycle_state, COUNT(*) FROM run_records GROUP BY lifecycle_state"),
                    {"queue_observed", "message_validated", "canonical_run_checked", "claim_intent_persisted",
                     "claim_authorized", "start_intent_persisted", "start_authorization_persisted",
                     "execution_active", "cancellation_requested", "execution_terminal"})
                diagnostics["launches"] = safe_states(
                    db.execute("SELECT state, COUNT(*) FROM container_launches GROUP BY state"),
                    {"launch_intent_persisted", "create_requested", "container_created", "start_requested",
                     "container_running", "stop_requested", "container_exited", "cleanup_pending",
                     "cleanup_completed", "manual_review_required"})
                diagnostics["callbacks"] = safe_states(
                    db.execute("SELECT delivery_state, COUNT(*) FROM callback_outbox GROUP BY delivery_state"),
                    {"pending", "delivered", "blocked"})
                diagnostics["occupied_slots"] = db.execute("SELECT COUNT(*) FROM execution_slot").fetchone()[0]
        except (sqlite3.Error, OSError, AttributeError):
            diagnostics["database_unavailable"] = True
        try:
            status = self.api("/__rf/combined/status")
            diagnostics["signed_requests"] = {
                kind: sum(event.get("attempts", 1) for event in status["events"]
                          if event.get("kind") == kind)
                for kind in ("claim", "completed")}
            if self.private_sidecar:
                diagnostics["faults"] = {
                    "claim_held": bool(status["control"]["claimHeld"]),
                    "completion_response_lost": bool(status["control"]["completionResponseLost"]),
                }
            else:
                diagnostics["faults"] = {key: int(status["control"][key]) for key in
                                         ("hold_claim", "completion_lost")}
        except (OSError, ValueError, KeyError, TypeError):
            diagnostics["fixture_unavailable"] = True
        if hasattr(self, "audit"):
            diagnostics["worker_audit"] = dict(self.audit)
        self.evidence["diagnostics"] = diagnostics

    def local_complete(self, run_id):
        try:
            return verify_db(self.state / "fossil.sqlite3", run_id)
        except (GateError, sqlite3.Error):
            return None

    def cleanup(self):
        failures = []
        def attempt(fn):
            try:
                fn()
            except (GateError, OSError, ValueError):
                failures.append(True)
        if getattr(self, "events", None):
            self.events.terminate()
            try:
                self.events.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.events.kill()
                self.events.wait()
            self.audit_thread.join(timeout=10)
        def remove_services():
            ids = docker("ps", "-aq", "--filter", "label=" + LABEL + "=" + self.id).splitlines()
            for identifier in ids:
                item = json.loads(docker("container", "inspect", identifier))[0]
                require(item["Config"]["Labels"].get(LABEL) == self.id, "container ownership mismatch")
                docker("rm", "-f", identifier)
        if self.services_owned:
            attempt(remove_services)
        def remove_worker():
            ids = docker("ps", "-aq", "--filter",
                         "label=io.rusty-fossil.test-pilot-instance=" + self.id).splitlines()
            for identifier in ids:
                item = json.loads(docker("container", "inspect", identifier))[0]
                require(item["Config"]["Labels"].get("io.rusty-fossil.test-pilot-instance") == self.id,
                        "worker ownership mismatch")
                docker("rm", "-f", identifier)
        if self.services_owned:
            attempt(remove_worker)
        if self.compose_owned:
            attempt(lambda: self.compose("down", "--timeout", "15", timeout=120))
            for key in ("FOSSIL_PI_PILOT_GATEWAY_IMAGE", "FOSSIL_PI_PILOT_MOCK_IMAGE"):
                tag = self.env[key]
                def remove_tag(tag=tag):
                    present = command(["docker", "--host", LOCAL_DOCKER, "image", "inspect", tag],
                                      check=False).returncode == 0
                    if present:
                        docker("image", "rm", tag)
                attempt(remove_tag)
        if self.worker is not None and self.worker.poll() is None:
            os.killpg(self.worker.pid, signal.SIGTERM)
            try:
                self.worker.wait(timeout=15)
            except subprocess.TimeoutExpired:
                os.killpg(self.worker.pid, signal.SIGKILL)
                self.worker.wait()
        for proxy in (self.proxy, self.controller_proxy):
            if proxy is not None:
                proxy.close()
        if self.sidecar_relay is not None:
            self.sidecar_relay.close()
        if self.log:
            self.log.close()
        if self.compose_owned:
            def verify_cleanup():
                require(not docker("ps", "-aq", "--filter", "label=" + LABEL + "=" + self.id),
                        "owned services remain")
                require(not docker("ps", "-aq", "--filter",
                                   "label=io.rusty-fossil.test-pilot-instance=" + self.id),
                        "owned worker remains")
                require(not docker("network", "ls", "-q", "--filter",
                                   "label=com.docker.compose.project=" + self.project),
                        "owned networks remain")
                require(not docker("ps", "-aq", "--filter",
                                   "label=com.docker.compose.project=" + self.project),
                        "owned compose services remain")
            attempt(verify_cleanup)
        if self.soyuz_network_owned:
            def remove_private_network():
                inspected = command(["docker", "--host", LOCAL_DOCKER, "network", "inspect",
                                     self.soyuz_network], check=False)
                if inspected.returncode:
                    return
                item = json.loads(inspected.stdout)[0]
                require(item.get("Labels", {}).get(LABEL) == self.id
                        and item.get("Internal") is True and item.get("Driver") == "bridge"
                        and item.get("Containers") == {},
                        "scoped Soyuz network changed or still has attachments")
                docker("network", "rm", self.soyuz_network)
            attempt(remove_private_network)
            def verify_private_network_removed():
                listed = docker("network", "ls", "-q", "--filter", "label=" + LABEL + "=" + self.id)
                require(not listed, "scoped Soyuz network remains")
            attempt(verify_private_network_removed)
        return not failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run-hosted", action="store_true", required=True)
    parser.add_argument("--soyuz-source", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--private-sidecar", action="store_true",
                        help="run the pinned new loopback sidecar entrypoint")
    args = parser.parse_args()
    if args.evidence.exists() or args.evidence.with_suffix(args.evidence.suffix + ".sha256").exists():
        parser.error("evidence output must be new")
    started = time.time()
    evidence = {"profile": "hosted-native-arm64", "production_activation": False, "passed": False}
    fixture = None
    scratch = None
    stage = "host guard"
    try:
        guard_host(os.environ, os.uname().machine, os.uname().sysname)
        scratch = Path(tempfile.mkdtemp(prefix="rf-combined-", dir=os.environ.get("RUNNER_TEMP"))).resolve()
        fixture = Fixture(scratch, args.soyuz_source.resolve(), private_sidecar=args.private_sidecar)
        stage = "preflight"
        fixture.preflight()
        stage = "local HTTPS fixture"
        fixture.start_soyuz()
        stage = "mock broker"
        fixture.prepare_broker()
        stage = "pending enrollment"
        fixture.enroll()
        if not fixture.private_sidecar:
            fixture.signed_controls("pending")
        stage = "standalone services"
        fixture.create_services()
        stage = "signed lifecycle and replay"
        fixture.exercise()
        evidence["passed"] = True
    except (GateError, OSError, ValueError, sqlite3.Error) as error:
        evidence["failure_stage"] = stage
        evidence["failure"] = str(error) if isinstance(error, GateError) else type(error).__name__
        if fixture and fixture.evidence.get("lifecycle_checkpoint"):
            evidence["failure_checkpoint"] = fixture.evidence["lifecycle_checkpoint"]
        if fixture and fixture.evidence.get("last_control_route"):
            evidence["failure_route"] = fixture.evidence["last_control_route"]
        if isinstance(error, urllib.error.HTTPError):
            evidence["failure_http_status"] = error.code
        elif isinstance(error, urllib.error.URLError):
            evidence["failure_transport_type"] = type(error.reason).__name__
        if fixture and fixture.services_owned:
            try:
                fixture.capture_diagnostics()
            except (GateError, OSError, ValueError, KeyError, sqlite3.Error):
                fixture.evidence["diagnostics_unavailable"] = True
    finally:
        if fixture:
            evidence.update(fixture.evidence)
            try:
                evidence["scoped_cleanup"] = fixture.cleanup()
            except (GateError, OSError, ValueError):
                evidence["scoped_cleanup"] = False
            if not evidence["scoped_cleanup"]:
                evidence["passed"] = False
        if scratch and evidence.get("scoped_cleanup", True):
            try:
                remove_scratch(scratch)
                evidence["temporary_files_removed"] = True
            except OSError as error:
                evidence["temporary_files_removed"] = False
                evidence["cleanup_errno"] = error.errno
                evidence["passed"] = False
        evidence["elapsed_seconds"] = round(time.time() - started, 2)
        evidence["exit_code"] = 0 if evidence["passed"] else 1
        args.evidence.parent.mkdir(parents=True, exist_ok=True)
        private_file(args.evidence, json.dumps(evidence, indent=2, sort_keys=True) + "\n")
        private_file(args.evidence.with_suffix(args.evidence.suffix + ".sha256"),
                     hashlib.sha256(args.evidence.read_bytes()).hexdigest() + "\n")
    print(json.dumps(evidence, sort_keys=True))
    return evidence["exit_code"]


if __name__ == "__main__":
    sys.exit(main())
