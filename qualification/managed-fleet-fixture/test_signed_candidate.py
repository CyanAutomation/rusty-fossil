"""Offline tests for the v1.0.14 candidate packaging contract."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("candidate", ROOT / "scripts/prepare-v1014-candidate.py")
candidate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(candidate)


def evidence():
    # Synthetic digests are confined to temporary test output.
    return {
        "sourceCommit": "1" * 40,
        "runtimeIndex": "sha256:" + "2" * 64,
        "platformDigests": {"linux/amd64": "sha256:" + "3" * 64,
                            "linux/arm64": "sha256:" + "4" * 64},
        "workflowRun": "https://github.com/CyanAutomation/rusty-fossil/actions/runs/123",
    }


class SignedCandidateTests(unittest.TestCase):
    def test_template_version_changes_only_in_version_file(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            template = root / "template"
            shutil.copytree(candidate.TEMPLATE, template)
            with (template / "network-preflight.py").open("a") as source:
                source.write("\n# Historical reference to 1.0.13\n")
            output = root / "output"
            output.mkdir()
            with patch.object(candidate, "TEMPLATE", template):
                archive, _, _ = candidate.prepare(evidence(), output)
            with tarfile.open(archive) as bundle:
                source = bundle.extractfile("v1.0.14/network-preflight.py").read().decode()
                version = bundle.extractfile("v1.0.14/release.version").read().decode()
            self.assertIn("Historical reference to 1.0.13", source)
            self.assertEqual(version, "1.0.14\n")

    def test_release_checksums_include_the_archive_sidecar(self):
        workflow = (ROOT / ".github/workflows/publish-v1014-candidate.yml").read_text()
        checksums = workflow.split("sha256sum ", 1)[1].split("> SHA256SUMS", 1)[0]
        self.assertIn("rusty-fossil-compose-v1.0.14.tar.gz.sha256", checksums)

    def test_native_feature_verifier_rejects_missing_feature_guard(self):
        script = ROOT / "qualification/managed-fleet-fixture/verify-feature-runtime.sh"
        with tempfile.TemporaryDirectory() as temporary:
            docker = Path(temporary) / "docker"
            docker.write_text("""#!/bin/sh
case "$*" in
  *enroll\ --help*) echo --fixture-ca-file; exit 0 ;;
  *'grep -aFq'*) exit 0 ;;
  *fossil-supervisord*) echo 'missing required configuration SOYUZ_FLEET_IDENTITY_FILE'; exit 1 ;;
  *fossil-gatewayd*) echo 'missing required configuration FOSSIL_GATEWAY_MODEL'; exit 1 ;;
  *) echo 'managed-fleet fixture requires SOYUZ_FLEET_FIXTURE_CA_FILE'; exit 1 ;;
esac
""")
            docker.chmod(0o755)
            env = {**os.environ, "PATH": temporary + ":" + os.environ["PATH"]}
            image = "docker.io/cyanautomation/rusty-fossil@sha256:" + "2" * 64
            result = subprocess.run(["bash", str(script), image], env=env, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            docker.write_text(docker.read_text().replace("managed-fleet fixture requires SOYUZ_FLEET_FIXTURE_CA_FILE",
                                                         "feature missing"))
            result = subprocess.run(["bash", str(script), image], env=env, capture_output=True)
            self.assertNotEqual(result.returncode, 0)

    def test_publisher_is_explicit_main_only_and_uses_a_separate_release_tag(self):
        workflow = (ROOT / ".github/workflows/publish-v1014-candidate.yml").read_text()
        self.assertNotIn("pull_request:", workflow)
        self.assertNotIn("push:", workflow.split("permissions:", 1)[0])
        self.assertIn("workflow_dispatch:", workflow)
        self.assertIn("default: false", workflow)
        self.assertIn("refs/heads/main", workflow)
        self.assertIn("source_sha", workflow)
        self.assertIn("ci_run_id", workflow)
        self.assertIn("Dockerfile.managed-fleet-qualification", workflow)
        self.assertIn("gh attestation verify", workflow)
        self.assertIn("managed-fleet-v1.0.14", workflow)
        self.assertNotIn("--tag \"$IMAGE:latest\"", workflow)

    def test_installer_accepts_only_managed_candidate_and_extracts_exact_bundle(self):
        source = (ROOT / "deploy/bootstrap/install-rusty-fossil-v1014.sh").read_text()
        source = source.split("<<'PYTHON'\n", 1)[1].rsplit("\nPYTHON", 1)[0]
        bootstrap = {"__name__": "bootstrap_test"}
        exec(compile(source, "bootstrap", "exec"), bootstrap)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive, _, manifest = candidate.prepare(evidence(), root)
            sha = hashlib.sha256(manifest.read_bytes()).hexdigest()
            verified = bootstrap["validate_manifest"](manifest, "1.0.14", sha)
            self.assertEqual(bootstrap["release_tag"]("1.0.14"), "managed-fleet-v1.0.14")
            self.assertEqual(bootstrap["release_tag"]("1.0.13"), "v1.0.13")
            extracted = bootstrap["extract"](archive, root, verified)
            self.assertTrue((extracted / "compose.managed-fleet.yaml").is_file())
            self.assertIn("v1.0.14 candidate requires managed-fleet transport",
                          (extracted / "fossil-release.sh").read_text())
            args = ["bootstrap", "--version", "1.0.14", "--manifest-sha256", sha,
                    "--manifest-file", str(manifest), "--archive-file", str(archive),
                    "--data-dir", str(root / "data"), "--project-name", "rf-fleet-test",
                    "--dry-run", "--allow-candidate"]
            with patch.object(sys, "argv", args):
                with self.assertRaisesRegex(ValueError, "requires managed-fleet transport"):
                    bootstrap["main"]()
            args[2] = "1.0.13"
            with patch.object(sys, "argv", args):
                with self.assertRaisesRegex(ValueError, "supports only v1.0.14"):
                    bootstrap["main"]()
            args[2] = "main"
            with patch.object(sys, "argv", args):
                with self.assertRaisesRegex(ValueError, "explicit numeric release version"):
                    bootstrap["main"]()

    def test_deterministic_archive_and_pins(self):
        with tempfile.TemporaryDirectory() as first, tempfile.TemporaryDirectory() as second:
            one, two = Path(first), Path(second)
            candidate.prepare(evidence(), one)
            candidate.prepare(evidence(), two)
            archive = one / "rusty-fossil-compose-v1.0.14.tar.gz"
            self.assertEqual(archive.read_bytes(), (two / archive.name).read_bytes())
            manifest = json.loads((one / "rusty-fossil-release-manifest-v1.0.14.json").read_text())
            self.assertEqual(manifest["archiveSha256"], hashlib.sha256(archive.read_bytes()).hexdigest())
            self.assertEqual(manifest["runtime"], "cyanautomation/rusty-fossil@" + evidence()["runtimeIndex"])
            with tarfile.open(archive) as bundle:
                lock = json.load(bundle.extractfile("v1.0.14/bundle.lock.json"))
                managed = bundle.extractfile("v1.0.14/compose.managed-fleet.yaml").read().decode()
            self.assertEqual(lock["sourceCommit"], evidence()["sourceCommit"])
            self.assertEqual(lock["images"]["runtime"]["platformDigests"], evidence()["platformDigests"])
            self.assertIn(manifest["runtime"], managed)
            self.assertIn("a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597", manifest["piWorker"])

    def test_rejects_invalid_or_reused_runtime_identity(self):
        for key, value in (("sourceCommit", "main"), ("runtimeIndex", "latest"),
                           ("platformDigests", {"linux/amd64": "sha256:" + "3" * 64}),
                           ("workflowRun", "https://example.com/run/123")):
            with self.subTest(key=key), tempfile.TemporaryDirectory() as output:
                data = evidence()
                data[key] = value
                with self.assertRaises(ValueError):
                    candidate.prepare(data, Path(output))
                self.assertEqual(list(Path(output).iterdir()), [])
        with tempfile.TemporaryDirectory() as output:
            data = evidence()
            data["runtimeIndex"] = "sha256:22a58021a2752de87588f24844793e3f01aa012feea393e9ac3837341ab0b3e6"
            self.assertEqual(len(data["runtimeIndex"].split(":")[1]), 64)
            with self.assertRaisesRegex(ValueError, "ordinary or frozen runtime"):
                candidate.prepare(data, Path(output))

    def test_refuses_to_overwrite_existing_assets(self):
        with tempfile.TemporaryDirectory() as output:
            candidate.prepare(evidence(), Path(output))
            with self.assertRaises(FileExistsError):
                candidate.prepare(evidence(), Path(output))


if __name__ == "__main__":
    unittest.main()
