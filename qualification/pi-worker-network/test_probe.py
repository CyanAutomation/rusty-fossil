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
             patch.object(probe, "_request_ipv6", return_value={"connected": True, "reachable": True}), \
             redirect_stdout(output):
            status = probe.host_control(args)
        self.assertEqual(status, 0)
        comparator = json.loads(output.getvalue())["controls"]["host_ipv6_link_local"]["comparator"]
        self.assertEqual(comparator["interface_index"], 9)
        self.assertEqual(comparator["source_link_local_addresses"], ["fe80::2"])
        self.assertTrue(comparator["connection"]["reachable"])

        output = io.StringIO()
        with patch.object(probe, "_request", return_value={"reachable": True}), \
             patch.object(probe.socket, "if_nametoindex", return_value=9), \
             patch.object(probe, "_interface_link_local_addresses", return_value=[]), \
             patch.object(probe, "_request_ipv6") as connect, \
             redirect_stdout(output):
            status = probe.host_control(args)
        self.assertEqual(status, 2)
        connect.assert_not_called()


if __name__ == "__main__":
    unittest.main()
