"""Offline tests for the hosted-only qualification gate."""
import importlib.util
import importlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import ipaddress
import json
import os
import ssl
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "fleet-conformance"))
SPEC = importlib.util.spec_from_file_location("combined", HERE / "run_combined.py")
combined = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(combined)
transport_ssh = importlib.import_module("private_transport_ssh")


class GateTests(unittest.TestCase):
    def test_host_guard_rejects_nonhosted_and_custom_daemons(self):
        env = {"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted",
               "RUNNER_ARCH": "ARM64", "RUNNER_OS": "Linux"}
        combined.guard_host(env, "aarch64", "Linux")
        for override in ({"RUNNER_ENVIRONMENT": "self-hosted"}, {"RUNNER_ARCH": "X64"},
                         {"DOCKER_HOST": "tcp://example.invalid:2375"},
                         {"DOCKER_CONTEXT": "remote"}, {"DOCKER_TLS_VERIFY": "1"}):
            with self.subTest(override=override), self.assertRaises(combined.GateError):
                combined.guard_host(dict(env, **override), "aarch64", "Linux")
        for machine, system in (("x86_64", "Linux"), ("arm64", "Darwin")):
            with self.assertRaises(combined.GateError):
                combined.guard_host(env, machine, system)

    def test_platform_requires_one_native_child(self):
        arm = {"platform": {"os": "linux", "architecture": "arm64"}, "digest": "sha256:" + "a" * 64}
        amd = {"platform": {"os": "linux", "architecture": "amd64"}, "digest": "sha256:" + "b" * 64}
        self.assertEqual(combined.platform_child({"manifests": [amd, arm]}), arm["digest"])
        for manifests in ([], [amd], [arm, arm], [dict(arm, digest="mutable")]):
            with self.subTest(manifests=manifests), self.assertRaises(combined.GateError):
                combined.platform_child({"manifests": manifests})

    def test_frozen_runtime_and_worker_arm_children_are_both_checked(self):
        self.assertEqual(
            combined.RUNTIME_CHILD,
            "sha256:e7d69210df2b5dd9fff76fea2c08d0fc9a526e274f5bd4864b4c033e1b0b197d",
        )
        self.assertEqual(
            combined.WORKER_CHILD,
            "sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45",
        )
        runtime = {"manifests": [{"platform": {"os": "linux", "architecture": "arm64"},
                                  "digest": combined.RUNTIME_CHILD}]}
        worker = {"manifests": [{"platform": {"os": "linux", "architecture": "arm64"},
                                 "digest": combined.WORKER_CHILD}]}
        combined.require_frozen_children(runtime, worker)
        runtime["manifests"][0]["digest"] = "sha256:" + "a" * 64
        with self.assertRaises(combined.GateError):
            combined.require_frozen_children(runtime, worker)

    def test_runner_resource_preflight_is_bounded_and_fails_closed(self):
        evidence = combined.require_runner_resources(
            cpus=4, memory_bytes=4 * 1024**3,
            docker_free_bytes=9 * 1024**3, scratch_free_bytes=9 * 1024**3,
        )
        self.assertEqual(evidence["cpus"], 4)
        for values in (
            dict(cpus=3, memory_bytes=8 * 1024**3,
                 docker_free_bytes=8 * 1024**3, scratch_free_bytes=8 * 1024**3),
            dict(cpus=4, memory_bytes=2 * 1024**3,
                 docker_free_bytes=8 * 1024**3, scratch_free_bytes=8 * 1024**3),
            dict(cpus=4, memory_bytes=8 * 1024**3,
                 docker_free_bytes=4 * 1024**3, scratch_free_bytes=8 * 1024**3),
            dict(cpus=4, memory_bytes=8 * 1024**3,
                 docker_free_bytes=8 * 1024**3, scratch_free_bytes=7 * 1024**3),
        ):
            with self.subTest(values=values), self.assertRaises(combined.GateError):
                combined.require_runner_resources(**values)

    def test_trusted_service_network_audit_requires_only_scoped_internal_route(self):
        gateway = "172.29.0.1"
        network = "rf-combined-synthetic_soyuz_internal"
        item = {
            "HostConfig": {
                "NetworkMode": network,
                "ExtraHosts": ["soyuz-fixture.test:" + gateway],
                "PortBindings": {},
            },
            "NetworkSettings": {"Networks": {network: {"IPAddress": "172.29.0.2"}}},
        }
        self.assertTrue(combined.trusted_service_network_matches(item, network, gateway))
        for bad in (
            {**item, "HostConfig": {**item["HostConfig"], "NetworkMode": "host"}},
            {**item, "HostConfig": {**item["HostConfig"], "ExtraHosts": ["soyuz-fixture.test:172.29.0.3"]}},
            {**item, "NetworkSettings": {"Networks": {network: {}, "bridge": {}}}},
        ):
            with self.subTest(bad=bad):
                self.assertFalse(combined.trusted_service_network_matches(bad, network, gateway))
        self.assertTrue(combined.private_network_matches({
            "Driver": "bridge", "Internal": True, "EnableIPv6": False,
            "Labels": {combined.LABEL: "a" * 32}, "Containers": {},
        }, "a" * 32))
        self.assertFalse(combined.private_network_matches({
            "Driver": "bridge", "Internal": True, "EnableIPv6": True,
            "Labels": {combined.LABEL: "a" * 32}, "Containers": {},
        }, "a" * 32))

    def test_shared_bridge_assumption_fails_for_the_frozen_compose_topology(self):
        root = HERE.parents[1]
        compose = (root / "deploy/compose/v1.0.13/compose.managed-fleet.yaml").read_text()
        self.assertRegex(compose, r"(?m)^    networks: \[controller_internal, controller_egress\]$")
        self.assertRegex(compose, r"(?m)^    networks: \[supervisor_egress\]$")

        controller_internal = "rf-fixture_controller_internal"
        controller_egress = "rf-fixture_controller_egress"
        supervisor_egress = "rf-fixture_supervisor_egress"
        controller_gateway = "172.30.0.1"
        supervisor_gateway = "172.31.0.1"
        controller = {
            "HostConfig": {
                "NetworkMode": controller_internal,
                "ExtraHosts": ["soyuz-fixture.test:" + controller_gateway],
                "PortBindings": {},
            },
            "NetworkSettings": {"Networks": {
                controller_internal: {"IPAddress": "172.29.0.2"},
                controller_egress: {
                    "IPAMConfig": {"IPv4Address": "172.30.0.254"},
                    "IPAddress": "172.30.0.254",
                },
            }},
        }
        supervisor = {
            "HostConfig": {
                "NetworkMode": supervisor_egress,
                "ExtraHosts": ["soyuz-fixture.test:" + supervisor_gateway],
                "PortBindings": {},
            },
            "NetworkSettings": {"Networks": {
                supervisor_egress: {
                    "IPAMConfig": {"IPv4Address": "172.31.0.254"},
                    "IPAddress": "172.31.0.254",
                },
            }},
        }
        self.assertTrue(combined.trusted_service_network_matches(
            controller, (controller_internal, controller_egress), controller_gateway))
        self.assertTrue(combined.trusted_service_network_matches(
            supervisor, (supervisor_egress,), supervisor_gateway))
        self.assertEqual(combined.private_service_reserved_address(
            controller, controller_egress, ipaddress.ip_network("172.30.0.0/24"),
            controller_gateway, "controller",
            expected_networks=(controller_internal, controller_egress)), "172.30.0.254")
        self.assertEqual(combined.private_service_address(
            supervisor, supervisor_egress, ipaddress.ip_network("172.31.0.0/24"),
            supervisor_gateway, "supervisor", expected_networks=(supervisor_egress,)),
            "172.31.0.254")

        old_shared_bridge = {
            "HostConfig": {
                "NetworkMode": "rf-fixture_shared_internal",
                "ExtraHosts": ["soyuz-fixture.test:172.28.0.1"],
                "PortBindings": {},
            },
            "NetworkSettings": {"Networks": {
                "rf-fixture_shared_internal": {"IPAddress": "172.28.0.254"},
            }},
        }
        self.assertFalse(combined.trusted_service_network_matches(
            old_shared_bridge, (controller_internal, controller_egress), controller_gateway))
        self.assertFalse(combined.trusted_service_network_matches(
            old_shared_bridge, (supervisor_egress,), supervisor_gateway))

    def test_controller_has_no_host_published_ports(self):
        item = {
            "HostConfig": {"PortBindings": {"8080/tcp": None}},
            "NetworkSettings": {"Ports": {"8080/tcp": None}},
        }
        self.assertTrue(combined.has_no_published_ports(item))

        item["HostConfig"]["PortBindings"]["39183/tcp"] = [
            {"HostIp": "127.0.0.1", "HostPort": ""},
        ]
        self.assertFalse(combined.has_no_published_ports(item))
        del item["HostConfig"]["PortBindings"]["39183/tcp"]

        item["NetworkSettings"]["Ports"]["39183/tcp"] = [
            {"HostIp": "127.0.0.1", "HostPort": "49152"},
        ]
        self.assertFalse(combined.has_no_published_ports(item))
        del item["NetworkSettings"]["Ports"]["39183/tcp"]
        item["HostConfig"]["PublishAllPorts"] = True
        self.assertFalse(combined.has_no_published_ports(item))

    def test_controller_readiness_proxy_targets_scoped_service_address(self):
        item = {"NetworkSettings": {"Networks": {
            "soyuz_internal": {"IPAddress": "172.28.0.2"},
        }}}
        subnet = ipaddress.ip_network("172.28.0.0/24")
        self.assertEqual(combined.private_service_address(
            item, "soyuz_internal", subnet, "172.28.0.1"), "172.28.0.2")

        with self.assertRaises(combined.GateError):
            combined.private_service_address(item, "soyuz_internal", subnet, "172.28.0.2")
        with self.assertRaises(combined.GateError):
            combined.private_service_address(item, "soyuz_internal", subnet, "172.29.0.1")
        item["NetworkSettings"]["Networks"]["soyuz_internal"]["IPAddress"] = "172.29.0.2"
        with self.assertRaises(combined.GateError):
            combined.private_service_address(item, "soyuz_internal", subnet, "172.28.0.1")
        item["NetworkSettings"]["Networks"]["soyuz_internal"]["IPAddress"] = "172.28.0.2"
        item["NetworkSettings"]["Networks"]["other"] = {"IPAddress": "172.28.0.3"}
        with self.assertRaises(combined.GateError):
            combined.private_service_address(item, "soyuz_internal", subnet, "172.28.0.1")

    def test_stopped_controller_reservation_uses_ipam_config_then_checks_actual_address(self):
        network = "soyuz_internal"
        subnet = ipaddress.ip_network("172.28.0.0/24")
        item = {
            "HostConfig": {"NetworkMode": network, "PortBindings": None,
                           "PublishAllPorts": False,
                           "ExtraHosts": ["soyuz-fixture.test:172.28.0.1"]},
            "NetworkSettings": {"Ports": None, "Networks": {
                network: {"IPAMConfig": {"IPv4Address": "172.28.0.254"}, "IPAddress": ""},
            }},
        }
        self.assertTrue(combined.trusted_service_network_matches(item, network, "172.28.0.1"))
        self.assertTrue(combined.has_no_published_ports(item))
        self.assertEqual(combined.private_service_reserved_address(
            item, network, subnet, "172.28.0.1"), "172.28.0.254")
        self.assertEqual(item["NetworkSettings"]["Networks"][network]["IPAddress"], "")

        item["NetworkSettings"]["Networks"][network]["IPAddress"] = "172.28.0.254"
        self.assertEqual(combined.private_service_address(
            item, network, subnet, "172.28.0.1"), "172.28.0.254")
        item["NetworkSettings"]["Networks"][network]["IPAMConfig"]["IPv4Address"] = "172.28.0.253"
        with self.assertRaises(combined.GateError):
            combined.private_service_reserved_address(item, network, subnet, "172.28.0.1")

    def test_private_transport_reserves_distinct_addresses_for_both_trusted_services(self):
        subnet = ipaddress.ip_network("172.28.0.0/24")
        addresses = combined.private_service_addresses(
            subnet, "172.28.0.1", ("controller", "supervisor"))
        self.assertEqual(set(addresses), {"controller", "supervisor"})
        self.assertEqual(len(set(addresses.values())), 2)
        self.assertTrue(all(ipaddress.ip_address(value) in subnet for value in addresses.values()))
        self.assertNotIn("172.28.0.1", addresses.values())
        with self.assertRaises(combined.GateError):
            combined.private_service_addresses(subnet, "172.28.0.1", ("controller", "controller"))
        with self.assertRaises(combined.GateError):
            combined.private_service_addresses(ipaddress.ip_network("172.28.0.0/31"),
                                               "172.28.0.0", ("controller", "supervisor"))

    def test_each_trusted_service_prestart_and_started_address_matches_its_reservation(self):
        network = "soyuz_internal"
        subnet = ipaddress.ip_network("172.28.0.0/24")
        addresses = combined.private_service_addresses(
            subnet, "172.28.0.1", ("controller", "supervisor"))
        for role, reserved in addresses.items():
            with self.subTest(role=role):
                item = {
                    "NetworkSettings": {"Networks": {
                        network: {"IPAMConfig": {"IPv4Address": reserved}, "IPAddress": ""},
                    }},
                }
                self.assertEqual(combined.private_service_reserved_address(
                    item, network, subnet, "172.28.0.1", role), reserved)
                item["NetworkSettings"]["Networks"][network]["IPAddress"] = reserved
                self.assertEqual(combined.private_service_reserved_address(
                    item, network, subnet, "172.28.0.1", role), reserved)
                self.assertEqual(combined.private_service_address(
                    item, network, subnet, "172.28.0.1", role), reserved)
                item["NetworkSettings"]["Networks"][network]["IPAddress"] = "172.28.0.2"
                with self.assertRaises(combined.GateError):
                    combined.private_service_reserved_address(
                        item, network, subnet, "172.28.0.1", role)

    def test_sidecar_control_connects_to_loopback_with_exact_tls_hostname(self):
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b'{"ok":true}')

            def log_message(self, *_args):
                pass

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            certificate, private_key = root / "server.pem", root / "server.key"
            subprocess.run([
                "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                "-keyout", str(private_key), "-out", str(certificate),
                "-subj", "/CN=soyuz-fixture.test",
                "-addext", "subjectAltName=DNS:soyuz-fixture.test",
            ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            server = HTTPServer(("127.0.0.1", 0), Handler)
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(certificate, private_key)
            server.socket = context.wrap_socket(server.socket, server_side=True)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                result = combined.control(
                    f"https://soyuz-fixture.test:{server.server_port}", certificate,
                    "synthetic-token", "/health", connect_host="127.0.0.1",
                )
                self.assertEqual(result, {"ok": True})
            finally:
                server.shutdown()
                thread.join(timeout=2)
                server.server_close()

    def test_workflow_pins_exact_attested_source_and_calls_signed_controls(self):
        root = HERE.parents[1]
        workflow = (root / ".github/workflows/managed-fleet-combined.yml").read_text()
        harness = (HERE / "run_combined.py").read_text()
        signed_helper_path = HERE.parents[1] / "crates/fossil-soyuz/examples/combined_claim_controls.rs"
        signed_helper = signed_helper_path.read_text()
        self.assertIn("--source-digest 834e582517fdc7909e32077471791d3f6ce22dcf", workflow)
        self.assertIn("resource preflight", workflow.lower())
        self.assertIn('"signed_pending_admission_denied"', harness)
        self.assertIn('"signed_stale_generation_denied"', harness)
        self.assertIn('"signed_invalid_claim_denied"', harness)
        self.assertIn('"signed_tampered_claim_denied"', harness)
        self.assertIn('"signed_busy_slot_denied"', harness)
        self.assertIn("pending != StatusCode::UNAUTHORIZED", signed_helper)
        self.assertIn("stale != StatusCode::UNAUTHORIZED", signed_helper)
        self.assertNotIn('"--network", "host"', harness)

    def test_workflow_triggers_on_inputs_and_requires_evidence_artifact(self):
        workflow = (HERE.parents[1] / ".github/workflows/managed-fleet-combined.yml").read_text()
        for path in (
            "Cargo.lock",
            "Cargo.toml",
            ".cargo/**",
            "crates/**",
            "docker-compose.pi-pilot-test.yml",
            "Dockerfile.pi-pilot-gateway",
            "qualification/fleet-conformance/**",
            "worker/pi/test/**",
        ):
            self.assertIn("      - " + path, workflow)
        self.assertIn("if-no-files-found: error", workflow)
        self.assertIn("types: [opened, synchronize, reopened, ready_for_review]", workflow)
        self.assertIn("github.event.pull_request.draft == false", workflow)
        self.assertIn("Prestage the digest-pinned native ARM64 curl probe", workflow)
        self.assertIn("curl\\ 8.24.0\\ *", workflow)
        self.assertIn("test_private_password_ssh.py", workflow)

    def test_private_sidecar_lifecycle_runs_through_its_loopback_entrypoint(self):
        workflow = (HERE.parents[1] / ".github/workflows/managed-fleet-combined.yml").read_text()
        harness = (HERE / "run_combined.py").read_text()
        self.assertIn("Hosted ARM64 private sidecar signed lifecycle", workflow)
        self.assertIn("--private-sidecar", workflow)
        self.assertIn("private-combined-fixture.sh", harness)
        self.assertIn('PRIVATE_SIDECAR_PORT = 18443', harness)
        self.assertIn('"sidecar_entrypoint": "src/rf-private-combined-fixture.ts"', harness)
        self.assertIn('"sidecar_listener": "127.0.0.1:18443"', harness)
        self.assertIn('"controller_relay_bind": (self.gateway + ":18443" if self.private_transport', harness)
        self.assertIn('"private_network_internal": not self.private_transport', harness)
        self.assertIn('"registry_remote_assignment_counts": readback_counts', harness)
        self.assertIn('"controller_restarted": True', harness)
        main = harness[harness.index("def main():"):]
        self.assertLess(main.index("fixture.create_services()"),
                        main.index("fixture.private_transport_tls_controls()"))
        self.assertLess(main.index("fixture.private_transport_tls_controls()"),
                        main.index("fixture.private_transport_tls_probes()"))

    def test_private_sidecar_lifecycle_uses_the_bounded_reverse_ssh_transport(self):
        workflow = (HERE.parents[1] / ".github/workflows/managed-fleet-combined.yml").read_text()
        harness = (HERE / "run_combined.py").read_text()
        relay = (HERE.parents[1] / "qualification/fleet-conformance/private_reverse_transport.py").read_text()
        self.assertIn("--private-transport", workflow)
        self.assertEqual(workflow.count("hosted sshd prerequisite missing"), 2)
        self.assertEqual(workflow.count("apt-get download"), 0)
        self.assertIn("if: github.event_name == 'workflow_dispatch' || github.event.pull_request.draft == false", workflow)
        self.assertIn("attestations: read", workflow)
        self.assertIn("-p 'test_combined.py'", workflow)
        self.assertIn('"GatewayPorts no"', harness)
        self.assertIn('sshd_binary = shutil.which("sshd")', harness)
        self.assertIn('[sshd_binary, "-D", "-e", "-f", str(config)]', harness)
        self.assertIn('"-oStrictHostKeyChecking=yes"', harness)
        self.assertIn("one_inspected_exact_role_/32_per_egress_listener", harness)
        self.assertIn("def create_private_transport_topology", harness)
        self.assertIn('self.controller_internal_network', harness)
        self.assertIn('self.supervisor_egress_network', harness)
        self.assertIn('address + "/32"', harness)
        self.assertIn('args.extend(["--ip", ipv4_address])', harness)
        self.assertIn('private_service_addresses(', harness)
        self.assertIn('"local_ip_reported_by_curl": self.trusted_service_addresses[role]', harness)
        self.assertIn('"peer_cross_role_attempts": cross_role', harness)
        self.assertIn('role + " address changed after controller restart"', harness)
        self.assertIn('"same_egress_siblings": same_egress', harness)
        self.assertIn('"synthetic_lan_equivalent"', harness)
        self.assertIn("start_network_sentinel", harness)
        self.assertIn("max_runtime_seconds=900", harness)
        self.assertIn('"127.0.0.1"', relay)
        self.assertIn("self._halt()", relay)
        self.assertIn("at least one explicit peer", relay)
        self.assertIn('"private_transport"', harness)
        self.assertIn("PRIVATE-TRANSPORT-RUNBOOK.md", (HERE.parents[1] /
                                                        "qualification/fleet-conformance/PRIVATE-COMBINED-FIXTURE.md").read_text())

    def test_private_transport_subnet_is_explicit_and_nonoverlapping(self):
        occupied = [ipaddress.ip_network("10.240.0.0/16"),
                    ipaddress.ip_network("172.20.0.0/16")]
        subnet = combined.unused_private_transport_subnet(occupied)
        self.assertEqual(subnet.prefixlen, 24)
        self.assertTrue(subnet.is_private)
        self.assertFalse(any(subnet.overlaps(network) for network in occupied))
        with self.assertRaises(combined.GateError):
            combined.unused_private_transport_subnet([
                ipaddress.ip_network("10.0.0.0/8"),
                ipaddress.ip_network("172.16.0.0/12"),
            ])

    def test_transport_subnet_selection_includes_sequence_reservations(self):
        reserved = ipaddress.ip_network("10.240.17.0/24")
        fixture = combined.Fixture.__new__(combined.Fixture)
        route_inventory = subprocess.CompletedProcess(
            [], 0, "default via 172.20.0.1 dev eth0\n", "")
        with patch.object(combined, "command", return_value=route_inventory), \
                patch.object(combined, "docker", return_value=""), \
                patch.object(combined, "unused_private_transport_subnet",
                             wraps=combined.unused_private_transport_subnet) as choose:
            selected = fixture.select_transport_subnet((reserved,))
        self.assertFalse(selected.overlaps(reserved))
        self.assertIn(reserved, choose.call_args.args[0])

    def test_docker_network_subnet_inventory_accepts_builtin_null_ipam(self):
        self.assertEqual(combined.docker_network_subnets({"IPAM": {"Config": None}}), ())
        self.assertEqual(
            combined.docker_network_subnets({"IPAM": {"Config": [
                {"Subnet": "172.19.0.0/16"},
                {"Subnet": "10.5.0.0/24"},
            ]}}),
            (ipaddress.ip_network("172.19.0.0/16"), ipaddress.ip_network("10.5.0.0/24")),
        )

    def test_transport_probe_classifies_completed_process_output(self):
        fixture = combined.Fixture.__new__(combined.Fixture)
        fixture.transport_probe_binary = Path("/tmp/private-transport-probe")
        fixture.project = "rf-transport-test"
        fixture.id = "test-instance"
        fixture.env = {}
        completed = subprocess.CompletedProcess([], 0, "http-ok\n", "")
        with patch.object(combined, "command", return_value=completed) as invoke:
            self.assertEqual(fixture.run_transport_probe("isolated-worker", "probe", 18765,
                                                         "http-ok"), "http-ok")
        argv = invoke.call_args.args[0]
        self.assertEqual(argv[:4], ["docker", "--host", combined.LOCAL_DOCKER, "run"])
        self.assertIn("--network", argv)
        self.assertIn("isolated-worker", argv)

    def test_network_sentinel_returns_its_inspected_ip_for_positive_probe(self):
        fixture = combined.Fixture.__new__(combined.Fixture)
        fixture.project = "rf-transport-test"
        fixture.id = "test-instance"
        fixture.transport_probe_binary = Path("/tmp/private-transport-probe")
        fixture.env = {}
        network = "isolated-worker"
        address = "172.28.0.12"
        events = []

        def fake_docker(*args, **kwargs):
            events.append(args)
            if args[:2] == ("container", "inspect"):
                item = {
                    "Config": {"Labels": {combined.LABEL: fixture.id},
                               "User": "65532:65532"},
                    "HostConfig": {"NetworkMode": network, "Privileged": False,
                                   "CapDrop": ["ALL"], "PortBindings": {}},
                    "NetworkSettings": {"Ports": None, "Networks": {
                        network: {"IPAddress": address},
                    }},
                }
                return json.dumps([item])
            if args[0] == "logs":
                return f"sentinel-ready {address}:18765\n"
            return ""

        with patch.object(combined, "docker", side_effect=fake_docker):
            name, host, port = fixture.start_network_sentinel(network, "rf-sentinel")
        self.assertEqual(host, address)
        self.assertEqual(port, 18765)
        self.assertEqual(events[0][0], "run")
        self.assertEqual(events[1][:2], ("container", "inspect"))
        self.assertEqual(events[2][0], "logs")
        self.assertEqual(name, events[1][2])

    def test_isolated_worker_sentinel_stays_alive_through_its_comparator(self):
        harness = (HERE / "run_combined.py").read_text()
        comparator = harness[harness.index("def verify_private_transport_comparators"):
                             harness.index("def private_transport_tls_controls")]
        self.assertLess(comparator.index("for label, network, positive_host, positive_port"),
                        comparator.index("self.stop_network_sentinel(sentinel_name)"))

    def test_credential_free_tls_probe_is_strict_and_expects_authenticated_route_denial(self):
        script = combined.credential_free_tls_probe_script("172.28.0.1", "172.28.0.254")
        self.assertIn("--cacert /run/fixture-ca.pem", script)
        self.assertIn("--pinnedpubkey /run/fixture-server-pubkey.pem", script)
        self.assertIn("--resolve soyuz-fixture.test:18443:172.28.0.1", script)
        self.assertIn("%{http_code} %{ssl_verify_result} %{remote_ip} %{local_ip}", script)
        self.assertIn("403 0 172.28.0.1 172.28.0.254", script)
        self.assertIn("/health", script)
        for forbidden in ("--insecure", "RF_FIXTURE_CONTROL", "x-rf-fixture-control",
                          "auth-token", "Authorization:"):
            self.assertNotIn(forbidden, script)
        for mode, expected in (
            ("wrong-ca", "60 172.28.0.1 172.28.0.254"),
            ("wrong-hostname", "60 172.28.0.1 172.28.0.254"),
            ("wrong-spki", "90 172.28.0.1 172.28.0.254"),
            ("wrong-token", "403 0 172.28.0.1 172.28.0.254"),
            ("unsigned-heartbeat", "401 0 172.28.0.1 172.28.0.254"),
        ):
            with self.subTest(mode=mode):
                control = combined.credential_free_tls_probe_script(
                    "172.28.0.1", "172.28.0.254", mode)
                self.assertIn(expected, control)
                self.assertNotIn("--insecure", control)
                self.assertNotIn("RF_FIXTURE_CONTROL", control)
                self.assertNotIn("auth-token", control)
        with self.assertRaises(combined.GateError):
            combined.credential_free_tls_probe_script("0.0.0.0", "172.28.0.254")

    def test_tls_denial_shell_fails_closed_for_real_generated_script(self):
        with tempfile.TemporaryDirectory() as directory:
            binary_dir = Path(directory)
            (binary_dir / "curl").write_text(
                "#!/bin/sh\nprintf '%s %s %s' \"$FAKE_CURL_EXIT_CODE\" "
                "\"$FAKE_CURL_REMOTE_IP\" \"$FAKE_CURL_LOCAL_IP\"\n"
                "exit \"$FAKE_CURL_EXIT_CODE\"\n")
            (binary_dir / "curl").chmod(0o755)
            (binary_dir / "id").write_text("#!/bin/sh\nprintf '65532\\n'\n")
            (binary_dir / "id").chmod(0o755)
            for mode, expected_code in (("wrong-ca", 60), ("wrong-hostname", 60),
                                        ("wrong-spki", 90)):
                script = combined.credential_free_tls_probe_script(
                    "172.28.0.1", "172.28.0.254", mode)
                for code in (0, 7, 28, 60):
                    with self.subTest(mode=mode, curl_code=code, peer="incorrect"):
                        result = subprocess.run(
                            ["/bin/sh", "-c", script], text=True, capture_output=True,
                            env=dict(os.environ, PATH=directory, FAKE_CURL_EXIT_CODE=str(code),
                                     FAKE_CURL_REMOTE_IP="172.28.0.99",
                                     FAKE_CURL_LOCAL_IP="172.28.0.254"), check=False)
                        self.assertNotEqual(result.returncode, 0)
                        self.assertNotIn("credential_free_wrong_", result.stdout)
                with self.subTest(mode=mode, curl_code=expected_code, peer="exact"):
                    result = subprocess.run(
                        ["/bin/sh", "-c", script], text=True, capture_output=True,
                        env=dict(os.environ, PATH=directory,
                                 FAKE_CURL_EXIT_CODE=str(expected_code),
                                 FAKE_CURL_REMOTE_IP="172.28.0.1",
                                 FAKE_CURL_LOCAL_IP="172.28.0.254"), check=False)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn("credential_free_wrong_", result.stdout)

    def test_curl_probe_image_exact_version_has_write_out_exitcode_support(self):
        self.assertEqual(combined.require_curl_probe_version(
            "curl 8.24.0 (aarch64-linux-gnu) libcurl/8.24.0\n"), "8.24.0")
        for output in ("curl 7.74.0 (old)\n", "curl 8.25.0 (different pin)\n", "curl unknown\n"):
            with self.subTest(output=output), self.assertRaises(combined.GateError):
                combined.require_curl_probe_version(output)

    def test_curl_probe_image_is_index_pinned_and_native_arm_child_pinned(self):
        manifest = {"manifests": [
            {"platform": {"os": "linux", "architecture": "amd64"},
             "digest": "sha256:" + "a" * 64},
            {"platform": {"os": "linux", "architecture": "arm64", "variant": "v8"},
             "digest": combined.CURL_PROBE_CHILD},
        ]}
        self.assertEqual(combined.platform_child(manifest), combined.CURL_PROBE_CHILD)
        self.assertTrue(combined.CURL_PROBE_IMAGE.startswith("quay.io/curl/curl@sha256:"))
        self.assertEqual(len(combined.CURL_PROBE_CHILD), len("sha256:") + 64)

    def test_password_ssh_options_remain_interactive_strict_and_keyless(self):
        options = transport_ssh.operator_password_ssh_options()
        self.assertEqual(transport_ssh.SSH_WINDOW_SECONDS, 900)
        self.assertIn("-oBatchMode=no", options)
        self.assertIn("-oPubkeyAuthentication=no", options)
        self.assertIn("-oPreferredAuthentications=password,keyboard-interactive", options)
        self.assertNotIn("-oBatchMode=yes", options)
        self.assertFalse(any(option == "-i" or option.startswith("-oIdentityFile=")
                             for option in options))
        with tempfile.TemporaryDirectory() as directory:
            known_hosts = Path(directory) / "known_hosts"
            known_hosts.write_text("[agentlab.test]:22 ssh-ed25519 synthetic-host-key\n")
            command = transport_ssh.build_ssh_command(
                "password", "agentlab.test", "fixture-user", known_hosts)
            self.assertEqual(command[0:4], ["ssh", "-F", "/dev/null", "-N"])
            self.assertIn("-oStrictHostKeyChecking=yes", command)
            self.assertIn("-oExitOnForwardFailure=yes", command)
            self.assertIn("-R", command)
            self.assertIn("127.0.0.1:18444:127.0.0.1:18443", command)
            self.assertFalse(any(argument == "-i" or argument.startswith("-oIdentityFile=")
                                 for argument in command))
            self.assertNotIn("synthetic-secret", " ".join(command))
            self.assertFalse(any("Password=" in argument or "sshpass" in argument
                                 for argument in command))
            with self.assertRaises(ValueError):
                transport_ssh.build_ssh_command(
                    "password", "agentlab.test", "fixture-user", known_hosts,
                    identity=Path(directory) / "identity")
            unattended = subprocess.run(
                [sys.executable, str(HERE.parents[1] / "qualification/fleet-conformance/private_transport_ssh.py"),
                 "password", "--host", "agentlab.test", "--account", "fixture-user",
                 "--known-hosts", str(known_hosts)], text=True, capture_output=True, check=False)
            self.assertEqual(unattended.returncode, 78)
            self.assertIn("operator_authentication_needed", unattended.stderr)
            identity = Path(directory) / "approved-identity"
            identity.write_text("synthetic private identity placeholder")
            identity.chmod(0o600)
            key_command = transport_ssh.build_ssh_command(
                "key", "agentlab.test", "fixture-user", known_hosts, identity=identity)
            self.assertIn("-oBatchMode=yes", key_command)
            self.assertIn("-oIdentitiesOnly=yes", key_command)
            self.assertIn("-oIdentityAgent=none", key_command)
            self.assertIn(str(identity), key_command)

    def test_credential_free_probe_runs_in_exact_role_namespace_without_environment_token(self):
        fixture = combined.Fixture.__new__(combined.Fixture)
        fixture.private_transport = True
        fixture.sidecar_relays = {"controller": object()}
        fixture.project = "rf-transport-test"
        fixture.id = "synthetic-instance"
        fixture.gateway = "172.28.0.1"
        fixture.supervisor_gateway = "172.29.0.1"
        fixture.trusted_service_addresses = {
            "controller": "172.28.0.254", "supervisor": "172.29.0.254",
        }
        fixture.ca = Path("/tmp/scoped-fixture-ca.pem")
        fixture.fixture_server_pubkey = Path(__file__).resolve()
        fixture.fixture_wrong_server_pubkey = HERE / "run_combined.py"
        fixture.env = {"PATH": "/usr/bin", "HOME": "/tmp/isolated-home"}
        marker = "credential_free_tls_http_403 1"
        completed = subprocess.CompletedProcess([], 0, marker + "\n", "")
        listed = subprocess.CompletedProcess([], 0, "", "")
        with patch.object(combined, "command", side_effect=[completed, listed, listed]) as invoke:
            self.assertEqual(fixture.run_credential_free_tls_probe("controller", "positive"), marker)
        argv = invoke.call_args_list[0].args[0]
        self.assertIn("--pull=never", argv)
        self.assertIn("container:rf-transport-test-controller", argv)
        self.assertIn("--read-only", argv)
        self.assertIn("--cap-drop", argv)
        self.assertIn("ALL", argv)
        self.assertIn("65532:65532", argv)
        self.assertIn(combined.CURL_PROBE_IMAGE, argv)
        self.assertNotIn("--env", argv)
        self.assertFalse(any(value.startswith("-e") for value in argv))
        self.assertIn("/run/fixture-ca.pem", " ".join(argv))
        self.assertIn("/run/fixture-server-pubkey.pem", " ".join(argv))
        self.assertNotIn("control-token", " ".join(argv))
        self.assertNotIn("Authorization:", " ".join(argv))
        self.assertEqual(invoke.call_args_list[0].kwargs["env"], fixture.env)
        self.assertIn("--filter", invoke.call_args_list[2].args[0])

    def test_wrong_spki_probe_mounts_only_the_unmatched_public_key(self):
        fixture = combined.Fixture.__new__(combined.Fixture)
        fixture.private_transport = True
        fixture.sidecar_relays = {"controller": object()}
        fixture.project = "rf-transport-test"
        fixture.id = "synthetic-instance"
        fixture.gateway = "172.28.0.1"
        fixture.supervisor_gateway = "172.29.0.1"
        fixture.trusted_service_addresses = {
            "controller": "172.28.0.254", "supervisor": "172.29.0.254",
        }
        fixture.ca = Path("/tmp/scoped-fixture-ca.pem")
        fixture.fixture_server_pubkey = Path(__file__).resolve()
        fixture.fixture_wrong_server_pubkey = HERE / "run_combined.py"
        fixture.env = {"PATH": "/usr/bin", "HOME": "/tmp/isolated-home"}
        completed = subprocess.CompletedProcess([], 0, "credential_free_wrong_spki_denied 1\n", "")
        empty = subprocess.CompletedProcess([], 0, "", "")
        with patch.object(combined, "command", side_effect=[completed, empty, empty]) as invoke:
            self.assertEqual(fixture.run_credential_free_tls_probe("controller", "wrong-spki"),
                             "credential_free_wrong_spki_denied 1")
        argv = invoke.call_args_list[0].args[0]
        joined = " ".join(argv)
        self.assertIn("src=" + str(fixture.fixture_wrong_server_pubkey), joined)
        self.assertIn("dst=/run/wrong-fixture-server-pubkey.pem,readonly", joined)
        self.assertNotIn("fixture-wrong-server.key", joined)

    def test_credential_free_probe_fails_if_owned_container_cleanup_is_unverified(self):
        fixture = combined.Fixture.__new__(combined.Fixture)
        fixture.private_transport = True
        fixture.sidecar_relays = {"controller": object()}
        fixture.project = "rf-transport-test"
        fixture.id = "synthetic-instance"
        fixture.gateway = "172.28.0.1"
        fixture.supervisor_gateway = "172.29.0.1"
        fixture.trusted_service_addresses = {
            "controller": "172.28.0.254", "supervisor": "172.29.0.254",
        }
        fixture.ca = Path("/tmp/scoped-fixture-ca.pem")
        fixture.fixture_server_pubkey = Path(__file__).resolve()
        fixture.fixture_wrong_server_pubkey = Path(__file__).resolve()
        fixture.env = {"PATH": "/usr/bin", "HOME": "/tmp/isolated-home"}
        completed = subprocess.CompletedProcess([], 0, "credential_free_tls_http_403 1\n", "")
        orphaned = subprocess.CompletedProcess([], 0, "orphaned-container-id\n", "")
        with patch.object(combined, "command", side_effect=[completed, completed, orphaned]):
            with self.assertRaisesRegex(combined.GateError, "cleanup could not be verified"):
                fixture.run_credential_free_tls_probe("controller", "positive")

    def test_credential_free_probe_requires_both_redacted_peer_role_counts(self):
        class RelayCounts:
            def __init__(self, role):
                self.values = {
                    "upstream_failures": 0,
                    "trusted_peer_roles": {
                        role: {"accepted": 0, "established": 0, "upstream_failures": 0}
                    },
                    "denied": 0,
                }

            def snapshot(self):
                return json.loads(json.dumps(self.values))

        fixture = combined.Fixture.__new__(combined.Fixture)
        fixture.private_transport = True
        fixture.fixture_server_fingerprint = "ab" * 32
        fixture.sidecar_relays = {
            "controller": RelayCounts("controller"),
            "supervisor": RelayCounts("supervisor"),
        }
        fixture.trusted_service_addresses = {
            "controller": "172.28.0.254", "supervisor": "172.29.0.254",
        }
        fixture.gateway = "172.28.0.1"
        fixture.supervisor_gateway = "172.29.0.1"
        fixture.soyuz_network = "controller_egress"
        fixture.supervisor_egress_network = "supervisor_egress"
        fixture.project = "rf-transport-test"
        fixture.run_transport_probe = lambda *_args: "unreachable"
        fixture.evidence = {"private_transport": {}}
        fixture.api = lambda path: {"schemaVersion": 1, "fixture": "private-combined"}

        def probe(role, mode):
            counts = fixture.sidecar_relays[role].values["trusted_peer_roles"][role]
            counts["accepted"] += 1
            counts["established"] += 1
            if mode == "positive":
                return "credential_free_tls_http_403 1"
            if mode == "wrong-ca":
                return "credential_free_wrong_ca_denied 1"
            if mode == "wrong-hostname":
                return "credential_free_wrong_hostname_denied 1"
            if mode == "wrong-spki":
                return "credential_free_wrong_spki_denied 1"
            if mode == "wrong-token":
                return "credential_free_wrong_token_denied 1"
            return "credential_free_unsigned_heartbeat_denied 1"

        fixture.run_credential_free_tls_probe = probe
        fixture.private_transport_tls_probes()
        evidence = fixture.evidence["private_transport"]["credential_free_probe"]
        self.assertFalse(evidence["credential_free_probe_token_present"])
        self.assertEqual(set(evidence["role_results"]), {"controller", "supervisor"})
        for outcomes in evidence["role_results"].values():
            self.assertEqual(set(outcomes), {
                "positive", "wrong-ca", "wrong-hostname", "wrong-spki",
                "wrong-token", "unsigned-heartbeat",
            })
            self.assertTrue(all(item["relay_accepted"] > 0 and item["relay_established"] > 0
                                and item["upstream_failures"] == 0
                                for item in outcomes.values()))

    def test_private_transport_runbook_has_separate_roles_and_physical_clock_guards(self):
        runbook = (HERE.parents[1] / "qualification/fleet-conformance/PRIVATE-TRANSPORT-RUNBOOK.md").read_text()
        for expected in (
            "password-authentication path",
            "normal, non-echoed SSH password prompt",
            "operator_authentication_needed",
            "--pinnedpubkey",
            "TLS `403`",
            "8.24.0",
            "synthetic LAN-equivalent",
            "Same-egress siblings",
            "Isolated worker-shaped comparator",
            "record `ABSENT`",
            "Absence is not a failed prerequisite",
            "does not establish actual runtime worker-network qualification",
            "Physical LAN",
            "Tunnel and relay loss controls",
            "counter increase of exactly one",
            "Do not claim full physical qualification",
            "controller_internal",
            "controller_egress",
            "supervisor_egress",
            "cross_egress_unroutable_after_role_positive",
            "date -u '+%Y-%m-%dT%H:%M:%SZ %s'",
            "sntp -d <configured-server>",
            "more than five seconds",
            "`127.0.0.1:18443`",
            "not on loopback",
            "openssl x509 -checkend 1200",
        ):
            self.assertIn(expected, runbook)

    def test_transport_probe_sentinel_has_exact_bind_and_hard_limits(self):
        source = (HERE.parents[1] / "qualification/fleet-conformance/private_transport_probe.rs").read_text()
        self.assertIn("TcpListener::bind(address)", source)
        self.assertIn("Duration::from_secs(300)", source)
        self.assertIn("accepted < 128", source)
        self.assertIn("set_nonblocking(true)", source)

    def test_private_registry_readback_is_exercised_across_the_synthetic_lifecycle(self):
        harness = (HERE / "run_combined.py").read_text()
        private_config = json.loads((HERE.parent / "fleet-conformance" / "wrangler.rf-private.jsonc").read_text())
        private_setup = (HERE.parent / "fleet-conformance" / "private-fixture.sh").read_text()
        fixture = HERE.parent / "fleet-conformance" / "worker.fixture.ts.in"
        readback = HERE.parent / "fleet-conformance" / "private-registry-readback.mjs"
        self.assertEqual(private_config["main"], "src/rf-private-fixture.ts")
        self.assertIn('config["main"] = "src/rf-combined.ts"', harness)
        self.assertIn("private-registry-readback.mjs:src/private-registry-readback.mjs", private_setup)
        self.assertTrue(readback.is_file())
        self.assertIn('"fleet-conformance/private-registry-readback.mjs"', harness)
        self.assertIn('"fleet-conformance/private-registry-readback.d.mts"', harness)
        self.assertIn('"src/private-registry-readback.mjs"', harness)
        self.assertIn('"/__rf/registry/lab_arm_1"', harness)
        self.assertIn('"remoteAssignments"', harness)
        self.assertIn("pending_expired", readback.read_text())
        self.assertIn("remote_assignment_count", readback.read_text())
        self.assertIn(r"__rf\/registry\/", fixture.read_text())

    def test_replays_preserve_both_identities(self):
        events = [{"kind": kind, "request_id": identity, "run_id": "run"}
                  for kind, identity in (("claim", "a"), ("claim", "a"),
                                         ("completed", "b"), ("completed", "b"))]
        self.assertEqual(combined.check_replay(events, "run"), (2, 2))
        for bad in (events[:3], events[:-1] + [dict(events[-1], request_id="c")],
                    events[:-1] + [dict(events[-1], run_id="other")]):
            with self.assertRaises(combined.GateError):
                combined.check_replay(bad, "run")
        with self.assertRaises(combined.GateError):
            combined.check_replay(events + [events[0]], "run")

    def test_redacted_sidecar_replay_proves_retry_counts_and_single_logical_run(self):
        events = [
            {"kind": "claim", "attempts": 2, "logicalRequests": 1, "logicalRuns": 1},
            {"kind": "completed", "attempts": 2, "logicalRequests": 1, "logicalRuns": 1},
        ]
        self.assertEqual(combined.check_redacted_replay(events), (2, 2))
        for bad in (
            events[:1],
            [events[0], dict(events[1], attempts=1)],
            [dict(events[0], logicalRequests=2), events[1]],
            [events[0], dict(events[1], logicalRuns=2)],
            events + [events[0]],
        ):
            with self.subTest(bad=bad), self.assertRaises(combined.GateError):
                combined.check_redacted_replay(bad)

    def test_negative_control_count_supports_sidecar_without_admission_matrix(self):
        self.assertEqual(combined.negative_control_attempt_count({
            "negative_controls": ["unsigned_heartbeat", "forged_signature"],
        }), 2)
        self.assertEqual(combined.negative_control_attempt_count({
            "negative_controls": ["unsigned_heartbeat", "forged_signature"],
            "signed_admission_controls": {"pending": 2, "invalid": 2, "busy": 1},
        }), 7)
        for evidence in (
            {},
            {"negative_controls": "unsigned_heartbeat"},
            {"negative_controls": [], "signed_admission_controls": {"bad": True}},
        ):
            with self.subTest(evidence=evidence), self.assertRaises(combined.GateError):
                combined.negative_control_attempt_count(evidence)

    def test_unique_launch_and_released_slot_required(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "state.sqlite3"
            with sqlite3.connect(path) as db:
                db.executescript("""
                  CREATE TABLE container_launches(run_id, state, outcome_class);
                  CREATE TABLE run_records(run_id, callback_delivery);
                  CREATE TABLE execution_slot(slot_id);
                  CREATE TABLE callback_outbox(delivery_state);
                  INSERT INTO container_launches VALUES ('run', 'cleanup_completed', 'pi_completed');
                  INSERT INTO run_records VALUES ('run', 'delivered');
                """)
            self.assertEqual(combined.verify_db(path, "run")["slots_remaining"], 0)
            self.assertFalse(combined.launch_requires_review(path))
            with sqlite3.connect(path) as db:
                db.execute("INSERT INTO execution_slot VALUES (1)")
            with self.assertRaises(combined.GateError):
                combined.verify_db(path, "run")
            with sqlite3.connect(path) as db:
                db.execute("UPDATE container_launches SET state = 'manual_review_required'")
            self.assertTrue(combined.launch_requires_review(path))

    def test_worker_mount_audit_requires_exact_fixture_sources_and_modes(self):
        root = Path("/fixture/workspaces")
        ca = Path("/fixture/keys/gateway/ca.pem")
        identity = "wsp_018f6f7b-3a1c-7cc1-8df2-2f16a7a66d01"
        expected = [
            (root / identity, "/workspace", True),
            (root / identity / ".git", "/workspace/.git", False),
            (root / (identity + ".task-prompt"), "/run/fossil/task-prompt.txt", False),
            (root / (identity + ".gateway-token"), "/run/fossil/gateway-token", False),
            (ca, "/run/fossil/gateway-ca.pem", False),
        ]
        binds = [str(src) + ":" + dst + (":rw" if rw else ":ro") for src, dst, rw in expected]
        mounts = [{"Type": "bind", "Source": str(src), "Destination": dst, "RW": rw}
                  for src, dst, rw in expected]
        def inspect(b=binds, m=mounts, **host):
            return {"HostConfig": dict(Binds=b, Tmpfs={"/tmp": "rw,noexec,nosuid,nodev,size=16777216"},
                                       **host), "Mounts": m}
        self.assertTrue(combined.worker_mounts_match(inspect(), root, ca, identity))
        self.assertTrue(combined.worker_mounts_match(inspect(b=list(reversed(binds)),
                                                              m=list(reversed(mounts))), root, ca, identity))
        for bad in (
            inspect(b=None), inspect(b=binds[:-1]), inspect(b=binds + ["/:/host:rw"]),
            inspect(b=[binds[0].replace(str(root), "/other")] + binds[1:]),
            inspect(b=binds[:-1] + [binds[-1].replace(":ro", ":rw")]),
            inspect(b=binds[:-1] + [binds[0]]),
            inspect(m=mounts + [{"Type": "volume", "Source": "/var/lib/docker/volumes/x",
                                "Destination": "/extra", "RW": True}]),
            inspect(m=[dict(mounts[0], Source="/other")] + mounts[1:]),
            inspect(m=[dict(mounts[0], RW=False)] + mounts[1:]),
            inspect(Mounts=[{"Type": "bind"}]), inspect(VolumesFrom=["other"]),
        ):
            with self.subTest(bad=bad):
                self.assertFalse(combined.worker_mounts_match(bad, root, ca, identity))
        for bad_id in (None, "../escape", "wsp_018F6F7B-3A1C-7CC1-8DF2-2F16A7A66D01"):
            with self.subTest(identity=bad_id):
                self.assertFalse(combined.worker_mounts_match(inspect(), root, ca, bad_id))

    def test_workspace_identity_comes_from_single_durable_launch(self):
        with tempfile.TemporaryDirectory() as directory:
            db_path = Path(directory) / "state.sqlite3"
            with sqlite3.connect(db_path) as db:
                db.execute("CREATE TABLE container_launches (workspace_identity TEXT)")
                db.execute("INSERT INTO container_launches VALUES (?)", (
                    "wsp_018f6f7b-3a1c-7cc1-8df2-2f16a7a66d01",))
            self.assertEqual(combined.launch_workspace_identity(db_path),
                             "wsp_018f6f7b-3a1c-7cc1-8df2-2f16a7a66d01")
            with sqlite3.connect(db_path) as db:
                db.execute("INSERT INTO container_launches VALUES ('other')")
            with self.assertRaises(combined.GateError):
                combined.launch_workspace_identity(db_path)

    def test_gateway_ca_is_readonly_for_supervisor_mount(self):
        with tempfile.TemporaryDirectory() as directory:
            ca = Path(directory) / "ca.pem"
            ca.write_text("synthetic certificate")
            ca.chmod(0o644)
            combined.freeze_gateway_ca(ca)
            self.assertEqual(ca.stat().st_mode & 0o222, 0)
            link = Path(directory) / "link"
            link.symlink_to(ca)
            with self.assertRaises(combined.GateError):
                combined.freeze_gateway_ca(link)

    def test_diagnostics_exclude_unrecognized_log_content(self):
        raw = "secret=private-token managed assignment claim failed\nprivate-key=secret"
        self.assertEqual(combined.classify_logs(raw), {"claim_failed": 1})
        self.assertEqual(combined.classify_logs('disposition_reason="supervisor_launch_failed"'),
                         {"supervisor_launch_failed": 1})

    def test_cleanup_restores_owned_directory_permissions_without_following_links(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "scratch"
            root.mkdir()
            locked = root / "locked"
            locked.mkdir()
            (locked / "file").write_text("fixture")
            locked.chmod(0o550)
            outside = Path(directory) / "outside"
            outside.mkdir(mode=0o500)
            (root / "link").symlink_to(outside, target_is_directory=True)
            combined.remove_scratch(root)
            self.assertFalse(root.exists())
            self.assertEqual(outside.stat().st_mode & 0o777, 0o500)
            outside.chmod(0o700)

    def test_instance_identity_and_private_files_are_bounded(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fixture = combined.Fixture(root, root)
            self.assertRegex(fixture.id, r"^[0-9a-f]{32}$")
            self.assertLessEqual(len(fixture.project + "_pi_worker_internal"), 64)
            path = root / "credential"
            combined.private_file(path, "synthetic")
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            with self.assertRaises(FileExistsError):
                combined.private_file(path, "replacement")
            link = root / "link"
            link.symlink_to(path)
            with self.assertRaises(FileExistsError):
                combined.private_file(link, "replacement")
            self.assertEqual(path.read_text(), "synthetic")

    def test_local_repository_has_exact_pinned_commit(self):
        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory) / "source"
            repo.mkdir(mode=0o700)
            env = {"PATH": __import__("os").environ["PATH"], "GIT_CONFIG_NOSYSTEM": "1",
                   "GIT_CONFIG_GLOBAL": "/dev/null"}
            combined.create_source(repo, env)
            actual = combined.command(["git", "-C", repo, "rev-parse", "HEAD"]).stdout.strip()
            self.assertEqual(actual, combined.COMMIT)

    def test_pins_and_request_match_release_contract(self):
        root = HERE.parents[1]
        self.assertEqual(combined.WORKER, (root / "crates/fossil-storage/src/pi-worker-release-image.txt").read_text().strip())
        self.assertEqual(combined.REQUEST["publishMode"], "none")
        self.assertEqual(combined.REQUEST["changedFilesAllowlist"], ["README.md"])
        self.assertEqual(combined.REQUEST["validationCommands"], ["fixture:readme-exact-v1"])
        self.assertLessEqual(combined.REQUEST["maxDiffBytes"], 4096)
        self.assertEqual(len(combined.RUNTIME.split("@sha256:")[1]), 64)
        self.assertEqual(len(combined.WORKER_CHILD.split(":")[1]), 64)
        self.assertNotIn("https://", combined.PROMPT)


if __name__ == "__main__":
    unittest.main()
