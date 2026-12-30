import copy
import importlib.util
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).with_name("render_paused.py")
SPEC = importlib.util.spec_from_file_location("render_paused", SCRIPT)
if SPEC is None or SPEC.loader is None:
    raise ImportError(f"Could not load module from {SCRIPT}")
RENDER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RENDER)


def example_base(home, host):
    suffix, worker, port = ("rurilab", "lab_arm_2", "18082") if host == "rurilab" else ("agentlab", "lab_arm_1", "18081")
    data = home + "/.local/share/rusty-fossil-v1.0.13-" + suffix
    template = Path(__file__).resolve().parents[2] / "deploy/compose/v1.0.13/compose.managed-fleet.yaml"
    with tempfile.TemporaryDirectory() as temporary:
        compose = Path(temporary) / "compose.yaml"
        compose.write_text(template.read_text().replace(RENDER.OLD_RUNTIME, RENDER.RUNTIME))
        env = {
            "PATH": os.environ["PATH"], "HOME": os.environ["HOME"],
            "RUSTY_FOSSIL_UID": "1000", "RUSTY_FOSSIL_GID": "1000", "DOCKER_GID": "999",
            "DOCKER_SOCKET_PATH": "/var/run/docker.sock", "RUSTY_FOSSIL_HOST_STATE_DIR": data + "/state",
            "RUSTY_FOSSIL_RUNTIME_DIR": data + "/run", "RUSTY_FOSSIL_HOST_PORT": port,
            "SOYUZ_API_ORIGIN": "https://soyuz-fixture.test", "SOYUZ_WORKER_ID": worker,
            "SOYUZ_FLEET_GENERATION": "1",
            "FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE": data + "/installer-home/secrets/fossil_supervisor_ipc_token",
        }
        output = subprocess.check_output(["docker", "compose", "--env-file", "/dev/null", "-p",
            "rf-fleet-v1013-" + suffix, "-f", str(compose), "config", "--format", "json"], env=env)
        return json.loads(output)


class PausedRenderTests(unittest.TestCase):
    def setUp(self):
        self.home = "/home/pi"
        self.data = self.home + "/.local/share/rusty-fossil-v1.0.13-rurilab"
        self.base = example_base(self.home, "rurilab")

    def render(self, base=None, address="192.168.88.10"):
        return RENDER.render(base or self.base, self.home, "rurilab", address)

    def test_paused_services_use_only_scoped_ca(self):
        original = copy.deepcopy(self.base)
        result = self.render()
        self.assertEqual(self.base, original)
        controller = result["services"]["rusty-fossil"]
        supervisor = result["services"]["fossil-supervisord"]
        self.assertEqual(controller["environment"]["RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE"], "true")
        self.assertEqual(controller["environment"]["RUSTY_FOSSIL_QUEUE_INTAKE"], "paused")
        self.assertEqual(supervisor["environment"]["FOSSIL_SUPERVISOR_EXECUTION_MODE"], "disabled")
        self.assertEqual(supervisor["environment"]["FOSSIL_SUPERVISOR_IMAGE"], "")
        self.assertNotIn("SOYUZ_FLEET_FIXTURE_CA_FILE", supervisor["environment"])
        for service in (controller, supervisor):
            self.assertEqual(service["extra_hosts"], {"soyuz-fixture.test": ["192.168.88.10"]})
            ca = [v for v in service["volumes"] if v["target"] == "/run/rusty-fossil-fixture/ca.pem"]
            self.assertEqual(len(ca), 1)
            self.assertEqual(ca[0]["source"], self.data + "/fixture/soyuz-ca.pem")
            self.assertTrue(ca[0]["read_only"])

    def test_rejects_unsafe_or_unexpected_input(self):
        for address in ("127.0.0.1", "8.8.8.8", "169.254.1.1", "::1", "not-an-ip"):
            with self.subTest(address=address), self.assertRaises(ValueError):
                self.render(address=address)
        for change in (
            lambda b: b.update(name="rusty-fossil"),
            lambda b: b["services"]["fossil-supervisord"]["environment"].update(FOSSIL_SUPERVISOR_EXECUTION_MODE="synthetic"),
            lambda b: b["services"]["rusty-fossil"]["environment"].update(CLOUDFLARE_QUEUE_TOKEN="unexpected"),
            lambda b: b["services"]["rusty-fossil"].update(privileged=True),
            lambda b: b["services"]["rusty-fossil"].update(user="0:0"),
            lambda b: b["services"]["fossil-supervisord"].update(group_add=["0"]),
            lambda b: b["services"]["rusty-fossil"]["logging"].update(driver="syslog"),
            lambda b: b["services"]["rusty-fossil"]["ports"][0].update(published="8080"),
            lambda b: b["services"]["fossil-supervisord"]["volumes"][0].update(source="/other/state"),
            lambda b: b["services"]["rusty-fossil"].update(image="rusty-fossil:latest"),
        ):
            base = copy.deepcopy(self.base)
            change(base)
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.render(base)

    def test_compose_226_omits_false_bind_options(self):
        base = copy.deepcopy(self.base)
        for service in base["services"].values():
            for volume in service["volumes"]:
                volume["bind"] = {}
        result = self.render(base)
        for service in result["services"].values():
            for volume in service["volumes"][:2]:
                self.assertEqual(volume["bind"], {"create_host_path": False})
        self.assertNotIn("bind", result["services"]["fossil-supervisord"]["volumes"][2])

    def test_rejects_unsafe_bind_options(self):
        for options in ({"create_host_path": True}, {"propagation": "shared"},
                        {"create_host_path": 0}):
            base = copy.deepcopy(self.base)
            base["services"]["rusty-fossil"]["volumes"][0]["bind"] = options
            with self.subTest(options=options), self.assertRaises(ValueError):
                self.render(base)
            base = copy.deepcopy(self.base)
            volumes = base["services"]["fossil-supervisord"]["volumes"]
            volumes[2]["bind"] = options
            with self.subTest(socket_options=options), self.assertRaises(ValueError):
                RENDER.normalize_bind_options("fossil-supervisord", volumes)
            with self.subTest(socket_render_options=options), self.assertRaises(ValueError):
                self.render(base)

    def test_rendered_json_is_valid_compose_without_a_daemon(self):
        with tempfile.TemporaryDirectory() as temporary:
            compose = Path(temporary) / "paused.json"
            compose.write_text(json.dumps(self.render()))
            subprocess.run(
                ["docker", "compose", "--env-file", "/dev/null", "-f", str(compose),
                 "config", "--quiet"], check=True, capture_output=True,
            )

    def test_hosts_have_distinct_identity_and_port(self):
        agent = example_base(self.home, "agentlab")
        result = RENDER.render(agent, self.home, "agentlab", "10.0.0.10")
        controller = result["services"]["rusty-fossil"]
        self.assertEqual(controller["environment"]["SOYUZ_WORKER_ID"], "lab_arm_1")
        self.assertEqual(controller["ports"][0]["published"], "18081")

    def test_unprivileged_fixture_port_is_explicit_and_bounded(self):
        result = RENDER.render(self.base, self.home, "rurilab", "192.168.88.10", fixture_port=8443)
        for service in result["services"].values():
            self.assertEqual(service["environment"]["SOYUZ_API_ORIGIN"], "https://soyuz-fixture.test:8443")
        for port in (0, 80, 9443, "8443", True):
            with self.subTest(port=port), self.assertRaises(ValueError):
                RENDER.render(self.base, self.home, "rurilab", "192.168.88.10", fixture_port=port)


if __name__ == "__main__":
    unittest.main()
