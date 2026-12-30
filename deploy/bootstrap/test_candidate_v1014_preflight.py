import json
import os
import socket
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "deploy/bootstrap/install-rusty-fossil-v1014.sh"
source = SCRIPT.read_text(encoding="utf-8").split("<<'PYTHON'\n", 1)[1].rsplit("\nPYTHON", 1)[0]
bootstrap = {"__name__": "bootstrap_test"}
exec(compile(source, str(SCRIPT), "exec"), bootstrap)


GOOD_INFO = {
    "OSType": "linux",
    "Architecture": "aarch64",
    "MemoryLimit": True,
    "CpuCfsPeriod": True,
    "CpuCfsQuota": True,
    "PidsLimit": True,
    "SecurityOptions": ["name=seccomp,profile=builtin"],
}


class DockerHostPreflightTests(unittest.TestCase):
    def test_engine_info_requires_supervisor_controls_and_strict_types(self):
        self.assertIsNone(bootstrap["validate_engine"](GOOD_INFO, ("aarch64",)))
        for field, invalid in (
            ("MemoryLimit", False),
            ("CpuCfsPeriod", False),
            ("CpuCfsQuota", False),
            ("PidsLimit", False),
            ("MemoryLimit", "true"),
            ("PidsLimit", 1),
            ("CpuCfsQuota", None),
            ("SecurityOptions", "name=seccomp,profile=builtin"),
            ("SecurityOptions", ["name=seccomp,profile=unconfined"]),
        ):
            with self.subTest(field=field, invalid=invalid):
                changed = {**GOOD_INFO, field: invalid}
                with self.assertRaisesRegex(ValueError, field if field != "SecurityOptions" else "seccomp"):
                    bootstrap["validate_engine"](changed, ("aarch64",))

        missing = {key: value for key, value in GOOD_INFO.items() if key != "MemoryLimit"}
        with self.assertRaisesRegex(ValueError, "MemoryLimit"):
            bootstrap["validate_engine"](missing, ("aarch64",))
        with self.assertRaisesRegex(ValueError, "malformed"):
            bootstrap["validate_engine"]([], ("aarch64",))

    def test_cgroup_v2_and_v1_memory_controller_fixtures(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            cgroup = root / "cgroup"
            cgroup.mkdir()
            proc = root / "proc-cgroups"
            (cgroup / "cgroup.controllers").write_text("cpuset cpu io pids\n", encoding="utf-8")
            self.assertEqual(bootstrap["memory_controller_state"](cgroup, proc), ("v2", False))
            (cgroup / "cgroup.controllers").write_text("cpuset cpu io memory pids\n", encoding="utf-8")
            self.assertEqual(bootstrap["memory_controller_state"](cgroup, proc), ("v2", True))

            (cgroup / "cgroup.controllers").unlink()
            proc.write_text(
                "#subsys_name hierarchy num_cgroups enabled\n"
                "cpu 0 1 1\n"
                "memory 0 1 0\n",
                encoding="utf-8",
            )
            self.assertEqual(bootstrap["memory_controller_state"](cgroup, proc), ("v1", False))
            proc.write_text(
                "#subsys_name hierarchy num_cgroups enabled\n"
                "cpu 0 1 1\n"
                "memory 0 1 1\n",
                encoding="utf-8",
            )
            self.assertEqual(bootstrap["memory_controller_state"](cgroup, proc), ("v1", True))

    def test_memory_remediation_is_local_pi_specific_and_operator_managed(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            cgroup = root / "cgroup"
            cgroup.mkdir()
            proc = root / "proc-cgroups"
            (cgroup / "cgroup.controllers").write_text("cpu pids\n", encoding="utf-8")
            message = bootstrap["memory_limit_remediation"](False, cgroup, proc)
            self.assertEqual(message.count("One-time operator remediation"), 1)
            self.assertIn("/sys/fs/cgroup/cgroup.controllers", message)
            self.assertIn("/boot/firmware/cmdline.txt", message)
            self.assertIn("/boot/cmdline.txt", message)
            self.assertIn("cgroup_enable=memory", message)
            self.assertIn("reboot", message.lower())
            self.assertIn("raspberrypi/linux/issues/6980", message)
            self.assertIn("raspberrypi.com/documentation/computers/configuration.html", message)
            self.assertIsNone(bootstrap["memory_limit_remediation"](True, cgroup, proc))

    def test_socket_permission_failure_is_explicit_and_read_only(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            sock_path = root / "docker.sock"
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
                listener.bind(str(sock_path))
            sock_path.chmod(0o660)
            with self.assertRaisesRegex(ValueError, "local Docker Unix socket.*permission"):
                bootstrap["validate_local_socket"](sock_path, access=lambda *_: False)
            self.assertTrue(stat.S_ISSOCK(sock_path.lstat().st_mode))

    def make_cli_fixture(self, memory_limit=False, info_failure=False, malformed_info=False, endpoint=None):
        temporary = tempfile.TemporaryDirectory(prefix="rf-v1014-docker-preflight-")
        root = Path(temporary.name)
        bin_dir = root / "bin"
        bin_dir.mkdir()
        socket_path = root / "docker.sock"
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            listener.bind(str(socket_path))
        socket_path.chmod(0o660)
        if endpoint and endpoint.startswith("unix://"):
            endpoint_path = Path(endpoint[len("unix://"):])
            if endpoint_path != socket_path:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
                    listener.bind(str(endpoint_path))
                endpoint_path.chmod(0o660)

        call_log = root / "calls.log"
        info = {**GOOD_INFO, "MemoryLimit": memory_limit, "Architecture": os.uname().machine}
        context_endpoint = endpoint or f"unix://{socket_path}"
        if info_failure:
            info_action = "sys.exit(1)"
        elif malformed_info:
            info_action = "print('not-json')"
        else:
            info_action = f"print(json.dumps({info!r}))"
        docker = bin_dir / "docker"
        docker.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            f"with open({str(call_log)!r}, 'a', encoding='utf-8') as log:\n"
            "    log.write('\\t'.join((os.environ.get('DOCKER_HOST', ''), os.environ.get('DOCKER_SOCKET_PATH', ''), os.environ.get('DOCKER_GID', ''), ' '.join(sys.argv[1:]))) + '\\n')\n"
            "args = sys.argv[1:]\n"
            "if args == ['context', 'show']:\n"
            "    print('fixture-context')\n"
            "elif args[:2] == ['context', 'inspect']:\n"
            f"    print({context_endpoint!r})\n"
            "elif args[:2] == ['compose', 'version']:\n"
            "    print('Docker Compose version v2.40.0')\n"
            "elif args[:2] == ['info', '--format']:\n"
            f"    {info_action}\n"
            "else:\n"
            "    sys.exit(64)\n",
            encoding="utf-8",
        )
        docker.chmod(0o755)
        curl = bin_dir / "curl"
        curl.write_text(
            "#!/bin/sh\n"
            "printf 'curl %s\\n' \"$*\" >> \"$DOCKER_CALL_LOG\"\n"
            "exit 96\n",
            encoding="utf-8",
        )
        curl.chmod(0o755)

        data = root / "data"
        identity_dir = data / "state" / "fleet-identity"
        identity_dir.mkdir(mode=0o700, parents=True)
        data.chmod(0o700)
        (data / "state").chmod(0o700)
        identity = identity_dir / "fixture-node-1.pk8"
        identity.write_text("fixture identity", encoding="utf-8")
        identity.chmod(0o600)
        env = {
            **os.environ,
            "PATH": f"{bin_dir}:{os.environ.get('PATH', '/usr/bin:/bin')}",
            "DOCKER_CALL_LOG": str(call_log),
            "DOCKER_HOST": f"unix://{socket_path}",
        }
        args = [
            "bash", str(SCRIPT), "--version", "1.0.14", "--manifest-sha256", "a" * 64,
            "--project-name", "rf-v1014-preflight", "--data-dir", str(data),
            "--soyuz-endpoint", "https://soyuz.example.invalid", "--worker-id", "fixture-node",
            "--transport", "managed-fleet", "--fleet-generation", "1", "--allow-candidate",
        ]
        return temporary, data, call_log, env, args

    def test_host_check_pins_context_endpoint_socket_and_group_for_compose(self):
        with tempfile.TemporaryDirectory(prefix="rf-v1014-context-") as temporary:
            socket_path = Path(temporary) / "context-docker.sock"
            fixture, data, call_log, env, args = self.make_cli_fixture(
                memory_limit=True, endpoint=f"unix://{socket_path}"
            )
            self.addCleanup(fixture.cleanup)
            env.pop("DOCKER_HOST")
            env["DOCKER_CONTEXT"] = "fixture-context"
            env["DOCKER_SOCKET_PATH"] = "/tmp/not-the-selected-daemon.sock"
            env["DOCKER_GID"] = "9999"
            with patch.dict(os.environ, env, clear=True):
                checked = bootstrap["host_check"]("rf-v1014-preflight")

            expected_endpoint = f"unix://{socket_path}"
            self.assertEqual(checked["DOCKER_HOST"], expected_endpoint)
            self.assertEqual(checked["DOCKER_SOCKET_PATH"], str(socket_path))
            self.assertEqual(checked["DOCKER_GID"], str(socket_path.stat().st_gid))
            self.assertEqual(checked["RUSTY_FOSSIL_COMPOSE_PROJECT_NAME"], "rf-v1014-preflight")

    def test_actual_installer_cli_uses_distinct_local_context_socket_and_group(self):
        with tempfile.TemporaryDirectory(prefix="rf-v1014-context-") as temporary:
            socket_path = Path(temporary) / "context-docker.sock"
            fixture, data, call_log, env, args = self.make_cli_fixture(
                memory_limit=False, endpoint=f"unix://{socket_path}"
            )
            self.addCleanup(fixture.cleanup)
            env.pop("DOCKER_HOST")
            env["DOCKER_CONTEXT"] = "fixture-context"
            env["DOCKER_SOCKET_PATH"] = "/tmp/not-the-selected-daemon.sock"
            env["DOCKER_GID"] = "9999"
            result = subprocess.run(args + ["--dry-run"], env=env, capture_output=True, text=True, check=False)
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 2, output)
            self.assertIn("MemoryLimit", output)
            calls = [line.split("\t") for line in call_log.read_text(encoding="utf-8").splitlines()]
            self.assertTrue(any(call[3] == "context inspect fixture-context --format {{.Endpoints.docker.Host}}" for call in calls))
            daemon_calls = [call for call in calls if call[3].startswith(("compose version", "info --format"))]
            self.assertEqual([call[3] for call in daemon_calls], ["compose version", "info --format {{json .}}"])
            self.assertTrue(all(call[:3] == [f"unix://{socket_path}", str(socket_path), str(socket_path.stat().st_gid)]
                                for call in daemon_calls))
            self.assertFalse(any(line.startswith("curl ") for line in call_log.read_text(encoding="utf-8").splitlines()))

    def test_actual_installer_cli_rejects_docker_host_context_ambiguity(self):
        temporary, data, call_log, env, args = self.make_cli_fixture(memory_limit=False)
        self.addCleanup(temporary.cleanup)
        env["DOCKER_CONTEXT"] = "fixture-context"
        result = subprocess.run(args + ["--install"], env=env, capture_output=True, text=True, check=False)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 2, output)
        self.assertIn("DOCKER_CONTEXT and DOCKER_HOST are both set", output)
        self.assertFalse(call_log.exists(), "ambiguous daemon selection must stop before Docker or curl calls")
        self.assertEqual(sorted(path.relative_to(data).as_posix() for path in data.rglob("*")), [
            "state", "state/fleet-identity", "state/fleet-identity/fixture-node-1.pk8"
        ])

    def test_actual_installer_cli_blocks_downloads_and_host_changes_when_memory_limit_is_false(self):
        temporary, data, call_log, env, args = self.make_cli_fixture(memory_limit=False)
        self.addCleanup(temporary.cleanup)
        before = {
            path.relative_to(data): (stat.S_IMODE(path.stat().st_mode), path.read_bytes() if path.is_file() else None)
            for path in (data, *data.rglob("*"))
        }
        for mode in ("--dry-run", "--install"):
            with self.subTest(mode=mode):
                call_log.write_text("", encoding="utf-8")
                result = subprocess.run(args + [mode], env=env, capture_output=True, text=True, check=False)
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 2, output)
                self.assertIn("MemoryLimit", output)
                calls = call_log.read_text(encoding="utf-8").splitlines()
                docker_calls = [line.split("\t") for line in calls if not line.startswith("curl ")]
                self.assertEqual([call[3] for call in docker_calls], [
                    "compose version", "info --format {{json .}}"
                ])
                self.assertTrue(all(call[:3] == [env["DOCKER_HOST"],
                                                 env["DOCKER_HOST"][len("unix://"):],
                                                 str(Path(env["DOCKER_HOST"][len("unix://"):]).stat().st_gid)]
                                    for call in docker_calls))
                self.assertFalse(any(line.startswith("curl ") for line in calls))
                self.assertFalse(any(call[3].startswith("compose ") and call[3] != "compose version"
                                     for call in docker_calls))
                after = {
                    path.relative_to(data): (stat.S_IMODE(path.stat().st_mode), path.read_bytes() if path.is_file() else None)
                    for path in (data, *data.rglob("*"))
                }
                self.assertEqual(after, before)

    def test_actual_installer_cli_rejects_remote_context_before_download(self):
        temporary, data, call_log, env, args = self.make_cli_fixture(
            endpoint="ssh://operator@remote-pi"
        )
        self.addCleanup(temporary.cleanup)
        env.pop("DOCKER_HOST")
        env["DOCKER_CONTEXT"] = "fixture-context"
        result = subprocess.run(args + ["--dry-run"], env=env, capture_output=True, text=True, check=False)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 2, output)
        self.assertRegex(output, "remote.*Docker|Docker.*remote")
        calls = call_log.read_text(encoding="utf-8")
        self.assertIn("context inspect", calls)
        self.assertNotIn("curl ", calls)
        self.assertNotRegex(calls, r"compose .*\b(pull|up|create|restart)\b")

    def test_actual_installer_cli_reports_daemon_permission_or_unreachable_failure_before_download(self):
        temporary, data, call_log, env, args = self.make_cli_fixture(info_failure=True)
        self.addCleanup(temporary.cleanup)
        result = subprocess.run(args + ["--dry-run"], env=env, capture_output=True, text=True, check=False)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 2, output)
        self.assertRegex(output, "inaccessible|unreachable|permission")
        calls = call_log.read_text(encoding="utf-8")
        self.assertIn("info --format", calls)
        self.assertNotIn("curl ", calls)

    def test_actual_installer_cli_rejects_malformed_daemon_info_before_download(self):
        temporary, data, call_log, env, args = self.make_cli_fixture(malformed_info=True)
        self.addCleanup(temporary.cleanup)
        result = subprocess.run(args + ["--dry-run"], env=env, capture_output=True, text=True, check=False)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 2, output)
        self.assertIn("Docker Engine info is malformed", output)
        calls = call_log.read_text(encoding="utf-8")
        self.assertIn("info --format", calls)
        self.assertNotIn("curl ", calls)

    def test_actual_installer_cli_accepts_true_daemon_info_then_fetches(self):
        temporary, data, call_log, env, args = self.make_cli_fixture(memory_limit=True)
        self.addCleanup(temporary.cleanup)
        result = subprocess.run(args + ["--dry-run"], env=env, capture_output=True, text=True, check=False)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 2, output)
        self.assertIn("Docker host capability preflight passed", output)
        calls = call_log.read_text(encoding="utf-8")
        self.assertIn("info --format", calls)
        self.assertIn("curl ", calls, "a supported local daemon must pass preflight before artifact fetch")


if __name__ == "__main__":
    unittest.main()
