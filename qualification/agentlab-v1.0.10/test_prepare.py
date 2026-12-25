import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location("qualification_prepare", Path(__file__).with_name("prepare.py"))
prepare = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(prepare)
REGISTRY_SPEC = importlib.util.spec_from_file_location("qualification_registry", Path(__file__).with_name("verify-registry.py"))
registry = importlib.util.module_from_spec(REGISTRY_SPEC)
REGISTRY_SPEC.loader.exec_module(registry)


class QualificationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.output = self.root / "artifacts"
        prepare.build(self.output)
        self.manifest = json.loads((self.output / "manifest.json").read_text())
        self.archive = self.output / self.manifest["archive"]
        self.manifest_sha = hashlib.sha256((self.output / "manifest.json").read_bytes()).hexdigest()
        self.bootstrap = {}
        script = (self.output / "install-rusty-fossil-qualification.sh").read_text()
        self.assertEqual(script.count("<<'PYTHON'\n"), 1, "missing or ambiguous bootstrap start")
        self.assertEqual(script.count("\nPYTHON\n"), 1, "missing or ambiguous bootstrap end")
        exec(script.split("<<'PYTHON'\n", 1)[1].rsplit("\nPYTHON\n", 1)[0], self.bootstrap)
        self.assertTrue(callable(self.bootstrap.get("validate_manifest")),
                        "generated bootstrap Python section was not extracted")
        self.bin = self.root / "bin"
        self.bin.mkdir()
        docker = self.bin / "docker"
        docker.write_text("""#!/usr/bin/env python3
import json, os, sys
args = sys.argv[1:]
if args[0] == 'info':
    print('aarch64')
elif args[:2] == ['image', 'inspect']:
    pin = args[2]
    digests = ['wrong'] if os.environ.get('FAKE_WRONG') else [pin]
    print(json.dumps(digests), os.environ.get('FAKE_PLATFORM', 'linux/arm64'))
else:
    raise SystemExit('unexpected Docker operation')
""")
        docker.chmod(0o700)
        self.env = {"PATH": str(self.bin) + os.pathsep + os.environ["PATH"],
                    "HOME": str(self.root)}

    def test_deterministic_archive_and_pins(self):
        other = self.root / "other"
        prepare.build(other)
        self.assertEqual(self.archive.read_bytes(), (other / self.manifest["archive"]).read_bytes())
        self.assertEqual(self.manifest["archiveSha256"], hashlib.sha256(self.archive.read_bytes()).hexdigest())
        with tarfile.open(self.archive) as archive:
            files = {m.name.removeprefix("v1.0.10/"): archive.extractfile(m).read()
                     for m in archive if m.isfile()}
        self.assertEqual(set(files), set(prepare.FILES))
        self.assertIn(prepare.RUNTIME.encode(), files["compose.yaml"])
        self.assertIn(prepare.WORKER.encode(), files["pi-worker-image"])
        self.assertNotIn(b"/srv/rusty-fossil-pi", files["compose.pi.yaml"])
        self.assertIn(b"FOSSIL_QUALIFICATION_PI_ROOT", files["compose.pi.yaml"])
        self.assertEqual(json.loads(files["bundle.lock.json"])["releaseStatus"], prepare.STATUS)

    def test_manifest_and_archive_are_checked(self):
        manifest = self.output / "manifest.json"
        parsed = self.bootstrap["validate_manifest"](manifest, "1.0.10", self.manifest_sha)
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            self.bootstrap["validate_manifest"](manifest, "1.0.10", "0" * 64)
        staged = self.root / "stage"
        staged.mkdir()
        self.bootstrap["extract"](self.archive, staged, parsed)
        self.assertTrue((staged / "v1.0.10/network-preflight.py").is_file())
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            self.bootstrap["extract"](manifest, staged, parsed)

    def test_pin_check_rejects_wrong_digest_and_platform(self):
        staged = self.root / "stage"
        staged.mkdir()
        bundle = self.bootstrap["extract"](self.archive, staged, self.manifest)
        command = [str(bundle / "fossil-release.sh"), "verify-qualification-pins"]
        subprocess.run(command, env=self.env, check=True, capture_output=True)
        for change in ({"FAKE_WRONG": "1"}, {"FAKE_PLATFORM": "linux/amd64"}):
            result = subprocess.run(command, env={**self.env, **change}, capture_output=True)
            self.assertNotEqual(result.returncode, 0)

    def test_dry_run_requires_offline_opt_in_and_writes_no_install(self):
        credential = self.root / "synthetic-credential"
        credential.write_text("synthetic")
        credential.chmod(0o600)
        args = ["bootstrap", "--version", "1.0.10", "--manifest-sha256", self.manifest_sha,
                "--manifest-file", str(self.output / "manifest.json"), "--archive-file", str(self.archive),
                "--project-name", "rf-qualification-test", "--data-dir", str(self.root / "data"),
                "--soyuz-endpoint", "https://example.invalid", "--worker-id", "fixture",
                "--credential-file", str(credential), "--dry-run"]
        with patch.object(sys, "argv", args), self.assertRaisesRegex(ValueError, "allow-candidate"):
            self.bootstrap["main"]()
        with patch.object(sys, "argv", args + ["--allow-candidate"]), \
             patch.dict(self.bootstrap, {"host_check": lambda project: self.env,
                                        "check_fresh_project": lambda *args: None}), \
             redirect_stdout(io.StringIO()) as output:
            self.bootstrap["main"]()
        self.assertIn("Dry-run passed", output.getvalue())
        self.assertFalse((self.root / "data").exists())

    def test_generated_shell_syntax(self):
        staged = self.root / "stage"
        staged.mkdir()
        bundle = self.bootstrap["extract"](self.archive, staged, self.manifest)
        for script in (bundle / "fossil-release.sh", self.output / "install-rusty-fossil-qualification.sh"):
            with self.subTest(script=script.name):
                subprocess.run(["bash", "-n", str(script)], check=True, capture_output=True)

    def test_registry_paths_are_validated_and_encoded(self):
        body = b"fixture"
        pin = "sha256:" + hashlib.sha256(body).hexdigest()
        with patch.object(registry, "get", return_value=body) as get:
            self.assertEqual(registry.verified("cyanautomation/rusty-fossil", "manifests", pin, {}), body)
            get.assert_called_once_with(
                "https://registry-1.docker.io/v2/cyanautomation/rusty-fossil/manifests/" + pin.replace(":", "%3A"), {})
        for repo, kind, digest in (("../other", "manifests", pin),
                                   ("name/%2e%2e", "manifests", pin),
                                   ("name/repo", "../blobs", pin),
                                   ("name/repo", "blobs", pin + "?redirect=1")):
            with self.subTest(repo=repo, kind=kind, digest=digest), patch.object(registry, "get") as get:
                with self.assertRaises(ValueError):
                    registry.verified(repo, kind, digest, {})
                get.assert_not_called()

    def test_source_replacements_fail_closed(self):
        with self.assertRaises(ValueError):
            prepare.replace_once("changed", "original", "replacement")
        with self.assertRaises(ValueError):
            prepare.replace_section("start start end", "start", "end", "")


if __name__ == "__main__":
    unittest.main()
