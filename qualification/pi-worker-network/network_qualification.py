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
) -> list[str]:
    errors: list[str] = []
    if profile not in PROFILE_OPTIONS:
        errors.append(f"unsupported qualification profile: {profile}")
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


def _measurement_complete(evidence: dict[str, Any]) -> bool:
    if (
        evidence.get("run_completed") is not True
        or evidence.get("preflight_passed") is not True
        or evidence.get("synthetic_provider_path") is not True
        or evidence.get("harness_error")
        or evidence.get("fresh_network") is not True
        or evidence.get("restart_preserved_network_id") is not True
        or evidence.get("mismatched_retained_network_rejected") is not True
        or evidence.get("probe_count") != len(REQUIRED_PROBES)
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
        not isinstance(controls.get(name), dict) or controls[name].get("reachable") is not True
        for name in REQUIRED_CONTROLS
    ):
        return False
    ipv6_control = controls.get("host_ipv6_link_local")
    if not isinstance(ipv6_control, dict) or ipv6_control.get("comparator_verified") is not True:
        return False
    probes = evidence.get("probes")
    if not isinstance(probes, dict):
        return False
    ipv6_incomplete, _ipv6_reachable = _worker_bridge_ipv6_evidence(evidence)
    if ipv6_incomplete:
        return False
    for name in REQUIRED_PROBES:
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
    for name in REQUIRED_CONTROLS:
        control = controls.get(name)
        if not isinstance(control, dict) or control.get("reachable") is not True:
            failures.append(f"positive control for {name} did not prove reachability")
    ipv6_control = controls.get("host_ipv6_link_local")
    if not isinstance(ipv6_control, dict) or ipv6_control.get("comparator_verified") is not True:
        failures.append("IPv6 link-local positive control lacks an independently scoped reachable comparator")
    for name in REQUIRED_PROBES:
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
    if count != len(REQUIRED_PROBES):
        failures.append(f"probe count must be {len(REQUIRED_PROBES)}, observed {count!r}")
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
        "failures": failures,
    }


def completed_run_errors(evidence: dict[str, Any], exit_status: int) -> list[str]:
    """Validate that a recorded pass or candidate NO-GO came from a real run."""
    errors: list[str] = []
    if exit_status not in (0, 3):
        errors.append(f"harness exit status {exit_status} does not describe a completed probe run")
    if evidence.get("run_completed") is not True or evidence.get("preflight_passed") is not True:
        errors.append("run or Docker capability preflight did not complete successfully")
    if evidence.get("probe_count") != len(REQUIRED_PROBES):
        errors.append(f"probe count must be exactly {len(REQUIRED_PROBES)}")
    if evidence.get("skipped_tests") != []:
        errors.append("skipped test evidence is present or missing")
    if evidence.get("harness_error"):
        errors.append("qualification harness reported an execution or cleanup error")

    controls = evidence.get("controls") if isinstance(evidence.get("controls"), dict) else {}
    for name in REQUIRED_CONTROLS:
        if not isinstance(controls.get(name), dict) or controls[name].get("reachable") is not True:
            errors.append(f"positive control {name} did not prove reachability")
    ipv6_control = controls.get("host_ipv6_link_local")
    if not isinstance(ipv6_control, dict) or ipv6_control.get("comparator_verified") is not True:
        errors.append("IPv6 link-local positive control lacks an independently scoped reachable comparator")

    probes = evidence.get("probes") if isinstance(evidence.get("probes"), dict) else {}
    for name in REQUIRED_PROBES:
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
