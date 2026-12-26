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


class CandidateV1012Tests(unittest.TestCase):
    def test_authenticated_archive_and_explicit_opt_in(self):
        manifest = ROOT / "deploy/bootstrap/manifests/v1.0.12.json"
        archive = ROOT / "deploy/compose/releases/rusty-fossil-compose-v1.0.12.tar.gz"
        sha = hashlib.sha256(manifest.read_bytes()).hexdigest()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            credential = root / "credential"
            credential.write_text("synthetic")
            credential.chmod(0o600)
            args = ["bootstrap", "--version", "1.0.12", "--manifest-sha256", sha,
                    "--manifest-file", str(manifest), "--archive-file", str(archive),
                    "--project-name", "rf-offline-test", "--data-dir", str(root / "data"),
                    "--soyuz-endpoint", "https://example.invalid", "--worker-id", "fixture",
                    "--credential-file", str(credential), "--dry-run"]
            with patch.object(sys, "argv", args), self.assertRaisesRegex(ValueError, "explicit --allow-candidate"):
                bootstrap["main"]()
            with patch.object(sys, "argv", args + ["--allow-candidate"]), \
                 patch.dict(bootstrap, {"host_check": lambda project: {}, "project_exists": lambda env, project: False,
                                        "local_candidate_check": lambda staged, env, manifest: None}), \
                 patch("socket.socket"), redirect_stdout(io.StringIO()) as output:
                bootstrap["main"]()
            self.assertIn("Dry-run passed", output.getvalue())
            self.assertFalse((root / "data").exists())
            parsed = bootstrap["validate_manifest"](manifest, "1.0.12", sha)
            bundle = bootstrap["extract"](archive, root, parsed)
            overlay = (bundle / "compose.testacoda-v4.yaml").read_text()
            self.assertIn("testacoda_pr_v4", overlay)
            self.assertIn("read_only: true", overlay)
            self.assertNotIn("testacoda_pr_v4", (bundle / "compose.yaml").read_text())

    def test_archive_matches_checked_in_bundle(self):
        manifest = json.loads((ROOT / "deploy/bootstrap/manifests/v1.0.12.json").read_text())
        archive = ROOT / "deploy/compose/releases" / manifest["archive"]
        with tempfile.TemporaryDirectory() as temporary:
            extracted = bootstrap["extract"](archive, Path(temporary), manifest)
            source = ROOT / "deploy/compose/v1.0.12"
            for file in extracted.iterdir():
                self.assertEqual(file.read_bytes(), (source / file.name).read_bytes())


if __name__ == "__main__":
    unittest.main()
