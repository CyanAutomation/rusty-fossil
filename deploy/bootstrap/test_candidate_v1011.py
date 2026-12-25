import hashlib
import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from test_bootstrap import ROOT, bootstrap


class CandidateBootstrapTests(unittest.TestCase):
    def test_published_candidate_requires_opt_in_and_checks_real_archive(self):
        manifest = ROOT / "deploy/bootstrap/manifests/v1.0.11.json"
        archive = ROOT / "deploy/compose/releases/rusty-fossil-compose-v1.0.11.tar.gz"
        sha = hashlib.sha256(manifest.read_bytes()).hexdigest()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            credential = root / "credential"
            credential.write_text("synthetic")
            credential.chmod(0o600)
            args = ["bootstrap", "--version", "1.0.11", "--manifest-sha256", sha,
                    "--manifest-file", str(manifest), "--archive-file", str(archive),
                    "--project-name", "rf-offline-test", "--data-dir", str(root / "data"),
                    "--soyuz-endpoint", "https://example.invalid", "--worker-id", "fixture",
                    "--credential-file", str(credential), "--dry-run"]
            with patch.object(sys, "argv", args), self.assertRaisesRegex(ValueError, "candidate use requires explicit --allow-candidate"):
                bootstrap["main"]()
            with patch.object(sys, "argv", args + ["--allow-candidate"]), \
                 patch.dict(bootstrap, {"host_check": lambda project: {}, "project_exists": lambda env, project: False,
                                        "local_candidate_check": lambda staged, env, manifest: None}), \
                 patch("socket.socket"), redirect_stdout(io.StringIO()) as output:
                bootstrap["main"]()
            self.assertIn("Dry-run passed", output.getvalue())
            self.assertFalse((root / "data").exists())

    def test_local_candidate_checks_preloaded_runtime_identity(self):
        manifest = {"releaseStatus": "candidate_local_arm64", "runtime": "sha256:" + "a" * 64,
                    "piWorker": "docker.io/example@sha256:" + "b" * 64}
        with patch.dict(bootstrap, {"command": lambda args, env: "sha256:wrong linux/arm64"}):
            with self.assertRaisesRegex(ValueError, "exact preloaded ARM64"):
                bootstrap["local_candidate_check"](Path("."), {}, manifest)


if __name__ == "__main__":
    unittest.main()
