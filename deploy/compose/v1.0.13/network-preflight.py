#!/usr/bin/env python3
"""Read-only checks for an explicitly selected, fresh Compose project."""
import argparse
import hashlib
import hmac
import ipaddress
import json
import os
import stat
import subprocess
import sys

KEYS = ("controller_internal", "controller_egress", "supervisor_egress", "pi_worker")
PRIVATE = tuple(ipaddress.ip_network(value) for value in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"))


def validate(values, occupied):
    if not isinstance(values, dict) or set(values) != set(KEYS):
        raise ValueError("provide exactly the four named project subnets")
    networks = []
    for key in KEYS:
        network = ipaddress.ip_network(values[key], strict=True)
        if network.version != 4 or not 16 <= network.prefixlen <= 29 or not any(
            network.subnet_of(parent) for parent in PRIVATE
        ):
            raise ValueError(f"{key} must be an RFC1918 IPv4 network between /16 and /29")
        if any(network.overlaps(other) for other in networks):
            raise ValueError(f"{key} overlaps another requested subnet")
        if any(network.overlaps(ipaddress.ip_network(other, strict=False)) for other in occupied):
            raise ValueError(f"{key} overlaps an existing host route or Docker network")
        networks.append(network)
    return dict(zip(KEYS, map(str, networks)))


def host_networks():
    def read(args):
        return subprocess.run(args, check=True, text=True, capture_output=True).stdout
    routes = json.loads(read(["ip", "-j", "-4", "route", "show", "table", "all"]))
    occupied = [route["dst"] for route in routes if route.get("dst") not in (None, "default", "0.0.0.0/0")]
    ids = read(["docker", "network", "ls", "--quiet"]).split()
    for network_id in ids:
        if not network_id.isalnum():
            raise ValueError("unexpected Docker network ID")
        configs = json.loads(read(["docker", "network", "inspect", "--format", "{{json .IPAM.Config}}", network_id]))
        for config in configs or []:
            subnet = config.get("Subnet")
            if subnet and ipaddress.ip_network(subnet, strict=False).version == 4:
                occupied.append(subnet)
    return occupied


def private_key_digest(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    with os.fdopen(fd, "rb") as source:
        metadata = os.fstat(source.fileno())
        if not stat.S_ISREG(metadata.st_mode) or stat.S_IMODE(metadata.st_mode) not in (0o400, 0o600):
            raise ValueError("signing key copies must be private regular files")
        data = source.read(4097)
        if not 32 <= len(data) <= 4096:
            raise ValueError("signing key copy has an invalid size")
        return hashlib.sha256(data).digest(), (metadata.st_dev, metadata.st_ino)


def main():
    parser = argparse.ArgumentParser()
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--subnets")
    group.add_argument("--signing-keys", nargs=2, metavar=("SUPERVISOR", "BROKER"))
    args = parser.parse_args()
    if args.signing_keys:
        first, first_id = private_key_digest(args.signing_keys[0])
        second, second_id = private_key_digest(args.signing_keys[1])
        if first_id == second_id or not hmac.compare_digest(first, second):
            raise ValueError("signing keys must be separate private files with equal contents")
        print("Separate private signing key copies match.")
    else:
        validate(json.loads(args.subnets), host_networks())
        print("Project subnets do not overlap current host routes or Docker networks.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f"Network or key preflight failed: {error}", file=sys.stderr)
        sys.exit(2)
