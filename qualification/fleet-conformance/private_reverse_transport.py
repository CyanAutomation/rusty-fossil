#!/usr/bin/env python3
"""Bounded TCP relay for the test-only SSH reverse-forward transport.

The relay accepts TLS bytes only from an explicit private peer allowlist and
connects only to the IPv4 loopback SSH listener. It never resolves names,
changes host networking, or logs peer addresses or payloads.
"""
import argparse
import ipaddress
import json
import re
import select
import signal
import socket
import threading
import time


def _port(value, label, *, allow_zero=False):
    if type(value) is not int or value < (0 if allow_zero else 1) or value > 65535:
        raise ValueError(label + " must be a valid TCP port")
    return value


def _ip(value, label):
    if not isinstance(value, str):
        raise ValueError(label + " must be an IP address")
    try:
        parsed = ipaddress.ip_address(value)
    except ValueError as error:
        raise ValueError(label + " must be an IP address") from error
    if parsed.version != 4 or parsed.is_unspecified or parsed.is_multicast:
        raise ValueError(label + " must be an exact IPv4 unicast address")
    return parsed


def _peer_networks(values):
    if isinstance(values, (str, bytes)) or not values:
        raise ValueError("at least one explicit peer address or subnet is required")
    peers = []
    for value in values:
        try:
            network = ipaddress.ip_network(value, strict=True)
        except (TypeError, ValueError) as error:
            raise ValueError("peer allowlist entry is not a canonical IP or subnet") from error
        if (network.version != 4 or network.network_address.is_unspecified
                or network.network_address.is_multicast or not network.is_private
                or network.prefixlen < 16):
            raise ValueError("peer allowlist entry must be a private IPv4 unicast address or subnet")
        peers.append(network)
    return tuple(peers)


def _peer_role_map(allowed, values):
    if values is None:
        return {}
    if not isinstance(values, dict) or not values:
        raise ValueError("peer roles must map every exact allowed peer to a role")
    if any(network.prefixlen != 32 for network in allowed):
        raise ValueError("role-labeled peers require exact /32 allowlist entries")
    parsed = {}
    for address, role in values.items():
        ip = _ip(address, "peer role address")
        if str(ip) != address or not isinstance(role, str) or not re.fullmatch(
                r"[a-z][a-z0-9_-]{0,31}", role):
            raise ValueError("peer role address or label is not canonical")
        parsed[str(ip)] = role
    expected = {str(network.network_address) for network in allowed}
    if set(parsed) != expected or len(set(parsed.values())) != len(parsed):
        raise ValueError("peer roles must identify each exact allowed peer once")
    return parsed


def _recv_nonblocking(source, size):
    try:
        return source.recv(size)
    except BlockingIOError:
        return None
    except OSError:
        return b""


def _send_nonblocking(destination, data):
    try:
        return destination.send(data)
    except BlockingIOError:
        return None
    except OSError:
        return 0


class PeerRestrictedRelay:
    """Forward bounded opaque TCP streams from exact allowed peers only."""

    def __init__(self, bind_address, bind_port, target_address, target_port, *,
                 allowed_peers, max_connections=4096, max_active=16,
                 max_runtime_seconds=900, idle_timeout_seconds=30,
                 max_bytes_per_connection=16 * 1024 * 1024, peer_roles=None):
        bind_ip = _ip(bind_address, "bind address")
        target_ip = _ip(target_address, "target address")
        if not bind_ip.is_loopback and not bind_ip.is_private:
            raise ValueError("bind address must be loopback or private")
        if str(target_ip) != "127.0.0.1":
            raise ValueError("relay target must be exactly 127.0.0.1")
        self.bind_address = str(bind_ip)
        self.bind_port = _port(bind_port, "bind port", allow_zero=True)
        self.target_address = str(target_ip)
        self.target_port = _port(target_port, "target port")
        self._allowed = _peer_networks(tuple(allowed_peers))
        self._peer_roles = _peer_role_map(self._allowed, peer_roles)
        self._role_counts = {
            role: {"accepted": 0, "established": 0, "upstream_failures": 0}
            for role in self._peer_roles.values()
        }
        if type(max_connections) is not int or not 1 <= max_connections <= 100000:
            raise ValueError("connection limit must be between 1 and 100000")
        if type(max_active) is not int or not 1 <= max_active <= 128:
            raise ValueError("active connection limit must be between 1 and 128")
        if type(max_runtime_seconds) is not int or not 1 <= max_runtime_seconds <= 86400:
            raise ValueError("runtime limit must be between 1 and 86400 seconds")
        if type(idle_timeout_seconds) is not int or not 1 <= idle_timeout_seconds <= 600:
            raise ValueError("idle timeout must be between 1 and 600 seconds")
        if type(max_bytes_per_connection) is not int or not 1 <= max_bytes_per_connection <= 64 * 1024 * 1024:
            raise ValueError("connection byte limit is invalid")
        self.max_connections = max_connections
        self.max_active = max_active
        self.max_runtime_seconds = max_runtime_seconds
        self.idle_timeout_seconds = idle_timeout_seconds
        self.max_bytes_per_connection = max_bytes_per_connection
        self._started = time.monotonic()
        self._deadline = self._started + max_runtime_seconds
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._attempts = 0
        self._accepted = 0
        self._denied = 0
        self._established = 0
        self._upstream_failures = 0
        self._idle_timeouts = 0
        self._byte_limit_hits = 0
        self._active = 0
        self._connections = set()
        self._threads = set()
        self._expired = False
        self._exhausted = False

        self._listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._listener.bind((self.bind_address, self.bind_port))
        self._listener.listen(max_active)
        self._listener.settimeout(0.25)
        self.port = self._listener.getsockname()[1]
        self._thread = threading.Thread(target=self._serve, name="private-reverse-relay", daemon=True)
        self._thread.start()

    def restrict_peers(self, allowed_peers, *, peer_roles=None):
        """Narrow the peer allowlist; never widen a running relay's scope."""
        narrowed = _peer_networks(tuple(allowed_peers))
        with self._lock:
            if not all(any(item.subnet_of(current) for current in self._allowed) for item in narrowed):
                raise ValueError("peer allowlist can only be narrowed")
            roles = _peer_role_map(narrowed, peer_roles)
            if peer_roles is None and self._peer_roles:
                raise ValueError("narrowing a role-labeled allowlist requires exact peer roles")
            self._allowed = narrowed
            self._peer_roles = roles
            self._role_counts = {
                role: {"accepted": 0, "established": 0, "upstream_failures": 0}
                for role in roles.values()
            }

    def _count(self, field, amount=1):
        with self._lock:
            setattr(self, field, getattr(self, field) + amount)

    def _serve(self):
        while not self._stop.is_set():
            if time.monotonic() >= self._deadline:
                self._halt(expired=True)
                break
            try:
                client, peer = self._listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with self._lock:
                self._attempts += 1
                stopping = self._stop.is_set()
                limit_reached = self._attempts >= self.max_connections
                over_limit = (stopping or self._attempts > self.max_connections
                              or self._active >= self.max_active)
                peer = ipaddress.ip_address(peer[0])
                peer_address = str(peer)
                role = self._peer_roles.get(peer_address)
                scoped = any(peer in network for network in self._allowed)
                if over_limit or not scoped or (self._peer_roles and role is None):
                    self._denied += 1
                    allowed = False
                else:
                    self._accepted += 1
                    self._active += 1
                    self._connections.add(client)
                    if role is not None:
                        self._role_counts[role]["accepted"] += 1
                    allowed = True
            if not allowed:
                client.close()
                if stopping:
                    break
                if limit_reached:
                    self._halt(exhausted=True)
                    break
                continue
            worker = threading.Thread(target=self._handle, args=(client, role), daemon=True)
            with self._lock:
                self._threads.add(worker)
                # Keep close() from observing a registered but unstarted
                # thread, which Python does not allow join() to wait on.
                worker.start()
        try:
            self._listener.close()
        except OSError:
            pass

    def _halt(self, *, expired=False, exhausted=False):
        with self._lock:
            if expired:
                self._expired = True
            if exhausted:
                self._exhausted = True
            self._stop.set()
            connections = tuple(self._connections)
        try:
            self._listener.close()
        except OSError:
            pass
        for connection in connections:
            try:
                connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                connection.close()
            except OSError:
                pass

    def _handle(self, client, role=None):
        upstream = None
        try:
            if self._stop.is_set():
                return
            upstream = socket.create_connection((self.target_address, self.target_port), timeout=3)
            upstream.setblocking(False)
            client.setblocking(False)
            with self._lock:
                if self._stop.is_set():
                    return
                self._established += 1
                self._connections.add(upstream)
                if role is not None:
                    self._role_counts[role]["established"] += 1
            sources = (client, upstream)
            peer = {client: upstream, upstream: client}
            read_open = {client: True, upstream: True}
            pending = {client: bytearray(), upstream: bytearray()}
            byte_count = 0
            last_activity = time.monotonic()
            while (any(read_open.values()) or any(pending.values())) and not self._stop.is_set():
                remaining = self._deadline - time.monotonic()
                if remaining <= 0:
                    with self._lock:
                        self._expired = True
                    break
                idle_remaining = self.idle_timeout_seconds - (time.monotonic() - last_activity)
                if idle_remaining <= 0:
                    self._count("_idle_timeouts")
                    break
                readable = [source for source in sources if read_open[source]
                            and len(pending[peer[source]]) < 65536]
                writable = [destination for destination in sources if pending[destination]]
                try:
                    ready_read, ready_write, _ = select.select(
                        readable, writable, (), min(idle_remaining, remaining))
                except (OSError, ValueError):
                    break
                if not ready_read and not ready_write:
                    if time.monotonic() >= self._deadline:
                        with self._lock:
                            self._expired = True
                    else:
                        self._count("_idle_timeouts")
                    break
                for source in ready_read:
                    destination = peer[source]
                    data = _recv_nonblocking(
                        source, min(65536, 65536 - len(pending[destination])))
                    if data is None:
                        continue
                    if not data:
                        read_open[source] = False
                        if not pending[destination]:
                            try:
                                destination.shutdown(socket.SHUT_WR)
                            except OSError:
                                pass
                        continue
                    byte_count += len(data)
                    if byte_count > self.max_bytes_per_connection:
                        self._count("_byte_limit_hits")
                        return
                    pending[destination].extend(data)
                    last_activity = time.monotonic()
                for destination in ready_write:
                    data = pending[destination]
                    sent = _send_nonblocking(destination, data)
                    if sent is None:
                        continue
                    if sent <= 0:
                        return
                    del data[:sent]
                    last_activity = time.monotonic()
                    source = peer[destination]
                    if not read_open[source] and not data:
                        try:
                            destination.shutdown(socket.SHUT_WR)
                        except OSError:
                            pass
        except OSError:
            if upstream is None:
                self._count("_upstream_failures")
                if role is not None:
                    with self._lock:
                        self._role_counts[role]["upstream_failures"] += 1
        finally:
            for connection in (client, upstream):
                if connection is not None:
                    try:
                        connection.close()
                    except OSError:
                        pass
            current = threading.current_thread()
            with self._lock:
                self._connections.discard(client)
                if upstream is not None:
                    self._connections.discard(upstream)
                self._active -= 1
                self._threads.discard(current)

    def snapshot(self):
        with self._lock:
            return {
                "attempts": self._attempts,
                "accepted": self._accepted,
                "denied": self._denied,
                "established": self._established,
                "upstream_failures": self._upstream_failures,
                "idle_timeouts": self._idle_timeouts,
                "byte_limit_hits": self._byte_limit_hits,
                "active": self._active,
                "expired": self._expired or time.monotonic() >= self._deadline,
                "exhausted": self._exhausted,
                "trusted_peer_roles": {
                    role: dict(counts) for role, counts in self._role_counts.items()
                },
            }

    def close(self):
        self._halt()
        with self._lock:
            threads = tuple(self._threads)
        self._thread.join(timeout=10)
        for worker in threads:
            worker.join(timeout=10)
        if self._thread.is_alive() or any(worker.is_alive() for worker in threads):
            raise OSError("private relay listener or stream worker did not stop")
        if self.snapshot()["active"] != 0:
            raise OSError("private relay retained an active stream after cleanup")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bind-address", required=True)
    parser.add_argument("--bind-port", type=int, required=True)
    parser.add_argument("--target-port", type=int, required=True,
                        help="SSH reverse-forward listener on Agentlab loopback")
    parser.add_argument("--allow-peer", action="append", required=True,
                        help="exact source IP or private bridge subnet; repeat as needed")
    parser.add_argument("--peer-role", action="append", default=[],
                        help="role for one exact allowed peer, as IPv4=role; repeat as needed")
    parser.add_argument("--max-seconds", type=int, default=900)
    parser.add_argument("--max-connections", type=int, default=4096)
    parser.add_argument("--max-active", type=int, default=16)
    parser.add_argument("--idle-seconds", type=int, default=30)
    args = parser.parse_args()
    peer_roles = {}
    for entry in args.peer_role:
        address, separator, role = entry.partition("=")
        if not separator or address in peer_roles:
            parser.error("peer roles must use unique IPv4=role entries")
        peer_roles[address] = role
    try:
        relay = PeerRestrictedRelay(
            args.bind_address, args.bind_port, "127.0.0.1", args.target_port,
            allowed_peers=args.allow_peer, max_connections=args.max_connections,
            max_active=args.max_active, max_runtime_seconds=args.max_seconds,
            idle_timeout_seconds=args.idle_seconds,
            peer_roles=peer_roles or None,
        )
    except (OSError, ValueError) as error:
        parser.error(str(error))

    stop = threading.Event()
    signal.signal(signal.SIGINT, lambda *_: stop.set())
    signal.signal(signal.SIGTERM, lambda *_: stop.set())
    print(json.dumps({"state": "ready", "bind_address": relay.bind_address,
                      "bind_port": relay.port, "target": "127.0.0.1:" + str(relay.target_port)},
                     sort_keys=True), flush=True)
    deadline = time.monotonic() + relay.max_runtime_seconds
    while not stop.is_set() and not relay._stop.is_set():
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        stop.wait(min(0.25, remaining))
    relay.close()
    print(json.dumps({"state": "stopped", "counts": relay.snapshot()}, sort_keys=True), flush=True)


if __name__ == "__main__":
    main()
