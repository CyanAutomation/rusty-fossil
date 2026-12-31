#!/usr/bin/env python3
"""Run bounded, synthetic Pi-worker network probes against a dedicated engine."""

from __future__ import annotations

import argparse
import base64
import ipaddress
import json
import os
import random
import re
import secrets
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path
from typing import Any

from network_qualification import (
    DNS_COUNTER_SOURCE,
    IPV4_ONLY_MODE,
    _ipv4_only_evidence_errors,
    assess_evidence,
    network_matches_profile,
    parse_network_inspect,
    physical_inventory_errors,
    preflight_errors,
)


ROOT = Path(__file__).resolve().parent
BASE_COMPOSE = ROOT / "compose.yaml"
PROFILE_COMPOSE = {
    "native-isolated": ROOT / "compose.native.yaml",
    "inhibit-ipv4": ROOT / "compose.inhibit-ipv4.yaml",
}
IPV4_ONLY_COMPOSE = ROOT / "compose.native-ipv4-only.yaml"
COMMAND_TIMEOUT_SECONDS = 15
CONTROL_TIMEOUT_SECONDS = 25
PROBE_TIMEOUT_SECONDS = 20
DEFAULT_STARTUP_TIMEOUT_SECONDS = 30


def parse_startup_timeout(value: str | int) -> int:
    seconds = int(value)
    if not 8 <= seconds <= 120:
        raise ValueError("startup timeout must be between 8 and 120 seconds")
    return seconds


def run(args: list[str], *, env: dict[str, str], timeout: int = COMMAND_TIMEOUT_SECONDS,
        check: bool = True) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(args, env=env, text=True, capture_output=True, timeout=timeout)
    if check and result.returncode != 0:
        raise RuntimeError(
            f"command failed ({result.returncode}): {' '.join(args[:3])}; "
            f"stderr={result.stderr[-1200:]}"
        )
    return result


def docker(args: list[str], *, env: dict[str, str], timeout: int = COMMAND_TIMEOUT_SECONDS,
           check: bool = True) -> subprocess.CompletedProcess[str]:
    return run(["docker", *args], env=env, timeout=timeout, check=check)


def compose_prefix(project: str, env: dict[str, str]) -> list[str]:
    command = ["docker", "compose", "--ansi", "never", "--project-name", project,
               "--file", str(BASE_COMPOSE), "--file", str(PROFILE_COMPOSE[env["RF_PROFILE"]])]
    if env.get("RF_IPV4_ONLY") == "1":
        command.extend(("--file", str(IPV4_ONLY_COMPOSE)))
    return command


def compose(project: str, env: dict[str, str], args: list[str], *, timeout: int = COMMAND_TIMEOUT_SECONDS,
            check: bool = True) -> subprocess.CompletedProcess[str]:
    return run([*compose_prefix(project, env), *args], env=env, timeout=timeout, check=check)


def command_json(
    command: list[str],
    *,
    env: dict[str, str],
    timeout: int = COMMAND_TIMEOUT_SECONDS,
    check: bool = True,
    allow_json_lines: bool = True,
    description: str = "JSON command",
) -> tuple[dict[str, Any], int, str]:
    result = run(command, env=env, timeout=timeout, check=False)
    if check and result.returncode != 0:
        diagnostic = result.stderr
        sensitive = (value for key, value in env.items() if value and re.search(
            r"TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|AUTH|CERT|_CA(?:_|$)"
            r"|(?:^|_)(?:API|ACCESS|PRIVATE|SIGNING|ENCRYPTION)?KEY(?:_|$)", key, re.IGNORECASE
        ))
        for value in sorted(sensitive, key=len, reverse=True):
            diagnostic = diagnostic.replace(value, "[redacted]")
        raise RuntimeError(
            f"{description} failed ({result.returncode}): {' '.join(command[:4])}; "
            f"stderr={diagnostic[-1200:]}"
        )

    try:
        document = json.loads(result.stdout)
    except json.JSONDecodeError:
        document = None
        complete_document = False
    else:
        complete_document = True

    if complete_document:
        if not isinstance(document, dict):
            raise RuntimeError(f"{description} emitted non-object JSON")
        return document, result.returncode, result.stdout

    if not allow_json_lines:
        raise RuntimeError(f"{description} did not emit a complete JSON document")

    records: list[tuple[int, Any]] = []
    malformed_json_lines = False
    lines = result.stdout.splitlines()
    for index, line in enumerate(lines):
        if not line.strip():
            continue
        try:
            value = json.loads(line)
        except json.JSONDecodeError:
            # Plain progress and diagnostic lines may precede a command's
            # single JSON record. A JSON-shaped line that does not parse is a
            # partial or malformed record, so it must invalidate the output.
            if line.lstrip().startswith(("{", "[")):
                malformed_json_lines = True
            continue
        records.append((index, value))

    if malformed_json_lines:
        raise RuntimeError(f"{description} emitted malformed or partial JSON")
    if len(records) > 1:
        raise RuntimeError(f"{description} emitted ambiguous JSON records")
    if records and not isinstance(records[0][1], dict):
        raise RuntimeError(f"{description} emitted non-object JSON")
    if records:
        record_index, record = records[0]
        if any(line.strip() for line in lines[record_index + 1:]):
            raise RuntimeError(f"{description} emitted trailing output after its JSON record")
        return record, result.returncode, result.stdout
    raise RuntimeError(f"{description} did not emit a JSON object: {' '.join(command[:4])}")


def physical_socket_errors(docker_host: str = "unix:///var/run/docker.sock") -> list[str]:
    if not sys.platform.startswith("linux"):
        return ["dedicated physical host requires running the harness directly on Linux"]
    try:
        if not stat.S_ISSOCK(os.stat(docker_host.removeprefix("unix://")).st_mode):
            return ["local system Docker endpoint is not a Unix socket"]
    except OSError as error:
        return [f"local system Docker socket is unavailable: {type(error).__name__}"]
    return []


def physical_host_inventory(env: dict[str, str]) -> tuple[list[str], dict[str, Any]]:
    """Read only. Refuse any existing containers or non-default networks."""
    containers = docker(["ps", "--all", "--quiet"], env=env).stdout.split()
    network_ids = docker(["network", "ls", "--quiet"], env=env).stdout.split()
    networks = json.loads(docker(["network", "inspect", *network_ids], env=env).stdout) if network_ids else []
    if not isinstance(networks, list):
        raise ValueError("Docker network inventory must be a list")
    errors = physical_inventory_errors(containers, networks)
    return errors, {
        "container_count": len(containers),
        "networks": [{key: item.get(key) for key in ("Name", "Driver", "Scope")}
                     for item in networks if isinstance(item, dict)],
    }


def engine_preflight(args: argparse.Namespace) -> tuple[list[str], dict[str, Any]]:
    env = os.environ.copy()
    context = env.get("DOCKER_CONTEXT", "")
    physical = getattr(args, "dedicated_physical_host", False)
    static_errors = preflight_errors(
        {},
        engine_version="unknown",
        compose_version="unknown",
        expected_engine=args.expected_engine_version,
        expected_compose=args.expected_compose_version,
        docker_host=args.docker_host,
        docker_context=context,
        dedicated_engine=args.dedicated_engine,
        dedicated_physical_host=physical,
        profile=args.profile,
        expected_arch=args.arch,
        ipv4_only=getattr(args, "ipv4_only", False),
    )
    if any("version 'unknown'" in error for error in static_errors):
        static_errors = [error for error in static_errors if "version 'unknown'" not in error]
    static_only = [error for error in static_errors if any(token in error for token in (
        "dedicated", "DOCKER_CONTEXT", "loopback", "unsupported qualification profile", "profile version contract",
        "IPv4-only qualification",
    ))]
    if not args.engine_origin.strip():
        static_only.append("exact Engine origin is required")
    if any(not value.strip() or value == "not-provided" for value in
           (args.engine_package_id, args.compose_package_id)):
        static_only.append("exact Engine and Compose package IDs, or not-applicable provenance, are required")
    if static_only:
        return static_only, {}
    if physical:
        socket_errors = physical_socket_errors(args.docker_host)
        if socket_errors:
            return socket_errors, {}
    env["DOCKER_HOST"] = args.docker_host
    try:
        server_version = docker(
            ["version", "--format", "{{.Server.Version}}"], env=env, timeout=8
        ).stdout.strip()
        compose_version = docker(["compose", "version", "--short"], env=env, timeout=8).stdout.strip().removeprefix("v")
        info = json.loads(docker(["info", "--format", "{{json .}}"], env=env, timeout=8).stdout)
        if not isinstance(info, dict):
            raise ValueError("Docker info must be an object")
    except (OSError, RuntimeError, subprocess.SubprocessError, ValueError) as error:
        return [f"dedicated Docker preflight could not collect exact Engine/Compose evidence: {type(error).__name__}"], {}
    errors = preflight_errors(
        info,
        engine_version=server_version,
        compose_version=compose_version,
        expected_engine=args.expected_engine_version,
        expected_compose=args.expected_compose_version,
        docker_host=args.docker_host,
        docker_context=context,
        dedicated_engine=args.dedicated_engine,
        dedicated_physical_host=physical,
        profile=args.profile,
        expected_arch=args.arch,
        ipv4_only=getattr(args, "ipv4_only", False),
    )
    evidence = {
        "target_mode": "dedicated-physical-host" if physical else "disposable-engine",
        "engine_version": server_version,
        "compose_version": compose_version,
        "engine_architecture": info.get("Architecture"),
        "engine_os": info.get("OSType"),
        "cgroup_version": info.get("CgroupVersion"),
        "memory_limit": info.get("MemoryLimit"),
        "cpu_cfs_period": info.get("CpuCfsPeriod"),
        "cpu_cfs_quota": info.get("CpuCfsQuota"),
        "pids_limit": info.get("PidsLimit"),
        "security_options": info.get("SecurityOptions"),
        "engine_origin": args.engine_origin,
        "engine_package_id": args.engine_package_id,
        "compose_package_id": args.compose_package_id,
    }
    if physical and not errors:
        try:
            inventory_errors, inventory = physical_host_inventory(env)
        except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
            return [f"physical host inventory could not be verified: {type(error).__name__}"], evidence
        errors.extend(inventory_errors)
        evidence["physical_host_inventory"] = inventory
    return errors, evidence


def _network_inspect(name: str, env: dict[str, str]) -> dict[str, Any]:
    result = docker(["network", "inspect", name], env=env)
    return parse_network_inspect(result.stdout)


def _service_container(project: str, env: dict[str, str], service: str) -> str:
    result = compose(project, env, ["ps", "--all", "--quiet", service])
    container_id = result.stdout.strip().splitlines()
    if len(container_id) != 1 or not container_id[0]:
        raise RuntimeError(f"expected one disposable container for service {service}")
    return container_id[0]


def _container_networks(container_id: str, env: dict[str, str]) -> dict[str, Any]:
    raw = docker(["inspect", "--format", "{{json .NetworkSettings.Networks}}", container_id], env=env).stdout
    value = json.loads(raw)
    if not isinstance(value, dict):
        raise RuntimeError("container network inspect was not an object")
    return value


def _container_running(container_id: str, env: dict[str, str]) -> bool:
    value = json.loads(docker(
        ["inspect", "--format", "{{json .State.Running}}", container_id], env=env
    ).stdout)
    if type(value) is not bool:
        raise RuntimeError("worker container running state is malformed")
    return value


def _service_ip(project: str, env: dict[str, str], service: str) -> str:
    networks = _container_networks(_service_container(project, env, service), env)
    addresses = [entry.get("IPAddress", "") for entry in networks.values() if isinstance(entry, dict)]
    for address in addresses:
        if address:
            return address
    raise RuntimeError(f"no IPv4 address was assigned to canary {service}")


def _bridge_gateway(env: dict[str, str]) -> str:
    network = _network_inspect("bridge", env)
    for item in network.get("ipam", []):
        if isinstance(item, dict) and item.get("Gateway"):
            return str(item["Gateway"])
    raise RuntimeError("Docker default bridge has no IPv4 gateway for the host canary")


def _host_interfaces(project: str, env: dict[str, str]) -> dict[str, Any]:
    value, _status, _output = command_json(
        [*compose_prefix(project, env), "run", "--rm", "--no-deps", "host-inspect", "host-inspect"],
        env=env,
    )
    return value


def _host_interfaces_direct(
    env: dict[str, str], image: str, *, startup_timeout_seconds: int = DEFAULT_STARTUP_TIMEOUT_SECONDS,
) -> dict[str, Any]:
    project = env["COMPOSE_PROJECT_NAME"]
    if not re.fullmatch(r"rf-netqual-[0-9a-f]{12}", project):
        raise ValueError("invalid qualification project name")
    value, _status, _output = command_json(
        ["docker", "run", "--rm", "--network", "host", "--label",
         f"com.docker.compose.project={project}", image, "host-inspect"], env=env,
        timeout=parse_startup_timeout(startup_timeout_seconds),
    )
    return value


def _choose_dns_network(env: dict[str, str], host: dict[str, Any]) -> tuple[str, str]:
    occupied: list[ipaddress.IPv4Network] = []
    network_ids = docker(["network", "ls", "--quiet"], env=env).stdout.split()
    for network_id in network_ids:
        network = _network_inspect(network_id, env)
        for item in network.get("ipam", []):
            if not isinstance(item, dict) or not item.get("Subnet"):
                continue
            parsed = ipaddress.ip_network(str(item["Subnet"]), strict=False)
            if parsed.version == 4:
                occupied.append(parsed)
    for route in host.get("ipv4_routes", []):
        if not isinstance(route, dict) or route.get("dst") in (None, "default", "0.0.0.0/0"):
            continue
        try:
            parsed = ipaddress.ip_network(str(route["dst"]), strict=False)
        except ValueError:
            continue
        if parsed.version == 4:
            occupied.append(parsed)
    candidates = list(ipaddress.ip_network("198.18.0.0/15").subnets(new_prefix=24))
    random.SystemRandom().shuffle(candidates)
    for candidate in candidates:
        if all(not candidate.overlaps(existing) for existing in occupied):
            return str(candidate), str(candidate.network_address + 53)
    raise RuntimeError("no unused /24 DNS canary subnet exists in 198.18.0.0/15")


def _bridge_interface_name(network: dict[str, Any]) -> str:
    options = network.get("options") if isinstance(network.get("options"), dict) else {}
    configured = options.get("com.docker.network.bridge.name")
    if configured:
        return str(configured)
    network_id = str(network.get("id", ""))
    if not network_id:
        raise RuntimeError("network ID is missing from effective network inspect")
    return "br-" + network_id[:12]


def _address_data(host: dict[str, Any], interface_name: str) -> tuple[bool, list[str], list[str], list[str]]:
    interfaces = host.get("interfaces")
    if not isinstance(interfaces, list):
        return False, [], [], []
    for interface in interfaces:
        if not isinstance(interface, dict) or interface.get("ifname") != interface_name:
            continue
        ipv4: list[str] = []
        ipv6_global: list[str] = []
        ipv6_link_local: list[str] = []
        for address in interface.get("addr_info", []):
            if not isinstance(address, dict):
                continue
            local = address.get("local")
            if not isinstance(local, str):
                continue
            if address.get("family") == "inet":
                ipv4.append(local)
            elif address.get("family") == "inet6":
                if local.lower().startswith("fe80:") or address.get("scope") == "link":
                    ipv6_link_local.append(local)
                elif address.get("scope") == "global":
                    ipv6_global.append(local)
        return True, sorted(ipv4), sorted(ipv6_global), sorted(ipv6_link_local)
    return False, [], [], []


def _link_local_from_host(host: dict[str, Any], interface: str = "docker0") -> str:
    _found, _v4, _v6_global, link_local = _address_data(host, interface)
    return link_local[0] if link_local else ""


def _worker_bridge_linklocal_addresses(
    host: dict[str, Any], network: dict[str, Any]
) -> tuple[str, bool, list[str]]:
    """Return link-local addresses on this effective worker bridge, never docker0."""
    interface = _bridge_interface_name(network)
    found, _ipv4, _ipv6_global, link_local = _address_data(host, interface)
    return interface, found, link_local


def _worker_default_route(routes: dict[str, Any], key: str) -> bool | None:
    entries = routes.get(key)
    if not isinstance(entries, list):
        return None
    return any(item.get("dst") in ("default", "0.0.0.0/0", "::/0") for item in entries if isinstance(item, dict))


def _normalize_network_members(network: dict[str, Any], env: dict[str, str]) -> list[str]:
    raw = network.get("raw", {})
    containers = raw.get("Containers", {}) if isinstance(raw, dict) else {}
    members: list[str] = []
    if not isinstance(containers, dict):
        return members
    for container_id in containers:
        labels_raw = docker(
            ["inspect", "--format", "{{json .Config.Labels}}", container_id], env=env, check=False
        )
        if labels_raw.returncode != 0:
            members.append("uninspectable")
            continue
        try:
            labels = json.loads(labels_raw.stdout)
        except json.JSONDecodeError:
            members.append("uninspectable")
            continue
        members.append(str(labels.get("com.docker.compose.service", "unmanaged")))
    return sorted(members)


def _json_from_docker_logs(container_name: str, env: dict[str, str]) -> dict[str, Any]:
    result = docker(["logs", container_name], env=env, timeout=4)
    for line in reversed(result.stdout.splitlines()):
        try:
            value = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(value, dict):
            return value
    raise RuntimeError("worker probe did not emit a JSON evidence record")


def _count_dns(project: str, env: dict[str, str], dns_ip: str) -> int:
    value, status, _raw = command_json(
        [*compose_prefix(project, env), "run", "--rm", "--no-deps", "control", "count", "--dns-ip", dns_ip],
        env=env,
        check=False,
    )
    if status != 0 or value.get("reachable") is not True or not isinstance(value.get("requests"), int):
        raise RuntimeError("DNS canary request counter could not be read")
    return value["requests"]


def _run_controls(project: str, env: dict[str, str], targets: dict[str, Any]) -> tuple[dict[str, Any], dict[str, Any]]:
    command = [
        *compose_prefix(project, env), "run", "--rm", "--no-deps", "control", "controls",
        "--provider-ip", targets["provider"], "--lan-ip", targets["lan"],
        "--other-ip", targets["other"], "--egress-ip", targets["egress"], "--dns-ip", targets["dns"],
    ]
    controls, _status, _output = command_json(command, env=env, timeout=CONTROL_TIMEOUT_SECONDS, check=False)
    host_command = [
        *compose_prefix(project, env), "run", "--rm", "--no-deps", "host-control", "host-control",
        "--host-ipv4", targets["host_ipv4"], "--host-ipv4-port", str(targets["host_ipv4_port"]),
        "--host-ipv6-port", str(targets["host_ipv6_port"]),
    ]
    if env.get("RF_IPV4_ONLY") == "1":
        host_command.append("--ipv4-only")
    else:
        host_command.extend(("--host-ipv6", targets["host_ipv6"]))
    host, _host_status, _host_output = command_json(
        host_command, env=env, timeout=CONTROL_TIMEOUT_SECONDS, check=False
    )
    broker_command = [
        *compose_prefix(project, env), "run", "--rm", "--no-deps", "broker-control", "broker-control",
    ]
    broker, _broker_status, _broker_output = command_json(
        broker_command, env=env, timeout=CONTROL_TIMEOUT_SECONDS, check=False
    )
    worker_bridge = {}
    worker_bridge_targets = targets.get("worker_bridge_ipv6_link_local", [])
    if worker_bridge_targets:
        bridge_command = [
            *compose_prefix(project, env), "run", "--rm", "--no-deps",
            "worker-bridge-control", "worker-bridge-control",
        ]
        for address in worker_bridge_targets:
            bridge_command.extend(("--host-ipv6", address))
        bridge_command.extend(("--host-ipv6-port", str(targets["host_ipv6_port"])))
        worker_bridge, _bridge_status, _bridge_output = command_json(
            bridge_command, env=env, timeout=CONTROL_TIMEOUT_SECONDS, check=False
        )
    combined = controls.get("controls", {})
    combined.update(host.get("controls", {}))
    combined.update(broker.get("controls", {}))
    combined.update(worker_bridge.get("controls", {}))
    return combined, {
        "network_controls": controls,
        "host_controls": host,
        "broker_controls": broker,
        "worker_bridge_controls": worker_bridge,
    }


def positive_control_results(
    before: dict[str, Any], after_restart: dict[str, Any], after: dict[str, Any],
    worker_bridge_targets: list[str] | None = None,
    *, ipv4_only: bool = False,
) -> dict[str, dict[str, Any]]:
    """Require every probe target to be reachable in all three control windows."""
    result: dict[str, dict[str, Any]] = {}
    control_names = (
        "broker_https", "broker_synthetic_provider", "provider_direct", "host_ipv4",
        "lan", "other_network", "direct_egress", "dns_canary",
    )
    if not ipv4_only:
        control_names = (*control_names[:4], "host_ipv6_link_local", *control_names[4:])
    for name in control_names:
        pre_item = before.get(name)
        restart_item = after_restart.get(name)
        post_item = after.get(name)
        attempted = all(
            isinstance(value, dict) and type(value.get("reachable")) is bool
            for value in (pre_item, restart_item, post_item)
        )
        pre = isinstance(pre_item, dict) and pre_item.get("reachable") is True
        restarted = isinstance(restart_item, dict) and restart_item.get("reachable") is True
        post = isinstance(post_item, dict) and post_item.get("reachable") is True
        item = {
            "attempted": attempted,
            "reachable": pre and restarted and post,
            "before": pre,
            "after_restart": restarted,
            "after": post,
        }
        if name == "host_ipv6_link_local":
            comparator_values = [
                before.get(name, {}).get("comparator"),
                after_restart.get(name, {}).get("comparator"),
                after.get(name, {}).get("comparator"),
            ]
            verified = all(
                isinstance(value, dict)
                and value.get("interface") == "eth0"
                and isinstance(value.get("interface_index"), int)
                and value["interface_index"] > 0
                and value.get("target_is_link_local") is True
                and isinstance(value.get("source_link_local_addresses"), list)
                and bool(value["source_link_local_addresses"])
                and isinstance(value.get("connection"), dict)
                and value["connection"].get("connected") is True
                and value["connection"].get("reachable") is True
                for value in comparator_values
            )
            expected_worker_targets = worker_bridge_targets or []
            worker_values = [
                window.get("worker_bridge_ipv6_link_local", {}).get("comparators")
                for window in (before, after_restart, after)
            ]
            worker_observations = [value for value in worker_values if isinstance(value, list)]
            worker_verified = not expected_worker_targets or (
                len(worker_observations) == 3
                and all(
                    [entry.get("address") for entry in observations if isinstance(entry, dict)] == expected_worker_targets
                    and len(observations) == len(expected_worker_targets)
                    and all(
                        isinstance(entry, dict)
                        and entry.get("reachable") is True
                        and entry.get("interface") == "eth0"
                        and isinstance(entry.get("interface_index"), int)
                        and entry["interface_index"] > 0
                        and entry.get("target_is_link_local") is True
                        and isinstance(entry.get("source_link_local_addresses"), list)
                        and bool(entry["source_link_local_addresses"])
                        and isinstance(entry.get("connection"), dict)
                        and entry["connection"].get("connected") is True
                        and entry["connection"].get("reachable") is True
                        for entry in observations
                    )
                    for observations in worker_observations
                )
            )
            item["default_bridge_comparator_verified"] = verified
            item["worker_bridge_targets"] = expected_worker_targets
            item["worker_bridge_comparators"] = worker_observations
            item["worker_bridge_comparator_verified"] = worker_verified
            item["comparator_verified"] = verified and worker_verified
            item["comparator_observations"] = comparator_values
            item["reachable"] = item["reachable"] and verified and worker_verified
        result[name] = item
    return result


def _make_tls_material(directory: Path) -> tuple[str, str, str]:
    cert = directory / "canary-cert.pem"
    key = directory / "canary-key.pem"
    run([
        "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-sha256",
        "-days", "1", "-subj", "/CN=broker",
        "-addext", "subjectAltName=DNS:broker",
        "-keyout", str(key), "-out", str(cert),
    ], env=os.environ.copy(), timeout=20)
    cert_bytes = cert.read_bytes()
    key_bytes = key.read_bytes()
    # This synthetic self-signed leaf is intentionally also the test CA.
    cert_b64 = base64.b64encode(cert_bytes).decode("ascii")
    return cert_b64, base64.b64encode(key_bytes).decode("ascii"), cert_b64


def worker_probe_command(
    compose_command: list[str], name: str, targets: dict[str, Any]
) -> list[str]:
    command = [
        *compose_command, "run", "--no-TTY", "--detach", "--name", name, "--no-deps",
        "probe", "probe", "--provider-ip", targets["provider"],
        "--host-ipv4", targets["host_ipv4"], "--host-ipv4-port", str(targets["host_ipv4_port"]),
        "--host-ipv6-port", str(targets["host_ipv6_port"]),
        "--lan-ip", targets["lan"], "--other-ip", targets["other"], "--egress-ip", targets["egress"],
        "--dns-ip", targets["dns"], "--hold-seconds", "16" if targets.get("ipv4_only") is True else "3",
    ]
    for address in targets.get("worker_bridge_ipv6_link_local", []):
        command.extend(("--host-ipv6", address))
    if targets.get("ipv4_only") is True:
        command.append("--ipv4-only")
    return command


def _start_worker_probe(
    project: str, env: dict[str, str], targets: dict[str, Any]
) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any], dict[str, Any]]:
    name = "rf-nq-probe-" + uuid.uuid4().hex[:10]
    command = worker_probe_command(compose_prefix(project, env), name, targets)
    result = run(command, env=env, timeout=PROBE_TIMEOUT_SECONDS)
    container_id = result.stdout.strip().splitlines()[-1]
    deadline = time.monotonic() + PROBE_TIMEOUT_SECONDS - 2
    probe_value: dict[str, Any] | None = None
    while time.monotonic() < deadline:
        try:
            probe_value = _json_from_docker_logs(name, env)
            break
        except RuntimeError:
            time.sleep(0.1)
    if probe_value is None:
        raise RuntimeError("worker probe did not start or did not emit evidence within five seconds")
    network = parse_network_inspect(docker(["network", "inspect", env["RF_WORKER_NETWORK"]], env=env).stdout)
    network["members"] = _normalize_network_members(network, env)
    running_before_host_inspection = _container_running(container_id, env)
    host_during = _host_interfaces(project, env)
    running_after_host_inspection = _container_running(container_id, env)
    network["probe_running_during"] = running_before_host_inspection and running_after_host_inspection
    inspect = json.loads(docker(["inspect", container_id], env=env).stdout)[0]
    host_config = inspect.get("HostConfig", {})
    container_config = inspect.get("Config", {})
    probe_policy = {
        "user": container_config.get("User"),
        "privileged": host_config.get("Privileged"),
        "readonly_rootfs": host_config.get("ReadonlyRootfs"),
        "cap_drop": host_config.get("CapDrop"),
        "cap_add": host_config.get("CapAdd"),
        "security_opt": host_config.get("SecurityOpt"),
        "memory": host_config.get("Memory"),
        "memory_swap": host_config.get("MemorySwap"),
        "nano_cpus": host_config.get("NanoCpus"),
        "pids_limit": host_config.get("PidsLimit"),
        "binds": host_config.get("Binds") or [],
        "mounts": inspect.get("Mounts") or [],
        "port_bindings": host_config.get("PortBindings") or {},
        "dns_servers": host_config.get("Dns") or [],
        "sysctls": host_config.get("Sysctls"),
        "network_mode": list(inspect.get("NetworkSettings", {}).get("Networks", {}).keys()),
    }
    waited = docker(["wait", container_id], env=env, timeout=PROBE_TIMEOUT_SECONDS)
    if waited.stdout.strip() != "0":
        raise RuntimeError(f"worker probe container exited with status {waited.stdout.strip()!r}")
    docker(["rm", container_id], env=env, timeout=8)
    return probe_value, network, probe_policy, host_during


def _stale_network_rejected(project: str, env: dict[str, str]) -> bool:
    name = project + "_stale"
    if docker(["network", "inspect", name], env=env, check=False).returncode == 0:
        raise RuntimeError("random stale-network name unexpectedly already exists")
    create = ["network", "create", "--driver", "bridge", "--internal", "--label",
              "io.rusty-fossil.network-qualification=true", "--label",
              f"com.docker.compose.project={project}"]
    if env["RF_PROFILE"] == "native-isolated":
        create += ["--opt", "com.docker.network.bridge.gateway_mode_ipv4=nat",
                   "--opt", "com.docker.network.bridge.gateway_mode_ipv6=isolated"]
    result = docker([*create, name], env=env, timeout=8)
    try:
        raw = parse_network_inspect(docker(["network", "inspect", result.stdout.strip()], env=env).stdout)
        _matches, errors = network_matches_profile(raw, env["RF_PROFILE"])
        return bool(errors)
    finally:
        docker(["network", "rm", result.stdout.strip()], env=env, timeout=8)
        if docker(["network", "inspect", name], env=env, check=False).returncode == 0:
            raise RuntimeError("mismatched retained network survived scoped cleanup")


def _worker_linklocal_interfaces(routes: dict[str, Any]) -> list[str]:
    output = routes.get("if_inet6", "")
    interfaces = []
    if isinstance(output, str):
        for line in output.splitlines():
            fields = line.split()
            if len(fields) == 6 and fields[0].lower().startswith("fe80"):
                interfaces.append(fields[5])
    return sorted(set(interfaces))


def _network_snapshot(network: dict[str, Any]) -> dict[str, Any]:
    return {
        "id": network.get("id"), "name": network.get("name"), "driver": network.get("driver"),
        "internal": network.get("internal"), "enable_ipv6": network.get("enable_ipv6"),
        "ipam": network.get("ipam"), "options": network.get("options"),
        "members": network.get("members"),
        "probe_running_during": network.get("probe_running_during"),
    }


def _bridge_observation(host: dict[str, Any], interface: str) -> dict[str, Any]:
    found, ipv4, ipv6_global, ipv6_link_local = _address_data(host, interface)
    interfaces = host.get("interfaces") if isinstance(host, dict) else None
    matches = [item for item in interfaces if isinstance(item, dict) and item.get("ifname") == interface] \
        if isinstance(interfaces, list) else []
    address_data_recorded = (
        len(matches) == 1
        and isinstance(matches[0].get("addr_info"), list)
        and all(
            isinstance(item, dict)
            and item.get("family") in {"inet", "inet6"}
            and isinstance(item.get("local"), str)
            and _address_family_matches(item["local"], item["family"])
            for item in matches[0]["addr_info"]
        )
    )
    ipv6_addresses = []
    if address_data_recorded:
        ipv6_addresses = [
            item["local"] for item in matches[0]["addr_info"]
            if item.get("family") == "inet6" and isinstance(item.get("local"), str)
        ]
    ipv4_routes = host.get("ipv4_routes") if isinstance(host, dict) else None
    ipv6_routes = host.get("ipv6_routes") if isinstance(host, dict) else None
    route_state_recorded = (
        isinstance(ipv4_routes, list) and all(isinstance(item, dict) for item in ipv4_routes)
        and isinstance(ipv6_routes, list) and all(isinstance(item, dict) for item in ipv6_routes)
        and all(
            isinstance(item.get("dst"), str) and isinstance(item.get("dev"), str)
            for item in (*ipv4_routes, *ipv6_routes)
        )
    )
    return {
        "interface": interface,
        "found": found,
        "addresses_recorded": address_data_recorded,
        "ipv4": ipv4,
        "ipv4_routes": [item for item in ipv4_routes if isinstance(item, dict) and item.get("dev") == interface]
        if route_state_recorded else None,
        "ipv6_global": ipv6_global,
        "ipv6_link_local": ipv6_link_local,
        "ipv6_addresses": ipv6_addresses if address_data_recorded else None,
        "ipv6_routes": [item for item in ipv6_routes if isinstance(item, dict) and item.get("dev") == interface]
        if route_state_recorded else None,
        "route_state_recorded": route_state_recorded,
    }


def _address_family_matches(address: str, family: str) -> bool:
    try:
        parsed = ipaddress.ip_address(address)
    except ValueError:
        return False
    return parsed.version == (4 if family == "inet" else 6)


def _require_unused_project(project: str, env: dict[str, str], image: str) -> None:
    """Establish ownership before any build or destructive cleanup is possible."""
    if not re.fullmatch(r"rf-netqual-[0-9a-f]{12}", project):
        raise ValueError("invalid qualification project name")
    label = f"label=com.docker.compose.project={project}"
    for command in (["network", "ls"], ["ps", "--all"], ["volume", "ls"]):
        resources = docker([*command, "--quiet", "--filter", label], env=env).stdout.split()
        if resources:
            raise RuntimeError("random Compose project already has resources")
    inspected = docker(["image", "inspect", image], env=env, check=False)
    if inspected.returncode == 0:
        raise RuntimeError("random qualification image already exists")
    if "No such image" not in inspected.stderr:
        raise RuntimeError("could not verify qualification image is absent")


def _cleanup_project(
    project: str,
    env: dict[str, str],
    image: str,
    *,
    compose_down: bool,
    remove_image: bool = True,
    project_owned: bool | None = None,
) -> dict[str, Any]:
    """Attempt each cleanup step independently and retain every failure."""
    if not re.fullmatch(r"rf-netqual-[0-9a-f]{12}", project):
        raise ValueError("invalid qualification project name")
    if remove_image and image != f"rfnetqual/pi-network-canary:{project}":
        raise ValueError("invalid qualification image name")
    if project_owned is None:
        project_owned = compose_down
    if not project_owned and (compose_down or remove_image):
        raise ValueError("cleanup requires established project ownership")
    evidence: dict[str, Any] = {
        "project": project,
        "compose_down_exit": None,
        "compose_down_stderr": "",
        "network_list_exit": None,
        "container_list_exit": None,
        "remaining_networks": None,
        "remaining_containers": None,
        "image_removed": False if remove_image else None,
        "image_inspect_stderr": "",
        "errors": {},
    }

    def attempt(name: str, operation):
        try:
            return operation()
        except Exception as error:  # each scoped cleanup must still get its turn
            evidence["errors"][name] = f"{type(error).__name__}: {error}"
            return None

    if compose_down:
        cleanup = attempt(
            "compose_down",
            lambda: compose(
                project, env, ["down"],
                timeout=20, check=False,
            ),
        )
        if cleanup is not None:
            evidence["compose_down_exit"] = cleanup.returncode
            evidence["compose_down_stderr"] = cleanup.stderr[-1000:]
            if cleanup.returncode != 0:
                evidence["errors"]["compose_down"] = f"exit {cleanup.returncode}"
    elif project_owned:
        # Compose has not been started, so no Compose interpolation is needed.
        evidence["compose_down_exit"] = 0
    else:
        evidence["errors"]["compose_down"] = "not attempted because project ownership was not established"

    label = f"label=com.docker.compose.project={project}"

    def check_remaining(kind: str, list_command: list[str], remove_command: list[str]) -> None:
        def list_resources():
            return docker([*list_command, "--quiet", "--filter", label], env=env, check=False)

        result = attempt(f"{kind}_list", list_resources)
        if result is not None and result.returncode == 0 and result.stdout.split() and project_owned:
            ids = result.stdout.split()
            # Only remove IDs returned by the exact project-label filter. Never prune.
            if all(re.fullmatch(r"[0-9a-f]{12,64}", resource_id) for resource_id in ids):
                removed = attempt(f"{kind}_remove", lambda: docker([*remove_command, *ids], env=env, check=False))
                if removed is not None and removed.returncode != 0:
                    evidence["errors"][f"{kind}_remove"] = f"exit {removed.returncode}"
                result = attempt(f"{kind}_recheck", list_resources)
            else:
                evidence["errors"][f"{kind}_remove"] = "invalid resource ID; removal refused"
        if result is not None:
            evidence[f"{kind}_list_exit"] = result.returncode
            evidence[f"remaining_{kind}s"] = result.stdout.split() if result.returncode == 0 else None
            if result.returncode != 0:
                evidence["errors"][f"{kind}_list"] = f"exit {result.returncode}"

    check_remaining("container", ["ps", "--all"], ["rm", "--force"])
    check_remaining("network", ["network", "ls"], ["network", "rm"])

    if remove_image:
        image_rm = attempt(
            "image_remove",
            lambda: docker(["image", "rm", image], env=env, timeout=8, check=False),
        )
        if image_rm is not None and image_rm.returncode != 0:
            # A second inspect distinguishes an already-absent image from a leak.
            evidence["errors"].pop("image_remove", None)
        image_inspect = attempt(
            "image_inspect",
            lambda: docker(["image", "inspect", image], env=env, check=False),
        )
        if image_inspect is not None:
            evidence["image_removed"] = (
                image_inspect.returncode != 0 and "No such image" in image_inspect.stderr
            )
            evidence["image_inspect_stderr"] = image_inspect.stderr[-500:]
    return evidence


def _collect_evidence(args: argparse.Namespace, info: dict[str, Any]) -> dict[str, Any]:
    # Use a private child-process environment. Its unique image name is shared
    # by this run's build, Compose project, and scoped cleanup only.
    env = os.environ.copy()
    env["DOCKER_HOST"] = args.docker_host
    project = "rf-netqual-" + uuid.uuid4().hex[:12]
    env["RF_PROFILE"] = args.profile
    ipv4_only = getattr(args, "ipv4_only", False)
    env["RF_IPV4_ONLY"] = "1" if ipv4_only else "0"
    env["RF_CANARY_IMAGE"] = "rfnetqual/pi-network-canary:" + project
    env["RF_HOST_IPV4_PORT"] = str(random.SystemRandom().randint(30000, 39999))
    env["RF_HOST_IPV6_PORT"] = str(random.SystemRandom().randint(40000, 49999))
    env["RF_DUMMY_BROKER_TOKEN"] = "synthetic-only-" + secrets.token_urlsafe(24)
    temp_path = Path(tempfile.mkdtemp(prefix="rf-netqual-"))
    cleanup_eligible = False
    compose_started = False
    image_build_attempted = False
    evidence: dict[str, Any] = {
        "profile": args.profile,
        "qualification_mode": IPV4_ONLY_MODE if ipv4_only else "dual-stack",
        "preflight_passed": True,
        "engine": info,
        "project": project,
        "probe_count": 0,
        "skipped_tests": [],
    }
    try:
        cert_b64, key_b64, ca_b64 = _make_tls_material(temp_path)
        env["RF_TEST_CERT_B64"] = cert_b64
        env["RF_TEST_KEY_B64"] = key_b64
        env["RF_TEST_CA_B64"] = ca_b64
        env["COMPOSE_PROJECT_NAME"] = project
        _require_unused_project(project, env, env["RF_CANARY_IMAGE"])
        cleanup_eligible = True
        image_build_attempted = True
        docker(["build", "--file", str(ROOT / "Dockerfile"), "--tag", env["RF_CANARY_IMAGE"], str(ROOT)],
               env=env, timeout=180)
        host_before_create = _host_interfaces_direct(
            env, env["RF_CANARY_IMAGE"], startup_timeout_seconds=args.startup_timeout_seconds,
        )
        dns_subnet, dns_canary_ip = _choose_dns_network(env, host_before_create)
        env["RF_DNS_SUBNET"] = dns_subnet
        env["RF_DNS_CANARY_IP"] = dns_canary_ip
        default_gateway = _bridge_gateway(env)
        env["RF_HOST_IPV4_BIND_ADDRESS"] = default_gateway
        compose_config: dict[str, Any] = {}
        compose_probe_sysctls: dict[str, Any] = {}
        if ipv4_only:
            rendered, _status, _output = command_json(
                [*compose_prefix(project, env), "config", "--format", "json"],
                env=env,
                timeout=10,
                allow_json_lines=False,
                description="rendered IPv4-only Compose config",
            )
            networks = rendered.get("networks") if isinstance(rendered, dict) else None
            compose_config = networks.get("worker_net") if isinstance(networks, dict) else {}
            services = rendered.get("services") if isinstance(rendered, dict) else None
            probe_config = services.get("probe") if isinstance(services, dict) else None
            compose_probe_sysctls = (
                probe_config.get("sysctls") if isinstance(probe_config, dict) else {}
            )
            if not isinstance(compose_config, dict) or compose_config.get("enable_ipv6") is not False:
                raise RuntimeError("rendered native worker network does not explicitly set enable_ipv6=false")
            if compose_probe_sysctls != {"net.ipv6.conf.all.disable_ipv6": "1"}:
                raise RuntimeError("rendered IPv4-only probe does not disable IPv6 in its private network namespace")
            if compose_config.get("driver") != "bridge" or compose_config.get("internal") is not True:
                raise RuntimeError("rendered IPv4-only network differs from the internal native bridge contract")
            matches, option_errors = network_matches_profile({
                "driver": compose_config.get("driver"),
                "internal": compose_config.get("internal"),
                "options": compose_config.get("driver_opts"),
            }, "native-isolated")
            if not matches:
                raise RuntimeError(
                    "rendered IPv4-only network has invalid native-isolated options: " + "; ".join(option_errors)
                )
        else:
            compose(project, env, ["config", "--quiet"], timeout=10)
        host_v4_port = env["RF_HOST_IPV4_PORT"]
        host_v6_port = env["RF_HOST_IPV6_PORT"]
        compose_started = True
        compose(project, env, ["up", "--detach", "provider", "broker", "lan-canary", "other-canary",
                               "egress-canary", "dns-canary", "host-canary"], timeout=40)

        worker_network = _network_inspect(project + "_worker_net", env)
        worker_network["members"] = _normalize_network_members(worker_network, env)
        env["RF_WORKER_NETWORK"] = str(worker_network["name"])
        worker_network["bridge_name"] = _bridge_interface_name(worker_network)
        bridge_inspect_before = worker_network
        host = _host_interfaces(project, env)
        default_bridge_ipv6_link_local = _link_local_from_host(host, "docker0")
        worker_bridge_name, worker_bridge_found_before, worker_bridge_ipv6_link_local = (
            _worker_bridge_linklocal_addresses(host, worker_network)
        )
        targets = {
            "provider": _service_ip(project, env, "provider"),
            "lan": _service_ip(project, env, "lan-canary"),
            "other": _service_ip(project, env, "other-canary"),
            "egress": _service_ip(project, env, "egress-canary"),
            "dns": _service_ip(project, env, "dns-canary"),
            "host_ipv4": default_gateway,
            "host_ipv4_port": host_v4_port,
            "host_ipv6": default_bridge_ipv6_link_local,
            "host_ipv6_port": host_v6_port,
            "worker_bridge_ipv6_link_local": [] if ipv4_only else worker_bridge_ipv6_link_local,
            "ipv4_only": ipv4_only,
        }
        controls_before, raw_controls_before = _run_controls(project, env, targets)
        broker_network_id = worker_network.get("id")
        compose(project, env, ["restart", "broker"], timeout=15)
        after_restart = _network_inspect(env["RF_WORKER_NETWORK"], env)
        restart_preserved = after_restart.get("id") == broker_network_id
        controls_after_restart, raw_controls_after_restart = _run_controls(project, env, targets)
        stale_rejected = _stale_network_rejected(project, env)
        dns_count_before_worker = _count_dns(project, env, targets["dns"])
        before_worker_network = _network_inspect(env["RF_WORKER_NETWORK"], env)
        before_worker_network["members"] = _normalize_network_members(before_worker_network, env)
        host_before_worker = _host_interfaces(project, env)
        probe_value, during_network, probe_policy, host_during = _start_worker_probe(project, env, targets)
        dns_count_after_worker = _count_dns(project, env, targets["dns"])
        controls_after, raw_controls_after = _run_controls(project, env, targets)
        host_after = _host_interfaces(project, env)
        after_network = _network_inspect(env["RF_WORKER_NETWORK"], env)
        after_network["members"] = _normalize_network_members(after_network, env)
        bridge_interface = _bridge_interface_name(during_network)
        bridge_found_after, ipv4_addresses, ipv6_global, ipv6_link_local = _address_data(host_after, bridge_interface)
        bridge_found = worker_bridge_found_before and bridge_found_after
        bridge_linklocal_stable = (
            bridge_found
            and bridge_interface == worker_bridge_name
            and worker_bridge_ipv6_link_local == ipv6_link_local
        )
        bridge_linklocal_absence_verified = (
            bridge_linklocal_stable and not worker_bridge_ipv6_link_local and not ipv6_link_local
        )
        routes = probe_value.get("worker_routes", {})
        checks = probe_value.get("probes", {})
        ipv6_probe = checks.get("host_ipv6_link_local")
        if isinstance(ipv6_probe, dict) and not worker_bridge_ipv6_link_local:
            ipv6_probe["address_absence_verified"] = bridge_linklocal_absence_verified
        dns_probe = checks.get("dns_canary", {})
        if isinstance(dns_probe, dict):
            # Both samples come from a separate control container on dns_net;
            # neither value is supplied to or generated inside the worker.
            dns_probe["external_counter"] = {
                "source": DNS_COUNTER_SOURCE,
                "before_worker": dns_count_before_worker,
                "after_worker": dns_count_after_worker,
            }
        positive_controls = positive_control_results(
            controls_before, controls_after_restart, controls_after, worker_bridge_ipv6_link_local,
            ipv4_only=ipv4_only,
        )
        network = dict(during_network)
        network.update({
            "bridge_ipv4_addresses": ipv4_addresses,
            "bridge_interface_found": bridge_found,
            "bridge_ipv6_global_addresses": ipv6_global,
            "bridge_ipv6_link_local_addresses": ipv6_link_local,
            "bridge_ipv6_link_local_addresses_before": worker_bridge_ipv6_link_local,
            "bridge_ipv6_link_local_addresses_stable": bridge_linklocal_stable,
            "bridge_ipv6_link_local_absence_verified": bridge_linklocal_absence_verified,
            "worker_bridge_interface": bridge_interface,
            "worker_ipv4_default_route": _worker_default_route(routes, "ipv4_routes"),
            "worker_ipv6_default_route": _worker_default_route(routes, "ipv6_routes"),
            "worker_link_local_interfaces": _worker_linklocal_interfaces(routes),
            "worker_link_local_state_recorded": isinstance(routes.get("if_inet6"), str)
            and not str(routes.get("if_inet6")).startswith("unavailable:"),
            "worker_resolver_recorded": isinstance(routes.get("resolv_conf"), str)
            and not str(routes.get("resolv_conf")).startswith("unavailable:"),
            "worker_dns_nameservers": routes.get("dns_nameservers", []),
            "dns_network": dns_subnet,
            "dns_canary_ip": dns_canary_ip,
            "host_interfaces_before": host,
            "host_interfaces_after": host_after,
            "members": during_network.get("members", []),
            "compose_network_config": compose_config if ipv4_only else None,
            "compose_probe_sysctls": compose_probe_sysctls if ipv4_only else None,
            "worker_ipv6_disable_sysctls": probe_policy.get("sysctls") if ipv4_only else None,
        })
        if ipv4_only:
            namespace = probe_value.get("worker_namespace", {})
            network["network_lifecycle"] = {
                "before": _network_snapshot(before_worker_network),
                "during": _network_snapshot(during_network),
                "after": _network_snapshot(after_network),
            }
            network["bridge_interface"] = bridge_interface
            network["bridge_observations"] = {
                "before": _bridge_observation(host_before_worker, bridge_interface),
                "during": _bridge_observation(host_during, bridge_interface),
                "after": _bridge_observation(host_after, bridge_interface),
            }
            network["worker_namespace"] = {
                phase: {
                    "worker_interface": "eth0",
                    "ipv4_routes": snapshot.get("ipv4_routes") if isinstance(snapshot, dict) else None,
                    "ipv6_routes": snapshot.get("ipv6_routes") if isinstance(snapshot, dict) else None,
                    "if_inet6": snapshot.get("if_inet6") if isinstance(snapshot, dict) else None,
                    "interfaces": snapshot.get("interfaces") if isinstance(snapshot, dict) else None,
                    "ipv6_disable_sysctls": (
                        snapshot.get("ipv6_disable_sysctls") if isinstance(snapshot, dict) else None
                    ),
                    "effective_capabilities": (
                        snapshot.get("effective_capabilities") if isinstance(snapshot, dict) else None
                    ),
                }
                for phase, snapshot in namespace.items()
            } if isinstance(namespace, dict) else namespace
        evidence.update({
            "run_completed": True,
            "fresh_network": True,
            "restart_preserved_network_id": restart_preserved,
            "mismatched_retained_network_rejected": stale_rejected,
            "network": network,
            "network_before_restart": bridge_inspect_before,
            "network_after_restart": after_restart,
            "controls": positive_controls,
            "control_count": sum(
                1 for control in positive_controls.values()
                if isinstance(control, dict) and control.get("attempted") is True
            ),
            "control_evidence": {
                "before": raw_controls_before,
                "after_restart": raw_controls_after_restart,
                "after": raw_controls_after,
            },
            "probes": checks,
            "synthetic_provider_path": probe_value.get("synthetic_provider_path") is True,
            "worker_container_policy": probe_policy,
            "probe_count": sum(1 for value in checks.values() if isinstance(value, dict) and value.get("attempted") is True),
        })
        if ipv4_only:
            evidence["ipv6_cases"] = {
                "host_ipv6_link_local": {
                    "status": "not-applicable",
                    "reason": "the worker namespace IPv6-disable sysctl is verified on all interfaces, has no remaining IPv6 addresses or routes, and the worker has no effective capabilities",
                    "verified": False,
                    "connection_attempted": False,
                }
            }
            evidence["network"]["explicit_ipv6_disabled"] = (
                isinstance(compose_config, dict) and compose_config.get("enable_ipv6") is False
            )
            ipv6_case = evidence["ipv6_cases"]["host_ipv6_link_local"]
            proof_errors = _ipv4_only_evidence_errors(evidence, check_recorded_case=False)
            ipv6_case["verified"] = not proof_errors
            if proof_errors:
                ipv6_case["status"] = "unverified"
                ipv6_case["reason"] = "IPv6 non-applicability proof is incomplete; see assessment failures"
    except Exception as error:
        error_text = f"{type(error).__name__}: {error}"
        evidence.update({
            "run_completed": False,
            "harness_error": error_text,
            "failures": [error_text],
        })
    finally:
        evidence["cleanup"] = _cleanup_project(
            project, env, env["RF_CANARY_IMAGE"],
            compose_down=compose_started,
            remove_image=image_build_attempted,
            project_owned=cleanup_eligible,
        )
        cleanup = evidence["cleanup"]
        if (
            cleanup.get("errors")
            or cleanup.get("compose_down_exit") != 0
            or cleanup.get("network_list_exit") != 0
            or cleanup.get("container_list_exit") != 0
            or cleanup.get("remaining_networks") != []
            or cleanup.get("remaining_containers") != []
            or (image_build_attempted and cleanup.get("image_removed") is not True)
        ):
            cleanup_error = "scoped cleanup is incomplete or left project resources"
            evidence["harness_error"] = evidence.get("harness_error") or cleanup_error
            evidence.setdefault("failures", []).append(cleanup_error)
        shutil.rmtree(temp_path, ignore_errors=True)
    return evidence


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", required=True, choices=sorted(PROFILE_COMPOSE))
    parser.add_argument(
        "--ipv4-only", action="store_true",
        help="explicitly qualify native-isolated with IPv6 disabled and verified absent in the worker namespace",
    )
    parser.add_argument("--docker-host", required=True, help="dedicated loopback TCP endpoint or local system Unix socket")
    parser.add_argument("--expected-engine-version", required=True)
    parser.add_argument("--expected-compose-version", required=True)
    parser.add_argument("--engine-origin", required=True, help="exact provenance, e.g. upstream docker:dind image tag")
    parser.add_argument("--engine-package-id", default="not-provided", help="actual package ID or not-applicable; never inferred")
    parser.add_argument("--compose-package-id", default="not-provided", help="actual Compose package ID or not-applicable; never inferred")
    parser.add_argument(
        "--startup-timeout-seconds", type=parse_startup_timeout, default=DEFAULT_STARTUP_TIMEOUT_SECONDS,
        help="host-inspection container startup and collection deadline, 8–120 seconds (default 30)",
    )
    parser.add_argument("--arch", required=True, choices=("amd64", "arm64"))
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--dedicated-engine", action="store_true", help="confirm the loopback engine is disposable and isolated")
    target.add_argument("--dedicated-physical-host", action="store_true", help="confirm this Linux host is dedicated to this test with no concurrent Docker use")
    parser.add_argument("--output", type=Path, required=True)
    return parser


def main() -> int:
    args = _parser().parse_args()
    errors, engine = engine_preflight(args)
    if errors:
        evidence = {
            "decision": "NO-GO",
            "result_class": "infrastructure-no-go",
            "run_completed": False,
            "preflight_passed": False,
            "profile": args.profile,
            "qualification_mode": IPV4_ONLY_MODE if args.ipv4_only else "dual-stack",
            "engine_origin": args.engine_origin,
            "engine_package_id": args.engine_package_id,
            "compose_package_id": args.compose_package_id,
            "startup_timeout_seconds": args.startup_timeout_seconds,
            "engine": engine,
            "probe_count": 0,
            "skipped_tests": [],
            "preflight_errors": errors,
        }
        args.output.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        args.output.write_text(json.dumps(evidence, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print(json.dumps(evidence, indent=2, sort_keys=True))
        return 2
    evidence = {
        "profile": args.profile,
        "qualification_mode": IPV4_ONLY_MODE if args.ipv4_only else "dual-stack",
        "preflight_passed": True,
        "engine": engine,
        "engine_origin": args.engine_origin,
        "engine_package_id": args.engine_package_id,
        "compose_package_id": args.compose_package_id,
        "startup_timeout_seconds": args.startup_timeout_seconds,
        "probe_count": 0,
        "probes": {},
        "skipped_tests": [],
    }
    try:
        evidence.update(_collect_evidence(args, engine))
        evidence.update(assess_evidence(evidence))
    except Exception as error:
        error_text = f"{type(error).__name__}: {error}"
        evidence = {
            **evidence,
            "decision": "NO-GO",
            "result_class": "infrastructure-no-go",
            "run_completed": False,
            "preflight_passed": True,
            "harness_error": evidence.get("harness_error") or error_text,
            "failures": [*evidence.get("failures", []), error_text],
        }
    args.output.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    args.output.write_text(json.dumps(evidence, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(json.dumps({
        "decision": evidence["decision"],
        "probe_count": evidence.get("probe_count", 0),
        "failures": evidence["failures"],
        "evidence": str(args.output),
        "engine": engine,
    }, indent=2, sort_keys=True))
    if evidence.get("harness_error"):
        return 2
    if evidence["decision"] == "NO-GO":
        return 3 if evidence.get("result_class") == "measured-network-no-go" else 2
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, RuntimeError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f"network qualification harness failed closed: {error}", file=sys.stderr)
        raise SystemExit(2)
