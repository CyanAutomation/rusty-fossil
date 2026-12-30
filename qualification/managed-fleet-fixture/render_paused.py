#!/usr/bin/env python3
"""Render a paused-only fixture configuration from canonical Compose JSON.

This program only reads JSON and writes JSON to stdout. It never runs Docker.
The caller must authenticate the release and review the private route separately.
"""
import argparse
import copy
import ipaddress
import json
from pathlib import PurePosixPath
import re
import sys


OLD_RUNTIME = "cyanautomation/rusty-fossil@sha256:22a58021a2752de87588f24844793e3f01aa012feea393e9ac3837341ab0b3e6"
RUNTIME = "cyanautomation/rusty-fossil@sha256:e6d66207473a2e05b5edeb4baa23934100cbd3f7bea08551576f332b14c39929"
HOSTS = {
    "agentlab": ("lab_arm_1", "18081"),
    "rurilab": ("lab_arm_2", "18082"),
}
CA_TARGET = "/run/rusty-fossil-fixture/ca.pem"
PRIVATE_RANGES = tuple(ipaddress.ip_network(cidr) for cidr in (
    "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16",
))


def require(condition, message):
    if not condition:
        raise ValueError(message)


def normalize_bind_options(service, volumes):
    """Account for Compose omitting false bind options in canonical JSON."""
    require(isinstance(volumes, list) and all(isinstance(v, dict) for v in volumes),
            "unexpected mounts or networks")
    normalized = copy.deepcopy(volumes)
    for index, volume in enumerate(normalized):
        if index < 2 and "bind" in volume:
            options = volume["bind"]
            require(options == {} or (isinstance(options, dict) and len(options) == 1
                    and options.get("create_host_path") is False), "unexpected mounts or networks")
            volume["bind"] = {"create_host_path": False}
        elif service == "fossil-supervisord" and index == 2 and "bind" in volume:
            require(volume["bind"] == {}, "unexpected mounts or networks")
            del volume["bind"]
    return normalized


def render(base, home, host, address, fixture_port=443):
    require(host in HOSTS, "unknown host")
    require(type(fixture_port) is int and fixture_port in (443, 8443), "invalid fixture port")
    path = PurePosixPath(home)
    require(path.is_absolute() and str(path) == home and ".." not in path.parts
            and home != "/" and not re.search(r"[\s$]", home), "invalid home path")
    try:
        ip = ipaddress.ip_address(address)
    except ValueError:
        raise ValueError("fixture address must be a private IPv4 address") from None
    require(ip.version == 4 and any(ip in network for network in PRIVATE_RANGES),
            "fixture address must be a private IPv4 address")

    worker, port = HOSTS[host]
    project = "rf-fleet-v1013-" + host
    data = home + "/.local/share/rusty-fossil-v1.0.13-" + host
    require(set(base) <= {"name", "services", "networks", "secrets", "x-runtime-image"}
            and base.get("name") == project, "unexpected project")
    require(set(base["services"]) == {"rusty-fossil", "fossil-supervisord"}, "unexpected services")
    require(base["secrets"] == {
        "fossil_supervisor_ipc_token": {
            "name": project + "_fossil_supervisor_ipc_token",
            "file": data + "/installer-home/secrets/fossil_supervisor_ipc_token",
        }
    }, "unexpected secret reference")
    expected_networks = {
        "controller_internal": {"name": project + "_controller_internal", "ipam": {}, "internal": True},
        "controller_egress": {"name": project + "_controller_egress", "ipam": {}},
        "supervisor_egress": {"name": project + "_supervisor_egress", "ipam": {}},
    }
    require(base["networks"] == expected_networks, "unexpected networks; review subnet configuration separately")
    result = copy.deepcopy(base)
    result.pop("x-runtime-image", None)
    common = {
        "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED": "true",
        "SOYUZ_API_ORIGIN": "https://soyuz-fixture.test",
        "SOYUZ_WORKER_ID": worker,
        "SOYUZ_FLEET_GENERATION": "1",
        "SOYUZ_FLEET_IDENTITY_FILE": f"/var/lib/rusty-fossil/fleet-identity/{worker}-1.pk8",
    }
    controller_env = dict(common, RUSTY_FOSSIL_BIND="0.0.0.0:8080",
                          RUSTY_FOSSIL_ENV="production", RUSTY_FOSSIL_LOG_LEVEL="info",
                          RUSTY_FOSSIL_QUEUE_INTAKE="paused",
                          RUSTY_FOSSIL_STATE_DIR="/var/lib/rusty-fossil",
                          RUSTY_FOSSIL_SUPERVISOR_SOCKET="/run/rusty-fossil/supervisor.sock",
                          RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE="/run/secrets/fossil_supervisor_ipc_token")
    supervisor_env = dict(common, FOSSIL_SUPERVISOR_EXECUTION_MODE="disabled",
                          FOSSIL_SUPERVISOR_IMAGE="", RUST_LOG="info",
                          FOSSIL_SUPERVISOR_IPC_TOKEN_FILE="/run/secrets/fossil_supervisor_ipc_token",
                          FOSSIL_SUPERVISOR_SOCKET="/run/rusty-fossil/supervisor.sock",
                          FOSSIL_SUPERVISOR_STATE_DB="/var/lib/rusty-fossil/fossil.sqlite3")
    mounts = [
        {"type": "bind", "source": data + "/state", "target": "/var/lib/rusty-fossil",
         "bind": {"create_host_path": False}},
        {"type": "bind", "source": data + "/run", "target": "/run/rusty-fossil",
         "bind": {"create_host_path": False}},
    ]
    ipc = [{"source": "fossil_supervisor_ipc_token", "target": "/run/secrets/fossil_supervisor_ipc_token"}]
    for name, environment, networks, volumes in (
        ("rusty-fossil", controller_env, {"controller_internal": None, "controller_egress": None}, mounts),
        ("fossil-supervisord", supervisor_env, {"supervisor_egress": None},
         mounts + [{"type": "bind", "source": "/var/run/docker.sock", "target": "/var/run/docker.sock"}]),
    ):
        service = result["services"][name]
        allowed = {"restart", "cap_drop", "cpus", "command", "entrypoint", "environment", "image",
                   "init", "logging", "mem_limit", "networks", "pids_limit", "read_only",
                   "secrets", "security_opt", "stop_grace_period", "tmpfs", "user", "volumes",
                   "ports", "group_add", "depends_on"}
        require(set(service) <= allowed, "unexpected service options")
        require(service.get("image") == RUNTIME and service.get("environment") == environment,
                "unexpected image or environment")
        require(normalize_bind_options(name, service.get("volumes")) == volumes and service.get("networks") == networks
                and service.get("secrets") == ipc, "unexpected mounts or networks")
        service["volumes"] = copy.deepcopy(volumes)
        require(service.get("read_only") is True and service.get("init") is True
                and service.get("cap_drop") == ["ALL"]
                and service.get("security_opt") == ["no-new-privileges:true"]
                and service.get("command") is None, "unexpected service security settings")
        user = service.get("user", "")
        require(re.fullmatch(r"[0-9]+:[0-9]+", user)
                and all(int(part) > 0 for part in user.split(":")), "invalid service user")
        require(service.get("logging") == {"driver": "json-file", "options": {
                    "max-file": "3", "max-size": "10m"}}
                and service.get("restart") == "unless-stopped"
                and service.get("pids_limit") == 64 and service.get("cpus") == 0.5
                and service.get("mem_limit") == ("134217728" if name == "rusty-fossil" else "268435456")
                and service.get("tmpfs") == ["/tmp:rw,noexec,nosuid,nodev,size=16m"],
                "unexpected service limits or logging")
        if name == "rusty-fossil":
            require(service.get("entrypoint") is None and "group_add" not in service
                    and "depends_on" not in service, "unexpected controller options")
            require(service.get("ports") == [{"mode": "ingress", "host_ip": "127.0.0.1",
                    "target": 8080, "published": port, "protocol": "tcp"}], "unexpected controller port")
            service["environment"]["RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE"] = "true"
            service["environment"]["SOYUZ_FLEET_FIXTURE_CA_FILE"] = CA_TARGET
        else:
            require(service.get("entrypoint") == ["/usr/local/bin/fossil-supervisord"]
                    and "ports" not in service and service.get("depends_on") == {
                        "rusty-fossil": {"condition": "service_started", "required": True}},
                    "unexpected supervisor options")
            require(len(service.get("group_add", [])) == 1
                    and re.fullmatch(r"[0-9]+", service["group_add"][0])
                    and int(service["group_add"][0]) > 0
                    and user == result["services"]["rusty-fossil"]["user"], "invalid Docker group or service user")
        service["extra_hosts"] = {"soyuz-fixture.test": [str(ip)]}
        if fixture_port == 8443:
            service["environment"]["SOYUZ_API_ORIGIN"] = "https://soyuz-fixture.test:8443"
        service["volumes"].append({
            "type": "bind", "source": data + "/fixture/soyuz-ca.pem", "target": CA_TARGET,
            "read_only": True, "bind": {"create_host_path": False},
        })
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--home", required=True, help="absolute service account home path")
    parser.add_argument("--host", choices=HOSTS, required=True)
    parser.add_argument("--fixture-address", required=True, help="reviewed private IPv4 address")
    parser.add_argument("--fixture-port", type=int, choices=(443, 8443), default=443,
                        help="reviewed private HTTPS port")
    args = parser.parse_args()
    try:
        result = render(json.load(sys.stdin), args.home, args.host, args.fixture_address, args.fixture_port)
    except (ValueError, KeyError, TypeError) as error:
        print("Paused fixture configuration rejected: " + str(error), file=sys.stderr)
        return 2
    json.dump(result, sys.stdout, indent=2)
    print()
    return 0


if __name__ == "__main__":
    sys.exit(main())
