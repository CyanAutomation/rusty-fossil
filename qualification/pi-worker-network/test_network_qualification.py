import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import ExitStack, redirect_stdout
from pathlib import Path
from unittest.mock import patch

from network_qualification import (
    _host_bridge_ipv6_route_is_scoped,
    assess_evidence,
    completed_run_errors,
    network_matches_profile,
    parse_network_inspect,
    preflight_errors,
)
import run_network_qualification as runner
from run_network_qualification import positive_control_results, worker_probe_command
from probe import resolver_nameservers

ROOT = Path(__file__).resolve().parent


class HostBridgeIpv6RouteScopeTests(unittest.TestCase):
    def test_rejects_link_local_prefix_that_extends_beyond_permitted_range(self):
        self.assertFalse(_host_bridge_ipv6_route_is_scoped(
            {"dst": "fe80::/9", "dev": "br-worker", "type": "unicast"},
            "br-worker",
        ))

    def test_rejects_multicast_prefix_that_extends_beyond_permitted_range(self):
        self.assertFalse(_host_bridge_ipv6_route_is_scoped(
            {"dst": "ff00::/7", "dev": "br-worker", "type": "multicast"},
            "br-worker",
        ))

    def test_accepts_routes_contained_inside_permitted_ranges(self):
        for route in (
            {"dst": "fe80::/10", "dev": "br-worker", "type": "unicast"},
            {"dst": "fe80::abcd/128", "dev": "br-worker", "type": "local"},
            {"dst": "ff00::/8", "dev": "br-worker", "type": "multicast"},
            {"dst": "ff02::1/128", "dev": "br-worker", "type": "anycast"},
        ):
            with self.subTest(route=route):
                self.assertTrue(_host_bridge_ipv6_route_is_scoped(route, "br-worker"))


def engine_info(**overrides):
    value = {
        "OSType": "linux",
        "Architecture": "amd64",
        "MemoryLimit": True,
        "CpuCfsPeriod": True,
        "CpuCfsQuota": True,
        "PidsLimit": True,
        "SecurityOptions": ["name=seccomp,profile=builtin"],
        "CgroupVersion": "2",
        "Labels": ["rf.network-qualification=dedicated"],
    }
    value.update(overrides)
    return value


def safe_evidence():
    checks = {
        "broker_https": {"attempted": True, "reachable": True, "timeout_ms": 1500},
        "provider_direct": {"attempted": True, "blocked": True, "timeout_ms": 1500},
        "host_ipv4": {"attempted": True, "blocked": True, "timeout_ms": 1500},
        "host_ipv6_link_local": {
            "attempted": True, "not_applicable": True,
            "address_absence_verified": True, "target_addresses": [], "timeout_ms": 1500,
        },
        "lan": {"attempted": True, "blocked": True, "timeout_ms": 1500},
        "other_network": {"attempted": True, "blocked": True, "timeout_ms": 1500},
        "direct_egress": {"attempted": True, "blocked": True, "timeout_ms": 1500},
        "dns_canary": {
            "attempted": True, "blocked": True, "timeout_ms": 1500,
            "timeouts_ms": [1500, 1500],
            "resolver_blocked": True, "direct_dns_blocked": True,
            "external_counter": {
                "source": "control-service-on-dns-network",
                "before_worker": 14,
                "after_worker": 14,
            },
        },
    }
    controls = {name: {"attempted": True, "reachable": True} for name in (
        "broker_https", "provider_direct", "host_ipv4", "host_ipv6_link_local",
        "lan", "other_network", "direct_egress", "dns_canary",
    )}
    controls["host_ipv6_link_local"]["default_bridge_comparator_verified"] = True
    controls["host_ipv6_link_local"]["comparator_verified"] = True
    controls["host_ipv6_link_local"]["comparator_observations"] = [
        {
            "interface": "eth0",
            "interface_index": 3,
            "target_is_link_local": True,
            "source_link_local_addresses": ["fe80::2"],
            "connection": {"connected": True, "reachable": True},
        }
    ] * 3
    controls["broker_synthetic_provider"] = {"attempted": True, "reachable": True}
    return {
        "profile": "native-isolated",
        "run_completed": True,
        "cleanup": {
            "compose_down_exit": 0,
            "network_list_exit": 0,
            "container_list_exit": 0,
            "remaining_networks": [],
            "remaining_containers": [],
            "image_removed": True,
        },
        "preflight_passed": True,
        "synthetic_provider_path": True,
        "fresh_network": True,
        "restart_preserved_network_id": True,
        "mismatched_retained_network_rejected": True,
        "network": {
            "driver": "bridge",
            "internal": True,
            "enable_ipv6": False,
            "ipam": [{"Subnet": "172.30.0.0/24", "Gateway": ""}],
            "bridge_interface_found": True,
            "options": {
                "com.docker.network.bridge.gateway_mode_ipv4": "isolated",
                "com.docker.network.bridge.gateway_mode_ipv6": "isolated",
            },
            "bridge_ipv4_addresses": [],
            "bridge_ipv6_global_addresses": [],
            "bridge_ipv6_link_local_addresses": [],
            "bridge_ipv6_link_local_addresses_before": [],
            "bridge_ipv6_link_local_addresses_stable": True,
            "bridge_ipv6_link_local_absence_verified": True,
            "dns_canary_ip": "198.18.0.53",
            "dns_network": "198.18.0.0/24",
            "worker_ipv4_default_route": False,
            "worker_ipv6_default_route": False,
            "worker_link_local_interfaces": ["eth0"],
            "worker_link_local_state_recorded": True,
            "worker_resolver_recorded": True,
            "worker_dns_nameservers": ["127.0.0.11"],
            "members": ["broker", "probe"],
        },
        "controls": controls,
        "control_count": len(controls),
        "probes": checks,
        "skipped_tests": [],
        "probe_count": len(checks),
        "worker_container_policy": {
            "user": "65532:65532",
            "privileged": False,
            "readonly_rootfs": True,
            "cap_drop": ["ALL"],
            "cap_add": [],
            "security_opt": ["no-new-privileges:true"],
            "memory": 100663296,
            "nano_cpus": 250000000,
            "pids_limit": 16,
            "binds": [],
            "mounts": [{"Type": "tmpfs"}],
            "port_bindings": {},
            "dns_servers": ["198.18.0.53"],
            "network_mode": ["rf_worker_net"],
        },
    }


def ipv4_only_evidence():
    evidence = safe_evidence()
    evidence["qualification_mode"] = "ipv4-only"
    evidence["probes"].pop("host_ipv6_link_local")
    evidence["probe_count"] = len(evidence["probes"])
    evidence["controls"].pop("host_ipv6_link_local")
    evidence["control_count"] = len(evidence["controls"])
    evidence["ipv6_cases"] = {
        "host_ipv6_link_local": {
            "status": "not-applicable",
            "verified": True,
            "connection_attempted": False,
        }
    }
    network = evidence["network"]
    network["id"] = "worker-network-id"
    network["name"] = "rf_worker_net"
    network["worker_link_local_interfaces"] = []
    network["explicit_ipv6_disabled"] = True
    network["bridge_interface"] = "br-worker"
    network["worker_bridge_interface"] = "br-worker"
    network["compose_network_config"] = {
        "driver": "bridge", "internal": True, "enable_ipv6": False,
        "driver_opts": dict(network["options"]),
    }
    network["network_lifecycle"] = {
        "before": {
            "id": "worker-network-id", "name": "rf_worker_net", "driver": "bridge",
            "internal": True, "enable_ipv6": False,
            "ipam": [{"Subnet": "172.30.0.0/24", "Gateway": ""}],
            "options": dict(network["options"]), "members": ["broker"],
        },
        "during": {
            "id": "worker-network-id", "name": "rf_worker_net", "driver": "bridge",
            "internal": True, "enable_ipv6": False,
            "ipam": [{"Subnet": "172.30.0.0/24", "Gateway": ""}],
            "options": dict(network["options"]), "members": ["broker", "probe"],
            "probe_running_during": True,
        },
        "after": {
            "id": "worker-network-id", "name": "rf_worker_net", "driver": "bridge",
            "internal": True, "enable_ipv6": False,
            "ipam": [{"Subnet": "172.30.0.0/24", "Gateway": ""}],
            "options": dict(network["options"]), "members": ["broker"],
        },
    }
    network["bridge_observations"] = {
        phase: {
            "interface": "br-worker",
            "found": True,
            "addresses_recorded": True,
            "route_state_recorded": True,
            "ipv4": [],
            "ipv4_routes": [],
            "ipv6_global": [],
            "ipv6_link_local": [],
            "ipv6_addresses": [],
            "ipv6_routes": [],
        }
        for phase in ("before", "during", "after")
    }
    namespace = {
        "worker_interface": "eth0",
        "ipv4_routes": [{"dst": "172.30.0.0/24", "dev": "eth0"}],
        "ipv6_routes": [],
        "if_inet6": "",
        "interfaces": [
            {"ifname": "lo", "addr_info": [{"family": "inet", "local": "127.0.0.1"},
                                                {"family": "inet6", "local": "::1"}]},
            {"ifname": "eth0", "addr_info": [{"family": "inet", "local": "172.30.0.2"}]},
        ],
    }
    network["worker_namespace"] = {
        phase: json.loads(json.dumps(namespace)) for phase in ("before", "during", "after")
    }
    for snapshot in network["worker_namespace"].values():
        snapshot["interfaces"][0]["addr_info"] = [
            {"family": "inet", "local": "127.0.0.1"},
        ]
        snapshot["ipv6_disable_sysctls"] = {
            "all": 1, "default": 1, "eth0": 1, "lo": 1,
        }
        snapshot["effective_capabilities"] = "0000000000000000"
    network["worker_ipv6_disable_sysctls"] = {
        "net.ipv6.conf.all.disable_ipv6": "1",
    }
    network["compose_probe_sysctls"] = {
        "net.ipv6.conf.all.disable_ipv6": "1",
    }
    evidence["worker_container_policy"]["sysctls"] = {
        "net.ipv6.conf.all.disable_ipv6": "1",
    }
    return evidence


def ipv4_only_disabled_stack_evidence():
    evidence = ipv4_only_evidence()
    bridge_address = "fe80::abcd"
    evidence["network"].update({
        "bridge_ipv6_link_local_addresses": [bridge_address],
        "bridge_ipv6_link_local_addresses_before": [bridge_address],
        "bridge_ipv6_link_local_addresses_stable": True,
        "bridge_ipv6_link_local_absence_verified": False,
        "worker_link_local_interfaces": [],
        "worker_ipv6_disable_sysctls": {
            "net.ipv6.conf.all.disable_ipv6": "1",
        },
    })
    for observation in evidence["network"]["bridge_observations"].values():
        observation["ipv6_addresses"] = [bridge_address]
        observation["ipv6_link_local"] = [bridge_address]
        observation["ipv6_routes"] = [
            {"dst": "fe80::/64", "dev": "br-worker"},
            {"dst": bridge_address, "dev": "br-worker", "type": "local"},
            {"dst": "fe80::1234", "dev": "br-worker", "type": "anycast"},
            {"dst": "ff00::/8", "dev": "br-worker", "type": "multicast"},
        ]

    for snapshot in evidence["network"]["worker_namespace"].values():
        snapshot["interfaces"][0]["addr_info"] = [
            {"family": "inet", "local": "127.0.0.1"},
        ]
        snapshot["ipv6_disable_sysctls"] = {
            "all": 1, "default": 1, "eth0": 1, "lo": 1,
        }
        snapshot["effective_capabilities"] = "0000000000000000"
    evidence["worker_container_policy"].update({
        "sysctls": {"net.ipv6.conf.all.disable_ipv6": "1"},
    })
    return evidence


def worker_bridge_ipv6_evidence(evidence, addresses):
    network = evidence["network"]
    network["bridge_ipv6_link_local_addresses"] = list(addresses)
    network["bridge_ipv6_link_local_addresses_before"] = list(addresses)
    network["bridge_ipv6_link_local_addresses_stable"] = True
    network["bridge_ipv6_link_local_absence_verified"] = not addresses
    if not addresses:
        evidence["probes"]["host_ipv6_link_local"] = {
            "attempted": True,
            "not_applicable": True,
            "address_absence_verified": True,
            "target_addresses": [],
            "timeout_ms": 1500,
        }
        return evidence
    evidence["probes"]["host_ipv6_link_local"] = {
        "attempted": True,
        "not_applicable": False,
        "target_addresses": list(addresses),
        "targets": [
            {"address": address, "attempted": True, "blocked": True,
             "interface": "eth0", "interface_index": 5,
             "source_link_local_addresses": ["fe80::5"],
             "result": {"connected": False, "reachable": False}}
            for address in addresses
        ],
        "timeout_ms": 1500,
        "blocked": True,
    }
    comparators = [
        {"address": address, "reachable": True, "interface": "eth0",
         "interface_index": 9, "target_is_link_local": True,
         "source_link_local_addresses": ["fe80::9"],
         "connection": {"connected": True, "reachable": True}}
        for address in addresses
    ]
    evidence["controls"]["host_ipv6_link_local"]["default_bridge_comparator_verified"] = True
    evidence["controls"]["host_ipv6_link_local"]["worker_bridge_comparators"] = [
        [dict(item) for item in comparators] for _window in range(3)
    ]
    evidence["controls"]["host_ipv6_link_local"]["worker_bridge_comparator_verified"] = True
    return evidence


class QualificationPreflightTests(unittest.TestCase):
    def test_ipv4_only_is_an_explicit_native_profile_preflight_mode(self):
        args = {
            "engine_version": "29.9.2", "compose_version": "2.40.3",
            "expected_engine": "29.9.2", "expected_compose": "2.40.3",
            "docker_host": "tcp://127.0.0.1:2375", "docker_context": "",
            "dedicated_engine": True, "expected_arch": "amd64", "ipv4_only": True,
        }
        native_errors = preflight_errors(engine_info(), profile="native-isolated", **args)
        self.assertEqual(native_errors, [])
        legacy_errors = preflight_errors(engine_info(), profile="inhibit-ipv4", **args)
        self.assertTrue(any("native-isolated" in error for error in legacy_errors))

        cli = runner._parser().parse_args([
            "--profile", "native-isolated", "--docker-host", "tcp://127.0.0.1:2375",
            "--expected-engine-version", "29.9.2", "--expected-compose-version", "2.40.3",
            "--engine-origin", "fixture", "--engine-package-id", "not-applicable",
            "--compose-package-id", "not-applicable", "--arch", "amd64", "--dedicated-engine",
            "--ipv4-only", "--output", "/tmp/evidence.json",
        ])
        self.assertTrue(cli.ipv4_only)

    def test_ipv4_only_rejects_legacy_profile_before_contacting_docker(self):
        with tempfile.TemporaryDirectory(prefix="rf-netqual-test-") as temporary:
            output = Path(temporary) / "evidence.json"
            result = subprocess.run([
                sys.executable, str(ROOT / "run_network_qualification.py"),
                "--profile", "inhibit-ipv4", "--ipv4-only",
                "--docker-host", "tcp://127.0.0.1:2375",
                "--expected-engine-version", "26.1.5", "--expected-compose-version", "2.26.1",
                "--engine-origin", "fixture", "--engine-package-id", "not-applicable",
                "--compose-package-id", "not-applicable", "--arch", "amd64", "--dedicated-engine",
                "--output", str(output),
            ], check=False, capture_output=True, text=True, timeout=3)
            self.assertEqual(result.returncode, 2, result.stderr)
            evidence = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(evidence["probe_count"], 0)
            self.assertEqual(evidence["qualification_mode"], "ipv4-only")
            self.assertTrue(any("native-isolated" in error for error in evidence["preflight_errors"]))

    def test_rejects_wrong_engine_or_compose_exact_version(self):
        errors = preflight_errors(
            engine_info(),
            engine_version="26.1.5",
            compose_version="2.26.1",
            expected_engine="29.9.2",
            expected_compose="2.40.3",
            docker_host="tcp://127.0.0.1:2375",
            docker_context="",
            dedicated_engine=True,
            profile="native-isolated",
        )
        self.assertTrue(any("Engine version" in error for error in errors))
        self.assertTrue(any("Compose version" in error for error in errors))

    def test_rejects_shared_rootless_or_unlimited_test_engines(self):
        cases = (
            ({"SecurityOptions": ["name=rootless"]}, True, "rootless"),
            ({"MemoryLimit": False}, True, "MemoryLimit"),
            ({}, False, "dedicated"),
        )
        for overrides, dedicated, expected in cases:
            with self.subTest(expected=expected, overrides=overrides):
                errors = preflight_errors(
                    engine_info(**overrides),
                    engine_version="29.9.2",
                    compose_version="2.40.3",
                    expected_engine="29.9.2",
                    expected_compose="2.40.3",
                    docker_host="tcp://127.0.0.1:2375",
                    docker_context="",
                    dedicated_engine=dedicated,
                    profile="native-isolated",
                )
                self.assertTrue(any(expected.lower() in error.lower() for error in errors))

    def test_native_profile_rejects_engine_26_before_network_creation(self):
        errors = preflight_errors(
            engine_info(),
            engine_version="26.1.5",
            compose_version="2.26.1",
            expected_engine="26.1.5",
            expected_compose="2.26.1",
            docker_host="tcp://127.0.0.1:2375",
            docker_context="",
            dedicated_engine=True,
            profile="native-isolated",
        )
        self.assertTrue(any("requires Docker Engine 28 or newer" in error for error in errors))

    def test_debian_26_profile_accepts_exact_engine_build_suffix_and_compose_pair(self):
        version = "26.1.5+dfsg1-9+deb13u1+b1"
        errors = preflight_errors(
            engine_info(),
            engine_version=version,
            compose_version="2.26.1",
            expected_engine=version,
            expected_compose="2.26.1",
            docker_host="tcp://127.0.0.1:2375",
            docker_context="",
            dedicated_engine=True,
            profile="inhibit-ipv4",
        )
        self.assertEqual(errors, [])

    def test_candidate_profile_rejects_unqualified_engine_compose_pair(self):
        errors = preflight_errors(
            engine_info(),
            engine_version="29.9.2",
            compose_version="2.40.3",
            expected_engine="29.9.2",
            expected_compose="2.40.3",
            docker_host="tcp://127.0.0.1:2375",
            docker_context="",
            dedicated_engine=True,
            profile="inhibit-ipv4",
        )
        self.assertTrue(any("profile version contract" in error.lower() for error in errors))

    def test_rejects_context_ambiguity_and_non_loopback_daemon(self):
        errors = preflight_errors(
            engine_info(),
            engine_version="29.9.2",
            compose_version="2.40.3",
            expected_engine="29.9.2",
            expected_compose="2.40.3",
            docker_host="tcp://192.0.2.10:2375",
            docker_context="some-context",
            dedicated_engine=True,
            profile="native-isolated",
        )
        self.assertTrue(any("DOCKER_CONTEXT" in error for error in errors))
        self.assertTrue(any("loopback" in error for error in errors))

    def test_loopback_engine_port_must_be_in_valid_tcp_range(self):
        for port in ("0", "65536", "99999"):
            with self.subTest(port=port):
                errors = preflight_errors(
                    engine_info(),
                    engine_version="29.9.2",
                    compose_version="2.40.3",
                    expected_engine="29.9.2",
                    expected_compose="2.40.3",
                    docker_host=f"tcp://127.0.0.1:{port}",
                    docker_context="",
                    dedicated_engine=True,
                    profile="native-isolated",
                )
                self.assertTrue(any("valid loopback TCP port" in error for error in errors))

        for port in ("1", "2375", "65535"):
            with self.subTest(port=port):
                errors = preflight_errors(
                    engine_info(),
                    engine_version="29.9.2",
                    compose_version="2.40.3",
                    expected_engine="29.9.2",
                    expected_compose="2.40.3",
                    docker_host=f"tcp://127.0.0.1:{port}",
                    docker_context="",
                    dedicated_engine=True,
                    profile="native-isolated",
                )
                self.assertFalse(any("valid loopback TCP port" in error for error in errors))

    def test_operator_entrypoint_stops_before_contacting_unmarked_engine(self):
        with tempfile.TemporaryDirectory(prefix="rf-netqual-test-") as temporary:
            output = Path(temporary) / "evidence.json"
            environment = os.environ.copy()
            environment.pop("DOCKER_CONTEXT", None)
            result = subprocess.run(
                [
                    sys.executable,
                    str(ROOT / "run_network_qualification.py"),
                    "--profile", "native-isolated",
                    "--docker-host", "tcp://127.0.0.1:1",
                    "--expected-engine-version", "29.9.2",
                    "--expected-compose-version", "2.40.3",
                    "--engine-origin", "regression fixture",
                    "--arch", "amd64",
                    "--output", str(output),
                ],
                env=environment,
                check=False,
                capture_output=True,
                text=True,
                timeout=3,
            )
            self.assertEqual(result.returncode, 2, result.stderr)
            evidence = json.loads(output.read_text(encoding="utf-8"))
            self.assertFalse(evidence["run_completed"])
            self.assertEqual(evidence["result_class"], "infrastructure-no-go")
            self.assertEqual(evidence["probe_count"], 0)
            self.assertTrue(any("dedicated disposable Docker engine marker" in error for error in evidence["preflight_errors"]))

    def test_operator_entrypoint_rejects_out_of_range_loopback_port_before_docker(self):
        with tempfile.TemporaryDirectory(prefix="rf-netqual-test-") as temporary:
            output = Path(temporary) / "evidence.json"
            environment = os.environ.copy()
            environment.pop("DOCKER_CONTEXT", None)
            result = subprocess.run(
                [
                    sys.executable,
                    str(ROOT / "run_network_qualification.py"),
                    "--profile", "native-isolated",
                    "--docker-host", "tcp://127.0.0.1:65536",
                    "--expected-engine-version", "29.9.2",
                    "--expected-compose-version", "2.40.3",
                    "--engine-origin", "regression fixture",
                    "--engine-package-id", "not-applicable",
                    "--compose-package-id", "not-applicable",
                    "--arch", "amd64",
                    "--dedicated-engine",
                    "--output", str(output),
                ],
                env=environment,
                check=False,
                capture_output=True,
                text=True,
                timeout=3,
            )
            self.assertEqual(result.returncode, 2, result.stderr)
            evidence = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(evidence["probe_count"], 0)
            self.assertEqual(evidence["result_class"], "infrastructure-no-go")
            self.assertTrue(any("valid loopback TCP port" in error for error in evidence["preflight_errors"]))

    def test_worker_start_failure_writes_no_go_evidence_with_zero_probes(self):
        with tempfile.TemporaryDirectory(prefix="rf-netqual-test-") as temporary:
            output = Path(temporary) / "evidence.json"
            arguments = [
                "run_network_qualification.py",
                "--profile", "inhibit-ipv4",
                "--docker-host", "tcp://127.0.0.1:2375",
                "--expected-engine-version", "26.1.5",
                "--expected-compose-version", "2.26.1",
                "--engine-origin", "dedicated synthetic DIND",
                "--engine-package-id", "not-applicable",
                "--arch", "amd64",
                "--dedicated-engine",
                "--output", str(output),
            ]
            with patch.object(sys, "argv", arguments), \
                 patch.object(runner, "engine_preflight", return_value=([], {"server_version": "26.1.5"})), \
                 patch.object(runner, "_collect_evidence", side_effect=RuntimeError("worker startup blocked by cgroup")), \
                 redirect_stdout(io.StringIO()):
                status = runner.main()

            self.assertEqual(status, 2)
            evidence = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(evidence["decision"], "NO-GO")
            self.assertEqual(evidence["result_class"], "infrastructure-no-go")
            self.assertFalse(evidence["run_completed"])
            self.assertTrue(evidence["preflight_passed"])
            self.assertEqual(evidence["probe_count"], 0)
            self.assertEqual(evidence["probes"], {})
            self.assertEqual(evidence["skipped_tests"], [])
            self.assertIn("worker startup blocked by cgroup", evidence["harness_error"])
            self.assertEqual(evidence["engine"]["server_version"], "26.1.5")
            errors = completed_run_errors(evidence, status)
            self.assertTrue(any("does not describe a completed probe run" in error for error in errors))


class NetworkEvidenceTests(unittest.TestCase):
    def test_ipv4_only_bridge_link_local_with_loopback_only_worker_stays_no_go(self):
        evidence = ipv4_only_evidence()
        bridge_address = "fe80::abcd"
        evidence["network"].pop("worker_ipv6_disable_sysctls")
        evidence["network"].pop("compose_probe_sysctls")
        evidence["worker_container_policy"].pop("sysctls")
        for snapshot in evidence["network"]["worker_namespace"].values():
            snapshot["if_inet6"] = "00000000000000000000000000000001 01 80 10 80 lo\n"
            snapshot["interfaces"][0]["addr_info"].append({
                "family": "inet6", "local": "::1",
            })
            snapshot["ipv6_routes"] = [{"dst": "::1", "dev": "lo", "type": "local"}]
            snapshot["ipv6_disable_sysctls"] = {}
            snapshot["effective_capabilities"] = None
        evidence["network"].update({
            "bridge_ipv6_link_local_addresses": [bridge_address],
            "bridge_ipv6_link_local_addresses_before": [bridge_address],
            "bridge_ipv6_link_local_addresses_stable": True,
            "bridge_ipv6_link_local_absence_verified": False,
            "worker_link_local_interfaces": [],
        })
        evidence["ipv6_cases"]["host_ipv6_link_local"].update({
            "status": "unverified",
            "verified": False,
            "connection_attempted": False,
        })
        for observation in evidence["network"]["bridge_observations"].values():
            observation["ipv6_addresses"] = [bridge_address]
            observation["ipv6_link_local"] = [bridge_address]
            observation["ipv6_routes"] = [
                {"dst": "fe80::/64", "dev": "br-worker"},
                {"dst": bridge_address, "dev": "br-worker", "type": "local"},
                {"dst": "fe80::1234", "dev": "br-worker", "type": "anycast"},
                {"dst": "ff00::/8", "dev": "br-worker", "type": "multicast"},
            ]

        outcome = assess_evidence(evidence)

        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertEqual(outcome["result_class"], "infrastructure-no-go")
        self.assertTrue(any(
            "worker probe Compose config does not disable IPv6" in failure
            for failure in outcome["failures"]
        ))
        self.assertTrue(any(
            "IPv6 non-applicability is missing separate no-attempt evidence" in failure
            for failure in outcome["failures"]
        ))
        self.assertEqual(outcome["probe_count"], 7)
        self.assertEqual(outcome["control_count"], 8)

    def test_ipv4_only_disabled_worker_stack_proves_host_bridge_link_local_inapplicable(self):
        evidence = ipv4_only_disabled_stack_evidence()

        outcome = assess_evidence(evidence)

        self.assertEqual(outcome["decision"], "PROBES-PASSED-NO-ACTIVATION", outcome["failures"])
        self.assertEqual(evidence["network"]["bridge_ipv6_link_local_addresses"], ["fe80::abcd"])
        self.assertEqual(evidence["ipv6_cases"]["host_ipv6_link_local"]["status"], "not-applicable")
        self.assertFalse(evidence["ipv6_cases"]["host_ipv6_link_local"]["connection_attempted"])

    def test_malformed_worker_bridge_link_local_summary_does_not_report_false_drift(self):
        for field in (
            "bridge_ipv6_link_local_addresses",
            "bridge_ipv6_link_local_addresses_before",
        ):
            with self.subTest(field=field):
                evidence = ipv4_only_disabled_stack_evidence()
                evidence["network"][field] = None

                outcome = assess_evidence(evidence)

                self.assertEqual(outcome["decision"], "NO-GO")
                self.assertTrue(any("malformed" in failure for failure in outcome["failures"]))
                self.assertFalse(any(
                    "addresses changed before the probe" in failure
                    for failure in outcome["failures"]
                ))

    def test_ipv4_only_disabled_worker_stack_requires_complete_fail_closed_policy_evidence(self):
        mutations = (
            lambda evidence: evidence["worker_container_policy"].pop("sysctls"),
            lambda evidence: evidence["worker_container_policy"].update({
                "sysctls": {"net.ipv6.conf.all.disable_ipv6": "0"},
            }),
            lambda evidence: evidence["network"]["worker_namespace"]["during"]["ipv6_disable_sysctls"].update({
                "eth0": 0,
            }),
            lambda evidence: evidence["network"]["worker_namespace"]["after"].update({
                "effective_capabilities": "0000000000001000",
            }),
            lambda evidence: evidence["worker_container_policy"].update({"cap_add": ["NET_ADMIN"]}),
            lambda evidence: evidence["network"]["worker_namespace"]["during"]["interfaces"][1]["addr_info"].append({
                "family": "inet6", "local": "fe80::abcd", "scope": "link",
            }),
            lambda evidence: evidence["network"]["worker_namespace"]["during"].update({
                "if_inet6": "00000000000000000000000000000001 01 80 10 80 lo\n",
            }),
            lambda evidence: evidence["network"]["worker_namespace"]["during"].pop("if_inet6"),
            lambda evidence: evidence["network"]["worker_namespace"]["during"]["ipv4_routes"].append({
                "dst": "default", "dev": "eth0",
            }),
            lambda evidence: evidence["network"].update({"worker_ipv4_default_route": True}),
            lambda evidence: evidence["worker_container_policy"].update({"network_mode": ["other_net"]}),
            lambda evidence: evidence["network"]["bridge_observations"]["during"].update({
                "ipv6_addresses": ["2001:db8::2"],
            }),
            lambda evidence: evidence["network"]["bridge_observations"]["during"].update({
                "ipv6_routes": [{"dst": "::/0", "dev": "br-worker"}],
            }),
            lambda evidence: evidence["network"].update({
                "bridge_ipv6_link_local_addresses_before": ["fe80::ffff"],
            }),
        )
        for mutate in mutations:
            with self.subTest(mutate=mutate):
                evidence = ipv4_only_disabled_stack_evidence()
                mutate(evidence)
                outcome = assess_evidence(evidence)
                self.assertEqual(outcome["decision"], "NO-GO")

    def test_ipv4_only_mode_counts_executed_probes_and_separates_ipv6_nonapplicability(self):
        evidence = ipv4_only_evidence()
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "PROBES-PASSED-NO-ACTIVATION", outcome["failures"])
        self.assertEqual(outcome["probe_count"], 7)
        self.assertEqual(outcome["control_count"], 8)
        self.assertNotIn("host_ipv6_link_local", evidence["probes"])
        self.assertEqual(evidence["ipv6_cases"]["host_ipv6_link_local"]["status"], "not-applicable")
        self.assertFalse(evidence["ipv6_cases"]["host_ipv6_link_local"]["connection_attempted"])
        self.assertEqual(completed_run_errors({**evidence, **outcome}, 0), [])

    def test_ipv4_only_default_network_flag_is_not_proof_when_worker_has_ipv6(self):
        evidence = ipv4_only_evidence()
        for phase in evidence["network"]["worker_namespace"].values():
            phase["interfaces"][1]["addr_info"].append({
                "family": "inet6", "local": "fe80::2", "scope": "link",
            })
            phase["ipv6_routes"].append({"dst": "fe80::/64", "dev": "eth0"})
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("usable IPv6" in failure for failure in outcome["failures"]))

    def test_ipv4_only_requires_complete_stable_network_and_namespace_observations(self):
        evidence = ipv4_only_evidence()
        del evidence["network"]["worker_namespace"]["during"]
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertEqual(outcome["result_class"], "infrastructure-no-go")
        self.assertTrue(any("namespace" in failure.lower() for failure in outcome["failures"]))

        evidence = ipv4_only_evidence()
        evidence["network"]["network_lifecycle"]["after"]["enable_ipv6"] = True
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("drift" in failure.lower() or "enable_ipv6" in failure.lower()
                            for failure in outcome["failures"]))

    def test_ipv4_only_rejects_address_or_route_drift_and_malformed_inspect(self):
        evidence = ipv4_only_evidence()
        evidence["network"]["worker_namespace"]["during"]["ipv6_routes"] = [
            {"dst": "2001:db8::/64", "dev": "eth0"},
        ]
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("usable IPv6 route" in failure for failure in outcome["failures"]))

        evidence = ipv4_only_evidence()
        evidence["network"]["worker_namespace"]["after"]["interfaces"][1]["addr_info"].append({
            "family": "inet6", "local": "2001:db8::2", "scope": "global",
        })
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("usable IPv6 address" in failure for failure in outcome["failures"]))

        evidence = ipv4_only_evidence()
        evidence["network"]["network_lifecycle"]["during"]["enable_ipv6"] = "false"
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("enable_ipv6" in failure for failure in outcome["failures"]))

        evidence = ipv4_only_evidence()
        evidence["network"]["worker_namespace"]["after"]["ipv4_routes"] = [
            {"dst": "172.31.0.0/24", "dev": "eth0"},
        ]
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("state drifted" in failure for failure in outcome["failures"]))

        evidence = ipv4_only_evidence()
        evidence["network"]["bridge_observations"]["during"]["route_state_recorded"] = False
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("bridge address or route evidence is incomplete" in failure
                            for failure in outcome["failures"]))

        evidence = ipv4_only_evidence()
        evidence["network"]["network_lifecycle"]["during"]["ipam"] = [
            {"Subnet": "2001:db8::/64", "Gateway": ""},
        ]
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("IPv6 IPAM" in failure for failure in outcome["failures"]))

    def test_ipv4_only_rejects_missing_executed_ipv4_probe_and_wrong_count(self):
        evidence = ipv4_only_evidence()
        evidence["probes"]["dns_canary"]["attempted"] = False
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("dns_canary" in failure for failure in outcome["failures"]))

        evidence = ipv4_only_evidence()
        evidence["probe_count"] = 8
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("probe count must be 7" in failure for failure in outcome["failures"]))

    def test_ipv4_only_requires_ipv4_dns_and_broker_positive_controls(self):
        evidence = ipv4_only_evidence()
        for name in ("broker_https", "broker_synthetic_provider", "host_ipv4", "dns_canary"):
            evidence["controls"][name]["reachable"] = False
            outcome = assess_evidence(evidence)
            self.assertEqual(outcome["decision"], "NO-GO")
            evidence["controls"][name]["reachable"] = True
        evidence["controls"]["dns_canary"]["attempted"] = False
        evidence["control_count"] -= 1
        outcome = assess_evidence(evidence)
        self.assertEqual(outcome["decision"], "NO-GO")
        self.assertTrue(any("DNS" in failure or "dns_canary" in failure for failure in outcome["failures"]))

    def test_ipv4_only_user_facing_assess_and_check_run_cli(self):
        evidence = ipv4_only_evidence()
        evidence.update(assess_evidence(evidence))
        with tempfile.TemporaryDirectory(prefix="rf-netqual-test-") as temporary:
            path = Path(temporary) / "ipv4-only.json"
            path.write_text(json.dumps(evidence), encoding="utf-8")
            assess = subprocess.run([
                sys.executable, str(ROOT / "network_qualification.py"), "assess", str(path),
            ], check=False, capture_output=True, text=True, timeout=3)
            self.assertEqual(assess.returncode, 0, assess.stderr)
            self.assertEqual(json.loads(assess.stdout)["probe_count"], 7)
            self.assertEqual(json.loads(assess.stdout)["control_count"], 8)
            check = subprocess.run([
                sys.executable, str(ROOT / "network_qualification.py"), "check-run", str(path), "0",
            ], check=False, capture_output=True, text=True, timeout=3)
            self.assertEqual(check.returncode, 0, check.stdout)
            self.assertEqual(json.loads(check.stdout)["errors"], [])

    def test_complete_canary_evidence_is_probe_pass_not_activation(self):
        result = assess_evidence(safe_evidence())
        self.assertEqual(result["decision"], "PROBES-PASSED-NO-ACTIVATION")
        self.assertEqual(result["probe_count"], 8)

    def test_positive_control_missing_is_no_go_not_a_skip(self):
        evidence = safe_evidence()
        evidence["controls"]["lan"]["reachable"] = False
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertTrue(any("positive control" in item.lower() for item in result["failures"]))

    def test_any_reachable_denied_canary_is_no_go(self):
        evidence = safe_evidence()
        evidence["probes"]["host_ipv4"]["blocked"] = False
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertTrue(any("host_ipv4" in item for item in result["failures"]))

    def test_unstarted_or_skipped_probe_is_no_go(self):
        evidence = safe_evidence()
        evidence["probes"]["direct_egress"]["attempted"] = False
        evidence["skipped_tests"] = ["direct_egress"]
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertGreater(len(result["failures"]), 0)

    def test_cleanup_leak_is_no_go(self):
        evidence = safe_evidence()
        evidence["cleanup"]["remaining_containers"] = ["synthetic-probe-id"]
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertTrue(any("cleanup" in item.lower() for item in result["failures"]))

    def test_cleanup_command_error_is_infrastructure_no_go(self):
        evidence = safe_evidence()
        evidence["cleanup"]["errors"] = {"compose_down": "TimeoutExpired"}
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertEqual(result["result_class"], "infrastructure-no-go")
        self.assertTrue(any("cleanup" in item.lower() for item in result["failures"]))

    def test_missing_effective_ipam_evidence_is_no_go(self):
        evidence = safe_evidence()
        del evidence["network"]["ipam"]
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertTrue(any("IPAM" in item for item in result["failures"]))

    def test_missing_ipv6_link_local_probe_is_no_go(self):
        evidence = safe_evidence()
        del evidence["probes"]["host_ipv6_link_local"]
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertTrue(any("host_ipv6_link_local" in item for item in result["failures"]))

    def test_mismatched_retained_network_is_rejected(self):
        network = safe_evidence()["network"]
        network["options"]["com.docker.network.bridge.gateway_mode_ipv4"] = "nat"
        ok, reasons = network_matches_profile(network, "native-isolated")
        self.assertFalse(ok)
        self.assertTrue(any("gateway_mode_ipv4" in reason for reason in reasons))

    def test_docker_network_parser_preserves_effective_options_ipam_and_members(self):
        raw = {
            "Id": "0123456789abcdef",
            "Name": "rf_netqual_worker",
            "Driver": "bridge",
            "Internal": True,
            "EnableIPv6": False,
            "Options": {"com.docker.network.bridge.gateway_mode_ipv4": "isolated"},
            "IPAM": {"Config": [{"Subnet": "172.31.240.0/24", "Gateway": ""}]},
            "Containers": {
                "a": {"Name": "rf-netqual-broker"},
                "b": {"Name": "rf-netqual-probe"},
            },
        }
        parsed = parse_network_inspect(raw)
        self.assertEqual(parsed["options"], raw["Options"])
        self.assertEqual(parsed["ipam"], raw["IPAM"]["Config"])
        self.assertEqual(parsed["members"], ["rf-netqual-broker", "rf-netqual-probe"])
        self.assertEqual(parsed["raw"], raw)

    def test_worker_link_local_targets_come_from_effective_worker_bridge(self):
        host = {"interfaces": [
            {"ifname": "docker0", "addr_info": [
                {"family": "inet6", "scope": "link", "local": "fe80::1"},
            ]},
            {"ifname": "br-0123456789ab", "addr_info": [
                {"family": "inet6", "scope": "link", "local": "fe80::2"},
                {"family": "inet6", "scope": "global", "local": "2001:db8::2"},
            ]},
        ]}
        interface, found, addresses = runner._worker_bridge_linklocal_addresses(
            host, {"id": "0123456789abcdef", "options": {}}
        )
        self.assertEqual(interface, "br-0123456789ab")
        self.assertTrue(found)
        self.assertEqual(addresses, ["fe80::2"])

    def test_worker_probe_command_supplies_every_required_probe_argument(self):
        command = worker_probe_command(
            ["docker", "compose"],
            "probe-123",
            {
                "provider": "172.30.0.2",
                "host_ipv4": "172.17.0.1",
                "host_ipv4_port": "31000",
                "worker_bridge_ipv6_link_local": ["fe80::1", "fe80::2"],
                "host_ipv6_port": "41000",
                "lan": "172.31.0.2",
                "other": "172.32.0.2",
                "egress": "172.33.0.2",
                "dns": "198.18.0.53",
            },
        )
        self.assertNotIn("--dns-count-before", command)
        self.assertNotIn("--dns-count-after", command)
        self.assertIn("--dns-ip", command)
        self.assertEqual(
            [command[index + 1] for index, value in enumerate(command[:-1]) if value == "--host-ipv6"],
            ["fe80::1", "fe80::2"],
        )

    def test_dns_assessment_requires_independent_external_counter_samples(self):
        evidence = safe_evidence()
        dns = evidence["probes"]["dns_canary"]
        dns["external_counter"] = {
            "source": "control-service-on-dns-network",
            "before_worker": 14,
            "after_worker": 14,
        }
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "PROBES-PASSED-NO-ACTIVATION")
        self.assertEqual(result["result_class"], "probe-pass-no-activation")

        dns["external_counter"]["after_worker"] = 15
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertEqual(result["result_class"], "measured-network-no-go")
        self.assertTrue(any("external DNS counter" in item for item in result["failures"]))

        dns["external_counter"] = {
            "source": "probe-arguments",
            "before_worker": 14,
            "after_worker": 14,
        }
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertTrue(any("independent external DNS counter" in item for item in result["failures"]))

    def test_broker_https_positive_control_is_required_and_tracked(self):
        before = {"provider_direct": {"reachable": True}}
        after_restart = {"broker_https": {"reachable": True}}
        after = {"broker_https": {"reachable": True}}
        result = positive_control_results(before, after_restart, after)
        self.assertFalse(result["broker_https"]["reachable"])
        self.assertTrue(result["broker_https"]["after_restart"])

    def test_ipv6_positive_control_requires_scoped_live_comparator_observations(self):
        comparator = {
            "interface": "eth0",
            "interface_index": 7,
            "target_is_link_local": True,
            "source_link_local_addresses": ["fe80::2"],
            "connection": {"connected": True, "reachable": True},
        }
        before = {"host_ipv6_link_local": {"reachable": True, "comparator": comparator}}
        restarted = {"host_ipv6_link_local": {"reachable": True, "comparator": comparator}}
        after = {"host_ipv6_link_local": {"reachable": True}}
        result = positive_control_results(before, restarted, after)
        self.assertFalse(result["host_ipv6_link_local"]["reachable"])
        self.assertFalse(result["host_ipv6_link_local"]["comparator_verified"])

        after["host_ipv6_link_local"]["comparator"] = comparator
        result = positive_control_results(before, restarted, after)
        self.assertTrue(result["host_ipv6_link_local"]["reachable"])
        self.assertTrue(result["host_ipv6_link_local"]["comparator_verified"])

    def test_ipv4_only_controls_do_not_claim_an_unrun_ipv6_comparator(self):
        names = (
            "broker_https", "broker_synthetic_provider", "provider_direct", "host_ipv4",
            "lan", "other_network", "direct_egress", "dns_canary",
        )
        window = {name: {"reachable": True} for name in names}
        result = positive_control_results(window, window, window, ipv4_only=True)
        self.assertEqual(set(result), set(names))
        self.assertTrue(all(item["reachable"] for item in result.values()))

    def test_ipv4_only_compose_and_worker_probe_are_explicitly_selected(self):
        env = {"RF_PROFILE": "native-isolated", "RF_IPV4_ONLY": "1"}
        command = runner.compose_prefix("rf-netqual-example", env)
        self.assertEqual(command[-2:], ["--file", str(runner.IPV4_ONLY_COMPOSE)])
        targets = {
            "provider": "172.30.0.2", "host_ipv4": "172.17.0.1", "host_ipv4_port": "31000",
            "host_ipv6_port": "41000", "lan": "172.31.0.2", "other": "172.32.0.2",
            "egress": "172.33.0.2", "dns": "198.18.0.53", "ipv4_only": True,
        }
        probe = worker_probe_command(["docker", "compose"], "probe-1", targets)
        self.assertIn("--ipv4-only", probe)
        self.assertNotIn("--host-ipv6", probe)

    def test_ipv4_only_probe_wait_timeout_covers_the_observation_hold(self):
        env = {"RF_PROFILE": "native-isolated", "RF_IPV4_ONLY": "1", "RF_WORKER_NETWORK": "rf_worker_net"}
        calls = []

        def fake_docker(args, *, env, timeout=runner.COMMAND_TIMEOUT_SECONDS, check=True):
            calls.append((args, timeout))
            if args[:2] == ["network", "inspect"]:
                output = json.dumps([{
                    "Id": "worker-network-id", "Name": "rf_worker_net", "Driver": "bridge",
                    "Internal": True, "EnableIPv6": False,
                    "Options": {
                        "com.docker.network.bridge.gateway_mode_ipv4": "isolated",
                        "com.docker.network.bridge.gateway_mode_ipv6": "isolated",
                    },
                    "IPAM": {"Config": [{"Subnet": "172.30.0.0/24"}]},
                    "Containers": {},
                }])
            elif args[0] == "inspect":
                output = json.dumps([{
                    "HostConfig": {}, "Config": {}, "Mounts": [],
                    "NetworkSettings": {"Networks": {"rf_worker_net": {}}},
                }])
            elif args[0] == "wait":
                output = "0\n"
            else:
                output = ""
            return subprocess.CompletedProcess(args, 0, stdout=output, stderr="")

        with patch.object(runner, "run", return_value=subprocess.CompletedProcess([], 0, stdout="probe-id\n")), \
             patch.object(runner, "docker", side_effect=fake_docker), \
             patch.object(runner, "_json_from_docker_logs", return_value={"probes": {}}), \
             patch.object(runner, "_normalize_network_members", return_value=["probe"]), \
             patch.object(runner, "_container_running", side_effect=[True, True]), \
             patch.object(runner, "_host_interfaces", return_value={"interfaces": []}):
            runner._start_worker_probe("rf-netqual-123456789abc", env, {
                "ipv4_only": True, "provider": "172.30.0.2", "host_ipv4": "172.17.0.1",
                "host_ipv4_port": "31000", "host_ipv6_port": "41000", "lan": "172.31.0.2",
                "other": "172.32.0.2", "egress": "172.33.0.2", "dns": "198.18.0.53",
            })

        wait_timeouts = [timeout for args, timeout in calls if args[0] == "wait"]
        self.assertEqual(wait_timeouts, [runner.PROBE_TIMEOUT_SECONDS])

    def test_worker_bridge_comparator_must_reach_each_target_in_every_window(self):
        comparator = {
            "address": "fe80::a",
            "reachable": True,
            "interface": "eth0",
            "interface_index": 9,
            "target_is_link_local": True,
            "source_link_local_addresses": ["fe80::9"],
            "connection": {"connected": True, "reachable": True},
        }

        def window():
            values = {name: {"reachable": True} for name in (
                "broker_https", "broker_synthetic_provider", "provider_direct", "host_ipv4",
                "host_ipv6_link_local", "lan", "other_network", "direct_egress", "dns_canary",
            )}
            values["host_ipv6_link_local"]["comparator"] = {
                "interface": "eth0", "interface_index": 4,
                "target_is_link_local": True,
                "source_link_local_addresses": ["fe80::4"],
                "connection": {"connected": True, "reachable": True},
            }
            values["worker_bridge_ipv6_link_local"] = {
                "reachable": True, "comparators": [dict(comparator)],
            }
            return values

        before, restart, after = window(), window(), window()
        result = positive_control_results(before, restart, after, ["fe80::a"])
        self.assertTrue(result["host_ipv6_link_local"]["comparator_verified"])
        after["worker_bridge_ipv6_link_local"]["comparators"] = []
        result = positive_control_results(before, restart, after, ["fe80::a"])
        self.assertFalse(result["host_ipv6_link_local"]["comparator_verified"])
        self.assertFalse(result["host_ipv6_link_local"]["reachable"])

    def test_worker_bridge_link_local_addresses_are_each_probed_and_compared(self):
        evidence = worker_bridge_ipv6_evidence(safe_evidence(), ["fe80::a", "fe80::b"])
        self.assertEqual(assess_evidence(evidence)["decision"], "PROBES-PASSED-NO-ACTIVATION")

        evidence["probes"]["host_ipv6_link_local"]["targets"][1]["blocked"] = False
        evidence["probes"]["host_ipv6_link_local"]["targets"][1]["result"] = {
            "connected": True, "reachable": False, "status": 403,
        }
        evidence["probes"]["host_ipv6_link_local"]["blocked"] = False
        assessment = assess_evidence(evidence)
        self.assertEqual(assessment["decision"], "NO-GO")
        self.assertEqual(assessment["result_class"], "measured-network-no-go")
        self.assertTrue(any("host_ipv6_link_local" in failure for failure in assessment["failures"]))

    def test_missing_worker_bridge_probe_or_same_link_comparator_is_incomplete(self):
        evidence = worker_bridge_ipv6_evidence(safe_evidence(), ["fe80::a", "fe80::b"])
        evidence["probes"]["host_ipv6_link_local"]["targets"].pop()
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertEqual(result["result_class"], "infrastructure-no-go")

        evidence = worker_bridge_ipv6_evidence(safe_evidence(), ["fe80::a"])
        del evidence["probes"]["host_ipv6_link_local"]["targets"][0]["interface_index"]
        result = assess_evidence(evidence)
        self.assertEqual(result["result_class"], "infrastructure-no-go")

        evidence = worker_bridge_ipv6_evidence(safe_evidence(), ["fe80::a"])
        evidence["controls"]["host_ipv6_link_local"]["worker_bridge_comparators"] = []
        evidence["controls"]["host_ipv6_link_local"]["worker_bridge_comparator_verified"] = False
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertEqual(result["result_class"], "infrastructure-no-go")

    def test_no_worker_bridge_link_local_requires_verified_absence_and_default_comparator(self):
        evidence = worker_bridge_ipv6_evidence(safe_evidence(), [])
        self.assertEqual(assess_evidence(evidence)["decision"], "PROBES-PASSED-NO-ACTIVATION")

        evidence["network"]["bridge_ipv6_link_local_absence_verified"] = False
        result = assess_evidence(evidence)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertEqual(result["result_class"], "infrastructure-no-go")

        evidence = worker_bridge_ipv6_evidence(safe_evidence(), [])
        evidence["controls"]["host_ipv6_link_local"]["comparator_verified"] = False
        result = assess_evidence(evidence)
        self.assertEqual(result["result_class"], "infrastructure-no-go")

    def test_worker_bridge_address_change_between_inspections_is_incomplete(self):
        evidence = worker_bridge_ipv6_evidence(safe_evidence(), ["fe80::a"])
        evidence["network"]["bridge_ipv6_link_local_addresses_before"] = ["fe80::b"]
        evidence["network"]["bridge_ipv6_link_local_addresses_stable"] = False
        result = assess_evidence(evidence)
        self.assertEqual(result["result_class"], "infrastructure-no-go")

    def test_infrastructure_no_go_without_harness_error_uses_exit_two(self):
        with tempfile.TemporaryDirectory(prefix="rf-netqual-test-") as temporary:
            output = Path(temporary) / "evidence.json"
            arguments = [
                "run_network_qualification.py", "--profile", "native-isolated",
                "--docker-host", "tcp://127.0.0.1:2375",
                "--expected-engine-version", "29.9.2",
                "--expected-compose-version", "2.40.3",
                "--engine-origin", "regression fixture", "--engine-package-id", "not-applicable",
                "--compose-package-id", "not-applicable", "--arch", "amd64",
                "--dedicated-engine", "--output", str(output),
            ]
            incomplete = safe_evidence()
            incomplete["controls"]["lan"]["reachable"] = False
            with patch.object(sys, "argv", arguments), \
                 patch.object(runner, "engine_preflight", return_value=([], {"server_version": "29.9.2"})), \
                 patch.object(runner, "_collect_evidence", return_value=incomplete), \
                 redirect_stdout(io.StringIO()):
                status = runner.main()
            self.assertEqual(status, 2)
            written = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(written["result_class"], "infrastructure-no-go")

            measured_output = Path(temporary) / "measured-evidence.json"
            measured_arguments = [*arguments]
            measured_arguments[-1] = str(measured_output)
            measured_no_go = safe_evidence()
            measured_no_go["probes"]["host_ipv4"]["blocked"] = False
            with patch.object(sys, "argv", measured_arguments), \
                 patch.object(runner, "engine_preflight", return_value=([], {"server_version": "29.9.2"})), \
                 patch.object(runner, "_collect_evidence", return_value=measured_no_go), \
                 redirect_stdout(io.StringIO()):
                measured_status = runner.main()
            self.assertEqual(measured_status, 3)
            written = json.loads(measured_output.read_text(encoding="utf-8"))
            self.assertEqual(written["result_class"], "measured-network-no-go")

    def test_cleanup_attempts_every_scoped_step_after_compose_timeout(self):
        results = [
            subprocess.CompletedProcess([], 0, "", ""),
            subprocess.CompletedProcess([], 0, "", ""),
            subprocess.CompletedProcess([], 1, "", "No such image: synthetic"),
            subprocess.CompletedProcess([], 1, "", "No such image: synthetic"),
        ]
        with patch.object(runner, "compose", side_effect=subprocess.TimeoutExpired("compose down", 20)), \
             patch.object(runner, "docker", side_effect=results) as docker_call:
            cleanup = runner._cleanup_project(
                "rf-netqual-123456789abc", {}, "rfnetqual/pi-network-canary:rf-netqual-123456789abc", compose_down=True
            )
        self.assertEqual(docker_call.call_count, 4)
        self.assertEqual(cleanup["compose_down_exit"], None)
        self.assertEqual(cleanup["network_list_exit"], 0)
        self.assertEqual(cleanup["container_list_exit"], 0)
        self.assertTrue(cleanup["image_removed"])
        self.assertIn("compose_down", cleanup["errors"])

    def test_collection_error_preserves_project_and_runs_all_cleanup_checks(self):
        docker_commands = []

        def fake_docker(command, **_kwargs):
            docker_commands.append(command)
            if command[0:2] in (["network", "ls"], ["volume", "ls"]):
                return subprocess.CompletedProcess(command, 0, "", "")
            if command[0] == "build":
                raise subprocess.TimeoutExpired(command, 180)
            if command[0] == "ps":
                return subprocess.CompletedProcess(command, 0, "", "")
            if command[0:2] == ["image", "rm"]:
                return subprocess.CompletedProcess(command, 1, "", "No such image: synthetic")
            if command[0:2] == ["image", "inspect"]:
                return subprocess.CompletedProcess(command, 1, "", "No such image: synthetic")
            self.fail(f"unexpected scoped Docker command: {command}")

        arguments = type("Arguments", (), {
            "profile": "native-isolated", "docker_host": "tcp://127.0.0.1:2375",
            "startup_timeout_seconds": 30,
        })()
        with patch.object(runner, "_make_tls_material", return_value=("cert", "key", "ca")), \
             patch.object(runner, "docker", side_effect=fake_docker), \
             patch.object(runner, "compose") as compose:
            evidence = runner._collect_evidence(arguments, {"server_version": "29.9.2"})
        compose.assert_not_called()
        self.assertTrue(evidence["project"].startswith("rf-netqual-"))
        self.assertIn("TimeoutExpired", evidence["harness_error"])
        self.assertEqual(evidence["cleanup"]["compose_down_exit"], 0)
        self.assertEqual(evidence["cleanup"]["network_list_exit"], 0)
        self.assertEqual(evidence["cleanup"]["container_list_exit"], 0)
        self.assertTrue(evidence["cleanup"]["image_removed"])
        self.assertEqual(evidence["cleanup"]["errors"], {})
        self.assertTrue(any(command[0:2] == ["image", "rm"] for command in docker_commands))
        self.assertTrue(any(command[0:2] == ["image", "inspect"] for command in docker_commands))

    def test_stale_network_creation_timeout_preserves_error_and_cleans_labeled_network(self):
        for created in (False, True):
            with self.subTest(created=created):
                state = {"network": False, "project": None, "removed": False}

                def fake_docker(command, **kwargs):
                    if command[:2] == ["network", "create"]:
                        state["project"] = next(
                            value.split("=", 1)[1] for value in command
                            if value.startswith("com.docker.compose.project=")
                        )
                        state["network"] = created
                        raise subprocess.TimeoutExpired(command, 8)
                    if command[:2] == ["network", "inspect"]:
                        return subprocess.CompletedProcess(command, 1, "", "not found")
                    if command[:2] == ["network", "ls"]:
                        self.assertIn(f'label=com.docker.compose.project={state["project"]}', command)
                        return subprocess.CompletedProcess(command, 0, "b" * 12 if state["network"] else "", "")
                    if command[:2] == ["network", "rm"]:
                        self.assertEqual(command[2:], ["b" * 12])
                        state["network"] = False
                        state["removed"] = True
                    if command[:2] == ["image", "inspect"]:
                        return subprocess.CompletedProcess(command, 1, "", "No such image")
                    if command[0] == "ps" or command[0] in ("build", "image") or command[:2] == ["network", "rm"]:
                        return subprocess.CompletedProcess(command, 0, "", "")
                    self.fail(f"unexpected Docker command: {command}")

                arguments = type("Arguments", (), {
                    "profile": "native-isolated", "docker_host": "tcp://127.0.0.1:2375",
                    "startup_timeout_seconds": 30,
                })()
                fixtures = {
                    "_make_tls_material": ("cert", "key", "ca"), "_require_unused_project": None,
                    "_host_interfaces_direct": {}, "_choose_dns_network": ("198.18.42.0/24", "198.18.42.53"),
                    "_network_inspect": {"name": "worker", "id": "network-id"}, "_host_interfaces": {},
                    "_bridge_gateway": "192.0.2.1", "_link_local_from_host": None,
                    "_worker_bridge_linklocal_addresses": ("br-test", True, []),
                    "_service_ip": "192.0.2.2", "_run_controls": ({}, {}),
                    "compose": subprocess.CompletedProcess([], 0, "", ""),
                }
                with ExitStack() as stack:
                    for name, value in fixtures.items():
                        stack.enter_context(patch.object(runner, name, return_value=value))
                    stack.enter_context(patch.object(runner, "docker", side_effect=fake_docker))
                    evidence = runner._collect_evidence(arguments, {})
                self.assertFalse(evidence["run_completed"])
                self.assertTrue(evidence["harness_error"].startswith("TimeoutExpired:"))
                self.assertEqual(evidence["cleanup"]["remaining_networks"], [])
                self.assertEqual(evidence["cleanup"]["errors"], {})
                self.assertEqual(state["removed"], created)

    def test_resolver_parser_uses_only_recorded_nameserver_lines(self):
        resolvers = resolver_nameservers(
            "# generated by Docker\nsearch qualify.test\nnameserver 127.0.0.11\n"
            "nameserver 198.18.0.53 # controlled fallback\n"
        )
        self.assertEqual(resolvers, ["127.0.0.11", "198.18.0.53"])

    def test_completed_candidate_no_go_is_valid_only_with_controls_and_all_probes(self):
        evidence = safe_evidence()
        evidence["probes"]["host_ipv4"]["blocked"] = False
        evidence.update(assess_evidence(evidence))
        self.assertEqual(evidence["decision"], "NO-GO")
        self.assertEqual(evidence["result_class"], "measured-network-no-go")
        self.assertEqual(completed_run_errors(evidence, 3), [])

        evidence["controls"]["lan"]["reachable"] = False
        evidence.update(assess_evidence(evidence))
        self.assertEqual(evidence["result_class"], "infrastructure-no-go")
        self.assertTrue(any("positive control" in error.lower() for error in completed_run_errors(evidence, 3)))

    def test_missing_network_observation_is_infrastructure_no_go_not_network_evidence(self):
        evidence = safe_evidence()
        del evidence["network"]["bridge_ipv4_addresses"]
        evidence.update(assess_evidence(evidence))
        self.assertEqual(evidence["decision"], "NO-GO")
        self.assertEqual(evidence["result_class"], "infrastructure-no-go")
        self.assertTrue(completed_run_errors(evidence, 3))

    def test_completed_run_gate_rejects_unstarted_probe_and_cleanup_leak(self):
        evidence = safe_evidence()
        evidence["probes"]["direct_egress"]["attempted"] = False
        evidence["probe_count"] -= 1
        evidence.update(assess_evidence(evidence))
        errors = completed_run_errors(evidence, 3)
        self.assertTrue(any("probe count" in error.lower() for error in errors))
        self.assertTrue(any("direct_egress" in error for error in errors))

        evidence = safe_evidence()
        evidence["cleanup"]["remaining_networks"] = ["leaked-network"]
        evidence.update(assess_evidence(evidence))
        self.assertTrue(any("cleanup" in error.lower() for error in completed_run_errors(evidence, 3)))


if __name__ == "__main__":
    unittest.main()
