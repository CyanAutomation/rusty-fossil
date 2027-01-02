"""TDD and disposable integration tests for the private SSH transport."""
import importlib.util
import os
from pathlib import Path
import pwd
import re
import signal
import shutil
import socket
import socketserver
import subprocess
import tempfile
import threading
import time
import unittest

HERE = Path(__file__).resolve().parent
TRANSPORT_PATH = HERE.parent / "fleet-conformance" / "private_reverse_transport.py"
SPEC = importlib.util.spec_from_file_location("private_reverse_transport", TRANSPORT_PATH)
transport = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(transport)


class EchoHandler(socketserver.BaseRequestHandler):
    def handle(self):
        while True:
            try:
                data = self.request.recv(4096)
                if not data:
                    return
                self.request.sendall(data)
            except OSError:
                return


class ThreadedTCPServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


class PayloadHandler(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.sendall(self.server.payload)


def unused_loopback_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def wait_for_listener(port, process):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise AssertionError("temporary sshd exited before becoming ready")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return
        except OSError:
            time.sleep(0.05)
    raise AssertionError("temporary sshd did not become ready")


def listeners_for(port):
    result = subprocess.run(["ss", "-ltnH"], check=True, capture_output=True, text=True)
    suffix = ":" + str(port)
    return [line.split()[3] for line in result.stdout.splitlines()
            if len(line.split()) >= 4 and line.split()[3].endswith(suffix)]


def stop_process_group(process):
    if process is None or process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    try:
        process.wait(timeout=3)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.wait(timeout=3)


def wait_for_relay_listener_close(relay, timeout=3):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not listeners_for(relay.port):
            return True
        time.sleep(0.05)
    return False


class PrivateTransportTests(unittest.TestCase):
    def test_nonblocking_eagain_is_distinct_from_eof_and_send_failure(self):
        class WouldBlockSocket:
            def recv(self, _size):
                raise BlockingIOError()

            def send(self, _data):
                raise BlockingIOError()

        blocked = WouldBlockSocket()
        self.assertIsNone(transport._recv_nonblocking(blocked, 32))
        self.assertIsNone(transport._send_nonblocking(blocked, b"pending"))

    def test_relay_backpressure_preserves_large_response_for_slow_reader(self):
        payload = bytes((index % 251 for index in range(4 * 1024 * 1024)))
        with ThreadedTCPServer(("127.0.0.1", 0), PayloadHandler) as origin:
            origin.payload = payload
            thread = threading.Thread(target=origin.serve_forever, daemon=True)
            thread.start()
            relay = transport.PeerRestrictedRelay(
                "127.0.0.1", 0, "127.0.0.1", origin.server_address[1],
                allowed_peers=("127.0.0.1/32",), max_connections=8,
                max_runtime_seconds=30, idle_timeout_seconds=10,
                max_bytes_per_connection=5 * 1024 * 1024,
            )
            try:
                client = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
                client.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 8192)
                client.settimeout(10)
                client.connect((relay.bind_address, relay.port))
                with client:
                    time.sleep(0.15)
                    received = bytearray()
                    while True:
                        chunk = client.recv(4096)
                        if not chunk:
                            break
                        received.extend(chunk)
                self.assertEqual(bytes(received), payload)
                deadline = time.monotonic() + 2
                while time.monotonic() < deadline and relay.snapshot()["active"]:
                    time.sleep(0.01)
                snapshot = relay.snapshot()
                self.assertEqual(snapshot["accepted"], 1)
                self.assertEqual(snapshot["established"], 1)
                self.assertEqual(snapshot["active"], 0)
            finally:
                relay.close()
                origin.shutdown()
                thread.join(timeout=2)

    def test_relay_validates_exact_scope_and_loopback_only_upstream(self):
        with self.assertRaises(ValueError):
            transport.PeerRestrictedRelay("0.0.0.0", 0, "127.0.0.1", 1234,
                                          allowed_peers=("127.0.0.1/32",))
        with self.assertRaises(ValueError):
            transport.PeerRestrictedRelay("127.0.0.1", 0, "192.0.2.1", 1234,
                                          allowed_peers=("127.0.0.1/32",))
        with self.assertRaises(ValueError):
            transport.PeerRestrictedRelay("127.0.0.1", 0, "127.0.0.1", 1234,
                                          allowed_peers=())
        with self.assertRaises(ValueError):
            transport.PeerRestrictedRelay("127.0.0.1", 0, "127.0.0.1", 1234,
                                          allowed_peers=("0.0.0.0/0",))

    def test_relay_requires_a_working_positive_path_and_denies_other_peers(self):
        with ThreadedTCPServer(("127.0.0.1", 0), EchoHandler) as origin:
            thread = threading.Thread(target=origin.serve_forever, daemon=True)
            thread.start()
            try:
                # Positive control proves that the target is live before the deny check.
                with socket.create_connection(origin.server_address, timeout=2) as control:
                    control.sendall(b"positive-control")
                    self.assertEqual(control.recv(64), b"positive-control")

                relay = transport.PeerRestrictedRelay(
                    "127.0.0.1", 0, "127.0.0.1", origin.server_address[1],
                    allowed_peers=("127.0.0.2/32",), max_connections=8,
                )
                try:
                    with socket.create_connection((relay.bind_address, relay.port), timeout=2) as denied:
                        self.assertEqual(denied.recv(1), b"")
                    stats = relay.snapshot()
                    self.assertEqual(stats["accepted"], 0)
                    self.assertEqual(stats["denied"], 1)
                    self.assertEqual(stats["upstream_failures"], 0)
                finally:
                    relay.close()
            finally:
                origin.shutdown()
                thread.join(timeout=2)

    def test_relay_forwards_only_from_allowlisted_peer_and_closes_cleanly(self):
        with ThreadedTCPServer(("127.0.0.1", 0), EchoHandler) as origin:
            thread = threading.Thread(target=origin.serve_forever, daemon=True)
            thread.start()
            relay = transport.PeerRestrictedRelay(
                "127.0.0.1", 0, "127.0.0.1", origin.server_address[1],
                allowed_peers=("127.0.0.1/32",), max_connections=8,
            )
            try:
                with socket.create_connection((relay.bind_address, relay.port), timeout=2) as accepted:
                    accepted.sendall(b"tls-bytes-are-opaque")
                    self.assertEqual(accepted.recv(64), b"tls-bytes-are-opaque")
                stats = relay.snapshot()
                self.assertEqual(stats["accepted"], 1)
                self.assertEqual(stats["denied"], 0)
                self.assertEqual(stats["established"], 1)
            finally:
                relay.close()
                origin.shutdown()
                thread.join(timeout=2)
            with self.assertRaises(OSError):
                socket.create_connection((relay.bind_address, relay.port), timeout=0.5)

    def test_relay_allowlist_can_only_narrow(self):
        relay = transport.PeerRestrictedRelay(
            "127.0.0.1", 0, "127.0.0.1", 1,
            allowed_peers=("127.0.0.0/24",), max_connections=8,
        )
        try:
            relay.restrict_peers(("127.0.0.2/32",))
            with self.assertRaises(ValueError):
                relay.restrict_peers(("127.0.0.0/24",))
        finally:
            relay.close()

    def test_relay_requires_exact_role_mapped_controller_and_supervisor_peers(self):
        with ThreadedTCPServer(("127.0.0.1", 0), EchoHandler) as origin:
            thread = threading.Thread(target=origin.serve_forever, daemon=True)
            thread.start()
            relay = transport.PeerRestrictedRelay(
                "127.0.0.1", 0, "127.0.0.1", origin.server_address[1],
                allowed_peers=("127.0.0.0/24",), max_connections=8,
            )
            try:
                relay.restrict_peers(
                    ("127.0.0.1/32", "127.0.0.2/32"),
                    peer_roles={"127.0.0.1": "controller", "127.0.0.2": "supervisor"},
                )
                for source_ip, role in (("127.0.0.1", "controller"),
                                        ("127.0.0.2", "supervisor")):
                    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as client:
                        client.settimeout(2)
                        client.bind((source_ip, 0))
                        client.connect((relay.bind_address, relay.port))
                        client.sendall((role + "-positive").encode())
                        self.assertEqual(client.recv(64), (role + "-positive").encode())
                with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sibling:
                    sibling.settimeout(2)
                    sibling.bind(("127.0.0.3", 0))
                    sibling.connect((relay.bind_address, relay.port))
                    self.assertEqual(sibling.recv(1), b"")
                counts = relay.snapshot()
                self.assertEqual(counts["denied"], 1)
                self.assertEqual(counts["trusted_peer_roles"], {
                    "controller": {"accepted": 1, "established": 1, "upstream_failures": 0},
                    "supervisor": {"accepted": 1, "established": 1, "upstream_failures": 0},
                })
            finally:
                relay.close()
                origin.shutdown()
                thread.join(timeout=2)

    def test_separate_egress_relays_allow_only_their_role_and_deny_cross_role_peers(self):
        with ThreadedTCPServer(("127.0.0.1", 0), EchoHandler) as origin:
            thread = threading.Thread(target=origin.serve_forever, daemon=True)
            thread.start()
            controller = transport.PeerRestrictedRelay(
                "127.0.0.1", 0, "127.0.0.1", origin.server_address[1],
                allowed_peers=("127.0.0.10/32",),
                peer_roles={"127.0.0.10": "controller"}, max_connections=8,
            )
            supervisor = transport.PeerRestrictedRelay(
                "127.0.0.2", 0, "127.0.0.1", origin.server_address[1],
                allowed_peers=("127.0.0.11/32",),
                peer_roles={"127.0.0.11": "supervisor"}, max_connections=8,
            )

            def exchange(source, relay, payload):
                with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as client:
                    client.settimeout(2)
                    client.bind((source, 0))
                    client.connect((relay.bind_address, relay.port))
                    client.sendall(payload)
                    try:
                        return client.recv(64)
                    except OSError:
                        return b""

            try:
                self.assertEqual(exchange("127.0.0.10", controller, b"controller"),
                                 b"controller")
                self.assertEqual(exchange("127.0.0.11", supervisor, b"supervisor"),
                                 b"supervisor")
                self.assertEqual(exchange("127.0.0.10", supervisor, b"wrong-role"), b"")
                self.assertEqual(exchange("127.0.0.11", controller, b"wrong-role"), b"")
                self.assertEqual(exchange("127.0.0.12", controller, b"sibling"), b"")
                self.assertEqual(exchange("127.0.0.12", supervisor, b"sibling"), b"")

                deadline = time.monotonic() + 2
                while time.monotonic() < deadline:
                    left = controller.snapshot()
                    right = supervisor.snapshot()
                    if (left["trusted_peer_roles"]["controller"]["established"] == 1
                            and right["trusted_peer_roles"]["supervisor"]["established"] == 1):
                        break
                    time.sleep(0.01)
                self.assertEqual(controller.snapshot()["denied"], 2)
                self.assertEqual(supervisor.snapshot()["denied"], 2)
                self.assertEqual(controller.snapshot()["trusted_peer_roles"], {
                    "controller": {"accepted": 1, "established": 1, "upstream_failures": 0},
                })
                self.assertEqual(supervisor.snapshot()["trusted_peer_roles"], {
                    "supervisor": {"accepted": 1, "established": 1, "upstream_failures": 0},
                })
            finally:
                controller.close()
                supervisor.close()
                origin.shutdown()
                thread.join(timeout=2)

    def test_relay_peer_roles_require_one_exact_address_per_allowed_peer(self):
        relay = transport.PeerRestrictedRelay(
            "127.0.0.1", 0, "127.0.0.1", 1,
            allowed_peers=("127.0.0.0/24",), max_connections=8,
        )
        try:
            with self.assertRaises(ValueError):
                relay.restrict_peers(("127.0.0.0/24",),
                                     peer_roles={"127.0.0.1": "controller"})
            with self.assertRaises(ValueError):
                relay.restrict_peers(("127.0.0.1/32", "127.0.0.2/32"),
                                     peer_roles={"127.0.0.1": "controller"})
            with self.assertRaises(ValueError):
                relay.restrict_peers(("127.0.0.1/32", "127.0.0.2/32"),
                                     peer_roles={"127.0.0.1": "controller",
                                                 "127.0.0.2": "controller"})
        finally:
            relay.close()

    def test_relay_deadline_closes_active_streams_and_listener(self):
        with ThreadedTCPServer(("127.0.0.1", 0), EchoHandler) as origin:
            thread = threading.Thread(target=origin.serve_forever, daemon=True)
            thread.start()
            relay = transport.PeerRestrictedRelay(
                "127.0.0.1", 0, "127.0.0.1", origin.server_address[1],
                allowed_peers=("127.0.0.1/32",), max_connections=8,
                max_runtime_seconds=1,
            )
            client = socket.create_connection((relay.bind_address, relay.port), timeout=2)
            try:
                deadline = time.monotonic() + 4
                while time.monotonic() < deadline and not relay.snapshot()["expired"]:
                    time.sleep(0.05)
                self.assertTrue(relay.snapshot()["expired"])
                client.settimeout(1)
                self.assertEqual(client.recv(1), b"")
                self.assertTrue(wait_for_relay_listener_close(relay),
                                "private relay listener remained open after its deadline")
            finally:
                client.close()
                relay.close()
                origin.shutdown()
                thread.join(timeout=2)

    def test_connection_exhaustion_closes_active_streams_and_listener(self):
        with ThreadedTCPServer(("127.0.0.1", 0), EchoHandler) as origin:
            thread = threading.Thread(target=origin.serve_forever, daemon=True)
            thread.start()
            relay = transport.PeerRestrictedRelay(
                "127.0.0.1", 0, "127.0.0.1", origin.server_address[1],
                allowed_peers=("127.0.0.1/32",), max_connections=1,
            )
            first = socket.create_connection((relay.bind_address, relay.port), timeout=2)
            try:
                first.sendall(b"first-stream")
                self.assertEqual(first.recv(64), b"first-stream")
                deadline = time.monotonic() + 2
                while time.monotonic() < deadline and relay.snapshot()["established"] != 1:
                    time.sleep(0.01)
                with socket.create_connection((relay.bind_address, relay.port), timeout=2) as denied:
                    self.assertEqual(denied.recv(1), b"")
                first.settimeout(2)
                self.assertEqual(first.recv(1), b"")
                self.assertTrue(wait_for_relay_listener_close(relay),
                                "private relay listener remained open after exhaustion")
                relay.close()
                self.assertEqual(relay.snapshot()["active"], 0)
                self.assertEqual(relay.snapshot()["denied"], 1)
                self.assertTrue(relay.snapshot()["exhausted"])
            finally:
                first.close()
                relay.close()
                origin.shutdown()
                thread.join(timeout=2)

    def test_real_sshd_gatewayports_no_keeps_reverse_listeners_on_loopback(self):
        sshd = shutil.which("sshd")
        ssh = shutil.which("ssh")
        ssh_keygen = shutil.which("ssh-keygen")
        ss = shutil.which("ss")
        self.assertTrue(sshd and ssh and ssh_keygen and ss,
                        "real sshd, ssh, ssh-keygen, and ss are required; this test may not skip")

        with ThreadedTCPServer(("127.0.0.1", 0), EchoHandler) as origin:
            echo_thread = threading.Thread(target=origin.serve_forever, daemon=True)
            echo_thread.start()
            with tempfile.TemporaryDirectory(prefix=".rf-ssh-transport-", dir=HERE.parents[1]) as directory:
                root = Path(directory)
                root.chmod(0o700)
                host_key = root / "host_key"
                wrong_host_key = root / "wrong_host_key"
                client_key = root / "client_key"
                authorized_keys = root / "authorized_keys"
                known_hosts = root / "known_hosts"
                subprocess.run([ssh_keygen, "-q", "-t", "ed25519", "-N", "", "-f", str(host_key)],
                               check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                subprocess.run([ssh_keygen, "-q", "-t", "ed25519", "-N", "", "-f", str(client_key)],
                               check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                subprocess.run([ssh_keygen, "-q", "-t", "ed25519", "-N", "", "-f",
                                str(wrong_host_key)], check=True, stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL)
                authorized_keys.write_text(client_key.with_suffix(".pub").read_text())
                authorized_keys.chmod(0o600)
                host_fields = host_key.with_suffix(".pub").read_text().split()
                ssh_port = unused_loopback_port()
                forward_port = unused_loopback_port()
                wildcard_request_port = unused_loopback_port()
                known_hosts.write_text(
                    f"[127.0.0.1]:{ssh_port} {host_fields[0]} {host_fields[1]}\n")
                known_hosts.chmod(0o600)
                wrong_host_fields = wrong_host_key.with_suffix(".pub").read_text().split()
                wrong_known_hosts = root / "wrong_known_hosts"
                wrong_known_hosts.write_text(
                    f"[127.0.0.1]:{ssh_port} {wrong_host_fields[0]} {wrong_host_fields[1]}\n")
                wrong_known_hosts.chmod(0o600)
                config = root / "sshd_config"
                config.write_text("\n".join((
                    f"Port {ssh_port}",
                    "ListenAddress 127.0.0.1",
                    f"HostKey {host_key}",
                    f"PidFile {root / 'sshd.pid'}",
                    f"AuthorizedKeysFile {authorized_keys}",
                    f"AllowUsers {pwd.getpwuid(os.getuid()).pw_name}",
                    "PubkeyAuthentication yes",
                    "PasswordAuthentication no",
                    "KbdInteractiveAuthentication no",
                    "PermitRootLogin no",
                    "AllowTcpForwarding remote",
                    "GatewayPorts no",
                    "PermitListen any",
                    "AllowAgentForwarding no",
                    "X11Forwarding no",
                    "PermitTTY no",
                    "MaxSessions 0",
                    "UsePAM no",
                    "StrictModes " + ("yes" if os.stat("/").st_uid == 0 else "no"),
                    "LogLevel DEBUG1",
                    "")))
                config.chmod(0o600)
                subprocess.run([sshd, "-t", "-f", str(config)], check=True,
                               capture_output=True, text=True)
                server = subprocess.Popen([sshd, "-D", "-e", "-f", str(config)],
                                          stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                          start_new_session=True)
                client = None
                relay = None
                try:
                    wait_for_listener(ssh_port, server)
                    ssh_options = [
                        ssh, "-F", "/dev/null", "-n", "-N", "-T", "-p", str(ssh_port),
                        "-oBatchMode=yes", "-oStrictHostKeyChecking=yes",
                        "-oGlobalKnownHostsFile=/dev/null",
                        "-oIdentitiesOnly=yes", "-oIdentityAgent=none",
                        "-oIdentityFile=" + str(client_key),
                        "-oPasswordAuthentication=no", "-oKbdInteractiveAuthentication=no",
                        "-oGSSAPIAuthentication=no", "-oConnectTimeout=3",
                        "-oExitOnForwardFailure=yes", "-oServerAliveInterval=3",
                        "-oServerAliveCountMax=2",
                    ]
                    wrong = subprocess.run([
                        *ssh_options, "-oUserKnownHostsFile=" + str(wrong_known_hosts), "-R",
                        f"127.0.0.1:{unused_loopback_port()}:127.0.0.1:{origin.server_address[1]}",
                        f"{pwd.getpwuid(os.getuid()).pw_name}@127.0.0.1",
                    ], timeout=5, capture_output=True, text=True, check=False)
                    self.assertNotEqual(wrong.returncode, 0)
                    self.assertIn("host key verification failed", wrong.stderr.lower())

                    client = subprocess.Popen([
                        *ssh_options, "-oUserKnownHostsFile=" + str(known_hosts),
                        "-R", f"127.0.0.1:{forward_port}:127.0.0.1:{origin.server_address[1]}",
                        "-R", f"0.0.0.0:{wildcard_request_port}:127.0.0.1:{origin.server_address[1]}",
                        f"{pwd.getpwuid(os.getuid()).pw_name}@127.0.0.1",
                    ], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                       start_new_session=True)
                    deadline = time.monotonic() + 8
                    exact = []
                    while time.monotonic() < deadline:
                        if client.poll() is not None:
                            message = client.stderr.read().decode("utf-8", "replace").lower()
                            stop_process_group(server)
                            server_message = server.stderr.read().decode("utf-8", "replace").lower()
                            message += " " + server_message
                            bad_directory = re.search(
                                r"bad ownership or modes for directory ([^\s]+)", message)
                            if bad_directory:
                                reason = "SSH server rejected directory " + \
                                    bad_directory.group(1).replace(str(root), "<temporary>")
                            else:
                                reason = next((label for marker, label in (
                                ("bad ownership or modes for directory", "SSH server rejected parent-directory ownership or mode"),
                                ("bad ownership or modes for file", "SSH server rejected authorization-file ownership or mode"),
                                ("could not open", "SSH server could not open a temporary authorization file"),
                                ("not found", "SSH server could not find temporary authorization data"),
                                ("authentication refused", "SSH server rejected authorization file"),
                                ("authorized_keys", "SSH server could not use the temporary authorization file"),
                                ("not allowed because not listed", "SSH user was not allowed"),
                                ("permission denied", "public-key authentication denied"),
                                ("bad ownership or modes", "SSH server rejected key-file ownership or mode"),
                                ("userauth_pubkey: signature algorithm", "SSH key signature was rejected"),
                                ("host key verification failed", "host-key verification failed"),
                                ("remote port forwarding failed", "remote-forward request denied"),
                                ("bad owner or permissions", "SSH file permissions rejected"),
                                ("are too open", "SSH file permissions rejected"),
                                ) if marker in message), "unclassified SSH client failure")
                            self.fail("strict-key SSH client exited before forwarding (" +
                                      str(client.returncode) + "): " + reason)
                        exact = listeners_for(forward_port)
                        if exact:
                            break
                        time.sleep(0.05)
                    self.assertEqual(exact, [f"127.0.0.1:{forward_port}"])
                    wildcard_result = listeners_for(wildcard_request_port)
                    self.assertTrue(wildcard_result)
                    self.assertTrue(set(wildcard_result) <= {
                        f"127.0.0.1:{wildcard_request_port}",
                        f"[::1]:{wildcard_request_port}",
                    })
                    with socket.create_connection(("127.0.0.1", forward_port), timeout=2) as forwarded:
                        forwarded.sendall(b"ssh-reverse-forward-control")
                        self.assertEqual(forwarded.recv(64), b"ssh-reverse-forward-control")

                    relay = transport.PeerRestrictedRelay(
                        "127.0.0.1", 0, "127.0.0.1", forward_port,
                        allowed_peers=("127.0.0.1/32",), max_connections=8,
                    )
                    with socket.create_connection((relay.bind_address, relay.port), timeout=2) as routed:
                        routed.sendall(b"relay-through-ssh")
                        self.assertEqual(routed.recv(64), b"relay-through-ssh")

                    # A wildcard bind address would be visible as 0.0.0.0 or * here.
                    observed = subprocess.run([ss, "-ltnH"], check=True, capture_output=True,
                                              text=True).stdout
                    self.assertNotIn(f"0.0.0.0:{forward_port}", observed)
                    self.assertNotIn(f"*:{forward_port}", observed)
                    self.assertNotIn(f"0.0.0.0:{wildcard_request_port}", observed)
                    self.assertNotIn(f"*:{wildcard_request_port}", observed)
                    client.terminate()
                    client.wait(timeout=3)
                    self.assertEqual(listeners_for(forward_port), [])
                    self.assertEqual(listeners_for(wildcard_request_port), [])
                    with socket.create_connection((relay.bind_address, relay.port), timeout=2) as failed:
                        failed.sendall(b"relay-after-tunnel-loss")
                        try:
                            self.assertEqual(failed.recv(1), b"")
                        except (ConnectionResetError, ConnectionAbortedError):
                            pass
                    self.assertEqual(relay.snapshot()["upstream_failures"], 1)
                finally:
                    stop_process_group(client)
                    stop_process_group(server)
                    if client is not None and client.stderr is not None:
                        client.stderr.close()
                    if server.stderr is not None:
                        server.stderr.close()
                    if relay is not None:
                        relay.close()
                        self.assertEqual(relay.snapshot()["active"], 0)
                        self.assertEqual(listeners_for(relay.port), [])
                    self.assertEqual(listeners_for(ssh_port), [])
                    self.assertEqual(listeners_for(forward_port), [])
                    self.assertEqual(listeners_for(wildcard_request_port), [])
            origin.shutdown()
            echo_thread.join(timeout=2)


if __name__ == "__main__":
    unittest.main()
