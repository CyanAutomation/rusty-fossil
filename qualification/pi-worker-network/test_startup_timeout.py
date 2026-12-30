import contextlib
import io
import subprocess
from argparse import Namespace
import unittest
from unittest.mock import patch

import probe
import run_network_qualification as runner


BASE_ARGS = [
    "--profile", "native-isolated", "--docker-host", "unix:///var/run/docker.sock",
    "--expected-engine-version", "29.9.2", "--expected-compose-version", "2.40.3",
    "--engine-origin", "synthetic", "--arch", "arm64", "--dedicated-physical-host",
    "--output", "/tmp/synthetic-evidence.json",
]


class StartupTimeoutTests(unittest.TestCase):
    def test_default_and_explicit_timeout_are_bounded(self):
        parser = runner._parser()
        self.assertEqual(parser.parse_args(BASE_ARGS).startup_timeout_seconds, 30)
        for seconds in (8, 45, 120):
            with self.subTest(seconds=seconds):
                args = parser.parse_args(BASE_ARGS + ["--startup-timeout-seconds", str(seconds)])
                self.assertEqual(args.startup_timeout_seconds, seconds)
        for value in ("0", "7", "121", "1.5", "unbounded"):
            with self.subTest(value=value), contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    parser.parse_args(BASE_ARGS + ["--startup-timeout-seconds", value])

    def test_host_inspection_uses_selected_timeout(self):
        env = {"COMPOSE_PROJECT_NAME": "rf-netqual-123456789abc"}
        with patch.object(runner, "command_json", return_value=({"interfaces": []}, 0, "")) as command:
            self.assertEqual(
                runner._host_interfaces_direct(env, "canary", startup_timeout_seconds=45),
                {"interfaces": []},
            )
        self.assertEqual(command.call_args.kwargs["timeout"], 45)
        self.assertEqual(command.call_args.args[0][-1], "host-inspect")

    def test_host_inspection_rejects_unbounded_programmatic_timeout(self):
        with patch.object(runner, "command_json") as command:
            for seconds in (0, 7, 121):
                with self.subTest(seconds=seconds), self.assertRaises(ValueError):
                    runner._host_interfaces_direct(
                        {"COMPOSE_PROJECT_NAME": "rf-netqual-123456789abc"},
                        "canary", startup_timeout_seconds=seconds,
                    )
        command.assert_not_called()

    def test_collection_passes_selected_timeout_to_host_inspection(self):
        args = Namespace(profile="native-isolated", docker_host="unix:///var/run/docker.sock",
                         startup_timeout_seconds=45)
        cleanup = {"compose_down_exit": 0, "network_list_exit": 0, "container_list_exit": 0,
                   "remaining_networks": [], "remaining_containers": [], "image_removed": True, "errors": {}}
        with patch.object(runner, "_make_tls_material", return_value=("cert", "key", "ca")), \
             patch.object(runner, "_require_unused_project"), patch.object(runner, "docker"), \
             patch.object(runner, "_host_interfaces_direct", side_effect=RuntimeError("stop")) as inspect, \
             patch.object(runner, "_cleanup_project", return_value=cleanup):
            runner._collect_evidence(args, {})
        self.assertEqual(inspect.call_args.kwargs["startup_timeout_seconds"], 45)

    def test_network_probe_deadlines_stay_strict(self):
        self.assertEqual(runner.CONTROL_TIMEOUT_SECONDS, 25)
        self.assertEqual(runner.PROBE_TIMEOUT_SECONDS, 20)
        self.assertEqual(probe.TIMEOUT_SECONDS, 1.5)

    def test_failed_json_command_preserves_redacted_diagnostic(self):
        result = subprocess.CompletedProcess([], 2, "", "network canary error: denied synthetic-secret")
        with patch.object(runner, "run", return_value=result):
            with self.assertRaises(RuntimeError) as failure:
                runner.command_json(["docker", "compose", "--ansi", "never"],
                                    env={"RF_DUMMY_BROKER_TOKEN": "synthetic-secret"})
        self.assertIn("network canary error: denied", str(failure.exception))
        self.assertNotIn("synthetic-secret", str(failure.exception))

    def test_redaction_distinguishes_key_components_from_ordinary_names(self):
        ordinary = {name: f"ordinary-{name}" for name in ("MONKEY", "DONKEY", "JOCKEY", "TURKEY")}
        credentials = {"KEY": "secret-one", "RF_TEST_KEY_B64": "secret-two",
                       "service_key": "secret-three", "APIKEY": "secret-four"}
        env = {**ordinary, **credentials}
        result = subprocess.CompletedProcess([], 2, "", " ".join(env.values()))
        with patch.object(runner, "run", return_value=result):
            with self.assertRaises(RuntimeError) as failure:
                runner.command_json(["docker", "compose"], env=env)
        for value in ordinary.values():
            self.assertIn(value, str(failure.exception))
        for value in credentials.values():
            self.assertNotIn(value, str(failure.exception))


if __name__ == "__main__":
    unittest.main()
