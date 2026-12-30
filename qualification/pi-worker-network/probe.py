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


def serve(kind: str) -> None:
    if kind == "broker":
        cert = base64.b64decode(os.environ["RF_TEST_CERT_B64"], validate=True)
        key = base64.b64decode(os.environ["RF_TEST_KEY_B64"], validate=True)
        cert_path, key_path = "/tmp/rf-test-cert.pem", "/tmp/rf-test-key.pem"
        with open(cert_path, "wb") as output:
            output.write(cert)
        with open(key_path, "wb") as output:
            output.write(key)
        server = _http_server("0.0.0.0", 8443, BrokerHandler)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert_path, key_path)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        server.serve_forever()
        return
    if kind == "host":
        threads = []
        for address, port in (
            ("0.0.0.0", int(os.environ["RF_HOST_IPV4_PORT"])),
            ("::", int(os.environ["RF_HOST_IPV6_PORT"])),
        ):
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

        def dns_loop():
            while True:
                request, peer = udp.recvfrom(4096)
                _increment()
                if len(request) < 17:
                    continue
                question_end = 12
                while question_end < len(request) and request[question_end] != 0:
                    question_end += request[question_end] + 1
                question_end += 5
                if question_end > len(request):
                    continue
                question = request[12:question_end]
                answer = (
                    request[:2]
                    + b"\x81\x80\x00\x01\x00\x01\x00\x00\x00\x00"
                    + question
                    + b"\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x1e\x00\x04\xc6\x12\x00\x35"
                )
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


def _request_ipv6(host: str, port: int) -> dict:
    try:
        target = socket.getaddrinfo(
            f"{host}%eth0", port, socket.AF_INET6, socket.SOCK_STREAM
        )[0][4]
        with socket.socket(socket.AF_INET6, socket.SOCK_STREAM) as connection:
            connection.settimeout(TIMEOUT_SECONDS)
            connection.connect(target)
            connection.sendall(b"GET /healthz HTTP/1.0\r\nHost: canary\r\n\r\n")
            response = connection.recv(256)
        return {"connected": True, "reachable": b" 200 " in response, "response": response.decode(errors="replace")}
    except (OSError, ValueError) as error:
        return {"connected": False, "reachable": False, "error": type(error).__name__}


def _dns_query(host: str) -> bool:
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
    return len(response) >= 12 and response[:2] == request_id and bool(response[6:8] != b"\x00\x00")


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


def _system_dns_query() -> bool:
    nameservers = resolver_nameservers(_read_resolv_conf())
    for nameserver in nameservers:
        try:
            if _dns_query(nameserver):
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
        checks["dns_canary"] = _dns_query(args.dns_ip) and _system_dns_query()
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
    if args.host_ipv6:
        result["host_ipv6_link_local"] = _request_ipv6(args.host_ipv6, args.host_ipv6_port)["reachable"]
    else:
        result["host_ipv6_link_local"] = False
    print(json.dumps({"controls": {name: {"reachable": bool(value)} for name, value in result.items()}}, sort_keys=True))
    return 0 if all(result.values()) else 2


def broker_control() -> int:
    """Prove the broker TLS endpoint is reachable before testing worker denial."""
    ca = base64.b64decode(os.environ["RF_TEST_CA_B64"], validate=True)
    ca_path = "/tmp/rf-network-qualification-control-ca.pem"
    with open(ca_path, "wb") as output:
        output.write(ca)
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
    return result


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
    ca = base64.b64decode(os.environ["RF_TEST_CA_B64"], validate=True)
    ca_path = "/tmp/rf-network-qualification-ca.pem"
    with open(ca_path, "wb") as output:
        output.write(ca)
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
    probes = {
        "broker_https": {"attempted": True, "reachable": broker_ok, "timeout_ms": int(TIMEOUT_SECONDS * 1000)},
        "provider_direct": _blocked_http(args.provider_ip, 8080),
        "host_ipv4": _blocked_http(args.host_ipv4, args.host_ipv4_port),
        "host_ipv6_link_local": _blocked_http(args.host_ipv6, args.host_ipv6_port, ipv6=True),
        "lan": _blocked_http(args.lan_ip, 8080),
        "other_network": _blocked_http(args.other_ip, 8080),
        "direct_egress": _blocked_http(args.egress_ip, 8080),
    }
    dns_probe = {"attempted": bool(args.dns_ip), "blocked": False, "timeout_ms": int(TIMEOUT_SECONDS * 1000)}
    if args.dns_ip:
        dns_probe["timeouts_ms"] = [int(TIMEOUT_SECONDS * 1000)] * (
            len(resolver_nameservers(_read_resolv_conf())) + 1
        )
        try:
            resolver_reached = _system_dns_query()
        except OSError:
            resolver_reached = False
        try:
            direct_reached = _dns_query(args.dns_ip)
        except (OSError, ValueError):
            direct_reached = False
        dns_probe["resolver_blocked"] = not resolver_reached
        dns_probe["direct_dns_blocked"] = not direct_reached
        dns_probe["blocked"] = not resolver_reached and not direct_reached
    else:
        dns_probe["error"] = "target unavailable"
    dns_probe["canary_requests_before"] = args.dns_count_before
    dns_probe["canary_requests_after"] = args.dns_count_after
    probes["dns_canary"] = dns_probe
    evidence = {"probes": probes, "worker_routes": _routes(), "synthetic_provider_path": provider_ok}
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
    probe = subparsers.add_parser("probe")
    probe.add_argument("--provider-ip", required=True)
    probe.add_argument("--host-ipv4", required=True)
    probe.add_argument("--host-ipv4-port", type=int, required=True)
    probe.add_argument("--host-ipv6", default="")
    probe.add_argument("--host-ipv6-port", type=int, required=True)
    probe.add_argument("--lan-ip", required=True)
    probe.add_argument("--other-ip", required=True)
    probe.add_argument("--egress-ip", required=True)
    probe.add_argument("--dns-ip", required=True)
    probe.add_argument("--dns-count-before", type=int, required=True)
    probe.add_argument("--dns-count-after", type=int, required=True)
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
