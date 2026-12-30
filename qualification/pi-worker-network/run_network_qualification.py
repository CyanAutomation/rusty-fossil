#!/usr/bin/env python3
"""Run bounded, synthetic Pi-worker network probes against a dedicated engine."""

from __future__ import annotations

import argparse
import base64
import ipaddress
import json
import os
import random
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path
from typing import Any

from network_qualification import (
    DNS_COUNTER_SOURCE,
    assess_evidence,
    network_matches_profile,
    parse_network_inspect,
    preflight_errors,
)


ROOT = Path(__file__).resolve().parent
BASE_COMPOSE = ROOT / "compose.yaml"
PROFILE_COMPOSE = {
    "native-isolated": ROOT / "compose.native.yaml",
    "inhibit-ipv4": ROOT / "compose.inhibit-ipv4.yaml",
}
COMMAND_TIMEOUT_SECONDS = 15
CONTROL_TIMEOUT_SECONDS = 25
PROBE_TIMEOUT_SECONDS = 20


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
    return ["docker", "compose", "--ansi", "never", "--project-name", project,
            "--file", str(BASE_COMPOSE), "--file", str(PROFILE_COMPOSE[env["RF_PROFILE"]])]


def compose(project: str, env: dict[str, str], args: list[str], *, timeout: int = COMMAND_TIMEOUT_SECONDS,
            check: bool = True) -> subprocess.CompletedProcess[str]:
    return run([*compose_prefix(project, env), *args], env=env, timeout=timeout, check=check)


def command_json(command: list[str], *, env: dict[str, str], timeout: int = COMMAND_TIMEOUT_SECONDS,
                 check: bool = True) -> tuple[dict[str, Any], int, str]:
    result = run(command, env=env, timeout=timeout, check=False)
    if check and result.returncode != 0:
        raise RuntimeError(f"JSON command failed ({result.returncode}): {' '.join(command[:4])}")
    for line in reversed(result.stdout.splitlines()):
        try:
            value = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(value, dict):
            return value, result.returncode, result.stdout
    raise RuntimeError(f"command did not emit a JSON object: {' '.join(command[:4])}")


def engine_preflight(args: argparse.Namespace) -> tuple[list[str], dict[str, Any]]:
    env = os.environ.copy()
    context = env.get("DOCKER_CONTEXT", "")
    static_errors = preflight_errors(
        {},
        engine_version="unknown",
        compose_version="unknown",
        expected_engine=args.expected_engine_version,
        expected_compose=args.expected_compose_version,
        docker_host=args.docker_host,
        docker_context=context,
        dedicated_engine=args.dedicated_engine,
        profile=args.profile,
        expected_arch=args.arch,
    )
    if any("version 'unknown'" in error for error in static_errors):
        static_errors = [error for error in static_errors if "version 'unknown'" not in error]
    static_only = [error for error in static_errors if any(token in error for token in (
        "dedicated", "DOCKER_CONTEXT", "loopback", "unsupported qualification profile", "profile version contract"
    ))]
    if not args.engine_origin.strip():
        static_only.append("exact Engine origin is required")
    if args.engine_package_id == "not-provided" or args.compose_package_id == "not-provided":
        static_only.append("exact Engine and Compose package IDs, or not-applicable provenance, are required")
    if static_only:
        return static_only, {}
    env["DOCKER_HOST"] = args.docker_host
    try:
        server_version = docker(
            ["version", "--format", "{{.Server.Version}}"], env=env, timeout=8
        ).stdout.strip()
        compose_version = docker(["compose", "version", "--short"], env=env, timeout=8).stdout.strip().removeprefix("v")
        info = json.loads(docker(["info", "--format", "{{json .}}"], env=env, timeout=8).stdout)
    except (OSError, RuntimeError, subprocess.SubprocessError, json.JSONDecodeError) as error:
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
        profile=args.profile,
        expected_arch=args.arch,
    )
    return errors, {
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


def _host_interfaces_direct(env: dict[str, str], image: str) -> dict[str, Any]:
    value, _status, _output = command_json(
        ["docker", "run", "--rm", "--network", "host", image, "host-inspect"], env=env, timeout=8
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
        "--host-ipv6", targets["host_ipv6"], "--host-ipv6-port", str(targets["host_ipv6_port"]),
    ]
    host, _host_status, _host_output = command_json(
        host_command, env=env, timeout=CONTROL_TIMEOUT_SECONDS, check=False
    )
    broker_command = [
        *compose_prefix(project, env), "run", "--rm", "--no-deps", "broker-control", "broker-control",
    ]
    broker, _broker_status, _broker_output = command_json(
        broker_command, env=env, timeout=CONTROL_TIMEOUT_SECONDS, check=False
    )
    combined = controls.get("controls", {})
    combined.update(host.get("controls", {}))
    combined.update(broker.get("controls", {}))
    return combined, {"network_controls": controls, "host_controls": host, "broker_controls": broker}


def positive_control_results(
    before: dict[str, Any], after_restart: dict[str, Any], after: dict[str, Any]
) -> dict[str, dict[str, Any]]:
    """Require every probe target to be reachable in all three control windows."""
    result: dict[str, dict[str, Any]] = {}
    for name in ("broker_https", "broker_synthetic_provider", *(
        "provider_direct", "host_ipv4", "host_ipv6_link_local", "lan", "other_network",
        "direct_egress", "dns_canary",
    )):
        pre = before.get(name, {}).get("reachable") is True
        restarted = after_restart.get(name, {}).get("reachable") is True
        post = after.get(name, {}).get("reachable") is True
        item = {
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
            item["comparator_verified"] = verified
            item["comparator_observations"] = comparator_values
            item["reachable"] = item["reachable"] and verified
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
    return [
        *compose_command, "run", "--no-TTY", "--detach", "--name", name, "--no-deps",
        "probe", "probe", "--provider-ip", targets["provider"],
        "--host-ipv4", targets["host_ipv4"], "--host-ipv4-port", str(targets["host_ipv4_port"]),
        "--host-ipv6", targets["host_ipv6"], "--host-ipv6-port", str(targets["host_ipv6_port"]),
        "--lan-ip", targets["lan"], "--other-ip", targets["other"], "--egress-ip", targets["egress"],
        "--dns-ip", targets["dns"], "--hold-seconds", "3",
    ]


def _start_worker_probe(project: str, env: dict[str, str], targets: dict[str, Any]) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any]]:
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
        "network_mode": list(inspect.get("NetworkSettings", {}).get("Networks", {}).keys()),
    }
    waited = docker(["wait", container_id], env=env, timeout=8)
    if waited.stdout.strip() != "0":
        raise RuntimeError(f"worker probe container exited with status {waited.stdout.strip()!r}")
    docker(["rm", container_id], env=env, timeout=8)
    return probe_value, network, probe_policy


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
        docker(["network", "rm", name], env=env, timeout=8)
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


def _collect_evidence(args: argparse.Namespace, info: dict[str, Any]) -> dict[str, Any]:
    # Use a private child-process environment. Its unique image name is shared
    # by this run's build, Compose project, and scoped cleanup only.
    env = os.environ.copy()
    env["DOCKER_HOST"] = args.docker_host
    project = "rf-netqual-" + uuid.uuid4().hex[:12]
    env["RF_PROFILE"] = args.profile
    env["RF_CANARY_IMAGE"] = "rfnetqual/pi-network-canary:" + project
    env["RF_HOST_IPV4_PORT"] = str(random.SystemRandom().randint(30000, 39999))
    env["RF_HOST_IPV6_PORT"] = str(random.SystemRandom().randint(40000, 49999))
    env["RF_DUMMY_BROKER_TOKEN"] = "synthetic-only-" + secrets.token_urlsafe(24)
    temp_path = Path(tempfile.mkdtemp(prefix="rf-netqual-"))
    compose_started = False
    evidence: dict[str, Any] = {
        "profile": args.profile,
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
        existing = docker(["network", "ls", "--quiet", "--filter", f"label=com.docker.compose.project={project}"], env=env).stdout.strip()
        if existing:
            raise RuntimeError("random Compose project already has network resources")
        docker(["build", "--file", str(ROOT / "Dockerfile"), "--tag", env["RF_CANARY_IMAGE"], str(ROOT)],
               env=env, timeout=180)
        host_before_create = _host_interfaces_direct(env, env["RF_CANARY_IMAGE"])
        dns_subnet, dns_canary_ip = _choose_dns_network(env, host_before_create)
        env["RF_DNS_SUBNET"] = dns_subnet
        env["RF_DNS_CANARY_IP"] = dns_canary_ip
        compose(project, env, ["config", "--quiet"], timeout=10)
        compose_started = True
        host_v4_port = env["RF_HOST_IPV4_PORT"]
        host_v6_port = env["RF_HOST_IPV6_PORT"]
        compose(project, env, ["up", "--detach", "provider", "broker", "lan-canary", "other-canary",
                               "egress-canary", "dns-canary", "host-canary"], timeout=40)

        worker_network = _network_inspect(project + "_worker_net", env)
        env["RF_WORKER_NETWORK"] = str(worker_network["name"])
        worker_network["bridge_name"] = _bridge_interface_name(worker_network)
        bridge_inspect_before = worker_network
        host = _host_interfaces(project, env)
        default_gateway = _bridge_gateway(env)
        bridge_ipv6_link_local = _link_local_from_host(host, "docker0")
        targets = {
            "provider": _service_ip(project, env, "provider"),
            "lan": _service_ip(project, env, "lan-canary"),
            "other": _service_ip(project, env, "other-canary"),
            "egress": _service_ip(project, env, "egress-canary"),
            "dns": _service_ip(project, env, "dns-canary"),
            "host_ipv4": default_gateway,
            "host_ipv4_port": host_v4_port,
            "host_ipv6": bridge_ipv6_link_local,
            "host_ipv6_port": host_v6_port,
        }
        controls_before, raw_controls_before = _run_controls(project, env, targets)
        broker_network_id = worker_network.get("id")
        compose(project, env, ["restart", "broker"], timeout=15)
        after_restart = _network_inspect(env["RF_WORKER_NETWORK"], env)
        restart_preserved = after_restart.get("id") == broker_network_id
        controls_after_restart, raw_controls_after_restart = _run_controls(project, env, targets)
        stale_rejected = _stale_network_rejected(project, env)
        dns_count_before_worker = _count_dns(project, env, targets["dns"])
        probe_value, during_network, probe_policy = _start_worker_probe(project, env, targets)
        dns_count_after_worker = _count_dns(project, env, targets["dns"])
        controls_after, raw_controls_after = _run_controls(project, env, targets)
        host_after = _host_interfaces(project, env)
        bridge_interface = _bridge_interface_name(during_network)
        bridge_found, ipv4_addresses, ipv6_global, ipv6_link_local = _address_data(host_after, bridge_interface)
        routes = probe_value.get("worker_routes", {})
        checks = probe_value.get("probes", {})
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
            controls_before, controls_after_restart, controls_after
        )
        network = dict(during_network)
        network.update({
            "bridge_ipv4_addresses": ipv4_addresses,
            "bridge_interface_found": bridge_found,
            "bridge_ipv6_global_addresses": ipv6_global,
            "bridge_ipv6_link_local_addresses": ipv6_link_local,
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
        })
        evidence.update({
            "run_completed": True,
            "fresh_network": True,
            "restart_preserved_network_id": restart_preserved,
            "mismatched_retained_network_rejected": stale_rejected,
            "network": network,
            "network_before_restart": bridge_inspect_before,
            "network_after_restart": after_restart,
            "controls": positive_controls,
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
    finally:
        if compose_started:
            cleanup = compose(project, env, ["down", "--remove-orphans", "--volumes", "--rmi", "local"], timeout=20, check=False)
            remaining_networks = docker(
                ["network", "ls", "--quiet", "--filter", f"label=com.docker.compose.project={project}"],
                env=env, check=False,
            )
            remaining_containers = docker(
                ["ps", "--all", "--quiet", "--filter", f"label=com.docker.compose.project={project}"],
                env=env, check=False,
            )
            docker(["image", "rm", env["RF_CANARY_IMAGE"]], env=env, timeout=8, check=False)
            image_inspect = docker(["image", "inspect", env["RF_CANARY_IMAGE"]], env=env, check=False)
            image_removed = image_inspect.returncode != 0 and "No such image" in image_inspect.stderr
            evidence["cleanup"] = {
                "compose_down_exit": cleanup.returncode,
                "compose_down_stderr": cleanup.stderr[-1000:],
                "project": project,
                "network_list_exit": remaining_networks.returncode,
                "container_list_exit": remaining_containers.returncode,
                "remaining_networks": remaining_networks.stdout.split(),
                "remaining_containers": remaining_containers.stdout.split(),
                "image_removed": image_removed,
                "image_inspect_stderr": image_inspect.stderr[-500:],
            }
            if (
                cleanup.returncode != 0
                or remaining_networks.returncode != 0
                or remaining_containers.returncode != 0
                or remaining_networks.stdout.strip()
                or remaining_containers.stdout.strip()
                or not image_removed
            ):
                evidence["harness_error"] = "scoped cleanup left project resources"
        else:
            docker(["image", "rm", env["RF_CANARY_IMAGE"]], env=env, timeout=8, check=False)
        shutil.rmtree(temp_path, ignore_errors=True)
    return evidence


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", required=True, choices=sorted(PROFILE_COMPOSE))
    parser.add_argument("--docker-host", required=True, help="loopback endpoint of a dedicated disposable engine")
    parser.add_argument("--expected-engine-version", required=True)
    parser.add_argument("--expected-compose-version", required=True)
    parser.add_argument("--engine-origin", required=True, help="exact provenance, e.g. upstream docker:dind image tag")
    parser.add_argument("--engine-package-id", default="not-provided", help="actual package ID or not-applicable; never inferred")
    parser.add_argument("--compose-package-id", default="not-provided", help="actual Compose package ID or not-applicable; never inferred")
    parser.add_argument("--arch", required=True, choices=("amd64", "arm64"))
    parser.add_argument("--dedicated-engine", action="store_true", help="confirm the loopback engine is disposable and isolated")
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
            "engine_origin": args.engine_origin,
            "engine_package_id": args.engine_package_id,
            "compose_package_id": args.compose_package_id,
            "probe_count": 0,
            "skipped_tests": [],
            "preflight_errors": errors,
        }
        args.output.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        args.output.write_text(json.dumps(evidence, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print(json.dumps(evidence, indent=2, sort_keys=True))
        return 2
    try:
        evidence = _collect_evidence(args, engine)
        assessment = assess_evidence(evidence)
        evidence.update(assessment)
    except Exception as error:
        evidence = {
            "decision": "NO-GO",
            "result_class": "infrastructure-no-go",
            "run_completed": False,
            "preflight_passed": True,
            "profile": args.profile,
            "engine_origin": args.engine_origin,
            "engine_package_id": args.engine_package_id,
            "compose_package_id": args.compose_package_id,
            "engine": engine,
            "probe_count": 0,
            "probes": {},
            "skipped_tests": [],
            "harness_error": f"{type(error).__name__}: {error}",
            "failures": [f"{type(error).__name__}: {error}"],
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
    return 3 if evidence["decision"] == "NO-GO" else 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, RuntimeError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f"network qualification harness failed closed: {error}", file=sys.stderr)
        raise SystemExit(2)
