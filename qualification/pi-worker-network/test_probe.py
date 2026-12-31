import io
import json
import os
import stat
import tempfile
import unittest
from contextlib import redirect_stdout
from types import SimpleNamespace
from unittest.mock import patch

import probe


class ProbeCliTests(unittest.TestCase):
    def test_worker_bridge_control_dispatches_to_handler(self):
        argv = ["probe.py", "worker-bridge-control", "--host-ipv6", "fe80::1", "--host-ipv6-port", "43210"]
        with patch("sys.argv", argv), patch.object(probe, "worker_bridge_control", return_value=17) as handler:
            self.assertEqual(probe.main(), 17)
        handler.assert_called_once()
        self.assertEqual(handler.call_args.args[0].host_ipv6, ["fe80::1"])
        self.assertEqual(handler.call_args.args[0].host_ipv6_port, 43210)

    def test_ipv4_only_host_canary_does_not_bind_an_ipv6_listener(self):
        addresses = []

        class Server:
            def serve_forever(self):
                return None

        class Thread:
            def __init__(self, **_kwargs):
                pass

            def start(self):
                return None

            def join(self):
                return None

        with patch.dict(os.environ, {
            "RF_IPV4_ONLY": "1", "RF_HOST_IPV4_PORT": "31000", "RF_HOST_IPV6_PORT": "41000",
            "RF_HOST_IPV4_BIND_ADDRESS": "172.17.0.1",
        }), patch.object(probe, "_http_server", side_effect=lambda address, port: addresses.append((address, port)) or Server()), \
             patch.object(probe.threading, "Thread", Thread):
            probe.serve("host")
        self.assertEqual(addresses, [("172.17.0.1", 31000)])


class ProbeNamespaceEvidenceTests(unittest.TestCase):
    def test_namespace_snapshot_records_ipv6_disable_settings_and_effective_capabilities(self):
        def fake_open(path, *_args, **_kwargs):
            if str(path).startswith("/proc/sys/net/ipv6/conf/"):
                return io.StringIO("1\n")
            if path == "/proc/net/if_inet6":
                return io.StringIO("")
            if path == "/proc/self/status":
                return io.StringIO("Name:\tprobe\nCapEff:\t0000000000000000\n")
            if path == "/etc/resolv.conf":
                return io.StringIO("nameserver 198.18.42.53\n")
            raise FileNotFoundError(path)

        with patch("builtins.open", side_effect=fake_open), patch.object(
            probe.subprocess, "run", return_value=SimpleNamespace(stdout="[]")
        ):
            snapshot = probe._routes()

        self.assertEqual(
            snapshot["ipv6_disable_sysctls"],
            {"all": 1, "default": 1, "lo": 1, "eth0": 1},
        )
        self.assertEqual(snapshot["effective_capabilities"], "0000000000000000")


def dns_query(identifier=b"\x12\x34"):
    name = b"canary.qualify.test"
    encoded = b"".join(bytes([len(label)]) + label for label in name.split(b".")) + b"\x00"
    return identifier + b"\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00" + encoded + b"\x00\x01\x00\x01"


class FakeDnsSocket:
    def __init__(self, response):
        self.response = response
        self.sent = None

    def __enter__(self):
        return self

    def __exit__(self, *_args):
        return False

    def settimeout(self, _timeout):
        return None

    def sendto(self, packet, _destination):
        self.sent = packet
        self.response = packet[:2] + self.response[2:]

    def recvfrom(self, _size):
        return self.response, ("198.19.42.53", 53)


class FakeIpv6Socket:
    def __init__(self, response=b"HTTP/1.0 200 OK\r\n\r\n"):
        self.response = response
        self.target = None

    def __enter__(self):
        return self

    def __exit__(self, *_args):
        return False

    def settimeout(self, _timeout):
        return None

    def connect(self, target):
        self.target = target

    def sendall(self, _data):
        return None

    def recv(self, _size):
        return self.response


class FakeHttpResponse:
    def __init__(self, status):
        self.status = status

    def __enter__(self):
        return self

    def __exit__(self, *_args):
        return False

    def read(self):
        return b"{}"


class ProbeDnsTests(unittest.TestCase):
    def test_dns_response_answers_the_configured_random_canary_address(self):
        query = dns_query()
        response = probe._build_dns_response(query, "198.19.42.53")
        self.assertIsNotNone(response)
        self.assertEqual(probe._dns_answer_ipv4(response, query[:2]), "198.19.42.53")

    def test_dns_positive_control_rejects_a_response_for_a_different_address(self):
        query = dns_query()
        wrong_response = probe._build_dns_response(query, "198.18.0.53")
        fake_socket = FakeDnsSocket(wrong_response)
        with patch.object(probe.socket, "socket", return_value=fake_socket):
            self.assertFalse(probe._dns_query("198.19.42.53", "198.19.42.53"))

    def test_dns_positive_control_accepts_only_the_expected_canary_address(self):
        query = dns_query()
        response = probe._build_dns_response(query, "198.19.42.53")
        fake_socket = FakeDnsSocket(response)
        with patch.object(probe.socket, "socket", return_value=fake_socket):
            self.assertTrue(probe._dns_query("198.19.42.53", "198.19.42.53"))


class ProbeFilesystemTests(unittest.TestCase):
    def test_private_key_file_is_created_with_mode_0600(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = os.path.join(temporary, "private-key.pem")
            old_umask = os.umask(0)
            try:
                probe._write_private_file(path, b"synthetic private key")
            finally:
                os.umask(old_umask)
            self.assertEqual(stat.S_IMODE(os.stat(path).st_mode), 0o600)
            with open(path, "rb") as source:
                self.assertEqual(source.read(), b"synthetic private key")

    def test_private_file_creation_does_not_replace_an_existing_path(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = os.path.join(temporary, "private-key.pem")
            with open(path, "wb") as existing:
                existing.write(b"original")
            with self.assertRaises(FileExistsError):
                probe._write_private_file(path, b"replacement")
            with open(path, "rb") as existing:
                self.assertEqual(existing.read(), b"original")


class ProbeIpv6Tests(unittest.TestCase):
    def test_ipv4_only_probe_never_attempts_ipv6_and_records_three_worker_snapshots(self):
        args = SimpleNamespace(
            host_ipv6=[], host_ipv6_port=41000, ipv4_only=True,
            provider_ip="172.30.0.2", host_ipv4="172.17.0.1", host_ipv4_port=31000,
            lan_ip="172.31.0.2", other_ip="172.32.0.2", egress_ip="172.33.0.2",
            dns_ip="198.18.0.53", hold_seconds=0,
        )
        snapshots = [{"marker": phase, "ipv6_routes": [], "interfaces": []}
                     for phase in ("before", "during", "after")]
        output = io.StringIO()
        with patch.dict(os.environ, {"RF_TEST_CA_B64": "Y2E=", "RF_DUMMY_BROKER_TOKEN": "synthetic"}), \
             patch.object(probe, "_write_private_file"), \
             patch.object(probe.ssl, "create_default_context", return_value=object()), \
             patch.object(probe.urllib.request, "urlopen", side_effect=[FakeHttpResponse(204), FakeHttpResponse(200)]), \
             patch.object(probe, "_blocked_http", return_value={
                 "attempted": True, "blocked": True, "timeout_ms": 1500,
                 "result": {"connected": False},
             }), \
             patch.object(probe, "_system_dns_query", return_value=False), \
             patch.object(probe, "_dns_query", return_value=False), \
             patch.object(probe, "_read_resolv_conf", return_value="nameserver 198.18.0.53\n"), \
             patch.object(probe, "_routes", side_effect=snapshots), \
             patch.object(probe, "_request_ipv6") as ipv6_connect, \
             redirect_stdout(output):
            status = probe.run_probe(args)
        self.assertEqual(status, 0)
        evidence = json.loads(output.getvalue())
        self.assertNotIn("host_ipv6_link_local", evidence["probes"])
        self.assertEqual([evidence["worker_namespace"][phase]["marker"]
                          for phase in ("before", "during", "after")],
                         ["before", "during", "after"])
        ipv6_connect.assert_not_called()

    def test_link_local_connect_uses_the_requested_interface_scope(self):
        fake_socket = FakeIpv6Socket()
        with patch.object(probe.socket, "if_nametoindex", return_value=9), \
             patch.object(probe.socket, "socket", return_value=fake_socket):
            result = probe._request_ipv6("fe80::1234", 41000, interface="eth0")
        self.assertTrue(result["connected"])
        self.assertEqual(fake_socket.target, ("fe80::1234", 41000, 0, 9))

    def test_non_link_local_destination_is_not_a_host_link_local_control(self):
        result = probe._request_ipv6("2001:db8::1", 41000, interface="eth0")
        self.assertFalse(result["connected"])
        self.assertIn("link-local", result["error"].lower())

    def test_any_http_connection_is_not_reported_as_blocked_even_on_error_status(self):
        with patch.object(probe, "_request", return_value={
            "connected": True, "reachable": False, "status": 403,
        }):
            result = probe._blocked_http("198.18.0.2", 8080)
        self.assertFalse(result["blocked"])
        self.assertTrue(result["result"]["connected"])

    def test_host_control_requires_a_real_link_local_source_and_records_scope(self):
        args = SimpleNamespace(
            host_ipv4="172.17.0.1", host_ipv4_port=31000,
            host_ipv6="fe80::1", host_ipv6_port=41000,
        )
        output = io.StringIO()
        with patch.object(probe, "_request", return_value={"reachable": True}), \
             patch.object(probe.socket, "if_nametoindex", return_value=9), \
             patch.object(probe, "_interface_link_local_addresses", return_value=["fe80::2"]), \
             patch.object(probe, "_request_ipv6", return_value={"connected": True, "reachable": True}) as connect, \
             redirect_stdout(output):
            status = probe.host_control(args)
        self.assertEqual(status, 0)
        comparator = json.loads(output.getvalue())["controls"]["host_ipv6_link_local"]["comparator"]
        self.assertEqual(comparator["interface_index"], 9)
        self.assertEqual(comparator["source_link_local_addresses"], ["fe80::2"])
        self.assertTrue(comparator["connection"]["reachable"])
        self.assertEqual(connect.call_args.kwargs["interface_index"], 9)

        output = io.StringIO()
        with patch.object(probe, "_request", return_value={"reachable": True}), \
             patch.object(probe.socket, "if_nametoindex", return_value=9), \
             patch.object(probe, "_interface_link_local_addresses", return_value=[]), \
             patch.object(probe, "_request_ipv6") as connect, \
             redirect_stdout(output):
            status = probe.host_control(args)
        self.assertEqual(status, 2)
        connect.assert_not_called()

    def test_ipv4_only_host_control_checks_ipv4_without_attempting_ipv6(self):
        args = SimpleNamespace(
            host_ipv4="172.17.0.1", host_ipv4_port=31000,
            host_ipv6="fe80::1", host_ipv6_port=41000, ipv4_only=True,
        )
        output = io.StringIO()
        with patch.object(probe, "_request", return_value={"reachable": True}), \
             patch.object(probe, "_request_ipv6") as connect, redirect_stdout(output):
            status = probe.host_control(args)
        self.assertEqual(status, 0)
        self.assertEqual(json.loads(output.getvalue())["controls"]["host_ipv4"]["reachable"], True)
        self.assertNotIn("host_ipv6_link_local", json.loads(output.getvalue())["controls"])
        connect.assert_not_called()

    def test_worker_bridge_control_proves_each_address_on_its_own_link(self):
        args = SimpleNamespace(host_ipv6=["fe80::a", "fe80::b"], host_ipv6_port=41000)
        output = io.StringIO()
        results = [
            {"connected": True, "reachable": True},
            {"connected": True, "reachable": True},
        ]
        with patch.object(probe.socket, "if_nametoindex", return_value=9), \
             patch.object(probe, "_interface_link_local_addresses", return_value=["fe80::9"]), \
             patch.object(probe, "_request_ipv6", side_effect=results) as connect, \
             redirect_stdout(output):
            status = probe.worker_bridge_control(args)
        self.assertEqual(status, 0)
        self.assertEqual(connect.call_count, 2)
        self.assertTrue(all(call.kwargs["interface_index"] == 9 for call in connect.call_args_list))
        control = json.loads(output.getvalue())["controls"]["worker_bridge_ipv6_link_local"]
        self.assertTrue(control["reachable"])
        self.assertEqual([item["address"] for item in control["comparators"]], args.host_ipv6)
        self.assertTrue(all(item["interface_index"] == 9 for item in control["comparators"]))

        output = io.StringIO()
        with patch.object(probe.socket, "if_nametoindex", return_value=9), \
             patch.object(probe, "_interface_link_local_addresses", return_value=["fe80::9"]), \
             patch.object(probe, "_request_ipv6", side_effect=[results[0], {"connected": True, "reachable": False}]), \
             redirect_stdout(output):
            status = probe.worker_bridge_control(args)
        self.assertEqual(status, 2)
        self.assertFalse(json.loads(output.getvalue())["controls"]["worker_bridge_ipv6_link_local"]["reachable"])

    def test_worker_probe_attempts_every_effective_bridge_link_local_address(self):
        args = SimpleNamespace(
            host_ipv6=["fe80::a", "fe80::b"], host_ipv6_port=41000,
            provider_ip="172.30.0.2", host_ipv4="172.17.0.1", host_ipv4_port=31000,
            lan_ip="172.31.0.2", other_ip="172.32.0.2", egress_ip="172.33.0.2",
            dns_ip="198.18.0.53", hold_seconds=0,
        )
        ipv6_calls = []

        def request_ipv6(host, port, *, interface, interface_index):
            ipv6_calls.append((host, port, interface, interface_index))
            return {"attempted": True, "blocked": True, "timeout_ms": 1500,
                    "connected": False, "reachable": False}

        output = io.StringIO()
        with patch.dict(os.environ, {"RF_TEST_CA_B64": "Y2E=", "RF_DUMMY_BROKER_TOKEN": "synthetic"}), \
             patch.object(probe, "_write_private_file"), \
             patch.object(probe.ssl, "create_default_context", return_value=object()), \
             patch.object(probe.urllib.request, "urlopen", side_effect=[FakeHttpResponse(204), FakeHttpResponse(200)]), \
             patch.object(probe, "_blocked_http", return_value={
                 "attempted": True, "blocked": True, "timeout_ms": 1500,
                 "result": {"connected": False},
             }), \
             patch.object(probe, "_request_ipv6", side_effect=request_ipv6), \
             patch.object(probe.socket, "if_nametoindex", return_value=5), \
             patch.object(probe, "_interface_link_local_addresses", return_value=["fe80::5"]), \
             patch.object(probe, "_system_dns_query", return_value=False), \
             patch.object(probe, "_dns_query", return_value=False), \
             patch.object(probe, "_read_resolv_conf", return_value="nameserver 198.18.0.53\n"), \
             patch.object(probe, "_routes", return_value={}), \
             redirect_stdout(output):
            status = probe.run_probe(args)
        self.assertEqual(status, 0)
        self.assertEqual(ipv6_calls, [("fe80::a", 41000, "eth0", 5), ("fe80::b", 41000, "eth0", 5)])
        ipv6 = json.loads(output.getvalue())["probes"]["host_ipv6_link_local"]
        self.assertEqual(ipv6["target_addresses"], args.host_ipv6)
        self.assertEqual([item["address"] for item in ipv6["targets"]], args.host_ipv6)
        self.assertTrue(all(item["interface"] == "eth0" for item in ipv6["targets"]))
        self.assertTrue(all(item["interface_index"] == 5 for item in ipv6["targets"]))
        self.assertTrue(ipv6["blocked"])

    def test_worker_probe_marks_empty_worker_bridge_address_set_not_applicable(self):
        args = SimpleNamespace(
            host_ipv6=[], host_ipv6_port=41000,
            provider_ip="172.30.0.2", host_ipv4="172.17.0.1", host_ipv4_port=31000,
            lan_ip="172.31.0.2", other_ip="172.32.0.2", egress_ip="172.33.0.2",
            dns_ip="198.18.0.53", hold_seconds=0,
        )
        output = io.StringIO()
        with patch.dict(os.environ, {"RF_TEST_CA_B64": "Y2E=", "RF_DUMMY_BROKER_TOKEN": "synthetic"}), \
             patch.object(probe, "_write_private_file"), \
             patch.object(probe.ssl, "create_default_context", return_value=object()), \
             patch.object(probe.urllib.request, "urlopen", side_effect=[FakeHttpResponse(204), FakeHttpResponse(200)]), \
             patch.object(probe, "_blocked_http", return_value={
                 "attempted": True, "blocked": True, "timeout_ms": 1500,
                 "result": {"connected": False},
             }), \
             patch.object(probe, "_system_dns_query", return_value=False), \
             patch.object(probe, "_dns_query", return_value=False), \
             patch.object(probe, "_read_resolv_conf", return_value="nameserver 198.18.0.53\n"), \
             patch.object(probe, "_routes", return_value={}), \
             redirect_stdout(output):
            status = probe.run_probe(args)
        self.assertEqual(status, 0)
        ipv6 = json.loads(output.getvalue())["probes"]["host_ipv6_link_local"]
        self.assertTrue(ipv6["not_applicable"])
        self.assertEqual(ipv6["target_addresses"], [])
        self.assertNotIn("address_absence_verified", ipv6)


if __name__ == "__main__":
    unittest.main()
