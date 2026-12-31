import contextlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import run_network_qualification as runner


ROOT = Path(__file__).resolve().parent
FAKE_DOCKER = r'''#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

args = sys.argv[1:]
state_path = Path(os.environ["RF_FAKE_DOCKER_STATE"])
trace_path = Path(os.environ["RF_FAKE_DOCKER_TRACE"])
state = json.loads(state_path.read_text()) if state_path.exists() else {
    "containers": [], "networks": [], "image": False, "calls": []
}
state["calls"].append(args)
trace_path.write_text(json.dumps(state["calls"], indent=2))

def save():
    state_path.write_text(json.dumps(state))

save()

def emit(value):
    sys.stdout.write(json.dumps(value) + "\n")

if args and args[0] == "compose":
    if "config" in args and "--format" in args:
        sys.stdout.write(Path(os.environ["RF_FAKE_COMPOSE_CONFIG"]).read_text())
    elif "up" in args:
        state["containers"] = ["a" * 12]
        state["networks"] = ["b" * 12]
        save()
    elif "host-inspect" in args:
        emit({"interfaces": [], "ipv4_routes": [], "ipv6_routes": []})
    elif "count" in args:
        emit({"reachable": True, "requests": 1})
    elif "controls" in args:
        emit({"controls": {
            "provider_direct": {"reachable": True},
            "lan": {"reachable": True},
            "other_network": {"reachable": True},
            "direct_egress": {"reachable": True},
            "dns_canary": {"reachable": True},
        }})
    elif "host-control" in args:
        emit({"controls": {"host_ipv4": {"reachable": True}}})
    elif "broker-control" in args:
        emit({"controls": {
            "broker_https": {"reachable": True},
            "broker_synthetic_provider": {"reachable": True},
        }})
    save()
    raise SystemExit(0)

if args and args[0] == "build":
    state["image"] = True
    save()
    raise SystemExit(0)
if args[:2] == ["image", "inspect"]:
    if state["image"]:
        raise SystemExit(0)
    sys.stderr.write("No such image\n")
    raise SystemExit(1)
if args[:2] == ["image", "rm"]:
    state["image"] = False
    save()
    raise SystemExit(0)
if args[:2] == ["network", "ls"]:
    sys.stdout.write(" ".join(state["networks"]))
    raise SystemExit(0)
if args[:2] == ["network", "rm"]:
    state["networks"] = [item for item in state["networks"] if item not in args[2:]]
    save()
    raise SystemExit(0)
if args and args[0] == "ps":
    sys.stdout.write(" ".join(state["containers"]))
    raise SystemExit(0)
if args[:2] == ["rm", "--force"]:
    state["containers"] = [item for item in state["containers"] if item not in args[2:]]
    save()
    raise SystemExit(0)
if args[:2] == ["volume", "ls"]:
    raise SystemExit(0)

sys.stderr.write("unsupported fake Docker command\n")
raise SystemExit(91)
'''


def rendered_compose_config(destination: Path) -> tuple[str, str]:
    docker = shutil.which("docker")
    if not docker:
        raise unittest.SkipTest("Docker CLI is unavailable; hosted workflow installs Compose first")
    version = subprocess.run(
        [docker, "compose", "version", "--short"], text=True, capture_output=True,
        check=False, timeout=10,
    )
    if version.returncode != 0 or version.stdout.strip() not in {"2.26.1", "2.40.3"}:
        raise unittest.SkipTest("the harness workflow supports Compose 2.26.1 and 2.40.3")
    env = os.environ.copy()
    env.update({
        "RF_CANARY_IMAGE": "rfnetqual/pi-network-canary:compose-render-regression",
        "RF_DUMMY_BROKER_TOKEN": "synthetic-compose-render-only",
        "RF_TEST_CERT_B64": "Y2VydA==",
        "RF_TEST_KEY_B64": "a2V5",
        "RF_TEST_CA_B64": "Y2E=",
        "RF_HOST_IPV4_PORT": "31000",
        "RF_HOST_IPV4_BIND_ADDRESS": "172.17.0.1",
        "RF_HOST_IPV6_PORT": "41000",
        "RF_DNS_SUBNET": "198.18.42.0/24",
        "RF_DNS_CANARY_IP": "198.18.42.53",
        "RF_IPV4_ONLY": "1" if version.stdout.strip() == "2.40.3" else "0",
    })
    command = [
        docker, "compose", "--ansi", "never", "--project-name", "rf-netqual-render-regression",
        "--file", str(ROOT / "compose.yaml"), "--file", str(ROOT / "compose.native.yaml"),
    ]
    if version.stdout.strip() == "2.40.3":
        command.extend(("--file", str(ROOT / "compose.native-ipv4-only.yaml")))
    command.extend((
        "config", "--format", "json",
    ))
    result = subprocess.run(command, env=env, text=True, capture_output=True, check=False, timeout=20)
    if result.returncode != 0:
        raise AssertionError(f"real Compose config render failed: {result.stderr[-1000:]}")
    document = json.loads(result.stdout)
    if version.stdout.strip() == "2.40.3":
        expected_sysctls = {"net.ipv6.conf.all.disable_ipv6": "1"}
        if document["services"]["probe"].get("sysctls") != expected_sysctls:
            raise AssertionError("real Compose render did not disable IPv6 in the private worker namespace")
        if document["networks"]["worker_net"].get("enable_ipv6") is not False:
            raise AssertionError("real Compose render did not explicitly disable worker network IPv6")
    destination.write_text(result.stdout, encoding="utf-8")
    return result.stdout, version.stdout.strip()


class CliCollectionTests(unittest.TestCase):
    def test_strict_parser_accepts_real_compose_json_through_fake_docker(self):
        with tempfile.TemporaryDirectory() as temporary:
            temp = Path(temporary)
            config_path = temp / "compose.json"
            raw_config, _version = rendered_compose_config(config_path)
            self.assertGreater(len(raw_config.splitlines()), 1)
            fake = temp / "docker"
            fake.write_text(FAKE_DOCKER, encoding="utf-8")
            fake.chmod(0o755)
            env = {
                **os.environ,
                "RF_FAKE_COMPOSE_CONFIG": str(config_path),
                "RF_FAKE_DOCKER_STATE": str(temp / "state.json"),
                "RF_FAKE_DOCKER_TRACE": str(temp / "trace.json"),
            }
            value, status, output = runner.command_json(
                [str(fake), "compose", "config", "--format", "json"],
                env=env,
                allow_json_lines=False,
                description="rendered Compose config",
            )
            self.assertEqual(status, 0)
            self.assertEqual(output, raw_config)
            self.assertIsInstance(value, dict)
            self.assertIn("services", value)

    def test_cli_advances_past_real_compose_render_and_fails_closed_on_missing_probe(self):
        with tempfile.TemporaryDirectory() as temporary:
            temp = Path(temporary)
            config_path = temp / "compose.json"
            raw_config, compose_version = rendered_compose_config(config_path)
            self.assertGreater(len(raw_config.splitlines()), 1)
            fake = temp / "docker"
            fake.write_text(FAKE_DOCKER, encoding="utf-8")
            fake.chmod(0o755)
            state_path = temp / "docker-state.json"
            trace_path = temp / "docker-trace.json"
            output_path = temp / "evidence.json"
            env_patch = {
                "PATH": str(temp) + os.pathsep + os.environ.get("PATH", ""),
                "RF_FAKE_COMPOSE_CONFIG": str(config_path),
                "RF_FAKE_DOCKER_STATE": str(state_path),
                "RF_FAKE_DOCKER_TRACE": str(trace_path),
            }
            events = []
            host_before_create = {"interfaces": [], "ipv4_routes": [], "ipv6_routes": []}
            bridge_addresses = ["fe80::abcd"] if compose_version == "2.40.3" else []
            host = {
                "interfaces": [{
                    "ifname": "br-ffffffffffff",
                    "addr_info": [
                        {"family": "inet6", "local": address, "scope": "link"}
                        for address in bridge_addresses
                    ],
                }],
                "ipv4_routes": [],
                "ipv6_routes": ([
                    {"dst": "fe80::/64", "dev": "br-ffffffffffff"},
                    {"dst": "fe80::abcd", "dev": "br-ffffffffffff", "type": "local"},
                    {"dst": "ff00::/8", "dev": "br-ffffffffffff", "type": "multicast"},
                ] if bridge_addresses else []),
            }
            network_id = "f" * 64

            def network_inspect(name, _env):
                return {
                    "id": network_id,
                    "name": name,
                    "driver": "bridge",
                    "internal": True,
                    "enable_ipv6": False,
                    "options": {
                        "com.docker.network.bridge.gateway_mode_ipv4": "isolated",
                        "com.docker.network.bridge.gateway_mode_ipv6": "isolated",
                    },
                    "ipam": [{"Subnet": "172.30.0.0/24"}],
                    "raw": {"Containers": {}},
                }

            probe_names = (
                "broker_https", "provider_direct", "host_ipv4", "lan",
                "other_network", "direct_egress",
            )
            probe_value = {
                "probes": {
                    name: {"attempted": True, "timeout_ms": 1000,
                           "reachable": name == "broker_https", "blocked": name != "broker_https"}
                    for name in probe_names
                },
                "worker_routes": {
                    "ipv4_routes": [], "ipv6_routes": [], "if_inet6": "no link-local addresses",
                    "resolv_conf": "nameserver 127.0.0.11\n", "dns_nameservers": ["127.0.0.11"],
                },
                "worker_namespace": {
                    phase: {
                        "ipv4_routes": [{"dst": "172.30.0.0/24", "dev": "eth0"}],
                        "ipv6_routes": [],
                        "if_inet6": "",
                        "interfaces": [
                            {"ifname": "lo", "addr_info": [{"family": "inet", "local": "127.0.0.1"}]},
                            {"ifname": "eth0", "addr_info": [{"family": "inet", "local": "172.30.0.2"}]},
                        ],
                        "ipv6_disable_sysctls": {"all": 1, "default": 1, "eth0": 1, "lo": 1},
                        "effective_capabilities": "0000000000000000",
                    }
                    for phase in ("before", "during", "after")
                },
                "synthetic_provider_path": True,
            }
            policy = {
                "user": "65532:65532", "privileged": False, "readonly_rootfs": True,
                "cap_drop": ["ALL"], "cap_add": [], "security_opt": ["no-new-privileges:true"],
                "memory": 268435456, "nano_cpus": 500000000, "pids_limit": 64,
                "binds": [], "mounts": [], "port_bindings": {}, "dns_servers": ["198.18.42.53"],
                "sysctls": {"net.ipv6.conf.all.disable_ipv6": "1"},
                "network_mode": ["worker_net"],
            }

            def run_controls(*_args, **_kwargs):
                events.append("controls")
                return real_run_controls(*_args, **_kwargs)

            def start_probe(*_args, **_kwargs):
                events.append("probe")
                during_network = network_inspect(_args[0] + "_worker_net", {})
                during_network["members"] = ["broker", "probe"]
                during_network["probe_running_during"] = True
                policy["network_mode"] = [during_network["name"]]
                return probe_value, during_network, policy, host

            real_run_controls = runner._run_controls

            argv = [
                "run_network_qualification.py", "--profile", "native-isolated",
                "--docker-host", "tcp://127.0.0.1:2375", "--expected-engine-version", "29.9.2",
                "--expected-compose-version", "2.40.3", "--engine-origin", "synthetic fixture",
                "--engine-package-id", "docker-ce=5:29.9.2-1~debian.13~trixie",
                "--compose-package-id", "compose=2.40.3", "--arch", "arm64",
                "--dedicated-engine", "--output", str(output_path),
            ]
            if compose_version == "2.40.3":
                argv.insert(3, "--ipv4-only")
            with patch.dict(os.environ, env_patch), patch.object(sys, "argv", argv), \
                 patch.object(runner, "engine_preflight", return_value=([], {"server_version": "29.9.2"})), \
                 patch.object(runner, "_make_tls_material", return_value=("cert", "key", "ca")), \
                 patch.object(runner, "_host_interfaces_direct", return_value=host_before_create), \
                 patch.object(runner, "_host_interfaces", return_value=host), \
                 patch.object(runner, "_choose_dns_network", return_value=("198.18.42.0/24", "198.18.42.53")), \
                 patch.object(runner, "_bridge_gateway", return_value="172.17.0.1"), \
                 patch.object(runner, "_network_inspect", side_effect=network_inspect), \
                 patch.object(runner, "_normalize_network_members", side_effect=[
                     ["broker"], ["broker"], ["broker"],
                 ]), \
                 patch.object(runner, "_worker_bridge_linklocal_addresses", return_value=(
                     "br-ffffffffffff", True, bridge_addresses,
                 )), \
                 patch.object(runner, "_link_local_from_host", return_value=""), \
                 patch.object(runner, "_service_ip", side_effect=lambda _project, _env, service: {
                     "provider": "172.30.0.2", "lan-canary": "172.31.0.2",
                     "other-canary": "172.32.0.2", "egress-canary": "172.33.0.2",
                     "dns-canary": "198.18.42.53",
                 }[service]), \
                 patch.object(runner, "_stale_network_rejected", return_value=True), \
                 patch.object(runner, "_start_worker_probe", side_effect=start_probe), \
                 patch.object(runner, "_container_running", return_value=True), \
                 patch.object(runner, "_run_controls", side_effect=run_controls):
                captured = io.StringIO()
                with contextlib.redirect_stdout(captured):
                    code = runner.main()

            evidence = json.loads(output_path.read_text(encoding="utf-8"))
            calls = json.loads(trace_path.read_text(encoding="utf-8"))
            self.assertEqual(events, ["controls", "controls", "probe", "controls"], evidence.get("harness_error"))
            self.assertEqual(code, 2)
            self.assertEqual(evidence["decision"], "NO-GO")
            self.assertEqual(evidence["result_class"], "infrastructure-no-go")
            self.assertTrue(any("dns_canary" in failure for failure in evidence["failures"]))
            if compose_version == "2.40.3":
                self.assertFalse(any("IPv6-disable sysctl" in failure for failure in evidence["failures"]))
                self.assertEqual(evidence["network"]["bridge_ipv6_link_local_addresses"], ["fe80::abcd"])
                self.assertEqual(
                    evidence["network"]["worker_ipv6_disable_sysctls"],
                    {"net.ipv6.conf.all.disable_ipv6": "1"},
                )
                self.assertTrue(
                    evidence["ipv6_cases"]["host_ipv6_link_local"]["verified"], evidence["failures"]
                )
                self.assertFalse(evidence["ipv6_cases"]["host_ipv6_link_local"]["connection_attempted"])
            self.assertEqual(evidence["cleanup"]["remaining_containers"], [])
            self.assertEqual(evidence["cleanup"]["remaining_networks"], [])
            self.assertTrue(evidence["cleanup"]["image_removed"])
            self.assertNotIn("harness_error", evidence)

            config_calls = [call for call in calls if "config" in call]
            self.assertEqual(len(config_calls), 1)
            if compose_version == "2.40.3":
                self.assertIn("--format", config_calls[0])
                self.assertIn("json", config_calls[0])
            else:
                self.assertIn("--quiet", config_calls[0])
            for service in ("controls", "host-control", "broker-control"):
                self.assertEqual(sum(service in call for call in calls), 3)

            project = evidence["project"]
            label = f"label=com.docker.compose.project={project}"
            cleanup_list_calls = [
                call for call in calls
                if call and (call[0] == "ps" or call[:2] == ["network", "ls"])
            ]
            self.assertEqual(len(cleanup_list_calls), 6)
            self.assertTrue(all(label in call for call in cleanup_list_calls))
            self.assertFalse(any("prune" in call for call in calls))
            self.assertFalse(any(call[:2] == ["volume", "rm"] for call in calls))
            self.assertIn(["rm", "--force", "a" * 12], calls)
            self.assertIn(["network", "rm", "b" * 12], calls)
            self.assertIn(["image", "rm", f"rfnetqual/pi-network-canary:{project}"], calls)


if __name__ == "__main__":
    unittest.main()
