import os
import subprocess
import tempfile
import unittest
from pathlib import Path

import run_network_qualification as runner


FAKE_DOCKER = """#!/usr/bin/env python3
import os
import sys

sys.stdout.write(os.environ.get("FAKE_DOCKER_STDOUT", ""))
sys.stderr.write(os.environ.get("FAKE_DOCKER_STDERR", ""))
raise SystemExit(int(os.environ.get("FAKE_DOCKER_STATUS", "0")))
"""


class CommandJsonTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.executable = Path(self.temp.name) / "fake-docker"
        self.executable.write_text(FAKE_DOCKER, encoding="utf-8")
        self.executable.chmod(0o755)

    def invoke(self, stdout, *, stderr="", status=0, env_overrides=None, **kwargs):
        env = {
            **os.environ,
            "FAKE_DOCKER_STDOUT": stdout,
            "FAKE_DOCKER_STDERR": stderr,
            "FAKE_DOCKER_STATUS": str(status),
            **(env_overrides or {}),
        }
        return runner.command_json([str(self.executable), "compose"], env=env, **kwargs)

    def test_parses_complete_pretty_multiline_object_from_stdout(self):
        raw = '{\n  "networks": {\n    "worker_net": {"enable_ipv6": false}\n  }\n}\n'
        value, status, output = self.invoke(raw, stderr='{"wrong": true}\n')
        self.assertEqual(value["networks"]["worker_net"]["enable_ipv6"], False)
        self.assertEqual(status, 0)
        self.assertEqual(output, raw)

    def test_accepts_one_json_record_after_plain_progress_output(self):
        raw = 'Preparing qualification project\n{"reachable": true}\n'
        value, status, output = self.invoke(raw)
        self.assertEqual(value, {"reachable": True})
        self.assertEqual(status, 0)
        self.assertEqual(output, raw)

    def test_strict_document_mode_does_not_accept_json_embedded_in_progress(self):
        with self.assertRaisesRegex(RuntimeError, "complete JSON document"):
            self.invoke(
                'rendering compose configuration\n{"networks": {}}\n',
                allow_json_lines=False,
                description="rendered Compose config",
            )

    def test_fails_closed_for_partial_json(self):
        for raw in ('{"reachable": true', 'progress\n{\n"reachable": true\n'):
            with self.subTest(raw=raw), self.assertRaises(RuntimeError):
                self.invoke(raw)

    def test_fails_closed_for_non_object_json(self):
        for raw in ('[1, 2]', 'null', 'progress\n[1, 2]\n'):
            with self.subTest(raw=raw), self.assertRaises(RuntimeError):
                self.invoke(raw)

    def test_fails_closed_for_multiple_json_records(self):
        with self.assertRaisesRegex(RuntimeError, "ambiguous"):
            self.invoke('progress\n{"first": 1}\n{"second": 2}\n')

    def test_fails_closed_for_output_after_the_json_record(self):
        with self.assertRaisesRegex(RuntimeError, "trailing output"):
            self.invoke('{"reachable": true}\ncommand still running\n')

    def test_nonzero_check_false_returns_stdout_object_and_status(self):
        value, status, output = self.invoke(
            'control did not pass\n{"reachable": false}\n', status=3, check=False
        )
        self.assertEqual(value, {"reachable": False})
        self.assertEqual(status, 3)
        self.assertIn('"reachable": false', output)

    def test_check_true_reports_nonzero_status_with_redacted_stderr(self):
        with self.assertRaises(RuntimeError) as failure:
            self.invoke(
                "",
                stderr="compose failed for synthetic-secret",
                status=2,
                env_overrides={"RF_DUMMY_BROKER_TOKEN": "synthetic-secret"},
            )
        self.assertIn("command failed (2)", str(failure.exception))
        self.assertIn("compose failed for [redacted]", str(failure.exception))
        self.assertNotIn("synthetic-secret", str(failure.exception))

    def test_json_is_never_read_from_stderr(self):
        with self.assertRaises(RuntimeError):
            self.invoke("ordinary progress", stderr='{"reachable": true}\n')


if __name__ == "__main__":
    unittest.main()
