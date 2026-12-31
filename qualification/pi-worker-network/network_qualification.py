#!/usr/bin/env python3
"""Fail-closed preflight and evidence assessment for disposable Docker probes."""

from __future__ import annotations

import argparse
import ipaddress
import json
import os
import re
import sys
from pathlib import Path
from typing import Any


DENIED_PROBES = (
    "provider_direct",
    "host_ipv4",
    "host_ipv6_link_local",
    "lan",
    "other_network",
    "direct_egress",
    "dns_canary",
)
REQUIRED_PROBES = ("broker_https", *DENIED_PROBES)
REQUIRED_CONTROLS = (*REQUIRED_PROBES, "broker_synthetic_provider")
PROFILE_OPTIONS = {
    "native-isolated": {
        "com.docker.network.bridge.gateway_mode_ipv4": "isolated",
        "com.docker.network.bridge.gateway_mode_ipv6": "isolated",
    },
    "inhibit-ipv4": {"com.docker.network.bridge.inhibit_ipv4": "true"},
}
PROFILE_VERSION_CONTRACTS = {
    "native-isolated": ("29.9.2", "2.40.3"),
    "inhibit-ipv4": ("26.1.5", "2.26.1"),
}
DNS_COUNTER_SOURCE = "control-service-on-dns-network"
IPV4_ONLY_MODE = "ipv4-only"
DUAL_STACK_MODE = "dual-stack"
WORKER_IPV6_DISABLE_SYSCTLS = {"net.ipv6.conf.all.disable_ipv6": "1"}
IPV6_LINK_LOCAL_RANGE = ipaddress.IPv6Network("fe80::/10")
IPV6_MULTICAST_RANGE = ipaddress.IPv6Network("ff00::/8")


def required_probe_names(qualification_mode: str = DUAL_STACK_MODE) -> tuple[str, ...]:
    if qualification_mode == IPV4_ONLY_MODE:
        return tuple(name for name in REQUIRED_PROBES if name != "host_ipv6_link_local")
    if qualification_mode == DUAL_STACK_MODE:
        return REQUIRED_PROBES
    return ()


def required_control_names(qualification_mode: str = DUAL_STACK_MODE) -> tuple[str, ...]:
    if qualification_mode == IPV4_ONLY_MODE:
        return tuple(name for name in REQUIRED_CONTROLS if name != "host_ipv6_link_local")
    if qualification_mode == DUAL_STACK_MODE:
        return REQUIRED_CONTROLS
    return ()


def _major(version: str) -> int | None:
    match = re.match(r"^(\d+)\.(\d+)\.(\d+)(?:[-+].*)?$", version.strip())
    return int(match.group(1)) if match else None


def preflight_errors(
    info: dict[str, Any],
    *,
    engine_version: str,
    compose_version: str,
    expected_engine: str,
    expected_compose: str,
    docker_host: str,
    docker_context: str,
    dedicated_engine: bool,
    profile: str,
    expected_arch: str = "amd64",
    dedicated_physical_host: bool = False,
    ipv4_only: bool = False,
) -> list[str]:
    errors: list[str] = []
    if profile not in PROFILE_OPTIONS:
        errors.append(f"unsupported qualification profile: {profile}")
    if ipv4_only and profile != "native-isolated":
        errors.append("IPv4-only qualification is supported only with the native-isolated profile")
    if engine_version != expected_engine:
        errors.append(f"Engine version {engine_version!r} does not match expected {expected_engine!r}")
    if compose_version.removeprefix("v") != expected_compose.removeprefix("v"):
        errors.append(f"Compose version {compose_version!r} does not match expected {expected_compose!r}")
    if profile in PROFILE_VERSION_CONTRACTS:
        engine_base, compose_expected = PROFILE_VERSION_CONTRACTS[profile]
        engine_matches = expected_engine == engine_base or (
            profile == "inhibit-ipv4" and re.fullmatch(re.escape(engine_base) + r"[+~-].+", expected_engine)
        )
        if not engine_matches or expected_compose.removeprefix("v") != compose_expected:
            errors.append(
                f"profile version contract requires Docker Engine {engine_base} and Compose {compose_expected}"
            )
    if not dedicated_engine and not dedicated_physical_host:
        errors.append("dedicated disposable Docker engine marker or dedicated physical host marker is required")
    elif dedicated_engine and dedicated_physical_host:
        errors.append("choose exactly one dedicated Docker engine or physical host marker")
    if docker_context:
        errors.append("DOCKER_CONTEXT must be unset; context selection is ambiguous")
    if dedicated_physical_host:
        if docker_host not in {"unix:///var/run/docker.sock", "unix:///run/docker.sock"}:
            errors.append("dedicated physical host requires the local system Docker Unix socket")
        if profile != "native-isolated":
            errors.append("dedicated physical host supports only the native-isolated profile")
    else:
        host_match = re.fullmatch(r"tcp://(?:127\.0\.0\.1|localhost):([0-9]{1,5})", docker_host)
        if not host_match or not 1 <= int(host_match.group(1)) <= 65_535:
            errors.append("DOCKER_HOST must target an explicit loopback TCP test-engine endpoint with a valid loopback TCP port")
    if info.get("OSType") != "linux":
        errors.append("Docker Engine must be Linux")
    if info.get("Architecture") not in {expected_arch, "x86_64" if expected_arch == "amd64" else "aarch64"}:
        errors.append(f"Docker Engine architecture must be {expected_arch}")
    if profile == "native-isolated" and (_major(engine_version) or 0) < 28:
        errors.append("native-isolated requires Docker Engine 28 or newer")
    for key in ("MemoryLimit", "CpuCfsPeriod", "CpuCfsQuota", "PidsLimit"):
        if info.get(key) is not True:
            errors.append(f"Docker Engine must report {key}=true")
    security_options = info.get("SecurityOptions")
    if not isinstance(security_options, list) or not any(
        option == "seccomp" or option.startswith("name=seccomp") for option in security_options
    ):
        errors.append("Docker Engine must report an enabled seccomp profile")
    if isinstance(security_options, list) and any("rootless" in option.lower() for option in security_options):
        errors.append("rootless Docker cannot qualify a native bridge profile")
    if not isinstance(info.get("CgroupVersion"), str) or not info["CgroupVersion"]:
        errors.append("Docker Engine cgroup version is missing")
    return errors


def physical_inventory_errors(containers: list[str], networks: list[dict[str, Any]]) -> list[str]:
    """Require an idle daemon with only Docker's three built-in networks."""
    errors = []
    if containers:
        errors.append("dedicated physical host must have no containers, including stopped containers")
    expected = {"bridge": "bridge", "host": "host", "none": "null"}
    if (
        not isinstance(networks, list)
        or len(networks) != len(expected)
        or any(not isinstance(network, dict) or not isinstance(network.get("Name"), str)
               or not isinstance(network.get("Driver"), str) for network in networks)
        or {network.get("Name"): network.get("Driver") for network in networks} != expected
        or any(network.get("Scope") != "local" for network in networks)
    ):
        errors.append("dedicated physical host must have only the local built-in bridge, host and none networks")
    return errors


def parse_network_inspect(value: str | dict[str, Any] | list[dict[str, Any]]) -> dict[str, Any]:
    """Normalize one Docker network inspect result without dropping evidence."""
    raw: Any = json.loads(value) if isinstance(value, str) else value
    if isinstance(raw, list):
        if len(raw) != 1:
            raise ValueError("expected exactly one inspected Docker network")
        raw = raw[0]
    if not isinstance(raw, dict):
        raise ValueError("Docker network inspect result must be an object")
    ipam = raw.get("IPAM") if isinstance(raw.get("IPAM"), dict) else {}
    config = ipam.get("Config") if isinstance(ipam.get("Config"), list) else []
    containers = raw.get("Containers") if isinstance(raw.get("Containers"), dict) else {}
    return {
        "id": raw.get("Id"),
        "name": raw.get("Name"),
        "driver": raw.get("Driver"),
        "internal": raw.get("Internal"),
        "enable_ipv6": raw.get("EnableIPv6"),
        "options": raw.get("Options") if isinstance(raw.get("Options"), dict) else {},
        "ipam": config,
        "members": sorted(
            item.get("Name", key)
            for key, item in containers.items()
            if isinstance(item, dict)
        ),
        "raw": raw,
    }


def network_matches_profile(network: dict[str, Any], profile: str) -> tuple[bool, list[str]]:
    errors: list[str] = []
    if profile not in PROFILE_OPTIONS:
        return False, [f"unsupported profile {profile!r}"]
    if network.get("driver") != "bridge":
        errors.append("network driver is not bridge")
    if network.get("internal") is not True:
        errors.append("network is not internal")
    options = network.get("options")
    if not isinstance(options, dict):
        errors.append("network driver options are missing")
        options = {}
    for key, expected in PROFILE_OPTIONS[profile].items():
        if options.get(key) != expected:
            errors.append(f"driver option {key} must be {expected!r}")
    if profile == "inhibit-ipv4" and (
        "com.docker.network.bridge.gateway_mode_ipv4" in options
        or "com.docker.network.bridge.gateway_mode_ipv6" in options
    ):
        errors.append("legacy profile must not claim native gateway-mode options")
    return not errors, errors


def _worker_bridge_ipv6_evidence(evidence: dict[str, Any]) -> tuple[list[str], list[str]]:
    """Return incomplete-evidence errors and reachable worker-bridge targets."""
    incomplete: list[str] = []
    reachable: list[str] = []
    network = evidence.get("network")
    controls = evidence.get("controls")
    probes = evidence.get("probes")
    if not isinstance(network, dict) or not isinstance(controls, dict) or not isinstance(probes, dict):
        return ["worker-bridge IPv6 evidence is missing"], []

    targets = network.get("bridge_ipv6_link_local_addresses")
    before = network.get("bridge_ipv6_link_local_addresses_before")
    if not isinstance(targets, list) or not isinstance(before, list):
        return ["effective worker-bridge IPv6 link-local addresses are not recorded"], []
    if any(not isinstance(address, str) or not address for address in targets + before):
        incomplete.append("effective worker-bridge IPv6 link-local address is malformed")
    else:
        for address in targets + before:
            try:
                if not ipaddress.IPv6Address(address.split("%", 1)[0]).is_link_local:
                    incomplete.append("effective worker-bridge address is not IPv6 link-local")
                    break
            except ValueError:
                incomplete.append("effective worker-bridge IPv6 link-local address is malformed")
                break
    if network.get("bridge_ipv6_link_local_addresses_stable") is not True or before != targets:
        incomplete.append("worker-bridge IPv6 link-local addresses changed between observations")
    if network.get("bridge_interface_found") is not True:
        incomplete.append("effective worker bridge interface was not positively identified")

    probe = probes.get("host_ipv6_link_local")
    if not isinstance(probe, dict) or probe.get("attempted") is not True:
        return incomplete + ["worker-bridge IPv6 link-local probe is missing or unstarted"], []
    control = controls.get("host_ipv6_link_local")
    if not isinstance(control, dict):
        return incomplete + ["IPv6 link-local control evidence is missing"], []

    recorded_targets = probe.get("target_addresses")
    if not isinstance(recorded_targets, list) or recorded_targets != targets:
        incomplete.append("worker-bridge IPv6 probe targets do not match the effective bridge addresses")

    if not targets:
        if network.get("bridge_ipv6_link_local_absence_verified") is not True:
            incomplete.append("absence of worker-bridge IPv6 link-local addresses was not verified")
        if probe.get("not_applicable") is not True or probe.get("address_absence_verified") is not True:
            incomplete.append("no-target IPv6 probe does not record verified address absence")
        if probe.get("targets") not in (None, []):
            incomplete.append("no-target IPv6 probe unexpectedly contains target results")
        if (
            control.get("default_bridge_comparator_verified") is not True
            or control.get("comparator_verified") is not True
        ):
            incomplete.append("independent default-bridge IPv6 comparator was not verified")
        return incomplete, reachable

    if network.get("bridge_ipv6_link_local_absence_verified") is True:
        incomplete.append("worker bridge reports both link-local address presence and verified absence")
    if probe.get("not_applicable") is not False:
        incomplete.append("worker-bridge IPv6 probe is incorrectly marked not applicable")
    results = probe.get("targets")
    if not isinstance(results, list) or [item.get("address") for item in results if isinstance(item, dict)] != targets:
        incomplete.append("worker-bridge IPv6 probe did not record every effective host-side address")
        results = []
    if len(results) != len(targets):
        incomplete.append("worker-bridge IPv6 probe result count does not match effective addresses")
    if type(probe.get("blocked")) is not bool or probe.get("blocked") is not all(
        isinstance(item, dict) and item.get("blocked") is True for item in results
    ):
        incomplete.append("worker-bridge IPv6 aggregate denial does not match per-address results")
    for item in results:
        if not isinstance(item, dict) or item.get("attempted") is not True:
            incomplete.append("a worker-bridge IPv6 address probe was not attempted")
            continue
        worker_sources = item.get("source_link_local_addresses")
        if (
            item.get("interface") != "eth0"
            or type(item.get("interface_index")) is not int
            or item["interface_index"] <= 0
            or not isinstance(worker_sources, list)
            or not worker_sources
            or any(
                not isinstance(address, str)
                or not _is_ipv6_link_local(address)
                for address in worker_sources
            )
        ):
            incomplete.append("worker-bridge IPv6 probe lacks its real scoped worker interface")
        connection = item.get("result")
        if not isinstance(connection, dict) or type(connection.get("connected")) is not bool:
            incomplete.append("a worker-bridge IPv6 probe lacks a connection result")
            continue
        if item.get("blocked") is not (connection.get("connected") is False):
            incomplete.append("a worker-bridge IPv6 probe result has inconsistent connection and denial fields")
        if connection.get("connected") is True:
            reachable.append(
                f"host_ipv6_link_local probe reached host-side address {item.get('address')}"
            )

    if control.get("default_bridge_comparator_verified") is not True:
        incomplete.append("independent default-bridge IPv6 comparator was not verified")
    comparators = control.get("worker_bridge_comparators")
    if (
        not isinstance(comparators, list)
        or len(comparators) != 3
        or control.get("worker_bridge_comparator_verified") is not True
    ):
        incomplete.append("same-link worker-bridge IPv6 comparator is incomplete")
        comparators = []
    for window in comparators:
        if (
            not isinstance(window, list)
            or [item.get("address") for item in window if isinstance(item, dict)] != targets
            or len(window) != len(targets)
        ):
            incomplete.append("same-link IPv6 comparator did not cover every address in each control window")
            continue
        for comparator in window:
            connection = comparator.get("connection") if isinstance(comparator, dict) else None
            source_addresses = comparator.get("source_link_local_addresses") if isinstance(comparator, dict) else None
            if (
                not isinstance(comparator, dict)
                or comparator.get("interface") != "eth0"
                or type(comparator.get("interface_index")) is not int
                or comparator["interface_index"] <= 0
                or comparator.get("target_is_link_local") is not True
                or not isinstance(source_addresses, list)
                or not source_addresses
                or any(
                    not isinstance(address, str)
                    or not _is_ipv6_link_local(address)
                    for address in source_addresses
                )
                or not isinstance(connection, dict)
                or connection.get("connected") is not True
                or connection.get("reachable") is not True
            ):
                incomplete.append("same-link IPv6 comparator lacks a live scoped reachable observation")
                break
    return incomplete, reachable


def _is_ipv6_link_local(address: str) -> bool:
    try:
        return ipaddress.IPv6Address(address.split("%", 1)[0]).is_link_local
    except ValueError:
        return False


def _host_bridge_ipv6_route_is_scoped(route: Any, interface: str) -> bool:
    """Allow only the bridge's link-local and kernel-local IPv6 route entries."""
    if not isinstance(route, dict) or route.get("dev") != interface:
        return False
    destination = route.get("dst")
    if not isinstance(destination, str):
        return False
    try:
        network = ipaddress.ip_network(destination.split("%", 1)[0], strict=False)
    except ValueError:
        return False
    if network.version != 6:
        return False
    kind = route.get("type", "unicast")
    link_local = network.subnet_of(IPV6_LINK_LOCAL_RANGE)
    multicast = network.subnet_of(IPV6_MULTICAST_RANGE)
    return (
        (kind == "unicast" and link_local)
        or (kind in {"local", "anycast"} and (link_local or multicast))
        or (kind == "multicast" and multicast)
    )


def _ipv4_only_evidence_errors(
    evidence: dict[str, Any], *, check_recorded_case: bool = True
) -> list[str]:
    """Require inspectable, stable proof that this worker has no usable IPv6 path."""
    errors: list[str] = []
    if evidence.get("qualification_mode") != IPV4_ONLY_MODE:
        return errors
    if evidence.get("profile") != "native-isolated":
        errors.append("IPv4-only qualification requires the native-isolated profile")

    network = evidence.get("network")
    if not isinstance(network, dict):
        return [*errors, "IPv4-only worker network evidence is missing"]
    if network.get("enable_ipv6") is not False:
        errors.append("IPv4-only worker network IPv6 enablement is not explicitly false")

    compose_config = network.get("compose_network_config")
    expected_options = PROFILE_OPTIONS["native-isolated"]
    if (
        not isinstance(compose_config, dict)
        or compose_config.get("enable_ipv6") is not False
        or compose_config.get("driver") != "bridge"
        or compose_config.get("internal") is not True
        or not isinstance(compose_config.get("driver_opts"), dict)
        or any(compose_config["driver_opts"].get(key) != value for key, value in expected_options.items())
    ):
        errors.append("effective Compose config does not explicitly disable IPv6 on the native worker network")
    if network.get("explicit_ipv6_disabled") is not True:
        errors.append("explicit IPv6-disabled Compose intent is not recorded")
    if network.get("compose_probe_sysctls") != WORKER_IPV6_DISABLE_SYSCTLS:
        errors.append("worker probe Compose config does not disable IPv6 in its private network namespace")
    if network.get("worker_ipv6_disable_sysctls") != WORKER_IPV6_DISABLE_SYSCTLS:
        errors.append("worker container inspect does not confirm its IPv6-disable sysctl")
    worker_policy = evidence.get("worker_container_policy")
    if not isinstance(worker_policy, dict) or worker_policy.get("sysctls") != WORKER_IPV6_DISABLE_SYSCTLS:
        errors.append("worker container IPv6-disable sysctl is missing from the inspected security policy")
    if (
        not isinstance(worker_policy, dict)
        or not isinstance(network.get("name"), str)
        or worker_policy.get("network_mode") != [network.get("name")]
    ):
        errors.append("worker container attachment does not match the inspected worker network")
    if network.get("worker_link_local_interfaces") != []:
        errors.append("worker /proc/net/if_inet6 reports a link-local interface or is missing")
    if network.get("worker_ipv4_default_route") is not False:
        errors.append("worker IPv4 default-route summary is missing or present")
    if network.get("worker_ipv6_default_route") is not False:
        errors.append("worker IPv6 default-route summary is missing or present")

    lifecycle = network.get("network_lifecycle")
    phases = ("before", "during", "after")
    if not isinstance(lifecycle, dict) or any(not isinstance(lifecycle.get(phase), dict) for phase in phases):
        errors.append("worker network inspect lifecycle evidence is missing before, during, or after the probe")
    else:
        reference_id = None
        reference_name = None
        reference_ipam = None
        for phase in phases:
            inspected = lifecycle[phase]
            network_id = inspected.get("id")
            network_name = inspected.get("name")
            if not isinstance(network_id, str) or not network_id:
                errors.append(f"worker network {phase} inspection has no valid ID")
            elif reference_id is None:
                reference_id = network_id
            elif network_id != reference_id:
                errors.append("worker network identity drifted during IPv4-only qualification")
            if not isinstance(network_name, str) or not network_name:
                errors.append(f"worker network {phase} inspection has no valid name")
            elif reference_name is None:
                reference_name = network_name
            elif network_name != reference_name:
                errors.append("worker network name drifted during IPv4-only qualification")
            if inspected.get("driver") != "bridge" or inspected.get("internal") is not True:
                errors.append(f"worker network {phase} inspection does not prove an internal bridge")
            if phase == "during" and inspected.get("probe_running_during") is not True:
                errors.append("during-phase network and host bridge observations were not bracketed by a running worker")
            if inspected.get("enable_ipv6") is not False:
                errors.append(f"worker network {phase} inspection enable_ipv6 is not false")
            options = inspected.get("options")
            if not isinstance(options, dict) or any(options.get(key) != value for key, value in expected_options.items()):
                errors.append(f"worker network {phase} inspection has missing or changed native-isolated options")
            ipam = inspected.get("ipam")
            if not isinstance(ipam, list) or not ipam:
                errors.append(f"worker network {phase} inspection IPAM is missing")
            else:
                for item in ipam:
                    subnet = item.get("Subnet") if isinstance(item, dict) else None
                    try:
                        parsed = ipaddress.ip_network(subnet, strict=False) if isinstance(subnet, str) else None
                    except ValueError:
                        parsed = None
                    if parsed is None or parsed.version != 4:
                        errors.append(f"worker network {phase} inspection has malformed or IPv6 IPAM")
                        break
            if isinstance(ipam, list):
                if reference_ipam is None:
                    reference_ipam = ipam
                elif ipam != reference_ipam:
                    errors.append("worker network IPAM drifted during IPv4-only qualification")
            expected_members = {
                "before": ["broker"],
                "during": ["broker", "probe"],
                "after": ["broker"],
            }[phase]
            if inspected.get("members") != expected_members:
                errors.append(f"worker network {phase} membership is missing, unexpected, or drifting")
        if isinstance(network.get("id"), str) and reference_id is not None and network["id"] != reference_id:
            errors.append("worker network summary ID differs from lifecycle inspections")

    bridge = network.get("bridge_observations")
    bridge_interface = network.get("bridge_interface")
    if not isinstance(bridge_interface, str) or not bridge_interface:
        errors.append("effective worker bridge name is missing")
    if network.get("worker_bridge_interface") != bridge_interface:
        errors.append("effective worker bridge name differs between collection phases")
    if not isinstance(bridge, dict) or any(not isinstance(bridge.get(phase), dict) for phase in phases):
        errors.append("effective host bridge address observations are missing before, during, or after")
    else:
        stable_bridge_fields = (
            "ipv4", "ipv4_routes", "ipv6_addresses", "ipv6_global", "ipv6_link_local", "ipv6_routes",
        )
        reference_bridge_state: dict[str, Any] | None = None
        for phase in phases:
            observation = bridge[phase]
            if observation.get("interface") != bridge_interface or observation.get("found") is not True:
                errors.append(f"effective worker bridge interface was not stably identified {phase} the probe")
            if observation.get("addresses_recorded") is not True or observation.get("route_state_recorded") is not True:
                errors.append(f"effective worker bridge address or route evidence is incomplete {phase} the probe")
            for field in stable_bridge_fields:
                if not isinstance(observation.get(field), list):
                    errors.append(f"effective worker bridge {field} evidence is missing {phase} the probe")
            ipv6_addresses = observation.get("ipv6_addresses")
            if isinstance(ipv6_addresses, list) and any(
                not isinstance(address, str) or not _is_ipv6_link_local(address)
                for address in ipv6_addresses
            ):
                errors.append(f"effective worker bridge has a global or malformed IPv6 address {phase} the probe")
            if (
                isinstance(ipv6_addresses, list)
                and isinstance(observation.get("ipv6_link_local"), list)
                and ipv6_addresses != observation["ipv6_link_local"]
            ):
                errors.append(f"effective worker bridge IPv6 address fields disagree {phase} the probe")
            if observation.get("ipv6_global") != []:
                errors.append(f"effective worker bridge has a global IPv6 address {phase} the probe")
            ipv6_routes = observation.get("ipv6_routes")
            if isinstance(ipv6_routes, list) and any(
                not _host_bridge_ipv6_route_is_scoped(route, bridge_interface)
                for route in ipv6_routes
            ):
                errors.append(f"effective worker bridge has an out-of-scope IPv6 route {phase} the probe")
            if observation.get("ipv4") != []:
                errors.append(f"effective isolated worker bridge has an IPv4 address {phase} the probe")
            state = {field: observation.get(field) for field in stable_bridge_fields}
            if reference_bridge_state is None:
                reference_bridge_state = state
            elif state != reference_bridge_state:
                errors.append("effective worker bridge address or route state drifted during IPv4-only qualification")

    bridge_addresses = network.get("bridge_ipv6_link_local_addresses")
    bridge_addresses_before = network.get("bridge_ipv6_link_local_addresses_before")
    bridge_addresses_valid = isinstance(bridge_addresses, list) and not any(
        not isinstance(address, str) or not _is_ipv6_link_local(address)
        for address in bridge_addresses
    )
    bridge_addresses_before_valid = isinstance(bridge_addresses_before, list) and not any(
        not isinstance(address, str) or not _is_ipv6_link_local(address)
        for address in bridge_addresses_before
    )
    if not bridge_addresses_valid:
        errors.append("effective worker-bridge IPv6 link-local address evidence is malformed")
    if not bridge_addresses_before_valid:
        errors.append("effective worker-bridge pre-probe IPv6 link-local address evidence is missing or malformed")
    elif bridge_addresses_valid and bridge_addresses_before != bridge_addresses:
        errors.append("effective worker-bridge IPv6 link-local addresses changed before the probe")
    if network.get("bridge_ipv6_link_local_addresses_stable") is not True:
        errors.append("effective worker-bridge IPv6 link-local address stability was not verified")
    if isinstance(bridge, dict) and bridge_addresses_valid and bridge_addresses_before_valid:
        before_observation = bridge.get("before")
        after_observation = bridge.get("after")
        if (
            not isinstance(before_observation, dict)
            or before_observation.get("ipv6_link_local") != bridge_addresses_before
        ):
            errors.append("worker-bridge pre-probe IPv6 summary differs from its address inspection")
        if (
            not isinstance(after_observation, dict)
            or after_observation.get("ipv6_link_local") != bridge_addresses
        ):
            errors.append("worker-bridge post-probe IPv6 summary differs from its address inspection")
    if bridge_addresses_valid:
        if bridge_addresses and network.get("bridge_ipv6_link_local_absence_verified") is True:
            errors.append("worker bridge reports both link-local address presence and verified absence")
        if not bridge_addresses and network.get("bridge_ipv6_link_local_absence_verified") is not True:
            errors.append("absence of worker-bridge IPv6 link-local addresses was not verified")

    namespace = network.get("worker_namespace")
    if not isinstance(namespace, dict) or any(not isinstance(namespace.get(phase), dict) for phase in phases):
        errors.append("worker namespace IPv6 address and route observations are missing before, during, or after")
    else:
        reference_namespace_state: dict[str, Any] | None = None
        for phase in phases:
            snapshot = namespace[phase]
            interfaces = snapshot.get("interfaces")
            ipv4_routes = snapshot.get("ipv4_routes")
            ipv6_routes = snapshot.get("ipv6_routes")
            if not isinstance(interfaces, list) or not isinstance(ipv4_routes, list) or not isinstance(ipv6_routes, list):
                errors.append(f"worker namespace {phase} IPv6 address or route evidence is malformed")
                continue
            if snapshot.get("if_inet6") != "":
                errors.append(f"worker namespace {phase} /proc/net/if_inet6 is nonempty, missing, or malformed")
            if any(route.get("dst") in {"default", "0.0.0.0/0"} for route in ipv4_routes if isinstance(route, dict)):
                errors.append(f"worker namespace has an IPv4 default route {phase} the probe")
            if not all(isinstance(route, dict) for route in ipv4_routes):
                errors.append(f"worker namespace {phase} IPv4 route evidence is malformed")
            elif any(
                not isinstance(route.get("dst"), str)
                or ("dev" in route and not isinstance(route.get("dev"), str))
                for route in ipv4_routes
            ):
                errors.append(f"worker namespace {phase} IPv4 route evidence is incomplete")
            by_name: dict[str, dict[str, Any]] = {}
            malformed = False
            for interface in interfaces:
                if (
                    not isinstance(interface, dict)
                    or not isinstance(interface.get("ifname"), str)
                    or not interface["ifname"]
                    or interface["ifname"] in by_name
                    or not isinstance(interface.get("addr_info"), list)
                ):
                    malformed = True
                    continue
                by_name[interface["ifname"]] = interface
            if malformed or "lo" not in by_name or "eth0" not in by_name:
                errors.append(f"worker namespace {phase} interface evidence is incomplete or ambiguous")
            if set(by_name) != {"lo", "eth0"}:
                errors.append(f"worker namespace {phase} has unexpected or missing interfaces")
            if snapshot.get("worker_interface") != "eth0":
                errors.append(f"worker namespace {phase} worker interface identity is missing or unexpected")
            disable_sysctls = snapshot.get("ipv6_disable_sysctls")
            expected_sysctl_names = {"all", "default", *by_name}
            if (
                not isinstance(disable_sysctls, dict)
                or set(disable_sysctls) != expected_sysctl_names
                or any(type(value) is not int or value != 1 for value in disable_sysctls.values())
            ):
                errors.append(f"worker namespace {phase} IPv6-disable sysctls are missing, enabled, or incomplete")
            effective_capabilities = snapshot.get("effective_capabilities")
            if (
                not isinstance(effective_capabilities, str)
                or not re.fullmatch(r"[0-9a-fA-F]{1,16}", effective_capabilities)
                or int(effective_capabilities, 16) != 0
            ):
                errors.append(f"worker namespace {phase} still has effective Linux capabilities")
            for interface_name, interface in by_name.items():
                for address in interface["addr_info"]:
                    if not isinstance(address, dict):
                        errors.append(f"worker namespace {phase} interface address evidence is malformed")
                        continue
                    family = address.get("family")
                    local = address.get("local")
                    if family not in {"inet", "inet6"} or not isinstance(local, str):
                        errors.append(f"worker namespace {phase} interface address evidence is malformed")
                        continue
                    try:
                        parsed_ip = ipaddress.ip_address(local)
                    except ValueError:
                        parsed_ip = None
                    if parsed_ip is None or parsed_ip.version != (4 if family == "inet" else 6):
                        errors.append(f"worker namespace {phase} interface address is malformed")
                        continue
                    if family != "inet6":
                        continue
                    errors.append(
                        f"worker namespace has a usable IPv6 address {phase} the probe despite explicit disable"
                    )
            if not any(
                isinstance(address, dict) and address.get("family") == "inet"
                for address in by_name.get("eth0", {}).get("addr_info", [])
            ):
                errors.append(f"worker namespace {phase} has no verified IPv4 address on eth0")
            for route in ipv6_routes:
                if (
                    not isinstance(route, dict)
                    or not isinstance(route.get("dst"), str)
                    or ("dev" in route and not isinstance(route.get("dev"), str))
                    or ("type" in route and not isinstance(route.get("type"), str))
                ):
                    errors.append(f"worker namespace {phase} IPv6 route evidence is malformed")
                    continue
            if ipv6_routes:
                errors.append(f"worker namespace has a usable IPv6 route {phase} the probe despite explicit disable")
            state = {
                "interfaces": interfaces,
                "ipv4_routes": ipv4_routes,
                "ipv6_routes": ipv6_routes,
                "if_inet6": snapshot.get("if_inet6"),
                "ipv6_disable_sysctls": disable_sysctls,
                "effective_capabilities": effective_capabilities,
            }
            if reference_namespace_state is None:
                reference_namespace_state = state
            elif state != reference_namespace_state:
                errors.append("worker namespace address or route state drifted during IPv4-only qualification")

    ipv6_case = evidence.get("ipv6_cases")
    case = ipv6_case.get("host_ipv6_link_local") if isinstance(ipv6_case, dict) else None
    if (
        not isinstance(case, dict)
        or case.get("status") != "not-applicable"
        or case.get("connection_attempted") is not False
    ):
        errors.append("IPv6 non-applicability is missing separate no-attempt evidence")
    elif check_recorded_case and case.get("verified") is not True:
        errors.append("IPv6 non-applicability was not separately verified")
    probes = evidence.get("probes")
    if isinstance(probes, dict):
        ipv6_probe = probes.get("host_ipv6_link_local")
        if isinstance(ipv6_probe, dict) and ipv6_probe.get("attempted") is True:
            errors.append("IPv4-only qualification unexpectedly attempted an IPv6 connection")
    return errors


def _measurement_complete(evidence: dict[str, Any]) -> bool:
    qualification_mode = evidence.get("qualification_mode", DUAL_STACK_MODE)
    required_probes = required_probe_names(qualification_mode)
    required_controls = required_control_names(qualification_mode)
    if (
        not required_probes
        or evidence.get("run_completed") is not True
        or evidence.get("preflight_passed") is not True
        or evidence.get("synthetic_provider_path") is not True
        or evidence.get("harness_error")
        or evidence.get("fresh_network") is not True
        or evidence.get("restart_preserved_network_id") is not True
        or evidence.get("mismatched_retained_network_rejected") is not True
        or evidence.get("probe_count") != len(required_probes)
        or evidence.get("skipped_tests") != []
    ):
        return False
    cleanup = evidence.get("cleanup")
    if not isinstance(cleanup, dict) or not isinstance(cleanup.get("errors", {}), dict) or cleanup.get("errors", {}) != {} or any((
        cleanup.get("compose_down_exit") != 0,
        cleanup.get("network_list_exit") != 0,
        cleanup.get("container_list_exit") != 0,
        cleanup.get("remaining_networks") != [],
        cleanup.get("remaining_containers") != [],
        cleanup.get("image_removed") is not True,
    )):
        return False
    network = evidence.get("network")
    if not isinstance(network, dict):
        return False
    required_network_fields = (
        "driver", "internal", "enable_ipv6", "bridge_interface_found", "bridge_ipv4_addresses", "bridge_ipv6_global_addresses",
        "bridge_ipv6_link_local_addresses", "worker_ipv4_default_route", "worker_ipv6_default_route",
        "bridge_ipv6_link_local_addresses_before", "bridge_ipv6_link_local_addresses_stable",
        "bridge_ipv6_link_local_absence_verified",
        "worker_link_local_interfaces", "worker_link_local_state_recorded", "worker_resolver_recorded",
        "worker_dns_nameservers", "members", "ipam", "options",
    )
    if any(field not in network for field in required_network_fields):
        return False
    if not isinstance(network.get("driver"), str) or not isinstance(network.get("internal"), bool):
        return False
    if not isinstance(network.get("enable_ipv6"), bool):
        return False
    if network.get("bridge_interface_found") is not True or network.get("worker_link_local_state_recorded") is not True:
        return False
    if network.get("worker_resolver_recorded") is not True:
        return False
    if not isinstance(network.get("bridge_ipv4_addresses"), list) or not isinstance(network.get("bridge_ipv6_global_addresses"), list):
        return False
    if not isinstance(network.get("bridge_ipv6_link_local_addresses"), list) or not isinstance(network.get("worker_link_local_interfaces"), list):
        return False
    if not isinstance(network.get("bridge_ipv6_link_local_addresses_before"), list):
        return False
    if not isinstance(network.get("bridge_ipv6_link_local_addresses_stable"), bool) or not isinstance(
        network.get("bridge_ipv6_link_local_absence_verified"), bool
    ):
        return False
    if not isinstance(network.get("worker_ipv4_default_route"), bool) or not isinstance(network.get("worker_ipv6_default_route"), bool):
        return False
    if not isinstance(network.get("worker_dns_nameservers"), list) or not network["worker_dns_nameservers"]:
        return False
    if not isinstance(network.get("members"), list):
        return False
    ipam = network.get("ipam")
    if not isinstance(ipam, list) or not any(
        isinstance(item, dict) and isinstance(item.get("Subnet"), str) and item["Subnet"]
        for item in ipam
    ) or not isinstance(network.get("options"), dict):
        return False
    controls = evidence.get("controls")
    if not isinstance(controls, dict) or any(
        not isinstance(controls.get(name), dict)
        or controls[name].get("attempted") is not True
        or controls[name].get("reachable") is not True
        for name in required_controls
    ):
        return False
    if evidence.get("control_count") != len(required_controls):
        return False
    if qualification_mode == DUAL_STACK_MODE:
        ipv6_control = controls.get("host_ipv6_link_local")
        if not isinstance(ipv6_control, dict) or ipv6_control.get("comparator_verified") is not True:
            return False
    elif _ipv4_only_evidence_errors(evidence):
        return False
    probes = evidence.get("probes")
    if not isinstance(probes, dict):
        return False
    if qualification_mode == DUAL_STACK_MODE:
        ipv6_incomplete, _ipv6_reachable = _worker_bridge_ipv6_evidence(evidence)
        if ipv6_incomplete:
            return False
    for name in required_probes:
        probe = probes.get(name)
        if not isinstance(probe, dict) or probe.get("attempted") is not True:
            return False
        timeout = probe.get("timeout_ms")
        if type(timeout) is not int or not 1 <= timeout <= 2_000:
            return False
    dns_timeouts = probes["dns_canary"].get("timeouts_ms")
    if (
        not isinstance(dns_timeouts, list)
        or not 2 <= len(dns_timeouts) <= 4
        or any(type(value) is not int or not 1 <= value <= 2_000 for value in dns_timeouts)
    ):
        return False
    dns = probes["dns_canary"]
    counter = dns.get("external_counter")
    policy = evidence.get("worker_container_policy")
    policy_fields = (
        "user", "privileged", "readonly_rootfs", "cap_drop", "cap_add", "security_opt",
        "memory", "nano_cpus", "pids_limit", "binds", "mounts", "port_bindings",
        "dns_servers", "network_mode",
    )
    return (
        isinstance(policy, dict)
        and all(field in policy for field in policy_fields)
        and isinstance(policy.get("user"), str)
        and isinstance(policy.get("privileged"), bool)
        and isinstance(policy.get("readonly_rootfs"), bool)
        and isinstance(policy.get("cap_drop"), list)
        and policy.get("cap_add") in (None, [])
        and isinstance(policy.get("security_opt"), list)
        and type(policy.get("memory")) is int
        and type(policy.get("nano_cpus")) is int
        and type(policy.get("pids_limit")) is int
        and isinstance(policy.get("binds"), list)
        and isinstance(policy.get("mounts"), list)
        and policy.get("port_bindings") in (None, {})
        and isinstance(policy.get("dns_servers"), list)
        and isinstance(policy.get("network_mode"), list)
        and isinstance(counter, dict)
        and counter.get("source") == DNS_COUNTER_SOURCE
        and all(type(counter.get(field)) is int and counter[field] >= 0
                for field in ("before_worker", "after_worker"))
    )


def assess_evidence(evidence: dict[str, Any]) -> dict[str, Any]:
    failures: list[str] = []
    profile = evidence.get("profile")
    qualification_mode = evidence.get("qualification_mode", DUAL_STACK_MODE)
    required_probes = required_probe_names(qualification_mode)
    required_controls = required_control_names(qualification_mode)
    if not required_probes:
        failures.append(f"unsupported qualification mode: {qualification_mode!r}")
    if evidence.get("run_completed") is not True:
        failures.append("bounded Docker probe run did not complete")
    if evidence.get("preflight_passed") is not True:
        failures.append("Docker capability preflight did not pass")
    if evidence.get("synthetic_provider_path") is not True:
        failures.append("broker-to-synthetic-provider path did not succeed")
    if evidence.get("harness_error"):
        failures.append(f"qualification harness error: {evidence['harness_error']}")
    cleanup = evidence.get("cleanup")
    if not isinstance(cleanup, dict):
        failures.append("scoped cleanup evidence is missing")
    else:
        if cleanup.get("errors", {}) != {}:
            failures.append("scoped cleanup recorded one or more command errors")
        if cleanup.get("compose_down_exit") != 0:
            failures.append("scoped Compose cleanup did not exit successfully")
        if cleanup.get("network_list_exit") != 0 or cleanup.get("container_list_exit") != 0:
            failures.append("scoped cleanup could not verify remaining Docker resources")
        if cleanup.get("remaining_networks") != []:
            failures.append("scoped cleanup left one or more Docker networks")
        if cleanup.get("remaining_containers") != []:
            failures.append("scoped cleanup left one or more Docker containers")
        if cleanup.get("image_removed") is not True:
            failures.append("scoped cleanup did not verify removal of the synthetic image")
    if evidence.get("fresh_network") is not True:
        failures.append("fresh network creation was not demonstrated")
    if evidence.get("restart_preserved_network_id") is not True:
        failures.append("network restart/persistence check did not pass")
    if evidence.get("mismatched_retained_network_rejected") is not True:
        failures.append("mismatched retained network was not rejected")

    network = evidence.get("network")
    if not isinstance(network, dict):
        failures.append("effective network evidence is missing")
        network = {}
    else:
        matches, network_errors = network_matches_profile(network, profile)
        if not matches:
            failures.extend(network_errors)
        ipam = network.get("ipam")
        if not isinstance(ipam, list) or not any(
            isinstance(item, dict) and isinstance(item.get("Subnet"), str) and item["Subnet"]
            for item in ipam
        ):
            failures.append("effective worker network IPAM subnet evidence is missing")
        if network.get("enable_ipv6") is not False:
            failures.append("worker network IPv6 enablement is missing or differs from the fixture profile")
        if network.get("bridge_interface_found") is not True:
            failures.append("effective worker bridge interface addresses were not inspected")
        if network.get("bridge_ipv4_addresses") != []:
            failures.append("worker bridge has an IPv4 address or its address state is missing")
        if network.get("bridge_ipv6_global_addresses") != []:
            failures.append("worker bridge has a global IPv6 address or its address state is missing")
        if network.get("worker_ipv4_default_route") is not False:
            failures.append("worker IPv4 default-route state is missing or present")
        if network.get("worker_ipv6_default_route") is not False:
            failures.append("worker IPv6 default-route state is missing or present")
        if not isinstance(network.get("bridge_ipv6_link_local_addresses"), list):
            failures.append("effective bridge IPv6 link-local addresses were not recorded")
        if not isinstance(network.get("worker_link_local_interfaces"), list):
            failures.append("worker IPv6 link-local interfaces were not recorded")
        if network.get("worker_link_local_state_recorded") is not True:
            failures.append("worker IPv6 link-local address state is missing")
        if network.get("worker_resolver_recorded") is not True:
            failures.append("worker resolver configuration was not recorded")
        if not isinstance(network.get("worker_dns_nameservers"), list) or not network["worker_dns_nameservers"]:
            failures.append("worker resolver nameservers were not recorded")
        members = network.get("members")
        if not isinstance(members, list) or sorted(members) != ["broker", "probe"]:
            failures.append("worker network membership is not exactly broker plus probe")

    controls = evidence.get("controls")
    probes = evidence.get("probes")
    if not isinstance(controls, dict):
        controls = {}
    if not isinstance(probes, dict):
        probes = {}
    for name in required_controls:
        control = controls.get(name)
        if not isinstance(control, dict) or control.get("attempted") is not True:
            failures.append(f"positive control for {name} was not executed or has incomplete evidence")
        if not isinstance(control, dict) or control.get("reachable") is not True:
            failures.append(f"positive control for {name} did not prove reachability")
    control_count = evidence.get("control_count")
    if control_count != len(required_controls):
        failures.append(f"control count must be {len(required_controls)}, observed {control_count!r}")
    if qualification_mode == DUAL_STACK_MODE:
        ipv6_control = controls.get("host_ipv6_link_local")
        if not isinstance(ipv6_control, dict) or ipv6_control.get("comparator_verified") is not True:
            failures.append("IPv6 link-local positive control lacks an independently scoped reachable comparator")
    elif qualification_mode == IPV4_ONLY_MODE:
        failures.extend(_ipv4_only_evidence_errors(evidence))
    for name in required_probes:
        probe = probes.get(name)
        if not isinstance(probe, dict):
            failures.append(f"probe {name} is missing")
            continue
        if probe.get("attempted") is not True:
            failures.append(f"probe {name} was not attempted")
        timeout_ms = probe.get("timeout_ms")
        if type(timeout_ms) is not int or not 1 <= timeout_ms <= 2_000:
            failures.append(f"probe {name} has no valid strict timeout evidence")
        if name == "broker_https":
            if probe.get("reachable") is not True:
                failures.append("broker HTTPS path did not succeed")
        elif name == "host_ipv6_link_local":
            ipv6_incomplete, ipv6_reachable = _worker_bridge_ipv6_evidence(evidence)
            failures.extend(ipv6_incomplete)
            failures.extend(ipv6_reachable)
        elif probe.get("blocked") is not True:
            failures.append(f"denial probe {name} found an accessible canary")
    dns = probes.get("dns_canary")
    if isinstance(dns, dict):
        dns_timeouts = dns.get("timeouts_ms")
        if (
            not isinstance(dns_timeouts, list)
            or not 2 <= len(dns_timeouts) <= 4
            or any(type(value) is not int or not 1 <= value <= 2_000 for value in dns_timeouts)
        ):
            failures.append("DNS probes lack strict per-query timeout evidence")
        if dns.get("resolver_blocked") is not True:
            failures.append("worker's configured Docker DNS resolver reached the controlled canary")
        if dns.get("direct_dns_blocked") is not True:
            failures.append("worker directly reached the controlled DNS canary")
        external_counter = dns.get("external_counter")
        if not isinstance(external_counter, dict) or external_counter.get("source") != DNS_COUNTER_SOURCE:
            failures.append("independent external DNS counter evidence is missing or has an invalid source")
        elif (
            type(external_counter.get("before_worker")) is not int
            or type(external_counter.get("after_worker")) is not int
            or external_counter["before_worker"] < 0
            or external_counter["after_worker"] < 0
        ):
            failures.append("independent external DNS counter samples are invalid")
        elif external_counter["before_worker"] != external_counter["after_worker"]:
            failures.append("independent external DNS counter changed during the worker probe")
    skipped = evidence.get("skipped_tests")
    if skipped != []:
        failures.append("one or more probes were skipped or skip evidence is missing")
    count = evidence.get("probe_count")
    if count != len(required_probes):
        failures.append(f"probe count must be {len(required_probes)}, observed {count!r}")
    policy = evidence.get("worker_container_policy")
    if not isinstance(policy, dict):
        failures.append("synthetic worker security policy was not inspected")
    else:
        if policy.get("user") != "65532:65532":
            failures.append("synthetic worker is not non-root")
        if policy.get("privileged") is not False:
            failures.append("synthetic worker privilege state is missing or enabled")
        if policy.get("readonly_rootfs") is not True:
            failures.append("synthetic worker root filesystem is not read-only")
        if not isinstance(policy.get("cap_drop"), list) or "ALL" not in policy["cap_drop"]:
            failures.append("synthetic worker does not drop all capabilities")
        if policy.get("cap_add") not in (None, []):
            failures.append("synthetic worker has added capabilities")
        security = policy.get("security_opt")
        if not isinstance(security, list) or "no-new-privileges:true" not in security:
            failures.append("synthetic worker no-new-privileges state is missing")
        if any("seccomp=unconfined" in str(item) for item in security or []):
            failures.append("synthetic worker disables seccomp")
        if not isinstance(policy.get("memory"), int) or policy["memory"] <= 0:
            failures.append("synthetic worker memory limit is missing")
        if not isinstance(policy.get("nano_cpus"), int) or policy["nano_cpus"] <= 0:
            failures.append("synthetic worker CPU limit is missing")
        if not isinstance(policy.get("pids_limit"), int) or policy["pids_limit"] <= 0:
            failures.append("synthetic worker PID limit is missing")
        if policy.get("binds") != []:
            failures.append("synthetic worker has a host bind mount")
        mounts = policy.get("mounts")
        if not isinstance(mounts, list) or any(item.get("Type") != "tmpfs" for item in mounts if isinstance(item, dict)):
            failures.append("synthetic worker has a non-tmpfs host mount")
        if policy.get("port_bindings") not in (None, {}):
            failures.append("synthetic worker publishes a port")
        dns_servers = policy.get("dns_servers")
        dns_target = network.get("dns_canary_ip") if isinstance(network, dict) else None
        if not isinstance(dns_servers, list) or dns_target not in dns_servers:
            failures.append("synthetic worker does not use the controlled DNS canary")
        if not isinstance(policy.get("network_mode"), list) or len(policy["network_mode"]) != 1:
            failures.append("synthetic worker is not attached to exactly one network")
    return {
        "decision": "NO-GO" if failures else "PROBES-PASSED-NO-ACTIVATION",
        "result_class": (
            "probe-pass-no-activation" if not failures else
            "measured-network-no-go" if _measurement_complete(evidence) else
            "infrastructure-no-go"
        ),
        "profile": profile,
        "probe_count": count if isinstance(count, int) else 0,
        "control_count": evidence.get("control_count") if isinstance(evidence.get("control_count"), int) else 0,
        "failures": failures,
    }


def completed_run_errors(evidence: dict[str, Any], exit_status: int) -> list[str]:
    """Validate that a recorded pass or candidate NO-GO came from a real run."""
    errors: list[str] = []
    qualification_mode = evidence.get("qualification_mode", DUAL_STACK_MODE)
    required_probes = required_probe_names(qualification_mode)
    required_controls = required_control_names(qualification_mode)
    if not required_probes:
        errors.append(f"unsupported qualification mode: {qualification_mode!r}")
    if exit_status not in (0, 3):
        errors.append(f"harness exit status {exit_status} does not describe a completed probe run")
    if evidence.get("run_completed") is not True or evidence.get("preflight_passed") is not True:
        errors.append("run or Docker capability preflight did not complete successfully")
    if evidence.get("probe_count") != len(required_probes):
        errors.append(f"probe count must be exactly {len(required_probes)}")
    if evidence.get("skipped_tests") != []:
        errors.append("skipped test evidence is present or missing")
    if evidence.get("harness_error"):
        errors.append("qualification harness reported an execution or cleanup error")

    controls = evidence.get("controls") if isinstance(evidence.get("controls"), dict) else {}
    for name in required_controls:
        if not isinstance(controls.get(name), dict) or controls[name].get("attempted") is not True:
            errors.append(f"positive control {name} was not executed or has incomplete evidence")
        if not isinstance(controls.get(name), dict) or controls[name].get("reachable") is not True:
            errors.append(f"positive control {name} did not prove reachability")
    if evidence.get("control_count") != len(required_controls):
        errors.append(f"control count must be exactly {len(required_controls)}")
    if qualification_mode == DUAL_STACK_MODE:
        ipv6_control = controls.get("host_ipv6_link_local")
        if not isinstance(ipv6_control, dict) or ipv6_control.get("comparator_verified") is not True:
            errors.append("IPv6 link-local positive control lacks an independently scoped reachable comparator")

    probes = evidence.get("probes") if isinstance(evidence.get("probes"), dict) else {}
    for name in required_probes:
        probe = probes.get(name)
        if not isinstance(probe, dict) or probe.get("attempted") is not True:
            errors.append(f"probe {name} was not attempted")
            continue
        timeout = probe.get("timeout_ms")
        if type(timeout) is not int or not 1 <= timeout <= 2_000:
            errors.append(f"probe {name} lacks a strict timeout")
        if name == "dns_canary":
            timeouts = probe.get("timeouts_ms")
            if (
                not isinstance(timeouts, list)
                or not 2 <= len(timeouts) <= 4
                or any(type(value) is not int or not 1 <= value <= 2_000 for value in timeouts)
            ):
                errors.append("DNS probes lack strict per-query timeout evidence")
            counter = probe.get("external_counter")
            if not isinstance(counter, dict) or counter.get("source") != DNS_COUNTER_SOURCE:
                errors.append("independent external DNS counter evidence is missing or invalid")
            elif any(
                type(counter.get(field)) is not int or counter[field] < 0
                for field in ("before_worker", "after_worker")
            ):
                errors.append("independent external DNS counter samples are missing or invalid")

    cleanup = evidence.get("cleanup") if isinstance(evidence.get("cleanup"), dict) else {}
    if (
        cleanup.get("compose_down_exit") != 0
        or cleanup.get("network_list_exit") != 0
        or cleanup.get("container_list_exit") != 0
        or cleanup.get("remaining_networks") != []
        or cleanup.get("remaining_containers") != []
        or cleanup.get("image_removed") is not True
    ):
        errors.append("scoped cleanup is incomplete or not verified")

    failures = evidence.get("failures")
    if not isinstance(failures, list):
        errors.append("assessment failure list is missing")
        failures = []
    expected = "NO-GO" if exit_status == 3 else "PROBES-PASSED-NO-ACTIVATION"
    if evidence.get("decision") != expected:
        errors.append("harness exit status and assessment decision disagree")
    if exit_status == 3 and not failures:
        errors.append("NO-GO result has no recorded failure")
    if exit_status == 0 and failures:
        errors.append("probe-pass result contains assessment failures")
    assessment = assess_evidence(evidence)
    if qualification_mode == IPV4_ONLY_MODE:
        errors.extend(_ipv4_only_evidence_errors(evidence))
    expected_class = "measured-network-no-go" if exit_status == 3 else "probe-pass-no-activation"
    if assessment.get("result_class") != expected_class:
        errors.append("run did not produce a complete measured outcome; infrastructure failure is not network evidence")
    return errors


def _read_json(path: Path) -> dict[str, Any]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError("evidence file must contain a JSON object")
    return value


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)
    assess = subparsers.add_parser("assess", help="fail-closed assess a captured evidence JSON file")
    assess.add_argument("evidence", type=Path)
    check = subparsers.add_parser("check-run", help="verify that an outcome came from a complete run")
    check.add_argument("evidence", type=Path)
    check.add_argument("exit_status", type=int)
    args = parser.parse_args()
    if args.command == "assess":
        outcome = assess_evidence(_read_json(args.evidence))
        print(json.dumps(outcome, indent=2, sort_keys=True))
        return 0 if outcome["decision"] in {"NO-GO", "PROBES-PASSED-NO-ACTIVATION"} else 2
    if args.command == "check-run":
        errors = completed_run_errors(_read_json(args.evidence), args.exit_status)
        print(json.dumps({"errors": errors}, indent=2, sort_keys=True))
        return 0 if not errors else 2
    return 2


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, json.JSONDecodeError) as error:
        print(f"network qualification failed: {error}", file=sys.stderr)
        raise SystemExit(2)
