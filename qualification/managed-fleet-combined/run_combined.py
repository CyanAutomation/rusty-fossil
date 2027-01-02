#!/usr/bin/env python3
"""Native ARM64 hosted-only combined managed-fleet qualification."""
import argparse
import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import pwd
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
CURL_PROBE_IMAGE = "quay.io/curl/curl@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c"
CURL_PROBE_CHILD = "sha256:6ab52666d9ec2bf44b2606df38f6fc07004004211c1bb2fa337665ae84582564"
CURL_PROBE_VERSION = "8.24.0"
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
sys.path.insert(0, str(HERE.parent / "fleet-conformance"))
from private_reverse_transport import PeerRestrictedRelay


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


def credential_free_tls_probe_script(gateway, source_address, mode="positive"):
    """Build a tokenless curl check that distinguishes TLS from HTTP or route denial."""
    try:
        address = ipaddress.ip_address(gateway)
        source = ipaddress.ip_address(source_address)
    except ValueError as error:
        raise GateError("private transport probe gateway is invalid") from error
    require(address.version == 4 and address.is_private and not address.is_unspecified
            and not address.is_loopback
            and not address.is_link_local and not address.is_multicast,
            "private transport probe gateway is invalid")
    require(source.version == 4 and source.is_private and not source.is_unspecified
            and not source.is_loopback and not source.is_link_local
            and not source.is_multicast,
            "private transport probe source address is invalid")
    if mode in ("positive", "wrong-token", "unsigned-heartbeat"):
        url_host = "soyuz-fixture.test"
        ca_argument = "--cacert /run/fixture-ca.pem"
        pin_argument = "--pinnedpubkey /run/fixture-server-pubkey.pem"
        if mode == "positive":
            route = "/health"
            request = ""
            status = 403
            marker = "credential_free_tls_http_403"
        elif mode == "wrong-token":
            route = "/__rf/combined/status"
            request = "-H 'x-rf-fixture-control: " + "0" * 64 + "'"
            status = 403
            marker = "credential_free_wrong_token_denied"
        else:
            route = "/v1/worker/fleet/heartbeat"
            request = "-H 'content-type: application/json' --data '{\"active\":0}'"
            status = 401
            marker = "credential_free_unsigned_heartbeat_denied"
        expected = f"{status} 0 {address} {source}"
        result = (
            "out=$(curl --noproxy '*' --silent --show-error --max-time 8 "
            "--output /dev/null --write-out '%{http_code} %{ssl_verify_result} %{remote_ip} %{local_ip}' "
            f"--resolve {url_host}:18443:{address} {ca_argument} {pin_argument} {request} "
            f"https://{url_host}:18443{route}); "
            f"test \"$out\" = '{expected}'"
        )
    elif mode == "wrong-ca":
        url_host = "soyuz-fixture.test"
        ca_argument = "--cacert /etc/ssl/certs/ca-certificates.crt"
        pin_argument = "--pinnedpubkey /run/fixture-server-pubkey.pem"
        expected = f"60 {address} {source}"
        result = (
            "set +e; out=$(curl --noproxy '*' --silent --show-error --max-time 8 "
            "--output /dev/null --write-out '%{exitcode} %{remote_ip} %{local_ip}' "
            f"--resolve {url_host}:18443:{address} {ca_argument} {pin_argument} "
            f"https://{url_host}:18443/health); rc=$?; set -e; "
            f"if [ \"$rc\" -ne 60 ]; then exit 1; fi; test \"$out\" = '{expected}'"
        )
        marker = "credential_free_wrong_ca_denied"
    elif mode == "wrong-hostname":
        url_host = "wrong-fixture.test"
        ca_argument = "--cacert /run/fixture-ca.pem"
        pin_argument = "--pinnedpubkey /run/fixture-server-pubkey.pem"
        expected = f"60 {address} {source}"
        result = (
            "set +e; out=$(curl --noproxy '*' --silent --show-error --max-time 8 "
            "--output /dev/null --write-out '%{exitcode} %{remote_ip} %{local_ip}' "
            f"--resolve {url_host}:18443:{address} {ca_argument} {pin_argument} "
            f"https://{url_host}:18443/health); rc=$?; set -e; "
            f"if [ \"$rc\" -ne 60 ]; then exit 1; fi; test \"$out\" = '{expected}'"
        )
        marker = "credential_free_wrong_hostname_denied"
    elif mode == "wrong-spki":
        url_host = "soyuz-fixture.test"
        ca_argument = "--cacert /run/fixture-ca.pem"
        pin_argument = "--pinnedpubkey /run/wrong-fixture-server-pubkey.pem"
        expected = f"90 {address} {source}"
        result = (
            "set +e; out=$(curl --noproxy '*' --silent --show-error --max-time 8 "
            "--output /dev/null --write-out '%{exitcode} %{remote_ip} %{local_ip}' "
            f"--resolve {url_host}:18443:{address} {ca_argument} {pin_argument} "
            f"https://{url_host}:18443/health); rc=$?; set -e; "
            f"if [ \"$rc\" -ne 90 ]; then exit 1; fi; test \"$out\" = '{expected}'"
        )
        marker = "credential_free_wrong_spki_denied"
    else:
        raise GateError("private transport TLS probe mode is invalid")
    return (
        "set -eu; test \"$(id -u)\" -ne 0; "
        "test -r /etc/ssl/certs/ca-certificates.crt; "
        + result + f"; printf '{marker} 1\\n'"
    )


def require_curl_probe_version(version_output):
    first_line = version_output.splitlines()[0] if version_output.splitlines() else ""
    match = re.match(r"^curl ([0-9]+)\.([0-9]+)\.([0-9]+)(?:\s|$)", first_line)
    require(match is not None, "curl probe version output is invalid")
    version = tuple(int(part) for part in match.groups())
    require(version >= (7, 75, 0), "curl probe lacks %{exitcode} write-out support")
    require(version == tuple(int(part) for part in CURL_PROBE_VERSION.split(".")),
            "curl probe image version differs from the qualified immutable image")
    return first_line.split()[1]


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


def fixture_network_matches(item, instance_id, *, internal):
    labels = item.get("Labels") if isinstance(item, dict) else None
    return (isinstance(item, dict) and item.get("Driver") == "bridge"
            and item.get("Internal") is internal and item.get("EnableIPv6") is False
            and isinstance(labels, dict) and labels.get(LABEL) == instance_id
            and isinstance(item.get("Containers"), dict))


def trusted_service_network_matches(item, networks, gateway):
    host = item.get("HostConfig") if isinstance(item, dict) else None
    settings = item.get("NetworkSettings") if isinstance(item, dict) else None
    expected = ((networks,) if isinstance(networks, str) else tuple(networks or ()))
    configured = settings.get("Networks") if isinstance(settings, dict) else None
    return (bool(expected) and isinstance(host, dict)
            and host.get("NetworkMode") == expected[0]
            and host.get("PublishAllPorts") is not True
            and host.get("ExtraHosts") == ["soyuz-fixture.test:" + gateway]
            and isinstance(configured, dict) and set(configured) == set(expected))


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


def private_service_address(item, network, subnet, gateway, role="controller", *,
                            expected_networks=None):
    settings = item.get("NetworkSettings") if isinstance(item, dict) else None
    networks = settings.get("Networks") if isinstance(settings, dict) else None
    expected = set(expected_networks) if expected_networks is not None else {network}
    require(isinstance(networks, dict) and set(networks) == expected and network in expected,
            role + " readiness target is not attached only to the scoped network")
    attachment = networks.get(network)
    require(isinstance(attachment, dict), role + " readiness target attachment is invalid")
    try:
        address = ipaddress.ip_address(attachment.get("IPAddress", ""))
        gateway_address = ipaddress.ip_address(gateway)
    except ValueError as error:
        raise GateError(role + " readiness target address is invalid") from error
    require(isinstance(subnet, ipaddress.IPv4Network) and address.version == 4
            and gateway_address.version == 4 and gateway_address in subnet
            and address in subnet and address != gateway_address
            and address != subnet.network_address and address != subnet.broadcast_address
            and address.is_private,
            role + " readiness target is outside the scoped private network")
    return str(address)


def private_service_reserved_address(item, network, subnet, gateway, role="trusted service", *,
                                     expected_networks=None):
    settings = item.get("NetworkSettings") if isinstance(item, dict) else None
    networks = settings.get("Networks") if isinstance(settings, dict) else None
    expected = set(expected_networks) if expected_networks is not None else {network}
    require(isinstance(networks, dict) and set(networks) == expected and network in expected,
            role + " reservation is not attached only to the scoped network")
    attachment = networks.get(network)
    require(isinstance(attachment, dict), role + " reservation attachment is invalid")
    ipam = attachment.get("IPAMConfig")
    require(isinstance(ipam, dict), role + " reserved IPAM configuration is missing")
    try:
        address = ipaddress.ip_address(ipam.get("IPv4Address", ""))
        gateway_address = ipaddress.ip_address(gateway)
    except ValueError as error:
        raise GateError(role + " reserved IPAM address is invalid") from error
    if attachment.get("IPAddress"):
        try:
            assigned = ipaddress.ip_address(attachment["IPAddress"])
        except ValueError as error:
            raise GateError(role + " assigned network address is invalid") from error
        require(assigned == address,
                role + " assigned address differs from its reserved IPAM address")
    require(isinstance(subnet, ipaddress.IPv4Network) and address.version == 4
            and gateway_address.version == 4 and gateway_address in subnet
            and address in subnet and address != gateway_address
            and address != subnet.network_address and address != subnet.broadcast_address
            and address.is_private,
            role + " reserved IPAM address is outside the scoped private network")
    return str(address)


def private_service_addresses(subnet, gateway, roles):
    require(isinstance(subnet, ipaddress.IPv4Network) and subnet.is_private
            and not subnet.is_loopback and not subnet.is_link_local and not subnet.is_multicast,
            "trusted service reservation subnet is invalid")
    require(isinstance(roles, (tuple, list)) and roles and
            all(isinstance(role, str) and re.fullmatch(r"[a-z][a-z0-9_-]{0,31}", role)
                for role in roles) and len(set(roles)) == len(roles),
            "trusted service reservation roles are invalid")
    try:
        gateway_address = ipaddress.ip_address(gateway)
    except ValueError as error:
        raise GateError("trusted service reservation gateway is invalid") from error
    require(gateway_address.version == 4 and gateway_address in subnet
            and gateway_address.is_private and not gateway_address.is_loopback
            and not gateway_address.is_link_local and not gateway_address.is_multicast,
            "trusted service reservation gateway is outside the subnet")
    candidates = []
    for offset in range(1, min(258, subnet.num_addresses)):
        address = ipaddress.IPv4Address(int(subnet.broadcast_address) - offset)
        if address not in subnet or address == gateway_address:
            continue
        candidates.append(str(address))
        if len(candidates) == len(roles):
            break
    require(len(candidates) == len(roles),
            "not enough distinct private service addresses are available")
    return dict(zip(roles, candidates))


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


def tcp_listener_addresses(port):
    result = command(["ss", "-ltnH"])
    suffix = ":" + str(port)
    return [line.split()[3] for line in result.stdout.splitlines()
            if len(line.split()) >= 4 and line.split()[3].endswith(suffix)]


def private_file(path, value, mode=0o600):
    # Never follow or overwrite an existing evidence or credential file.
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode)
    with os.fdopen(fd, "w") as output:
        os.fchmod(output.fileno(), mode)
        output.write(value)


def unused_private_transport_subnet(occupied):
    occupied = tuple(occupied)
    if any(not isinstance(network, ipaddress.IPv4Network) for network in occupied):
        raise GateError("transport subnet inventory must contain IPv4 networks")
    for pool in (ipaddress.ip_network("10.240.0.0/16"),
                 ipaddress.ip_network("172.20.0.0/14")):
        count = pool.num_addresses // 256
        first = secrets.randbelow(count)
        for offset in range(count):
            candidate = ipaddress.ip_network(
                (int(pool.network_address) + ((first + offset) % count) * 256, 24))
            if not any(candidate.overlaps(network) for network in occupied):
                return candidate
    raise GateError("no non-overlapping private /24 is available for the test bridge")


def docker_network_subnets(network):
    ipam = network.get("IPAM", {})
    if ipam is None:
        return ()
    if not isinstance(ipam, dict):
        raise GateError("Docker network IPAM inventory is invalid")
    configs = ipam.get("Config") or []
    if not isinstance(configs, list):
        raise GateError("Docker network IPAM inventory is invalid")
    subnets = []
    for config in configs:
        if isinstance(config, dict) and config.get("Subnet"):
            try:
                subnets.append(ipaddress.ip_network(config["Subnet"], strict=True))
            except ValueError as error:
                raise GateError("Docker route inventory contains an invalid subnet") from error
    return tuple(subnets)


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
        if self.thread.is_alive():
            raise OSError("transport positive sentinel did not stop")


class LoopbackProxy(TcpRelay):
    """Forward localhost-only control traffic to a fixture's private bridge listener."""

    def __init__(self, gateway, target_port):
        super().__init__("127.0.0.1", 0, gateway, target_port)


class ProbeSentinel:
    """Short-lived, exact-address HTTP positive control for a network path."""

    def __init__(self, bind_address):
        self.listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.listener.bind((bind_address, 0))
        self.listener.listen(8)
        self.listener.settimeout(0.25)
        self.bind_address, self.port = self.listener.getsockname()
        self.stop_event = threading.Event()
        self.accepted = 0
        self.lock = threading.Lock()
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.thread.start()

    def _serve(self):
        response = (b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n"
                    b"Connection: close\r\n\r\nOK")
        while not self.stop_event.is_set():
            try:
                connection, _ = self.listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with connection:
                try:
                    connection.settimeout(2)
                    connection.recv(1024)
                    connection.sendall(response)
                    with self.lock:
                        self.accepted += 1
                except OSError:
                    pass

    def close(self):
        self.stop_event.set()
        try:
            self.listener.close()
        except OSError:
            pass
        self.thread.join(timeout=2)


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
    def __init__(self, scratch, source, *, private_sidecar=False, private_transport=False):
        self.tmp = scratch
        self.source = source
        self.private_sidecar = private_sidecar
        self.private_transport = private_transport
        self.id = secrets.token_hex(16)
        self.project = "rf-combined-" + self.id
        self.soyuz_network = self.project + "_soyuz_internal"
        self.soyuz_network_owned = False
        self.fixture_networks_owned = []
        self.fixture_network_profiles = {}
        self.controller_internal_network = None
        self.controller_internal_subnet = None
        self.controller_internal_gateway = None
        self.supervisor_egress_network = None
        self.soyuz_subnet = None
        self.supervisor_subnet = None
        self.gateway = None
        self.supervisor_gateway = None
        self.proxy = None
        self.controller_proxy = None
        self.sidecar_relays = {}
        self.private_sshd = None
        self.private_ssh_client = None
        self.private_ssh_client_args = None
        self.private_ssh_state = None
        self.private_sshd_port = None
        self.private_tunnel_port = None
        self.controller_address = None
        self.supervisor_address = None
        self.trusted_service_addresses = {}
        self.transport_networks = []
        self.transport_sentinels = []
        self.transport_probe_binary = None
        self.fixture_server_pubkey = None
        self.fixture_wrong_server_pubkey = None
        self.fixture_server_fingerprint = None
        self.transport_comparators = {}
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
        if self.private_transport:
            manifest = json.loads(docker(
                "buildx", "imagetools", "inspect", "--raw", CURL_PROBE_IMAGE, timeout=180))
            child = platform_child(manifest)
            require(child == CURL_PROBE_CHILD,
                    "curl probe image ARM64 child differs from the qualified digest")
            smoke = command([
                "docker", "--host", LOCAL_DOCKER, "run", "--pull=never",
                "--platform", "linux/arm64", "--rm",
                "--network", "none", "--read-only", "--cap-drop", "ALL",
                "--security-opt", "no-new-privileges", "--user", "65532:65532",
                "--entrypoint", "/bin/sh", CURL_PROBE_IMAGE, "-c",
                "set -eu; test \"$(uname -m)\" = aarch64; test \"$(id -u)\" -ne 0; "
                "command -v curl >/dev/null; "
                "command -v sleep >/dev/null; test -r /etc/ssl/certs/ca-certificates.crt; "
                "curl --version",
            ], env=self.env, timeout=20, check=False)
            require(smoke.returncode == 0,
                    "digest-pinned curl image lacks its nonroot TLS probe tools")
            curl_version = require_curl_probe_version(smoke.stdout)
            self.evidence["transport_probe_image"] = {
                "source": "curl/curl-container official curl image",
                "image": CURL_PROBE_IMAGE,
                "index_digest": CURL_PROBE_IMAGE.rsplit("@", 1)[1],
                "arm64_child_digest": child,
                "native_arm64": True,
                "curl_version": curl_version,
                "nonroot_probe_uid": 65532,
                "tools": ["/bin/sh", "sleep", "curl", "/etc/ssl/certs/ca-certificates.crt"],
                "prestage_verified": True,
            }
        require_frozen_children(manifests[RUNTIME], manifests[WORKER])
        self.runtime_image_id = image_ids[RUNTIME]
        self.worker_image_id = image_ids[WORKER]
        self.evidence["runtime_image_id"] = self.runtime_image_id
        self.evidence["worker_image_id"] = self.worker_image_id

    def select_transport_subnet(self, reserved_subnets=()):
        """Choose an explicit run-owned /24 outside active host and Docker routes."""
        routes = command(["ip", "-o", "-4", "route", "show"]).stdout.splitlines()
        occupied = []
        for route in routes:
            destination = route.split(maxsplit=1)[0] if route.split() else ""
            if destination == "default":
                continue
            try:
                occupied.append(ipaddress.ip_network(destination, strict=False))
            except ValueError as error:
                raise GateError("host route inventory contains an invalid network") from error
        existing = docker("network", "ls", "--format", "{{.Name}}").splitlines()
        for name in existing:
            item = json.loads(docker("network", "inspect", name))[0]
            occupied.extend(docker_network_subnets(item))
        occupied.extend(reserved_subnets)
        return unused_private_transport_subnet(occupied)

    def create_fixture_bridge_network(self, name, *, internal, selected_subnet=None):
        args = ["network", "create", "--driver", "bridge", "--ipv6=false",
                "--label", LABEL + "=" + self.id]
        if internal:
            args.append("--internal")
        if selected_subnet is not None:
            args.extend(["--subnet", str(selected_subnet), "--gateway",
                         str(selected_subnet.network_address + 1)])
        args.append(name)
        docker(*args)
        self.fixture_networks_owned.append(name)
        self.fixture_network_profiles[name] = internal
        item = json.loads(docker("network", "inspect", name))[0]
        require(fixture_network_matches(item, self.id, internal=internal)
                and item.get("Containers") == {},
                "run-owned fixture bridge has an unexpected profile or attachment")
        configs = item.get("IPAM", {}).get("Config", [])
        gateways = [value.get("Gateway") for value in configs
                    if isinstance(value, dict) and value.get("Gateway")]
        subnets = [ipaddress.ip_network(value.get("Subnet", ""), strict=True)
                   for value in configs if isinstance(value, dict) and value.get("Subnet")]
        require(len(gateways) == 1 and len(subnets) == 1,
                "run-owned fixture bridge gateway or subnet is ambiguous")
        gateway = ipaddress.ip_address(gateways[0])
        subnet = subnets[0]
        if selected_subnet is not None:
            require(subnet == selected_subnet,
                    "Docker did not create the selected fixture bridge subnet")
        require(isinstance(subnet, ipaddress.IPv4Network) and gateway.version == 4
                and gateway in subnet and gateway.is_private and not gateway.is_loopback
                and not gateway.is_link_local and not gateway.is_multicast,
                "run-owned fixture bridge gateway or subnet is invalid")
        return subnet, str(gateway)

    def create_private_transport_topology(self):
        """Mirror the frozen controller_internal/controller_egress/supervisor_egress roles."""
        self.controller_internal_network = self.project + "_controller_internal"
        self.soyuz_network = self.project + "_controller_egress"
        self.supervisor_egress_network = self.project + "_supervisor_egress"
        reserved_subnets = []
        topology_networks = (
            (self.controller_internal_network, True),
            (self.soyuz_network, False),
            (self.supervisor_egress_network, False),
        )
        topology = {}
        for name, internal in topology_networks:
            selected = self.select_transport_subnet(reserved_subnets)
            subnet, gateway = self.create_fixture_bridge_network(
                name, internal=internal, selected_subnet=selected)
            require(all(not subnet.overlaps(existing) for existing in reserved_subnets),
                    "run-owned fixture bridge overlaps a previously reserved subnet")
            reserved_subnets.append(subnet)
            topology[name] = (subnet, gateway)
        self.controller_internal_subnet, self.controller_internal_gateway = \
            topology[self.controller_internal_network]
        self.soyuz_subnet, self.gateway = topology[self.soyuz_network]
        self.supervisor_subnet, self.supervisor_gateway = topology[self.supervisor_egress_network]
        controller = private_service_addresses(
            self.soyuz_subnet, self.gateway, ("controller",))
        supervisor = private_service_addresses(
            self.supervisor_subnet, self.supervisor_gateway, ("supervisor",))
        self.trusted_service_addresses = {
            "controller": controller["controller"],
            "supervisor": supervisor["supervisor"],
        }
        self.controller_address = self.trusted_service_addresses["controller"]
        self.supervisor_address = self.trusted_service_addresses["supervisor"]
        self.evidence["fixture_network_topology"] = {
            "source": "deploy/compose/v1.0.13/compose.managed-fleet.yaml",
            "controller": {
                "networks": [self.controller_internal_network, self.soyuz_network],
                "egress_network": self.soyuz_network,
                "gateway": self.gateway,
                "reserved_address": self.controller_address,
            },
            "supervisor": {
                "networks": [self.supervisor_egress_network],
                "egress_network": self.supervisor_egress_network,
                "gateway": self.supervisor_gateway,
                "reserved_address": self.supervisor_address,
            },
            "internal_bridge_shared_with_supervisor": False,
        }

    def start_soyuz(self):
        if self.private_transport:
            self.create_private_transport_topology()
        else:
            self.soyuz_subnet, self.gateway = self.create_fixture_bridge_network(
                self.soyuz_network, internal=True)
            self.soyuz_network_owned = True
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
        if self.private_transport:
            leaf = self.private_sidecar_state / "server.pem"
            pubkey = self.tmp / "fixture-server-pubkey.pem"
            public_key = command(["openssl", "x509", "-in", leaf, "-pubkey", "-noout"]).stdout
            private_file(pubkey, public_key, 0o444)
            fingerprint = command(["openssl", "x509", "-in", leaf, "-noout",
                                   "-fingerprint", "-sha256"]).stdout.strip().split("=", 1)[-1]
            require(re.fullmatch(r"[0-9A-Fa-f:]{95}", fingerprint) is not None,
                    "private sidecar leaf certificate fingerprint is invalid")
            self.fixture_server_pubkey = pubkey
            self.fixture_server_fingerprint = fingerprint.replace(":", "").lower()
            wrong_key = self.tmp / "fixture-wrong-server.key"
            command(["openssl", "genpkey", "-algorithm", "ED25519", "-out", wrong_key])
            wrong_key.chmod(0o600)
            wrong_pubkey = self.tmp / "fixture-wrong-server-pubkey.pem"
            private_file(wrong_pubkey, command([
                "openssl", "pkey", "-in", wrong_key, "-pubout",
            ]).stdout, 0o444)
            self.fixture_wrong_server_pubkey = wrong_pubkey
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
        if self.private_transport:
            self.start_private_reverse_tunnel()
        else:
            self.sidecar_relays["controller"] = TcpRelay(
                self.gateway, PRIVATE_SIDECAR_PORT, "127.0.0.1", PRIVATE_SIDECAR_PORT)
        if self.private_transport:
            for name, internal in ((self.controller_internal_network, True),
                                   (self.soyuz_network, False),
                                   (self.supervisor_egress_network, False)):
                network = json.loads(docker("network", "inspect", name))[0]
                require(fixture_network_matches(network, self.id, internal=internal)
                        and network.get("Containers") == {},
                        "private sidecar topology changed before role attachment")
        else:
            network = json.loads(docker("network", "inspect", self.soyuz_network))[0]
            require(private_network_matches(network, self.id),
                    "private sidecar bridge changed before service startup")
        self.evidence["fixture_route"] = {
            "driver": ("private_sidecar_with_role_scoped_egress_relays" if self.private_transport
                       else "private_sidecar_with_scoped_bridge_relay"),
            "sidecar_entrypoint": "src/rf-private-combined-fixture.ts",
            "sidecar_listener": "127.0.0.1:18443",
            "source_lock_verified": True,
            "controller_origin": "https://soyuz-fixture.test:18443",
            "controller_relay_bind": (self.gateway + ":18443" if self.private_transport
                                       else "isolated_bridge_gateway:18443"),
            "controller_relay_target": ("127.0.0.1:ssh_reverse_forward" if self.private_transport
                                         else "127.0.0.1:18443"),
            "private_network_internal": not self.private_transport,
            "host_port_publication": False,
        }
        if self.private_transport:
            self.evidence["private_transport"] = {
                "mode": "authenticated_ssh_reverse_forward",
                "sshd_config_scoped_to_run": True,
                "gateway_ports": "no",
                "allow_tcp_forwarding": "remote",
                "permit_listen": "exact_ipv4_loopback_port",
                "ssh_host_key_verification": "strict",
                "reverse_forward_listener": "127.0.0.1",
                "relay_listeners": {
                    "controller": self.gateway + ":18443",
                    "supervisor": self.supervisor_gateway + ":18443",
                },
                "relay_target": "127.0.0.1_reverse_forward",
                "peer_allowlist": "one_inspected_exact_role_/32_per_egress_listener",
                "max_runtime_seconds": 900,
                "max_active_connections": 16,
                "max_connections": 4096,
                "idle_timeout_seconds": 30,
                "comparator_scope": "synthetic_hosted_networks_only",
                "container_ports_published": False,
                "privileged_or_root_transport_container": False,
                "docker_socket_mounted_into_transport": False,
            }

    def role_networks(self, role):
        require(role in ("controller", "supervisor"), "private transport role is invalid")
        if not self.private_transport:
            return (self.soyuz_network,)
        if role == "controller":
            return (self.controller_internal_network, self.soyuz_network)
        return (self.supervisor_egress_network,)

    def role_gateway(self, role):
        require(role in ("controller", "supervisor"), "private transport role is invalid")
        if not self.private_transport or role == "controller":
            return self.gateway
        return self.supervisor_gateway

    def role_subnet(self, role):
        require(role in ("controller", "supervisor"), "private transport role is invalid")
        return self.soyuz_subnet if role == "controller" else self.supervisor_subnet

    def start_role_relay(self, role):
        require(self.private_transport and role in self.trusted_service_addresses,
                "private relay role address is not reserved and inspected")
        require(role not in self.sidecar_relays,
                "private relay already exists for this role")
        address = self.trusted_service_addresses[role]
        relay = PeerRestrictedRelay(
            self.role_gateway(role), PRIVATE_SIDECAR_PORT, "127.0.0.1", self.private_tunnel_port,
            allowed_peers=(address + "/32",), peer_roles={address: role},
            max_connections=4096, max_active=16, max_runtime_seconds=900,
            idle_timeout_seconds=30,
        )
        self.sidecar_relays[role] = relay
        require(tcp_listener_addresses(PRIVATE_SIDECAR_PORT).count(
            f"{self.role_gateway(role)}:{PRIVATE_SIDECAR_PORT}") == 1,
                role + " relay did not bind its exact egress gateway")
        return relay

    def start_private_reverse_tunnel(self):
        """Run a disposable sshd and an exact loopback reverse forward for CI."""
        self.private_ssh_state = self.tmp / "transport-ssh"
        self.private_ssh_state.mkdir(mode=0o700)
        sshd_binary = shutil.which("sshd")
        require(sshd_binary is not None and Path(sshd_binary).is_absolute(),
                "temporary OpenSSH server executable is unavailable")
        host_key = self.private_ssh_state / "host_key"
        client_key = self.private_ssh_state / "client_key"
        authorized_keys = self.private_ssh_state / "authorized_keys"
        known_hosts = self.private_ssh_state / "known_hosts"
        self.private_sshd_port = free_port("127.0.0.1")
        self.private_tunnel_port = free_port("127.0.0.1")
        while self.private_tunnel_port == self.private_sshd_port:
            self.private_tunnel_port = free_port("127.0.0.1")
        command(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", host_key],
                env=self.env, timeout=10)
        command(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", client_key],
                env=self.env, timeout=10)
        private_file(authorized_keys, (client_key.with_suffix(".pub")).read_text(), 0o600)
        host_fields = host_key.with_suffix(".pub").read_text().split()
        require(len(host_fields) >= 2 and host_fields[0] == "ssh-ed25519",
                "temporary SSH host key format differs")
        private_file(known_hosts,
                     f"[127.0.0.1]:{self.private_sshd_port} {host_fields[0]} {host_fields[1]}\n",
                     0o600)
        config = self.private_ssh_state / "sshd_config"
        username = pwd.getpwuid(os.getuid()).pw_name
        lines = (
            f"Port {self.private_sshd_port}",
            "ListenAddress 127.0.0.1",
            f"HostKey {host_key}",
            f"PidFile {self.private_ssh_state / 'sshd.pid'}",
            f"AuthorizedKeysFile {authorized_keys}",
            f"AllowUsers {username}",
            "PubkeyAuthentication yes",
            "PasswordAuthentication no",
            "KbdInteractiveAuthentication no",
            "PermitRootLogin no",
            "AllowTcpForwarding remote",
            "GatewayPorts no",
            f"PermitListen 127.0.0.1:{self.private_tunnel_port}",
            "AllowAgentForwarding no",
            "X11Forwarding no",
            "PermitTTY no",
            "MaxSessions 0",
            "UsePAM no",
            "StrictModes yes",
            "LogLevel ERROR",
            "",
        )
        private_file(config, "\n".join(lines), 0o600)
        command([sshd_binary, "-t", "-f", config], env=self.env, timeout=5)
        self.private_sshd = subprocess.Popen(
            [sshd_binary, "-D", "-e", "-f", str(config)], cwd=self.private_ssh_state,
            env=self.env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL, start_new_session=True,
        )

        def sshd_ready():
            require(self.private_sshd.poll() is None, "temporary scoped sshd exited")
            try:
                with socket.create_connection(("127.0.0.1", self.private_sshd_port), timeout=1):
                    return True
            except OSError:
                return False

        wait_for("temporary scoped sshd", sshd_ready, 10)
        require(tcp_listener_addresses(self.private_sshd_port) ==
                [f"127.0.0.1:{self.private_sshd_port}"],
                "temporary sshd opened an unexpected listener address")
        self.private_ssh_client_args = [
            "ssh", "-F", "/dev/null", "-n", "-N", "-T", "-p", str(self.private_sshd_port),
            "-oBatchMode=yes", "-oStrictHostKeyChecking=yes",
            "-oGlobalKnownHostsFile=/dev/null", "-oUserKnownHostsFile=" + str(known_hosts),
            "-oIdentitiesOnly=yes", "-oIdentityAgent=none", "-oIdentityFile=" + str(client_key),
            "-oPasswordAuthentication=no", "-oKbdInteractiveAuthentication=no",
            "-oGSSAPIAuthentication=no", "-oConnectTimeout=3", "-oExitOnForwardFailure=yes",
            "-oServerAliveInterval=10", "-oServerAliveCountMax=2",
            "-R", f"127.0.0.1:{self.private_tunnel_port}:127.0.0.1:{PRIVATE_SIDECAR_PORT}",
            f"{username}@127.0.0.1",
        ]
        self.launch_private_ssh_client()

    def launch_private_ssh_client(self):
        self.private_ssh_client = subprocess.Popen(
            self.private_ssh_client_args, cwd=self.private_ssh_state, env=self.env,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            start_new_session=True)

        def tunnel_ready():
            require(self.private_ssh_client.poll() is None,
                    "temporary strict-key reverse SSH client exited")
            return tcp_listener_addresses(self.private_tunnel_port) == \
                [f"127.0.0.1:{self.private_tunnel_port}"]

        wait_for("exact loopback SSH reverse listener", tunnel_ready, 20)

    def stop_private_ssh_client(self):
        process = self.private_ssh_client
        if process is None or process.poll() is not None:
            return
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait(timeout=5)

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

    def run_transport_probe(self, network, host, port, mode):
        require(self.transport_probe_binary is not None, "private transport probe is not prepared")
        name = self.project + "-probe-" + secrets.token_hex(4)
        result = command(
            ["docker", "--host", LOCAL_DOCKER, "run", "--pull=never", "--rm",
            "--name", name,
            "--label", LABEL + "=" + self.id,
            "--network", network, "--read-only", "--cap-drop", "ALL",
            "--security-opt", "no-new-privileges", "--user", "65532:65532",
            "--mount", "type=bind,src=" + str(self.transport_probe_binary) +
            ",dst=/tmp/private-transport-probe,readonly",
            "--entrypoint", "/tmp/private-transport-probe", RUNTIME,
            str(host), str(port), mode], env=self.env, timeout=20, check=False,
        )
        outcome = result.stdout.strip()
        if result.returncode == 0 and outcome in {"http-ok", "peer-closed"}:
            return outcome
        if result.returncode == 10 and outcome == "unreachable":
            return outcome
        raise GateError("private transport network probe failed its outcome check: "
                        + (outcome or "empty result") + " (exit " + str(result.returncode) + ")")

    def start_network_sentinel(self, network, alias):
        name = self.project + "-sentinel-" + secrets.token_hex(4)
        port = 18765
        docker(
            "run", "--pull=never", "--detach", "--name", name,
            "--label", LABEL + "=" + self.id,
            "--network", network, "--network-alias", alias, "--read-only",
            "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
            "--user", "65532:65532",
            "--mount", "type=bind,src=" + str(self.transport_probe_binary) +
            ",dst=/tmp/private-transport-probe,readonly",
            "--entrypoint", "/tmp/private-transport-probe", RUNTIME,
            alias, str(port), "serve", env=self.env, timeout=20,
        )
        item = json.loads(docker("container", "inspect", name))[0]
        require(item.get("Config", {}).get("Labels", {}).get(LABEL) == self.id
                and item.get("HostConfig", {}).get("NetworkMode") == network
                and item.get("HostConfig", {}).get("Privileged") is False
                and item.get("HostConfig", {}).get("CapDrop") == ["ALL"]
                and item.get("Config", {}).get("User") == "65532:65532"
                and has_no_published_ports(item)
                and set(item.get("NetworkSettings", {}).get("Networks", {})) == {network},
                "network positive sentinel is not unprivileged and single-network scoped")
        addresses = item["NetworkSettings"]["Networks"][network]
        address = ipaddress.ip_address(addresses.get("IPAddress", ""))
        require(address.version == 4 and address.is_private,
                "network positive sentinel address is outside its private network")
        expected_line = "sentinel-ready " + str(address) + ":" + str(port)
        wait_for("scoped network positive sentinel", lambda:
                 expected_line in docker("logs", name, env=self.env, check=False), 10)
        return name, str(address), port

    def stop_network_sentinel(self, name):
        inspected = command(["docker", "--host", LOCAL_DOCKER, "container", "inspect", name],
                            check=False)
        if inspected.returncode:
            return
        item = json.loads(inspected.stdout)[0]
        require(item.get("Config", {}).get("Labels", {}).get(LABEL) == self.id,
                "network positive sentinel ownership mismatch")
        docker("rm", "-f", name)

    def make_transport_network(self, suffix, *, internal):
        name = self.project + suffix
        args = ["network", "create", "--driver", "bridge", "--ipv6=false",
                "--label", LABEL + "=" + self.id]
        if internal:
            args.append("--internal")
        args.append(name)
        docker(*args)
        self.transport_networks.append(name)
        item = json.loads(docker("network", "inspect", name))[0]
        require(item.get("Driver") == "bridge" and item.get("Internal") is internal
                and item.get("EnableIPv6") is False
                and item.get("Labels", {}).get(LABEL) == self.id
                and item.get("Containers") == {},
                "transport comparator network is not run-owned and isolated as requested")
        config = item.get("IPAM", {}).get("Config", [])
        gateways = [value.get("Gateway") for value in config
                    if isinstance(value, dict) and value.get("Gateway")]
        subnets = [ipaddress.ip_network(value.get("Subnet", ""), strict=True)
                   for value in config if isinstance(value, dict) and value.get("Subnet")]
        require(len(gateways) == 1 and len(subnets) == 1,
                "transport comparator gateway or subnet is ambiguous")
        gateway = ipaddress.ip_address(gateways[0])
        require(gateway.version == 4 and gateway in subnets[0] and gateway.is_private,
                "transport comparator gateway is outside its private subnet")
        return name, str(gateway)

    def verify_private_transport_comparators(self):
        """Exercise each source network with an independent positive control."""
        if not self.private_transport:
            return
        self.services_owned = True
        self.transport_probe_binary = self.tmp / "private-transport-probe"
        source = HERE.parent / "fleet-conformance/private_transport_probe.rs"
        command(["rustc", "--edition=2021", "--deny", "warnings", "-O", source,
                 "-o", self.transport_probe_binary], env=self.cargo_env, timeout=120)
        self.transport_probe_binary.chmod(0o555)

        other_name, other_gateway = self.make_transport_network("_other_bridge", internal=True)
        lan_name, lan_gateway = self.make_transport_network("_lan_equivalent", internal=False)
        other_sentinel = ProbeSentinel(other_gateway)
        lan_sentinel = ProbeSentinel(lan_gateway)
        self.transport_sentinels.extend((other_sentinel, lan_sentinel))

        def relay_attempt(network, target_role):
            relay = self.sidecar_relays[target_role]
            before = relay.snapshot()["denied"]
            outcome = self.run_transport_probe(
                network, self.role_gateway(target_role), PRIVATE_SIDECAR_PORT, "closed")
            delta = relay.snapshot()["denied"] - before
            if outcome == "peer-closed" and delta == 1:
                disposition = "reachable_then_peer_acl_denied"
            elif outcome == "unreachable" and delta == 0:
                disposition = "cross_network_unroutable_after_positive_control"
            else:
                raise GateError("transport comparator had an unverified relay denial")
            return {"result": outcome, "relay_denied_delta": delta,
                    "disposition": disposition}

        same_egress = {}
        for role in ("controller", "supervisor"):
            network = self.soyuz_network if role == "controller" else self.supervisor_egress_network
            gateway = self.role_gateway(role)
            sentinel = ProbeSentinel(gateway)
            self.transport_sentinels.append(sentinel)
            positive = self.run_transport_probe(network, gateway, sentinel.port, "http-ok")
            require(positive == "http-ok",
                    role + " same-egress sibling positive control failed")
            denial = relay_attempt(network, role)
            require(denial["disposition"] == "reachable_then_peer_acl_denied",
                    role + " same-egress sibling did not reach and fail its exact /32 ACL")
            same_egress[role] = {
                "network": network,
                "gateway": gateway,
                "independent_positive_control": positive,
                "relay": denial,
            }

        worker_name = self.project + "_pi_worker_internal"
        worker_network = json.loads(docker("network", "inspect", worker_name))[0]
        require(worker_network.get("Driver") == "bridge" and worker_network.get("Internal") is True
                and worker_network.get("EnableIPv6") is False
                and worker_network.get("Options", {}).get(
                    "com.docker.network.bridge.gateway_mode_ipv4") == "isolated"
                and worker_network.get("Options", {}).get(
                    "com.docker.network.bridge.gateway_mode_ipv6") == "isolated",
                "existing worker network isolation changed")
        sentinel_name, worker_host, worker_port = self.start_network_sentinel(
            worker_name, "rf-worker-transport-sentinel")
        try:
            worker_positive = self.run_transport_probe(
                worker_name, worker_host, worker_port, "http-ok")
            require(worker_positive == "http-ok",
                    "worker network scoped sentinel positive control failed: " + worker_positive)
        finally:
            self.stop_network_sentinel(sentinel_name)

        comparators = (
            ("isolated_worker", worker_name, worker_host, worker_port),
            ("other_bridge", other_name, other_gateway, other_sentinel.port),
            ("synthetic_lan_equivalent", lan_name, lan_gateway, lan_sentinel.port),
        )
        results = {"same_egress_siblings": same_egress}
        acl_denials = 0
        unroutable = 0
        for label, network, positive_host, positive_port in comparators:
            positive = self.run_transport_probe(network, positive_host, positive_port, "http-ok")
            require(positive == "http-ok", label + " network positive control failed")
            attempts = {role: relay_attempt(network, role)
                        for role in ("controller", "supervisor")}
            acl_denials += sum(value["relay_denied_delta"] for value in attempts.values())
            unroutable += sum(value["result"] == "unreachable" for value in attempts.values())
            results[label] = {
                "network": network,
                "independent_positive_control": positive,
                "relay_attempts": attempts,
            }
        acl_denials += sum(value["relay"]["relay_denied_delta"]
                           for value in same_egress.values())
        self.transport_comparators = {
            "scope": "synthetic_hosted_networks_only",
            "results": results,
            "positive_controls": 5,
            "relay_attempts": 8,
            "peer_acl_denials": acl_denials,
            "cross_network_unroutable": unroutable,
            "unroutable_results_are_not_acl_denials": True,
        }
        self.evidence["private_transport"]["network_comparators"] = dict(self.transport_comparators)

    def private_transport_tls_controls(self):
        """Exercise exact-host TLS and fixture authorization through the relay."""
        if not self.private_transport:
            return

        def positive(role, label):
            response = self.run_credential_free_tls_probe(role, "positive")
            require(response == "credential_free_tls_http_403 1",
                    label + " exact-role TLS positive control failed")
            return response

        def role_tcp_probe(role):
            return self.run_transport_probe(
                "container:" + self.project + "-" + role,
                self.role_gateway(role), PRIVATE_SIDECAR_PORT, "closed")

        for role in ("controller", "supervisor"):
            positive(role, role)

        self.stop_private_ssh_client()
        wait_for("reverse listener removal after SSH loss",
                 lambda: tcp_listener_addresses(self.private_tunnel_port) == [], 10)
        direct_positive = control(self.service_origin, self.ca, self.control_token, "/health",
                                  connect_host="127.0.0.1")
        require(direct_positive == {"schemaVersion": 1, "fixture": "private-combined"},
                "loopback sidecar positive control failed during tunnel loss")
        failures_before = {role: self.sidecar_relays[role].snapshot()["upstream_failures"]
                           for role in ("controller", "supervisor")}
        for role in ("controller", "supervisor"):
            outcome = role_tcp_probe(role)
            failures_after = self.sidecar_relays[role].snapshot()["upstream_failures"]
            require(outcome == "peer-closed" and failures_after == failures_before[role] + 1,
                    role + " reverse-tunnel loss did not fail at the loopback upstream")
        self.launch_private_ssh_client()
        wait_for("reverse listener after SSH reconnect", lambda:
                 tcp_listener_addresses(self.private_tunnel_port) ==
                 [f"127.0.0.1:{self.private_tunnel_port}"], 20)
        for role in ("controller", "supervisor"):
            positive(role, role + " route after SSH reconnect")

        relay_recovery = {}
        for role in ("controller", "supervisor"):
            other = "supervisor" if role == "controller" else "controller"
            positive(other, other + " positive during " + role + " relay loss")
            relay = self.sidecar_relays.pop(role)
            relay.close()
            wait_for(role + " relay listener removal", lambda role=role:
                     f"{self.role_gateway(role)}:{PRIVATE_SIDECAR_PORT}" not in
                     tcp_listener_addresses(PRIVATE_SIDECAR_PORT), 5)
            require(role_tcp_probe(role) == "unreachable",
                    role + " relay loss did not close the listener")
            positive(other, other + " positive after " + role + " relay loss")
            self.start_role_relay(role)
            positive(role, role + " route after relay restart")
            relay_recovery[role] = "loss_failed_closed_and_exact_listener_recovered"
        self.evidence["private_transport"]["tls_controls"] = {
            "exact_hostname_and_scoped_ca_by_role": {
                role: "positive_403_without_token" for role in ("controller", "supervisor")},
            "reverse_tunnel_loss": "both_role_upstreams_failed_closed",
            "reverse_tunnel_reconnect": "both_role_routes_positive",
            "role_relay_loss_recovery": relay_recovery,
        }

    def run_credential_free_tls_probe(self, role, mode):
        require(role in ("controller", "supervisor"),
                "private transport probe role is invalid")
        require(self.private_transport and role in self.sidecar_relays
                and self.fixture_server_pubkey is not None,
                "credential-free private transport probe is not prepared")
        pubkey = (self.fixture_wrong_server_pubkey if mode == "wrong-spki"
                  else self.fixture_server_pubkey)
        require(pubkey is not None and pubkey.is_file(),
                "credential-free private transport SPKI control is not prepared")
        service_name = self.project + "-" + role
        probe_name = self.project + "-tls-probe-" + role + "-" + secrets.token_hex(4)
        script = credential_free_tls_probe_script(
            self.role_gateway(role), self.trusted_service_addresses[role], mode)
        arguments = [
            "docker", "--host", LOCAL_DOCKER, "run", "--pull=never", "--rm",
            "--name", probe_name, "--label", LABEL + "=" + self.id,
            "--network", "container:" + service_name,
            "--read-only", "--cap-drop", "ALL",
            "--security-opt", "no-new-privileges", "--user", "65532:65532",
            "--mount", "type=bind,src=" + str(self.ca) + ",dst=/run/fixture-ca.pem,readonly",
            "--mount", "type=bind,src=" + str(pubkey) +
            ",dst=/run/fixture-server-pubkey.pem,readonly",
        ]
        if mode == "wrong-spki":
            arguments[-1] = "type=bind,src=" + str(pubkey) + ",dst=/run/wrong-fixture-server-pubkey.pem,readonly"
        arguments.extend([
            "--entrypoint", "/bin/sh", CURL_PROBE_IMAGE, "-c", script,
        ])
        result = None
        primary_error = None
        cleanup_error = None
        try:
            result = command(arguments, env=self.env, timeout=20, check=False)
        except (GateError, OSError, ValueError) as error:
            primary_error = error
        try:
            command(["docker", "--host", LOCAL_DOCKER, "rm", "-f", probe_name],
                    env=self.env, check=False, timeout=10)
            listed = command([
                "docker", "--host", LOCAL_DOCKER, "ps", "-aq", "--filter",
                "name=^/" + probe_name + "$",
            ], env=self.env, check=False, timeout=10)
            require(listed.returncode == 0 and not listed.stdout.strip(),
                    "credential-free private transport probe cleanup could not be verified")
        except (GateError, OSError, ValueError) as error:
            cleanup_error = error
        if primary_error is not None:
            if cleanup_error is not None:
                raise GateError(
                    "credential-free private transport probe failed and cleanup could not be verified"
                ) from primary_error
            raise primary_error
        if cleanup_error is not None:
            raise GateError(
                "credential-free private transport probe cleanup could not be verified"
            ) from cleanup_error
        require(result is not None, "credential-free private transport probe returned no result")
        marker = {
            "positive": "credential_free_tls_http_403 1",
            "wrong-ca": "credential_free_wrong_ca_denied 1",
            "wrong-hostname": "credential_free_wrong_hostname_denied 1",
            "wrong-spki": "credential_free_wrong_spki_denied 1",
            "wrong-token": "credential_free_wrong_token_denied 1",
            "unsigned-heartbeat": "credential_free_unsigned_heartbeat_denied 1",
        }.get(mode)
        require(marker is not None, "private transport probe mode is invalid")
        if result.returncode != 0 or result.stdout.strip() != marker:
            raise GateError("credential-free private transport probe failed its outcome check")
        return marker

    def private_transport_tls_probes(self):
        """Correlate tokenless TLS/HTTP outcomes with the local fixture and exact peer roles."""
        if not self.private_transport:
            return
        require(self.fixture_server_fingerprint is not None,
                "private sidecar certificate identity was not recorded")
        local_health = self.api("/health")
        require(local_health == {"schemaVersion": 1, "fixture": "private-combined"},
                "authenticated local health did not identify the private combined fixture")
        modes = ("positive", "wrong-ca", "wrong-hostname", "wrong-spki",
                 "wrong-token", "unsigned-heartbeat")
        role_results = {}
        cross_role = {}
        for role in ("controller", "supervisor"):
            relay = self.sidecar_relays[role]
            before_all = relay.snapshot()
            outcomes = {}
            for mode in modes:
                before = relay.snapshot()
                outcome = self.run_credential_free_tls_probe(role, mode)
                after = relay.snapshot()
                accepted = after["trusted_peer_roles"][role]["accepted"] - \
                    before["trusted_peer_roles"][role]["accepted"]
                established = after["trusted_peer_roles"][role]["established"] - \
                    before["trusted_peer_roles"][role]["established"]
                upstream_failures = after["trusted_peer_roles"][role]["upstream_failures"] - \
                    before["trusted_peer_roles"][role]["upstream_failures"]
                require(accepted > 0 and established > 0 and upstream_failures == 0,
                        role + " credential-free probe did not use its exact relay peer role")
                outcomes[mode] = {
                    "result": outcome,
                    "relay_accepted": accepted,
                    "relay_established": established,
                    "upstream_failures": upstream_failures,
                }
            role_results[role] = outcomes
            after_all = relay.snapshot()
            require(after_all["upstream_failures"] == before_all["upstream_failures"],
                "credential-free private transport probes had an upstream failure")
            other = "supervisor" if role == "controller" else "controller"
            other_relay = self.sidecar_relays[other]
            denied_before = other_relay.snapshot()["denied"]
            cross_outcome = self.run_transport_probe(
                "container:" + self.project + "-" + role,
                self.role_gateway(other), PRIVATE_SIDECAR_PORT, "closed")
            denied_delta = other_relay.snapshot()["denied"] - denied_before
            if cross_outcome == "peer-closed" and denied_delta == 1:
                disposition = "reachable_then_other_role_acl_denied"
            elif cross_outcome == "unreachable" and denied_delta == 0:
                disposition = "cross_egress_unroutable_after_role_positive"
            else:
                raise GateError("cross-role relay denial was not independently verified")
            cross_role[role + "_to_" + other] = {
                "source_namespace_role": role,
                "target_gateway": self.role_gateway(other),
                "result": cross_outcome,
                "target_relay_denied_delta": denied_delta,
                "disposition": disposition,
            }
        self.evidence["private_transport"]["credential_free_probe"] = {
            "local_authenticated_fixture_health": "private-combined",
            "local_authenticated_health_positive": True,
            "tls_identity": {
                "hostname": "soyuz-fixture.test",
                "scoped_ca_verified": True,
                "leaf_spki_pinned": True,
                "leaf_sha256": self.fixture_server_fingerprint,
            },
            "credential_free_probe_token_present": False,
            "nonroot_probe_uid": 65532,
            "actual_route_by_role": {
                role: {
                    "network": self.soyuz_network if role == "controller"
                    else self.supervisor_egress_network,
                    "source_address": self.trusted_service_addresses[role],
                    "gateway": self.role_gateway(role),
                    "listener": self.role_gateway(role) + ":18443",
                    "local_ip_reported_by_curl": self.trusted_service_addresses[role],
                    "remote_ip_reported_by_curl": self.role_gateway(role),
                } for role in ("controller", "supervisor")
            },
            "role_results": role_results,
            "peer_cross_role_attempts": cross_role,
        }
        self.evidence["private_transport"]["control_counts"] = {
            "local_authenticated_health_positive": 1,
            "role_tls_positive_403": 2,
            "role_tls_negative": {
                mode: 2 for mode in ("wrong-ca", "wrong-hostname", "wrong-spki",
                                     "wrong-token", "unsigned-heartbeat")
            },
            "peer_cross_role_attempts": 2,
        }

    def mount(self, path, readonly=False):
        return ["--mount", "type=bind,src=" + str(path) + ",dst=" + str(path) +
                (",readonly" if readonly else "")]

    def base(self, role, *, ipv4_address=None):
        network = self.soyuz_network
        gateway = self.gateway
        if self.private_transport:
            if role in ("controller", "enroll"):
                network = self.controller_internal_network
                gateway = self.gateway
            elif role == "supervisor":
                network = self.supervisor_egress_network
                gateway = self.supervisor_gateway
        args = ["create", "--name", self.project + "-" + role, "--label", LABEL + "=" + self.id,
                "--network", network]
        if ipv4_address is not None:
            args.extend(["--ip", ipv4_address])
        args.extend(["--add-host", "soyuz-fixture.test:" + gateway,
                     "--read-only", "--tmpfs", "/tmp:rw,nosuid,nodev,size=16m",
                     "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
                     "--user", str(os.getuid()) + ":" + str(os.getgid())])
        return args

    @staticmethod
    def env_args(values):
        result = []
        for key, value in values.items():
            result.extend(["--env", key + "=" + str(value)])
        return result

    def enroll(self):
        self.services_owned = True
        name = self.project + "-enrollment"
        if self.private_transport:
            docker("create", "--name", name, "--label", LABEL + "=" + self.id,
                   "--network", self.controller_internal_network,
                   "--add-host", "soyuz-fixture.test:" + self.gateway,
                   "--read-only", "--cap-drop", "ALL",
                   "--security-opt", "no-new-privileges", "--user",
                   str(os.getuid()) + ":" + str(os.getgid()),
                   *self.mount(self.state / "fleet-identity"), *self.mount(self.ca, True), RUNTIME,
                   "enroll", "--origin", self.service_origin, "--worker-id", "lab_arm_1",
                   "--directory", self.state / "fleet-identity", "--generation", "1",
                   "--fixture-ca-file", self.ca)
            result = None
            primary_error = None
            cleanup_error = None
            try:
                docker("network", "connect", "--ip", self.controller_address,
                       self.soyuz_network, name)
                item = json.loads(docker("container", "inspect", name))[0]
                require(trusted_service_network_matches(
                    item, self.role_networks("controller"), self.gateway)
                        and has_no_published_ports(item),
                        "enrollment container does not match the controller network role")
                address = private_service_reserved_address(
                    item, self.soyuz_network, self.soyuz_subnet, self.gateway, "controller",
                    expected_networks=self.role_networks("controller"))
                require(address == self.controller_address,
                        "enrollment container did not receive the reserved controller egress address")
                self.start_role_relay("controller")
                result = docker("start", "--attach", name, timeout=90)
            except (GateError, OSError, ValueError) as error:
                primary_error = error
            try:
                docker("rm", "-f", name, check=False)
                remaining = docker("ps", "-aq", "--filter", "name=^/" + name + "$",
                                   check=False)
                require(not remaining, "scoped enrollment container cleanup could not be verified")
            except (GateError, OSError, ValueError) as error:
                cleanup_error = error
            if primary_error is not None:
                if cleanup_error is not None:
                    raise GateError(
                        "controller enrollment failed and its owned container cleanup is unverified"
                    ) from primary_error
                raise primary_error
            if cleanup_error is not None:
                raise GateError("controller enrollment container cleanup could not be verified") \
                    from cleanup_error
            require(result is not None, "controller enrollment returned no result")
        else:
            result = docker("run", "--rm", "--network", self.soyuz_network,
                            "--label", LABEL + "=" + self.id,
                            "--add-host", "soyuz-fixture.test:" + self.gateway,
                            "--read-only", "--cap-drop", "ALL",
                            "--security-opt", "no-new-privileges", "--user",
                            str(os.getuid()) + ":" + str(os.getgid()),
                            *self.mount(self.state / "fleet-identity"),
                            *self.mount(self.ca, True), RUNTIME,
                            "enroll", "--origin", self.service_origin, "--worker-id", "lab_arm_1",
                            "--directory", self.state / "fleet-identity", "--generation", "1",
                            "--fixture-ca-file", self.ca, timeout=90)
        match = re.search(r"Compare this public key in Soyuz Fleet before approval: ([0-9a-f]{64})", result)
        require(match and "Enrollment state: pending" in result, "enrollment was not pending")
        self.fingerprint = hashlib.sha256(bytes.fromhex(match.group(1))).hexdigest()
        if self.private_transport:
            for network_name, internal in ((self.controller_internal_network, True),
                                           (self.soyuz_network, False)):
                network = json.loads(docker("network", "inspect", network_name))[0]
                require(fixture_network_matches(network, self.id, internal=internal)
                        and network.get("Containers") == {},
                        "enrollment left an unexpected controller network attachment")
        else:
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
        if self.private_transport:
            require(self.trusted_service_addresses == {
                "controller": self.controller_address,
                "supervisor": self.supervisor_address,
            }, "role-specific egress reservations were not prepared")
        for role, env, extra, entry in (
            ("supervisor", supervisor, ["--group-add", str(sock.stat().st_gid),
                *self.mount(sock), *self.mount(self.workspace), *self.mount(self.repo, True),
                *self.mount(self.keys / "gateway/ca.pem", True), *self.mount(self.keys / "signing-key", True),
                *self.mount(self.keys / "auth-token", True)], ["--entrypoint", "/usr/local/bin/fossil-supervisord"]),
            ("controller", controller, [], []),
        ):
            name = self.project + "-" + role
            docker(*self.base(role, ipv4_address=(self.trusted_service_addresses.get(role)
                                                  if self.private_transport and role == "supervisor"
                                                  else None)),
                   *shared, *extra, *self.env_args(env), *entry, RUNTIME)
            self.names.append(name)
            if self.private_transport and role == "controller":
                docker("network", "connect", "--ip", self.controller_address,
                       self.soyuz_network, name)
            item = json.loads(docker("container", "inspect", name))[0]
            require(item.get("Image") == self.runtime_image_id,
                    "trusted service image identity differs from frozen runtime")
            require(trusted_service_network_matches(
                item, self.role_networks(role), self.role_gateway(role)),
                    "trusted service network attachment or fixture route differs")
            if self.private_transport:
                require(has_no_published_ports(item),
                        role + " unexpectedly configured host ports before start")
                target = private_service_reserved_address(
                    item, self.soyuz_network if role == "controller" else self.supervisor_egress_network,
                    self.role_subnet(role), self.role_gateway(role), role,
                    expected_networks=self.role_networks(role))
                require(target == self.trusted_service_addresses[role],
                        role + " did not receive its reserved exact peer address before start")
                if role == "supervisor":
                    self.start_role_relay("supervisor")

        if self.private_transport:
            require(set(self.sidecar_relays) == {"controller", "supervisor"},
                    "both role-specific relay listeners were not started")
            self.evidence["private_transport"]["peer_allowlist"] = {
                role: [self.trusted_service_addresses[role] + "/32"]
                for role in ("controller", "supervisor")
            }
            self.verify_private_transport_comparators()

        if self.private_transport:
            for role in ("supervisor", "controller"):
                name = self.project + "-" + role
                docker("start", name)
                item = json.loads(docker("container", "inspect", name))[0]
                require(item.get("Image") == self.runtime_image_id,
                        "trusted service image identity differs after start")
                require(trusted_service_network_matches(
                    item, self.role_networks(role), self.role_gateway(role)),
                        "trusted service network attachment changed after start")
                if role == "controller":
                    require(has_no_published_ports(item),
                            "controller unexpectedly published a host port")
                    target = private_service_address(
                        item, self.soyuz_network, self.soyuz_subnet, self.gateway,
                        expected_networks=self.role_networks(role))
                    require(target == self.controller_address,
                            "controller address changed from its reserved exact peer address")
                    self.controller_proxy = LoopbackProxy(target, CONTROLLER_PORT)
                else:
                    require(has_no_published_ports(item),
                            "supervisor unexpectedly published a host port")
                    target = private_service_address(
                        item, self.supervisor_egress_network, self.supervisor_subnet,
                        self.supervisor_gateway, "supervisor",
                        expected_networks=self.role_networks(role))
                    require(target == self.supervisor_address,
                            "supervisor address changed from its reserved exact peer address")
                    wait_for("supervisor IPC socket", lambda: (self.ipc / "supervisor.sock").is_socket(), 60)
        else:
            # Preserve the original non-transport path: create and inspect both
            # services before starting either one.
            for role in ("supervisor", "controller"):
                name = self.project + "-" + role
                docker("start", name)
                item = json.loads(docker("container", "inspect", name))[0]
                require(item.get("Image") == self.runtime_image_id,
                        "trusted service image identity differs after start")
                require(trusted_service_network_matches(item, self.soyuz_network, self.gateway),
                        "trusted service network attachment changed after start")
                require(has_no_published_ports(item),
                        "trusted service unexpectedly published a host port")
                if role == "supervisor":
                    wait_for("supervisor IPC socket", lambda: (self.ipc / "supervisor.sock").is_socket(), 60)
                else:
                    target = private_service_address(item, self.soyuz_network,
                                                     self.soyuz_subnet, self.gateway)
                    self.controller_proxy = LoopbackProxy(target, CONTROLLER_PORT)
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
        if self.private_transport:
            for role in ("controller", "supervisor"):
                item = json.loads(docker("container", "inspect",
                                          self.project + "-" + role))[0]
                require(item.get("Image") == self.runtime_image_id
                        and item.get("State", {}).get("Running") is True
                        and trusted_service_network_matches(
                            item, self.role_networks(role), self.role_gateway(role))
                        and has_no_published_ports(item),
                        role + " identity or network changed after controller restart")
                address = private_service_address(
                    item,
                    self.soyuz_network if role == "controller" else self.supervisor_egress_network,
                    self.role_subnet(role), self.role_gateway(role), role,
                    expected_networks=self.role_networks(role))
                require(address == self.trusted_service_addresses[role],
                        role + " address changed after controller restart")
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
        if self.private_transport:
            relay_counts = {role: self.sidecar_relays[role].snapshot()
                            for role in ("controller", "supervisor")}
            require(all(not counts["expired"] and counts["established"] > 0
                        for counts in relay_counts.values()),
                    "role-specific private relay expired or had no established streams")
            role_counts = {role: counts["trusted_peer_roles"].get(role, {})
                           for role, counts in relay_counts.items()}
            require(all(set(counts) == {"accepted", "established", "upstream_failures"}
                        and counts["accepted"] > 0 and counts["established"] > 0
                        and counts["upstream_failures"] == 0
                        for counts in role_counts.values()),
                    "controller and supervisor did not use only their exact-peer relay listener")
            require(tcp_listener_addresses(self.private_tunnel_port) ==
                    [f"127.0.0.1:{self.private_tunnel_port}"],
                    "reverse tunnel listener changed address during lifecycle")
            relay_listeners = set(tcp_listener_addresses(PRIVATE_SIDECAR_PORT))
            require(relay_listeners == {
                f"{self.gateway}:{PRIVATE_SIDECAR_PORT}",
                f"{self.supervisor_gateway}:{PRIVATE_SIDECAR_PORT}",
                f"127.0.0.1:{PRIVATE_SIDECAR_PORT}",
            },
                    "role relay listeners changed address during lifecycle")
            self.evidence["private_transport"]["relay_counts"] = relay_counts
            self.evidence["private_transport"]["trusted_peer_roles"] = role_counts
            self.evidence["private_transport"]["actual_lifecycle"] = {
                "controller_restart": "passed",
                "signed_claim_and_completion": "passed",
                "logical_requests": 1,
                "logical_runs": 1,
                "publications": 0,
            }

    def capture_diagnostics(self):
        """Capture bounded, allowlisted state before scoped teardown."""
        diagnostics = {}
        if self.sidecar_relays:
            diagnostics["private_transport_relays"] = {
                role: relay.snapshot() for role, relay in self.sidecar_relays.items()
                if hasattr(relay, "snapshot")
            }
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
        for process in (self.private_ssh_client, self.private_sshd):
            if process is None or process.poll() is not None:
                continue
            def stop_owned_process(process=process):
                try:
                    os.killpg(process.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    process.wait(timeout=5)
            attempt(stop_owned_process)
        if self.private_tunnel_port is not None:
            attempt(lambda: require(not tcp_listener_addresses(self.private_tunnel_port),
                                    "owned reverse-forward listener remains after cleanup"))
        if self.private_sshd_port is not None:
            attempt(lambda: require(not tcp_listener_addresses(self.private_sshd_port),
                                    "owned temporary sshd listener remains after cleanup"))
        for proxy in (self.proxy, self.controller_proxy):
            if proxy is not None:
                proxy.close()
        for role, relay in tuple(self.sidecar_relays.items()):
            def stop_relay(role=role, relay=relay):
                relay.close()
                if hasattr(relay, "snapshot"):
                    require(relay.snapshot()["active"] == 0,
                            role + " owned private relay retained an active stream")
                require(f"{self.role_gateway(role)}:{PRIVATE_SIDECAR_PORT}" not in
                        tcp_listener_addresses(PRIVATE_SIDECAR_PORT),
                        role + " private relay listener remains after cleanup")
            attempt(stop_relay)
            self.sidecar_relays.pop(role, None)
        for sentinel in self.transport_sentinels:
            attempt(sentinel.close)
            attempt(lambda sentinel=sentinel: require(
                not tcp_listener_addresses(sentinel.port),
                "owned transport positive sentinel listener remains after cleanup"))
        self.transport_sentinels.clear()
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
        for network in self.transport_networks:
            def remove_transport_network(network=network):
                inspected = command(["docker", "--host", LOCAL_DOCKER, "network", "inspect",
                                     network], check=False)
                if inspected.returncode:
                    return
                item = json.loads(inspected.stdout)[0]
                require(item.get("Labels", {}).get(LABEL) == self.id
                        and item.get("Driver") == "bridge" and item.get("Containers") == {},
                        "transport comparator network changed or remains attached")
                docker("network", "rm", network)
            attempt(remove_transport_network)
        if self.transport_networks:
            def verify_transport_networks_removed():
                for network in self.transport_networks:
                    require(command(["docker", "--host", LOCAL_DOCKER, "network", "inspect",
                                     network], check=False).returncode != 0,
                            "owned transport comparator network remains")
            attempt(verify_transport_networks_removed)
        for network in tuple(self.fixture_networks_owned):
            def remove_fixture_network(network=network):
                inspected = command(["docker", "--host", LOCAL_DOCKER, "network", "inspect",
                                     network], check=False)
                if inspected.returncode:
                    return
                item = json.loads(inspected.stdout)[0]
                internal = self.fixture_network_profiles[network]
                require(fixture_network_matches(item, self.id, internal=internal)
                        and item.get("Containers") == {},
                        "run-owned fixture network changed or still has attachments")
                docker("network", "rm", network)
            attempt(remove_fixture_network)
        if self.fixture_networks_owned:
            def verify_fixture_networks_removed():
                for network in self.fixture_networks_owned:
                    require(command(["docker", "--host", LOCAL_DOCKER, "network", "inspect",
                                     network], check=False).returncode != 0,
                            "run-owned fixture network remains")
                listed = docker("network", "ls", "-q", "--filter",
                                "label=" + LABEL + "=" + self.id)
                require(not listed, "labeled fixture network remains")
            attempt(verify_fixture_networks_removed)
        return not failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run-hosted", action="store_true", required=True)
    parser.add_argument("--soyuz-source", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--private-sidecar", action="store_true",
                        help="run the pinned new loopback sidecar entrypoint")
    parser.add_argument("--private-transport", action="store_true",
                        help="route the private sidecar through a test-only SSH reverse forward")
    args = parser.parse_args()
    if args.private_transport and not args.private_sidecar:
        parser.error("--private-transport requires --private-sidecar")
    if args.evidence.exists() or args.evidence.with_suffix(args.evidence.suffix + ".sha256").exists():
        parser.error("evidence output must be new")
    started = time.time()
    evidence = {"profile": "hosted-native-arm64", "production_activation": False, "passed": False}
    fixture = None
    scratch = None
    stage = "host guard"
    try:
        guard_host(os.environ, os.uname().machine, os.uname().sysname)
        qualification_commit = command(["git", "-C", ROOT, "rev-parse", "HEAD"]).stdout.strip()
        require(re.fullmatch(r"[0-9a-f]{40}", qualification_commit) is not None,
                "qualification checkout commit is unavailable")
        evidence["qualification_source_commit"] = qualification_commit
        evidence["frozen_runtime_attestation_source_commit"] = SOURCE_COMMIT
        scratch = Path(tempfile.mkdtemp(prefix="rf-combined-", dir=os.environ.get("RUNNER_TEMP"))).resolve()
        fixture = Fixture(scratch, args.soyuz_source.resolve(), private_sidecar=args.private_sidecar,
                          private_transport=args.private_transport)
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
        if fixture.private_transport:
            stage = "private transport TLS controls"
            fixture.private_transport_tls_controls()
            stage = "credential-free private transport probes"
            fixture.private_transport_tls_probes()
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
