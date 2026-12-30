#!/usr/bin/env python3
"""Fail-closed preflight and evidence assessment for disposable Docker probes."""

from __future__ import annotations

import argparse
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
    if not dedicated_engine:
        errors.append("dedicated disposable Docker engine marker is required")
    if docker_context:
        errors.append("DOCKER_CONTEXT must be unset; context selection is ambiguous")
    if not re.fullmatch(r"tcp://(?:127\.0\.0\.1|localhost):[0-9]{1,5}", docker_host):
        errors.append("DOCKER_HOST must target an explicit loopback TCP test-engine endpoint")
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
    for name in REQUIRED_PROBES:
        probe = probes.get(name)
        if not isinstance(probe, dict):
            failures.append(f"probe {name} is missing")
            continue
        if probe.get("attempted") is not True:
            failures.append(f"probe {name} was not attempted")
        timeout_ms = probe.get("timeout_ms")
        if not isinstance(timeout_ms, int) or not 1 <= timeout_ms <= 2_000:
            failures.append(f"probe {name} has no valid strict timeout evidence")
        if name == "broker_https":
            if probe.get("reachable") is not True:
                failures.append("broker HTTPS path did not succeed")
        elif probe.get("blocked") is not True:
            failures.append(f"denial probe {name} found an accessible canary")
    dns = probes.get("dns_canary")
    if isinstance(dns, dict):
        dns_timeouts = dns.get("timeouts_ms")
        if (
            not isinstance(dns_timeouts, list)
            or not 2 <= len(dns_timeouts) <= 4
            or any(not isinstance(value, int) or not 1 <= value <= 2_000 for value in dns_timeouts)
        ):
            failures.append("DNS probes lack strict per-query timeout evidence")
        if dns.get("resolver_blocked") is not True:
            failures.append("worker's configured Docker DNS resolver reached the controlled canary")
        if dns.get("direct_dns_blocked") is not True:
            failures.append("worker directly reached the controlled DNS canary")
        if dns.get("canary_requests_before") != dns.get("canary_requests_after"):
            failures.append("worker DNS probe reached the controlled DNS canary")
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

    probes = evidence.get("probes") if isinstance(evidence.get("probes"), dict) else {}
    for name in REQUIRED_PROBES:
        probe = probes.get(name)
        if not isinstance(probe, dict) or probe.get("attempted") is not True:
            errors.append(f"probe {name} was not attempted")
            continue
        timeout = probe.get("timeout_ms")
        if not isinstance(timeout, int) or not 1 <= timeout <= 2_000:
            errors.append(f"probe {name} lacks a strict timeout")
        if name == "dns_canary":
            timeouts = probe.get("timeouts_ms")
            if (
                not isinstance(timeouts, list)
                or not 2 <= len(timeouts) <= 4
                or any(not isinstance(value, int) or not 1 <= value <= 2_000 for value in timeouts)
            ):
                errors.append("DNS probes lack strict per-query timeout evidence")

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
