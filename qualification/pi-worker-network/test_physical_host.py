import argparse
import io
import json
import os
import subprocess
import unittest
from contextlib import redirect_stderr
from unittest.mock import patch

from network_qualification import preflight_errors, physical_inventory_errors
import run_network_qualification as runner


def info():
    return {
        "OSType": "linux", "Architecture": "aarch64", "CgroupVersion": "2",
        "MemoryLimit": True, "CpuCfsPeriod": True, "CpuCfsQuota": True,
        "PidsLimit": True, "SecurityOptions": ["name=seccomp,profile=builtin"],
    }


def defaults():
    return [{"Name": name, "Driver": driver, "Scope": "local"}
            for name, driver in (("bridge", "bridge"), ("host", "host"), ("none", "null"))]


def check(**overrides):
    arguments = dict(
        engine_version="29.9.2", compose_version="2.40.3", expected_engine="29.9.2",
        expected_compose="2.40.3", docker_host="unix:///var/run/docker.sock",
        docker_context="", dedicated_engine=False, dedicated_physical_host=True,
        profile="native-isolated", expected_arch="arm64",
    )
    arguments.update(overrides)
    return preflight_errors(info(), **arguments)


class PhysicalHostTests(unittest.TestCase):
    def test_explicit_physical_opt_in_accepts_only_local_socket_and_native_profile(self):
        self.assertEqual(check(), [])
        for options in (
            {"docker_host": "tcp://127.0.0.1:2375"},
            {"docker_host": "unix:///tmp/docker.sock"},
            {"docker_context": "default"},
            {"dedicated_physical_host": False},
            {"dedicated_engine": True},
            {"profile": "inhibit-ipv4"},
        ):
            with self.subTest(options=options):
                self.assertTrue(check(**options))

    def test_physical_mode_keeps_exact_release_pair(self):
        for options in (
            {"compose_version": "5.6.1"},
            {"compose_version": "5.6.1", "expected_compose": "5.6.1"},
            {"engine_version": "29.9.3"},
            {"engine_version": "29.9.3", "expected_engine": "29.9.3"},
        ):
            with self.subTest(options=options):
                self.assertTrue(check(**options))

    def test_inventory_rejects_existing_containers_or_nondefault_networks(self):
        self.assertEqual(physical_inventory_errors([], defaults()), [])
        for containers, networks in (
            (["stopped-container"], defaults()),
            ([], defaults() + [{"Name": "other", "Driver": "bridge", "Scope": "local"}]),
            ([], defaults()[:2]),
            ([], [dict(item, Scope="swarm") for item in defaults()]),
            ([], [dict(item, Driver="overlay") for item in defaults()]),
            ([], [None]),
        ):
            with self.subTest(containers=containers, networks=networks):
                self.assertTrue(physical_inventory_errors(containers, networks))

    def test_preflight_checks_inventory_only_after_versions_and_never_mutates(self):
        args = argparse.Namespace(
            docker_host="unix:///var/run/docker.sock", dedicated_engine=False,
            dedicated_physical_host=True, profile="native-isolated", arch="arm64",
            expected_engine_version="29.9.2", expected_compose_version="2.40.3",
            engine_origin="synthetic", engine_package_id="docker-ce=29.9.2",
            compose_package_id="compose=2.40.3",
        )
        def fake_docker(command, **_kwargs):
            outputs = {
                ("version", "--format", "{{.Server.Version}}"): "29.9.2",
                ("compose", "version", "--short"): "2.40.3",
                ("info", "--format", "{{json .}}"): json.dumps(info()),
                ("ps", "--all", "--quiet"): "existing-container",
                ("network", "ls", "--quiet"): "bridge-id host-id none-id",
                ("network", "inspect", "bridge-id", "host-id", "none-id"): json.dumps(defaults()),
            }
            return subprocess.CompletedProcess(command, 0, outputs[tuple(command)], "")

        with patch.dict(os.environ, {}, clear=True), patch.object(runner, "physical_socket_errors", return_value=[]), \
             patch.object(runner, "docker", side_effect=fake_docker) as call:
            errors, _evidence = runner.engine_preflight(args)
        self.assertTrue(any("container" in error for error in errors))
        self.assertTrue(all(c.args[0][0] in {"version", "compose", "info", "ps", "network"} for c in call.call_args_list))

    def test_cleanup_never_deletes_volumes_or_uses_global_prune(self):
        def fake_docker(command, **_kwargs):
            if command[:2] == ["image", "inspect"]:
                return subprocess.CompletedProcess(command, 1, "", "No such image")
            return subprocess.CompletedProcess(command, 0, "", "")

        with patch.object(runner, "compose", return_value=subprocess.CompletedProcess([], 0, "", "")) as compose, \
             patch.object(runner, "docker", side_effect=fake_docker) as docker:
            cleanup = runner._cleanup_project(
                "rf-netqual-123456789abc", {}, "rfnetqual/pi-network-canary:rf-netqual-123456789abc", compose_down=True
            )
        self.assertEqual(cleanup["errors"], {})
        self.assertEqual(compose.call_args.args[2], ["down"])
        for call in docker.call_args_list:
            self.assertNotIn("prune", call.args[0])
            self.assertNotIn("volume", call.args[0])

    def test_project_collision_check_includes_volumes_and_image(self):
        def fake_docker(command, **_kwargs):
            if command[:2] == ["volume", "ls"]:
                return subprocess.CompletedProcess(command, 0, "existing-volume", "")
            return subprocess.CompletedProcess(command, 0, "", "")

        with patch.object(runner, "docker", side_effect=fake_docker) as docker:
            with self.assertRaisesRegex(RuntimeError, "already has"):
                runner._require_unused_project("rf-netqual-123456789abc", {}, "unique-image")
        self.assertTrue(any(c.args[0][:2] == ["volume", "ls"] for c in docker.call_args_list))

    def test_cleanup_removes_only_verified_project_resources_after_down(self):
        container = "a" * 12
        network = "b" * 12
        state = {"containers": [container], "networks": [network]}
        calls = []

        def fake_docker(command, **_kwargs):
            calls.append(command)
            if command[:2] == ["network", "ls"]:
                return subprocess.CompletedProcess(command, 0, " ".join(state["networks"]), "")
            if command[0] == "ps":
                return subprocess.CompletedProcess(command, 0, " ".join(state["containers"]), "")
            if command[0] == "rm":
                state["containers"] = []
            if command[:2] == ["network", "rm"]:
                state["networks"] = []
            if command[:2] == ["image", "inspect"]:
                return subprocess.CompletedProcess(command, 1, "", "No such image")
            return subprocess.CompletedProcess(command, 0, "", "")

        with patch.object(runner, "compose", return_value=subprocess.CompletedProcess([], 0, "", "")), \
             patch.object(runner, "docker", side_effect=fake_docker):
            cleanup = runner._cleanup_project(
                "rf-netqual-123456789abc", {}, "rfnetqual/pi-network-canary:rf-netqual-123456789abc", compose_down=True
            )
        self.assertEqual(cleanup["errors"], {})
        self.assertEqual(cleanup["remaining_containers"], [])
        self.assertEqual(cleanup["remaining_networks"], [])
        self.assertIn(["rm", "--force", container], calls)
        self.assertIn(["network", "rm", network], calls)
        for command in calls:
            if command[0] == "ps" or command[:2] == ["network", "ls"]:
                self.assertIn("label=com.docker.compose.project=rf-netqual-123456789abc", command)

    def test_socket_check_rejects_non_linux_runner(self):
        with patch.object(runner.sys, "platform", "darwin"):
            self.assertTrue(runner.physical_socket_errors())

    def test_host_inspection_container_is_project_scoped(self):
        project = "rf-netqual-123456789abc"
        with patch.object(runner, "command_json", return_value=({}, 0, "")) as command:
            runner._host_interfaces_direct({"COMPOSE_PROJECT_NAME": project}, "unique-image")
        args = command.call_args.args[0]
        self.assertIn(f"com.docker.compose.project={project}", args)

    def test_cleanup_before_compose_start_does_not_require_compose_interpolation(self):
        project = "rf-netqual-123456789abc"
        def fake_docker(command, **_kwargs):
            if command[:2] == ["image", "inspect"]:
                return subprocess.CompletedProcess(command, 1, "", "No such image")
            return subprocess.CompletedProcess(command, 0, "", "")

        with patch.object(runner, "compose") as compose, patch.object(runner, "docker", side_effect=fake_docker):
            cleanup = runner._cleanup_project(
                project, {}, f"rfnetqual/pi-network-canary:{project}", compose_down=False, project_owned=True
            )
        compose.assert_not_called()
        self.assertEqual(cleanup["compose_down_exit"], 0)
        self.assertEqual(cleanup["errors"], {})
        self.assertTrue(cleanup["image_removed"])

    def test_entrypoint_rejects_both_opt_ins(self):
        with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            runner._parser().parse_args([
                "--profile", "native-isolated", "--docker-host", "unix:///var/run/docker.sock",
                "--expected-engine-version", "29.9.2", "--expected-compose-version", "2.40.3",
                "--engine-origin", "fixture", "--arch", "arm64", "--output", "/tmp/evidence.json",
                "--dedicated-engine", "--dedicated-physical-host",
            ])

    def test_physical_preflight_accepts_idle_host_and_skips_inventory_on_wrong_version(self):
        args = argparse.Namespace(
            docker_host="unix:///run/docker.sock", dedicated_engine=False, dedicated_physical_host=True,
            profile="native-isolated", arch="arm64", expected_engine_version="29.9.2",
            expected_compose_version="2.40.3", engine_origin="synthetic",
            engine_package_id="docker-ce=29.9.2", compose_package_id="compose=2.40.3",
        )
        for compose_version in ("2.40.3", "5.6.1"):
            calls = []
            def fake_docker(command, **_kwargs):
                calls.append(command)
                outputs = {
                    ("version", "--format", "{{.Server.Version}}"): "29.9.2",
                    ("compose", "version", "--short"): compose_version,
                    ("info", "--format", "{{json .}}"): json.dumps(info()),
                    ("ps", "--all", "--quiet"): "",
                    ("network", "ls", "--quiet"): "a b c",
                    ("network", "inspect", "a", "b", "c"): json.dumps(defaults()),
                }
                return subprocess.CompletedProcess(command, 0, outputs[tuple(command)], "")

            with patch.dict(os.environ, {}, clear=True), patch.object(runner, "physical_socket_errors", return_value=[]), \
                 patch.object(runner, "docker", side_effect=fake_docker):
                errors, evidence = runner.engine_preflight(args)
            self.assertEqual(bool(errors), compose_version != "2.40.3")
            self.assertEqual(evidence["target_mode"], "dedicated-physical-host")
            self.assertEqual(any(command[0] == "ps" for command in calls), compose_version == "2.40.3")
            if not errors:
                self.assertEqual(evidence["physical_host_inventory"]["container_count"], 0)

    def test_cleanup_refuses_unrecognized_resource_ids(self):
        def fake_docker(command, **_kwargs):
            if command[0] == "ps":
                return subprocess.CompletedProcess(command, 0, "untrusted-name", "")
            if command[:2] == ["image", "inspect"]:
                return subprocess.CompletedProcess(command, 1, "", "No such image")
            return subprocess.CompletedProcess(command, 0, "", "")

        with patch.object(runner, "compose", return_value=subprocess.CompletedProcess([], 0, "", "")), \
             patch.object(runner, "docker", side_effect=fake_docker) as docker:
            cleanup = runner._cleanup_project(
                "rf-netqual-123456789abc", {}, "rfnetqual/pi-network-canary:rf-netqual-123456789abc", compose_down=True
            )
        self.assertIn("container_remove", cleanup["errors"])
        self.assertFalse(any(call.args[0][0] == "rm" for call in docker.call_args_list))


if __name__ == "__main__":
    unittest.main()
