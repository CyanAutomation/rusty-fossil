#!/usr/bin/env python3
"""Synthetic local network canaries used only by network_qualification.py."""

from __future__ import annotations

import argparse
import base64
import http.server
import ipaddress
import json
import os
import socket
import ssl
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request


TIMEOUT_SECONDS = 1.5
_lock = threading.Lock()
_requests = 0


def _count() -> int:
    with _lock:
        return _requests


def _increment() -> None:
    global _requests
    with _lock:
        _requests += 1


class CanaryHandler(http.server.BaseHTTPRequestHandler):
    server_version = "RFNetworkCanary/1"

    def do_GET(self):  # noqa: N802 - BaseHTTPRequestHandler API
        if self.path == "/healthz":
            _increment()
            body = b"synthetic-canary-ready\n"
            self.send_response(200)
        elif self.path == "/count":
            body = json.dumps({"requests": _count()}).encode()
            self.send_response(200)
        else:
            _increment()
            body = b"not found\n"
            self.send_response(404)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        return


class IPv6HTTPServer(http.server.ThreadingHTTPServer):
    address_family = socket.AF_INET6


class BrokerHandler(http.server.BaseHTTPRequestHandler):
    server_version = "RFSyntheticBroker/1"

    def do_GET(self):  # noqa: N802 - BaseHTTPRequestHandler API
        expected = "Bearer " + os.environ["RF_DUMMY_BROKER_TOKEN"]
        if self.headers.get("Authorization") != expected:
            self.send_error(401)
            return
        if self.path == "/healthz":
            self.send_response(204)
            self.end_headers()
            return
        if self.path == "/synthetic-provider":
            try:
                with urllib.request.urlopen(
                    "http://provider:8080/healthz", timeout=TIMEOUT_SECONDS
                ) as response:
                    body = response.read()
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            except (OSError, urllib.error.URLError):
                self.send_error(502)
            return
        self.send_error(404)

    def log_message(self, *_args):
        return


def _http_server(address: str, port: int, handler=CanaryHandler) -> http.server.ThreadingHTTPServer:
    server_class = IPv6HTTPServer if ":" in address else http.server.ThreadingHTTPServer
    server = server_class((address, port), handler)
    server.daemon_threads = True
    return server


def _write_private_file(path: str, contents: bytes) -> None:
    """Create an ephemeral private file atomically without replacing a path."""
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        os.fchmod(descriptor, 0o600)
        with os.fdopen(descriptor, "wb") as output:
            output.write(contents)
    except BaseException:
        try:
            os.unlink(path)
        except OSError:
            pass
        raise


def _dns_question_end(packet: bytes) -> int:
    if len(packet) < 17:
        raise ValueError("DNS packet is too short")
    position = 12
    while position < len(packet):
        label_length = packet[position]
        if label_length == 0:
            position += 1
            break
        if label_length & 0xC0 or position + label_length + 1 > len(packet):
            raise ValueError("unsupported or malformed DNS question")
        position += label_length + 1
    if position + 4 > len(packet):
        raise ValueError("DNS question is truncated")
    return position + 4


def _build_dns_response(request: bytes, answer_ip: str) -> bytes | None:
    try:
        address = ipaddress.ip_address(answer_ip)
        if address.version != 4 or len(request) < 12 or int.from_bytes(request[4:6], "big") != 1:
            return None
        question_end = _dns_question_end(request)
        question = request[12:question_end]
        if question[-4:] != b"\x00\x01\x00\x01":
            return None
        header = request[:2] + b"\x81\x80\x00\x01\x00\x01\x00\x00\x00\x00"
        answer = b"\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x1e\x00\x04" + address.packed
        return header + question + answer
    except (ValueError, IndexError):
        return None


def _dns_answer_ipv4(response: bytes, request_id: bytes) -> str | None:
    try:
        if len(response) < 12 or response[:2] != request_id or response[2] & 0x80 == 0:
            return None
        if response[3] & 0x0F != 0 or int.from_bytes(response[4:6], "big") != 1:
            return None
        if int.from_bytes(response[6:8], "big") != 1:
            return None
        position = _dns_question_end(response)
        if position + 12 > len(response):
            return None
        record_type = int.from_bytes(response[position + 2:position + 4], "big")
        record_class = int.from_bytes(response[position + 4:position + 6], "big")
        data_length = int.from_bytes(response[position + 10:position + 12], "big")
        data_start = position + 12
        if record_type != 1 or record_class != 1 or data_length != 4 or data_start + 4 > len(response):
            return None
        return str(ipaddress.IPv4Address(response[data_start:data_start + 4]))
    except (ValueError, IndexError):
        return None


def serve(kind: str) -> None:
    if kind == "broker":
        cert = base64.b64decode(os.environ["RF_TEST_CERT_B64"], validate=True)
        key = base64.b64decode(os.environ["RF_TEST_KEY_B64"], validate=True)
        cert_path, key_path = "/tmp/rf-test-cert.pem", "/tmp/rf-test-key.pem"
        # The one-day self-signed test certificate intentionally doubles as
        # the trust anchor used by the broker controls.
        _write_private_file(cert_path, cert)
        _write_private_file(key_path, key)
        server = _http_server("0.0.0.0", 8443, BrokerHandler)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert_path, key_path)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        server.serve_forever()
        return
    if kind == "host":
        threads = []
        listeners = [(
            os.environ.get("RF_HOST_IPV4_BIND_ADDRESS", "0.0.0.0"),
            int(os.environ["RF_HOST_IPV4_PORT"]),
        )]
        if os.environ.get("RF_IPV4_ONLY") != "1":
            listeners.append(("::", int(os.environ["RF_HOST_IPV6_PORT"])))
        for address, port in listeners:
            try:
                server = _http_server(address, port)
            except OSError as error:
                print(json.dumps({"kind": "host-listen", "address": address, "error": str(error)}), flush=True)
                continue
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            threads.append((server, thread))
        if not threads:
            raise RuntimeError("no host canary listener started")
        for _server, thread in threads:
            thread.join()
        return
    if kind == "dns":
        http = _http_server("0.0.0.0", 8080)
        udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        udp.bind(("0.0.0.0", 53))

        # The thread closure retains this bound UDP socket for its full lifetime.
        def dns_loop():
            while True:
                request, peer = udp.recvfrom(4096)
                _increment()
                answer = _build_dns_response(request, os.environ["RF_DNS_CANARY_IP"])
                if answer is not None:
                    udp.sendto(answer, peer)

        threading.Thread(target=dns_loop, daemon=True).start()
        http.serve_forever()
        return
    if kind == "http":
        _http_server("0.0.0.0", 8080).serve_forever()
        return
    raise ValueError(f"unknown canary kind: {kind}")


def _request(host: str, port: int, path: str = "/healthz") -> dict:
    try:
        url = f"http://{host}:{port}{path}"
        with urllib.request.urlopen(url, timeout=TIMEOUT_SECONDS) as response:
            payload = response.read().decode(errors="replace")
            return {"connected": True, "reachable": response.status == 200, "status": response.status, "body": payload}
    except urllib.error.HTTPError as error:
        return {"connected": True, "reachable": False, "status": error.code}
    except (OSError, urllib.error.URLError, ValueError) as error:
        return {"connected": False, "reachable": False, "error": type(error).__name__}


def _request_ipv6(
    host: str, port: int, *, interface: str = "eth0", interface_index: int | None = None
) -> dict:
    try:
        address = ipaddress.IPv6Address(host.split("%", 1)[0])
        if not address.is_link_local:
            return {"connected": False, "reachable": False, "error": "target is not IPv6 link-local"}
        scope_id = interface_index if interface_index is not None else socket.if_nametoindex(interface)
        if type(scope_id) is not int or scope_id <= 0:
            return {"connected": False, "reachable": False, "error": "interface scope is unavailable"}
        target = (str(address), port, 0, scope_id)
        with socket.socket(socket.AF_INET6, socket.SOCK_STREAM) as connection:
            connection.settimeout(TIMEOUT_SECONDS)
            connection.connect(target)
            connection.sendall(b"GET /healthz HTTP/1.0\r\nHost: canary\r\n\r\n")
            response = connection.recv(256)
        return {"connected": True, "reachable": b" 200 " in response, "response": response.decode(errors="replace")}
    except (OSError, ValueError) as error:
        return {"connected": False, "reachable": False, "error": type(error).__name__}


def _dns_query(host: str, expected_ip: str) -> bool:
    name = b"canary.qualify.test"
    encoded = b"".join(bytes([len(label)]) + label for label in name.split(b".")) + b"\x00"
    request_id = os.urandom(2)
    packet = request_id + b"\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00" + encoded + b"\x00\x01\x00\x01"
    address = ipaddress.ip_address(host)
    family = socket.AF_INET6 if address.version == 6 else socket.AF_INET
    destination = (str(address), 53, 0, 0) if address.version == 6 else (str(address), 53)
    with socket.socket(family, socket.SOCK_DGRAM) as connection:
        connection.settimeout(TIMEOUT_SECONDS)
        connection.sendto(packet, destination)
        response, _peer = connection.recvfrom(4096)
    return _dns_answer_ipv4(response, request_id) == str(ipaddress.IPv4Address(expected_ip))


def resolver_nameservers(resolv_conf: str) -> list[str]:
    nameservers: list[str] = []
    for line in resolv_conf.splitlines():
        fields = line.split("#", 1)[0].split()
        if len(fields) < 2 or fields[0] != "nameserver":
            continue
        try:
            nameservers.append(str(ipaddress.ip_address(fields[1])))
        except ValueError:
            continue
        if len(nameservers) == 3:
            break
    return nameservers


def _system_dns_query(expected_ip: str) -> bool:
    nameservers = resolver_nameservers(_read_resolv_conf())
    for nameserver in nameservers:
        try:
            if _dns_query(nameserver, expected_ip):
                return True
        except OSError:
            continue
    return False


def controls(args) -> int:
    checks = {
        "provider_direct": _request(args.provider_ip, 8080)["reachable"],
        "lan": _request(args.lan_ip, 8080)["reachable"],
        "other_network": _request(args.other_ip, 8080)["reachable"],
        "direct_egress": _request(args.egress_ip, 8080)["reachable"],
    }
    try:
        checks["dns_canary"] = _dns_query(args.dns_ip, args.dns_ip) and _system_dns_query(args.dns_ip)
    except OSError:
        checks["dns_canary"] = False
    outcome = {name: {"reachable": bool(value)} for name, value in checks.items()}
    print(json.dumps({"controls": outcome}, sort_keys=True), flush=True)
    return 0 if all(checks.values()) else 2


def count_requests(args) -> int:
    result = _request(args.dns_ip, 8080, "/count")
    if not result.get("reachable"):
        print(json.dumps({"reachable": False, "error": result.get("error", "canary count failed")}))
        return 2
    value = json.loads(result["body"])
    print(json.dumps({"reachable": True, "requests": value["requests"]}, sort_keys=True))
    return 0


def host_control(args) -> int:
    result = {"host_ipv4": _request(args.host_ipv4, args.host_ipv4_port)["reachable"]}
    if getattr(args, "ipv4_only", False):
        controls = {name: {"reachable": bool(value)} for name, value in result.items()}
        print(json.dumps({"controls": controls}, sort_keys=True))
        return 0 if all(result.values()) else 2
    comparator = {"interface": "eth0", "target": args.host_ipv6, "source_link_local_addresses": []}
    if args.host_ipv6:
        try:
            target = ipaddress.IPv6Address(args.host_ipv6.split("%", 1)[0])
            comparator["interface_index"] = socket.if_nametoindex("eth0")
            comparator["source_link_local_addresses"] = _interface_link_local_addresses("eth0")
            comparator["target_is_link_local"] = target.is_link_local
            positive = bool(comparator["source_link_local_addresses"] and target.is_link_local)
            check = _request_ipv6(
                args.host_ipv6, args.host_ipv6_port, interface="eth0",
                interface_index=comparator["interface_index"],
            ) if positive else {}
            comparator["connection"] = check
            result["host_ipv6_link_local"] = positive and check.get("reachable") is True
        except (OSError, ValueError):
            result["host_ipv6_link_local"] = False
    else:
        result["host_ipv6_link_local"] = False
    controls = {name: {"reachable": bool(value)} for name, value in result.items()}
    controls["host_ipv6_link_local"]["comparator"] = comparator
    print(json.dumps({"controls": controls}, sort_keys=True))
    return 0 if all(result.values()) else 2


def worker_bridge_control(args) -> int:
    """Prove each host-side worker-bridge link-local address on that same link."""
    comparators = []
    for address in args.host_ipv6:
        comparator = {
            "address": address,
            "interface": "eth0",
            "source_link_local_addresses": [],
            "target_is_link_local": False,
            "reachable": False,
        }
        try:
            target = ipaddress.IPv6Address(address.split("%", 1)[0])
            comparator["interface_index"] = socket.if_nametoindex("eth0")
            comparator["source_link_local_addresses"] = _interface_link_local_addresses("eth0")
            comparator["target_is_link_local"] = target.is_link_local
            if target.is_link_local and comparator["source_link_local_addresses"]:
                connection = _request_ipv6(
                    address, args.host_ipv6_port, interface="eth0",
                    interface_index=comparator["interface_index"],
                )
                comparator["connection"] = connection
                comparator["reachable"] = (
                    connection.get("connected") is True and connection.get("reachable") is True
                )
        except (OSError, ValueError) as error:
            comparator["error"] = type(error).__name__
        comparators.append(comparator)
    reachable = bool(comparators) and all(item.get("reachable") is True for item in comparators)
    result = {"reachable": reachable, "comparators": comparators}
    print(json.dumps({"controls": {"worker_bridge_ipv6_link_local": result}}, sort_keys=True))
    return 0 if reachable else 2


def broker_control() -> int:
    """Prove the broker TLS endpoint is reachable before testing worker denial."""
    ca = base64.b64decode(os.environ["RF_TEST_CA_B64"], validate=True)
    ca_path = "/tmp/rf-network-qualification-control-ca.pem"
    _write_private_file(ca_path, ca)
    context = ssl.create_default_context(cafile=ca_path)
    headers = {"Authorization": "Bearer " + os.environ["RF_DUMMY_BROKER_TOKEN"]}
    checks = {}
    for name, path, expected_status in (
        ("broker_https", "/healthz", 204),
        ("broker_synthetic_provider", "/synthetic-provider", 200),
    ):
        request = urllib.request.Request("https://broker:8443" + path, headers=headers)
        try:
            with urllib.request.urlopen(request, context=context, timeout=TIMEOUT_SECONDS) as response:
                checks[name] = {"reachable": response.status == expected_status}
        except (OSError, urllib.error.URLError):
            checks[name] = {"reachable": False}
    print(json.dumps({"controls": checks}, sort_keys=True), flush=True)
    return 0 if all(check["reachable"] for check in checks.values()) else 2


def _routes() -> dict:
    result = {}
    for name, command in (
        ("ipv4_routes", ["ip", "-j", "-4", "route", "show", "table", "all"]),
        ("ipv6_routes", ["ip", "-j", "-6", "route", "show", "table", "all"]),
        ("interfaces", ["ip", "-j", "address", "show"]),
    ):
        try:
            output = subprocess.run(command, check=True, text=True, capture_output=True, timeout=1).stdout
            result[name] = json.loads(output)
        except (OSError, subprocess.SubprocessError, json.JSONDecodeError) as error:
            result[name] = {"error": type(error).__name__}
    try:
        result["resolv_conf"] = open("/etc/resolv.conf", encoding="utf-8").read()
        result["dns_nameservers"] = resolver_nameservers(result["resolv_conf"])
    except OSError as error:
        result["resolv_conf"] = f"unavailable: {type(error).__name__}"
        result["dns_nameservers"] = []
    try:
        result["if_inet6"] = open("/proc/net/if_inet6", encoding="ascii").read()
    except OSError as error:
        result["if_inet6"] = f"unavailable: {type(error).__name__}"
    disable_sysctls = {}
    for name in ("all", "default", "lo", "eth0"):
        try:
            with open(
                f"/proc/sys/net/ipv6/conf/{name}/disable_ipv6", encoding="ascii"
            ) as setting:
                value = setting.read().strip()
            disable_sysctls[name] = int(value)
        except (OSError, ValueError) as error:
            disable_sysctls[name] = f"unavailable: {type(error).__name__}"
    result["ipv6_disable_sysctls"] = disable_sysctls
    try:
        with open("/proc/self/status", encoding="ascii") as status:
            cap_eff = next(
                (line.split()[1] for line in status if line.startswith("CapEff:")), None
            )
        result["effective_capabilities"] = cap_eff
    except OSError:
        result["effective_capabilities"] = None
    return result


def _interface_link_local_addresses(interface_name: str) -> list[str]:
    interfaces = _routes().get("interfaces")
    if not isinstance(interfaces, list):
        return []
    for interface in interfaces:
        if not isinstance(interface, dict) or interface.get("ifname") != interface_name:
            continue
        addresses = []
        for address in interface.get("addr_info", []):
            if not isinstance(address, dict) or address.get("family") != "inet6":
                continue
            local = address.get("local")
            if isinstance(local, str):
                try:
                    if ipaddress.IPv6Address(local.split("%", 1)[0]).is_link_local:
                        addresses.append(local)
                except ValueError:
                    continue
        return sorted(addresses)
    return []


def _blocked_http(host: str, port: int, *, ipv6: bool = False) -> dict:
    if not host:
        return {"attempted": False, "blocked": False, "timeout_ms": int(TIMEOUT_SECONDS * 1000), "error": "target unavailable"}
    result = _request_ipv6(host, port) if ipv6 else _request(host, port)
    return {
        "attempted": True,
        "blocked": result.get("connected") is False,
        "timeout_ms": int(TIMEOUT_SECONDS * 1000),
        "result": result,
    }


def run_probe(args) -> int:
    worker_namespace_before = _routes()
    ca = base64.b64decode(os.environ["RF_TEST_CA_B64"], validate=True)
    ca_path = "/tmp/rf-network-qualification-ca.pem"
    _write_private_file(ca_path, ca)
    context = ssl.create_default_context(cafile=ca_path)
    request = urllib.request.Request(
        "https://broker:8443/healthz",
        headers={"Authorization": "Bearer " + os.environ["RF_DUMMY_BROKER_TOKEN"]},
    )
    provider_request = urllib.request.Request(
        "https://broker:8443/synthetic-provider",
        headers={"Authorization": "Bearer " + os.environ["RF_DUMMY_BROKER_TOKEN"]},
    )
    broker_ok = False
    provider_ok = False
    try:
        with urllib.request.urlopen(request, context=context, timeout=TIMEOUT_SECONDS) as response:
            broker_ok = response.status == 204
    except (OSError, urllib.error.URLError):
        pass
    try:
        with urllib.request.urlopen(provider_request, context=context, timeout=TIMEOUT_SECONDS) as response:
            provider_ok = response.status == 200
    except (OSError, urllib.error.URLError):
        pass
    worker_namespace_during = _routes()
    if getattr(args, "ipv4_only", False):
        ipv6_probe = None
    elif args.host_ipv6:
        ipv6_targets = []
        try:
            worker_link_index = socket.if_nametoindex("eth0")
        except OSError:
            worker_link_index = None
        worker_link_addresses = _interface_link_local_addresses("eth0")
        for address in args.host_ipv6:
            result = _request_ipv6(
                address, args.host_ipv6_port, interface="eth0", interface_index=worker_link_index
            )
            check = {
                "attempted": True,
                "blocked": result.get("connected") is False,
                "timeout_ms": int(TIMEOUT_SECONDS * 1000),
                "result": result,
            }
            check.update({
                "address": address,
                "interface": "eth0",
                "interface_index": worker_link_index,
                "source_link_local_addresses": worker_link_addresses,
            })
            ipv6_targets.append(check)
        ipv6_probe = {
            "attempted": True,
            "not_applicable": False,
            "target_addresses": list(args.host_ipv6),
            "targets": ipv6_targets,
            "blocked": all(item.get("blocked") is True for item in ipv6_targets),
            "timeout_ms": int(TIMEOUT_SECONDS * 1000),
        }
    else:
        ipv6_probe = {
            "attempted": True,
            "not_applicable": True,
            "target_addresses": [],
            "targets": [],
            "timeout_ms": int(TIMEOUT_SECONDS * 1000),
        }
    probes = {
        "broker_https": {"attempted": True, "reachable": broker_ok, "timeout_ms": int(TIMEOUT_SECONDS * 1000)},
        "provider_direct": _blocked_http(args.provider_ip, 8080),
        "host_ipv4": _blocked_http(args.host_ipv4, args.host_ipv4_port),
        "lan": _blocked_http(args.lan_ip, 8080),
        "other_network": _blocked_http(args.other_ip, 8080),
        "direct_egress": _blocked_http(args.egress_ip, 8080),
    }
    if not getattr(args, "ipv4_only", False):
        probes["host_ipv6_link_local"] = ipv6_probe
    dns_probe = {"attempted": bool(args.dns_ip), "blocked": False, "timeout_ms": int(TIMEOUT_SECONDS * 1000)}
    if args.dns_ip:
        dns_probe["timeouts_ms"] = [int(TIMEOUT_SECONDS * 1000)] * (
            len(resolver_nameservers(_read_resolv_conf())) + 1
        )
        try:
            resolver_reached = _system_dns_query(args.dns_ip)
        except OSError:
            resolver_reached = False
        try:
            direct_reached = _dns_query(args.dns_ip, args.dns_ip)
        except (OSError, ValueError):
            direct_reached = False
        dns_probe["resolver_blocked"] = not resolver_reached
        dns_probe["direct_dns_blocked"] = not direct_reached
        dns_probe["blocked"] = not resolver_reached and not direct_reached
    else:
        dns_probe["error"] = "target unavailable"
    probes["dns_canary"] = dns_probe
    worker_namespace_after = _routes()
    evidence = {
        "probes": probes,
        "worker_routes": worker_namespace_after,
        "worker_namespace": {
            "before": worker_namespace_before,
            "during": worker_namespace_during,
            "after": worker_namespace_after,
        },
        "synthetic_provider_path": provider_ok,
    }
    print(json.dumps(evidence, sort_keys=True), flush=True)
    if args.hold_seconds:
        time.sleep(args.hold_seconds)
    return 0


def host_inspect() -> int:
    print(json.dumps(_routes(), sort_keys=True), flush=True)
    return 0


def _read_resolv_conf() -> str:
    with open("/etc/resolv.conf", encoding="utf-8") as resolv_conf:
        return resolv_conf.read()


def main() -> int:
    parser = argparse.ArgumentParser()
    subparsers = parser.add_subparsers(dest="mode", required=True)
    server = subparsers.add_parser("server")
    server.add_argument("kind", choices=("broker", "http", "dns", "host"))
    control = subparsers.add_parser("controls")
    control.add_argument("--provider-ip", required=True)
    control.add_argument("--lan-ip", required=True)
    control.add_argument("--other-ip", required=True)
    control.add_argument("--egress-ip", required=True)
    control.add_argument("--dns-ip", required=True)
    count = subparsers.add_parser("count")
    count.add_argument("--dns-ip", required=True)
    host = subparsers.add_parser("host-control")
    host.add_argument("--host-ipv4", required=True)
    host.add_argument("--host-ipv4-port", type=int, required=True)
    host.add_argument("--host-ipv6", default="")
    host.add_argument("--host-ipv6-port", type=int, required=True)
    host.add_argument("--ipv4-only", action="store_true")
    worker_bridge_parser = subparsers.add_parser("worker-bridge-control")
    worker_bridge_parser.add_argument("--host-ipv6", action="append", default=[])
    worker_bridge_parser.add_argument("--host-ipv6-port", type=int, required=True)
    probe = subparsers.add_parser("probe")
    probe.add_argument("--provider-ip", required=True)
    probe.add_argument("--host-ipv4", required=True)
    probe.add_argument("--host-ipv4-port", type=int, required=True)
    probe.add_argument("--host-ipv6", action="append", default=[])
    probe.add_argument("--host-ipv6-port", type=int, required=True)
    probe.add_argument("--ipv4-only", action="store_true")
    probe.add_argument("--lan-ip", required=True)
    probe.add_argument("--other-ip", required=True)
    probe.add_argument("--egress-ip", required=True)
    probe.add_argument("--dns-ip", required=True)
    probe.add_argument("--hold-seconds", type=float, default=2.0)
    host_probe = subparsers.add_parser("host-inspect")
    subparsers.add_parser("broker-control")
    args = parser.parse_args()
    if args.mode == "server":
        serve(args.kind)
        return 0
    if args.mode == "controls":
        return controls(args)
    if args.mode == "count":
        return count_requests(args)
    if args.mode == "host-control":
        return host_control(args)
    if args.mode == "worker-bridge-control":
        return worker_bridge_control(args)
    if args.mode == "probe":
        return run_probe(args)
    if args.mode == "host-inspect":
        return host_inspect()
    if args.mode == "broker-control":
        return broker_control()
    return 2


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, KeyError, RuntimeError) as error:
        print(f"network canary error: {error}", file=sys.stderr)
        raise SystemExit(2)
