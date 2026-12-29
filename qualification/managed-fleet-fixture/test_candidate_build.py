"""Policy checks for the opt-in managed-fleet qualification image path."""

from pathlib import Path
import hashlib
import importlib.util
import io
import json
import os
import subprocess
import tarfile
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
INSPECT_OCI = ROOT / "qualification/managed-fleet-fixture/inspect_oci_archive.py"
WORKER_REFERENCE = (
    "docker.io/cyanautomation/rusty-fossil-pi-worker@"
    "sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597"
)


class CandidateBuildTests(unittest.TestCase):
    def test_qualification_dockerfile_builds_both_feature_enabled_entrypoints(self):
        dockerfile = (ROOT / "Dockerfile.managed-fleet-qualification").read_text()
        command = " ".join(dockerfile.replace("\\\n", " ").split())

        self.assertIn(
            "cargo build --locked --release -p rusty-fossil "
            "--features managed-fleet-qualification --bin rusty-fossil",
            command,
        )
        self.assertIn(
            "cargo build --locked --release -p fossil-supervisor "
            "--features managed-fleet-qualification --bin fossil-supervisord",
            command,
        )
        self.assertIn(
            "cargo build --locked --release -p fossil-gateway "
            "--features test-support --bin fossil-gatewayd",
            command,
        )
        self.assertIn("fossil-gatewayd", command)

    def test_ordinary_runtime_build_stays_default_off(self):
        dockerfile = (ROOT / "Dockerfile").read_text()

        self.assertNotIn("managed-fleet-qualification", dockerfile)
        self.assertIn("cargo build --locked --release --workspace", dockerfile)

    def test_qualification_build_uses_the_reviewed_worker_trust_pin(self):
        pin = (ROOT / "crates/fossil-storage/src/pi-worker-release-image.txt").read_text()
        notes = (ROOT / "qualification/managed-fleet-fixture/README.md").read_text()

        self.assertEqual(pin.strip(), WORKER_REFERENCE)
        self.assertIn(
            "sha256:90d5f5c8203a858fdb256c26d61659d71362a07474039865b006ca4015c7b37f",
            notes,
        )
        self.assertIn(
            "sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45",
            notes,
        )

    def test_candidate_image_workflow_is_pr_only_and_non_publishing(self):
        workflow = (
            ROOT / ".github/workflows/managed-fleet-qualification-image.yml"
        ).read_text()
        event_header = workflow.split("permissions:", maxsplit=1)[0]

        self.assertIn("pull_request:", event_header)
        self.assertNotIn("push:", event_header)
        self.assertIn("Dockerfile.managed-fleet-qualification", workflow)
        self.assertIn("linux/amd64", workflow)
        self.assertIn("linux/arm64", workflow)
        self.assertIn("push: false", workflow)
        self.assertIn("type=oci", workflow)
        self.assertIn(".configDigest", workflow)
        self.assertIn("docker image inspect --format '{{.Id}}'", workflow)
        self.assertIn('test "$docker_config" = "$oci_config"', workflow)
        self.assertIn(
            "sha256:90d5f5c8203a858fdb256c26d61659d71362a07474039865b006ca4015c7b37f",
            workflow,
        )
        self.assertIn(
            "sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45",
            workflow,
        )
        self.assertIn("actions/upload-artifact", workflow)
        self.assertIn("Verify the controller's feature-enabled fixture guard", workflow)
        self.assertIn("Verify the supervisor reaches the feature-enabled managed guard", workflow)
        self.assertIn("Verify the gateway has only the fixed fixture mock support", workflow)
        self.assertIn("cache-to: type=gha", workflow)
        self.assertIn("actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1", workflow)
        self.assertIn("docker/setup-buildx-action@f87e5991a6d7451dcb8d9637bfbc97413f497069", workflow)
        self.assertIn("docker/build-push-action@c3c9e263c25d99ce0380d002d59b67737d91b0dc", workflow)
        self.assertNotIn("actions/checkout@v", workflow)
        self.assertNotIn("docker/setup-buildx-action@v", workflow)
        self.assertNotIn("docker/build-push-action@v", workflow)
        self.assertNotIn("docker/login-action", workflow)
        self.assertNotIn("push-by-digest", workflow)

    def test_workflow_summary_keeps_architecture_literal_without_command_execution(self):
        workflow = (
            ROOT / ".github/workflows/managed-fleet-qualification-image.yml"
        ).read_text()
        summary_line = next(
            line.strip()
            for line in workflow.splitlines()
            if line.strip().startswith("The feature-enabled runtime built for ")
        )
        with tempfile.TemporaryDirectory() as temp_dir:
            marker = Path(temp_dir) / "command-ran"
            bin_dir = Path(temp_dir) / "bin"
            bin_dir.mkdir()
            fake_arch_command = bin_dir / "amd64"
            fake_arch_command.write_text(
                "#!/bin/sh\nprintf ran > \"$EXEC_MARKER\"\n"
            )
            fake_arch_command.chmod(0o755)
            shell = f"""set -euo pipefail
summary="$(cat <<EOF
{summary_line}
EOF
)"
printf '%s\\n' "$summary"
"""
            result = subprocess.run(
                ["bash", "-c", shell],
                check=False,
                capture_output=True,
                text=True,
                env={
                    **os.environ,
                    "ARCH": "amd64",
                    "PLATFORM": "linux/amd64",
                    "EXEC_MARKER": str(marker),
                    "PATH": f"{bin_dir}:{os.environ['PATH']}",
                },
            )

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("linux/amd64", result.stdout)
            self.assertIn("amd64 manifest", result.stdout)
            self.assertFalse(marker.exists(), "architecture text ran as a command")

    def test_oci_inspector_reports_and_verifies_platform_manifest(self):
        inspector_source = INSPECT_OCI.read_text()
        self.assertIn("OCI layer digest mismatch", inspector_source)
        spec = importlib.util.spec_from_file_location("inspect_oci_archive", INSPECT_OCI)
        self.assertIsNotNone(spec)
        self.assertIsNotNone(spec.loader)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)

        config_bytes = json.dumps({"architecture": "amd64", "os": "linux"}).encode()
        config_digest = hashlib.sha256(config_bytes).hexdigest()
        layer_bytes = b"fixture layer bytes"
        layer_digest = hashlib.sha256(layer_bytes).hexdigest()
        manifest_bytes = json.dumps(
            {
                "schemaVersion": 2,
                "config": {
                    "digest": f"sha256:{config_digest}",
                    "mediaType": "application/vnd.oci.image.config.v1+json",
                    "size": len(config_bytes),
                },
                "layers": [
                    {
                        "digest": f"sha256:{layer_digest}",
                        "mediaType": "application/vnd.oci.image.layer.v1.tar",
                        "size": len(layer_bytes),
                    }
                ],
            }
        ).encode()
        manifest_digest = hashlib.sha256(manifest_bytes).hexdigest()
        index_bytes = json.dumps(
            {
                "schemaVersion": 2,
                "manifests": [
                    {
                        "digest": f"sha256:{manifest_digest}",
                        "mediaType": "application/vnd.oci.image.manifest.v1+json",
                        "platform": {"architecture": "amd64", "os": "linux"},
                        "size": len(manifest_bytes),
                    }
                ],
            }
        ).encode()
        with tempfile.TemporaryDirectory() as temp_dir:
            archive_path = Path(temp_dir) / "candidate.oci.tar"
            with tarfile.open(archive_path, "w") as archive:
                for name, contents in (
                    ("index.json", index_bytes),
                    (f"blobs/sha256/{manifest_digest}", manifest_bytes),
                    (f"blobs/sha256/{config_digest}", config_bytes),
                    (f"blobs/sha256/{layer_digest}", layer_bytes),
                ):
                    info = tarfile.TarInfo(name)
                    info.size = len(contents)
                    archive.addfile(info, io.BytesIO(contents))

            report = module.inspect_archive(archive_path, "linux/amd64")
            self.assertEqual(report["manifest"], f"sha256:{manifest_digest}")
            self.assertEqual(report["configDigest"], f"sha256:{config_digest}")
            self.assertEqual(report["platform"], "linux/amd64")
            self.assertEqual(report["layerDigests"], [f"sha256:{layer_digest}"])
            self.assertTrue(report["archiveSha256"].startswith("sha256:"))
            with self.assertRaisesRegex(ValueError, "does not match"):
                module.inspect_archive(archive_path, "linux/arm64")

            corrupt_path = Path(temp_dir) / "corrupt.oci.tar"
            with tarfile.open(corrupt_path, "w") as archive:
                for name, contents in (
                    ("index.json", index_bytes),
                    (f"blobs/sha256/{manifest_digest}", manifest_bytes),
                    (f"blobs/sha256/{config_digest}", config_bytes),
                    (f"blobs/sha256/{layer_digest}", b"other layer content"),
                ):
                    info = tarfile.TarInfo(name)
                    info.size = len(contents)
                    archive.addfile(info, io.BytesIO(contents))
            with self.assertRaisesRegex(ValueError, "layer digest mismatch"):
                module.inspect_archive(corrupt_path, "linux/amd64")


if __name__ == "__main__":
    unittest.main()
