import contextlib
import hashlib
import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "deploy/bootstrap/install-rusty-fossil.sh"
MANIFEST = ROOT / "deploy/bootstrap/manifests/v1.0.9.json"
ARCHIVE = ROOT / "deploy/compose/releases/rusty-fossil-compose-v1.0.9.tar.gz"
source = SCRIPT.read_text().split("<<'PYTHON'\n", 1)[1].rsplit("\nPYTHON", 1)[0]
bootstrap = {"__name__": "bootstrap_test"}
exec(compile(source, str(SCRIPT), "exec"), bootstrap)


class BootstrapTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="rf-bootstrap-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.data = self.root / "data"
        self.credential = self.root / "credential"
        self.credential.write_text("synthetic-token")
        self.credential.chmod(0o600)
        self.manifest = json.loads(MANIFEST.read_text())
        self.sha = hashlib.sha256(MANIFEST.read_bytes()).hexdigest()
        self.args = [
            "bootstrap", "--version", "1.0.9", "--manifest-sha256", self.sha,
            "--manifest-file", str(MANIFEST), "--archive-file", str(ARCHIVE),
            "--data-dir", str(self.data), "--project-name", "rf-bootstrap-test",
            "--soyuz-endpoint", "https://example.invalid", "--worker-id", "fixture",
            "--credential-file", str(self.credential), "--allow-candidate",
        ]

    def invoke(self, mode, runner=None):
        with patch.object(sys, "argv", self.args + [mode]), \
             patch.dict(bootstrap, {"host_check": lambda project: {"PATH": os.environ["PATH"]},
                                    "project_exists": lambda env, project: False}), \
             patch("socket.socket") as sock, contextlib.redirect_stdout(io.StringIO()) as output:
            sock.return_value.__enter__.return_value.bind.return_value = None
            if runner is None:
                bootstrap["main"]()
            else:
                with patch("subprocess.run", side_effect=runner), \
                     patch.dict(bootstrap, {"verify_services": lambda env, project: None}):
                    bootstrap["main"]()
        return output.getvalue()

    def test_dry_run_verifies_real_archive_without_writes(self):
        output = self.invoke("--dry-run")
        self.assertIn("Dry-run passed", output)
        self.assertNotIn("synthetic-token", output)
        self.assertFalse(self.data.exists())

    def test_manifest_authentication_and_candidate_gate(self):
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            bootstrap["validate_manifest"](MANIFEST, "1.0.9", "0" * 64)
        self.args.remove("--allow-candidate")
        with self.assertRaisesRegex(ValueError, "unqualified"):
            self.invoke("--dry-run")
        self.assertFalse(self.data.exists())

    def test_worker_registry_requires_literal_dot(self):
        manifest = self.root / "manifest.json"
        changed = dict(self.manifest, piWorker=self.manifest["piWorker"].replace("docker.io", "dockerXio"))
        manifest.write_text(json.dumps(changed), encoding="utf-8")
        sha = hashlib.sha256(manifest.read_bytes()).hexdigest()
        with self.assertRaisesRegex(ValueError, "invalid worker pin"):
            bootstrap["validate_manifest"](manifest, "1.0.9", sha)

    def test_service_snapshot_rejects_malformed_restart_count(self):
        for count in ("", "oops", "-1"):
            def command(args, env=None):
                if args[1] == "ps":
                    return "a" * 64
                return "a" * 64 + "|true|" + count + "|rusty-fossil"
            with self.subTest(count=count), patch.dict(bootstrap, {"command": command}):
                with self.assertRaisesRegex(ValueError, "unexpected service container data"):
                    bootstrap["service_snapshot"]({}, "test")

    def test_service_snapshot_formats_docker_json_number_as_string(self):
        def command(args, env=None):
            if args[1] == "ps":
                return "a" * 64
            # Docker's template exposes RestartCount as json.Number. Formatting
            # it with %d produces %!d(json.Number=0), not a decimal count.
            count = "0" if '%s|%t|%s|%s' in args[3] else "%!d(json.Number=0)"
            return "a" * 64 + "|true|" + count + "|rusty-fossil"

        with patch.dict(bootstrap, {"command": command}):
            self.assertEqual(bootstrap["service_snapshot"]({}, "test"),
                             {"rusty-fossil": ("a" * 64, True, 0)})

    def test_install_metadata_is_private_even_with_permissive_umask(self):
        def run(args, **kwargs):
            if args[1] == "install":
                self.assertEqual((self.data / "install-pending.json").stat().st_mode & 0o777, 0o600)
                (self.data / "active-release").write_text(str(self.data / "bundles/v1.0.9"))
                (self.data / ".env").write_text("RUSTY_FOSSIL_HOST_PORT='8080'\n")
                (self.data / ".env").chmod(0o600)
            return subprocess.CompletedProcess(args, 0)
        previous = os.umask(0)
        try:
            self.invoke("--install", run)
        finally:
            os.umask(previous)
        self.assertEqual((self.data / "bootstrap-install.json").stat().st_mode & 0o777, 0o600)
        self.assertEqual((self.data / "bundles/v1.0.9/compose.yaml").stat().st_mode & 0o777, 0o600)

    def test_recovery_reads_journal_as_utf8(self):
        self.data.mkdir(mode=0o700)
        journal = self.data / "install-pending.json"
        journal.write_text(json.dumps({"version": "1.0.9", "manifestSha256": self.sha,
                                       "project": "rf-bootstrap-test"}), encoding="utf-8")
        original = Path.read_text
        def read(path, *args, **kwargs):
            if path == journal:
                self.assertEqual(kwargs.get("encoding"), "utf-8")
            return original(path, *args, **kwargs)
        with patch.object(Path, "read_text", read), patch.object(sys, "argv", self.args + ["--recover"]), \
             contextlib.redirect_stdout(io.StringIO()):
            bootstrap["main"]()

    def test_network_fetch_downloads_to_file_over_https(self):
        target = self.root / "download"
        def curl(args, **kwargs):
            self.assertEqual(args[0], "curl")
            self.assertEqual(args[args.index("--proto") + 1], "=https")
            self.assertEqual(args[args.index("--proto-redir") + 1], "=https")
            self.assertEqual(args[args.index("--output") + 1], str(target))
            self.assertEqual(args[-1], "https://example.invalid/asset")
            self.assertNotIn("shell", kwargs)
            target.write_bytes(b"verified later")
            return subprocess.CompletedProcess(args, 0)
        with patch("subprocess.run", side_effect=curl):
            bootstrap["fetch"]("https://example.invalid/asset", None, target, 100)
        self.assertEqual(target.read_bytes(), b"verified later")

    def test_local_fetch_rejects_symlinks_and_oversized_files(self):
        link = self.root / "link"
        link.symlink_to(MANIFEST)
        for source, limit in ((link, 10000), (MANIFEST, 1)):
            with self.subTest(source=source), self.assertRaisesRegex(ValueError, "regular file"):
                bootstrap["fetch"]("", source, self.root / "download", limit)

    def test_wrong_archive_and_lock_are_rejected(self):
        changed = dict(self.manifest, archiveSha256="0" * 64)
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            bootstrap["extract"](ARCHIVE, self.root, changed)
        changed = dict(self.manifest, stateFormat="rusty-fossil-sqlite-v9")
        with tempfile.TemporaryDirectory(dir=self.root) as directory:
            with self.assertRaisesRegex(ValueError, "authenticated manifest"):
                bootstrap["extract"](ARCHIVE, Path(directory), changed)

    def test_rejects_traversal_links_duplicates_and_missing_files(self):
        for kind in ("traversal", "link", "duplicate", "missing"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory(dir=self.root) as directory:
                directory = Path(directory)
                archive = directory / "bad.tar.gz"
                with tarfile.open(archive, "w:gz") as tar:
                    name = "v1.0.9/../outside" if kind == "traversal" else "v1.0.9/README.md"
                    item = tarfile.TarInfo(name)
                    if kind == "link":
                        item.type = tarfile.SYMTYPE
                        item.linkname = "/etc/passwd"
                    tar.addfile(item, io.BytesIO())
                    if kind == "duplicate":
                        tar.addfile(item, io.BytesIO())
                manifest = dict(self.manifest, archiveSha256=hashlib.sha256(archive.read_bytes()).hexdigest())
                with self.assertRaises(ValueError):
                    bootstrap["extract"](archive, directory, manifest)
                self.assertFalse((directory / "outside").exists())

    def test_bad_inputs_and_unsupported_host_do_not_write(self):
        self.credential.chmod(0o644)
        with self.assertRaisesRegex(ValueError, "0400 or 0600"):
            self.invoke("--dry-run")
        self.assertFalse(self.data.exists())
        with patch("platform.system", return_value="Darwin"):
            with self.assertRaisesRegex(ValueError, "Linux"):
                bootstrap["host_check"]("test")
        self.credential.chmod(0o600)
        with patch("shutil.which", return_value=None), patch("platform.system", return_value="Linux"), \
             patch("platform.machine", return_value="aarch64"):
            with self.assertRaisesRegex(ValueError, "Docker"):
                bootstrap["host_check"]("test")

    def test_engine_must_match_supervisor_resource_requirements(self):
        good = {"OSType": "linux", "Architecture": "aarch64", "MemoryLimit": True,
                "CpuCfsPeriod": True, "CpuCfsQuota": True, "PidsLimit": True,
                "SecurityOptions": ["name=seccomp,profile=builtin"]}
        bootstrap["validate_engine"](good, ("aarch64",))
        for changes in ({"Architecture": "x86_64"}, {"PidsLimit": False},
                        {"SecurityOptions": ["name=seccomp,profile=unconfined"]},
                        {"SecurityOptions": []}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                bootstrap["validate_engine"]({**good, **changes}, ("aarch64",))

    def test_services_must_be_running_without_restart_loops(self):
        good = {"rusty-fossil": ("controller-id", True, 0),
                "fossil-supervisord": ("supervisor-id", True, 0)}
        bootstrap["validate_services"](good, good)
        for changed in ({"rusty-fossil": good["rusty-fossil"]},
                        {**good, "fossil-supervisord": ("supervisor-id", False, 0)},
                        {**good, "fossil-supervisord": ("supervisor-id", True, 1)},
                        {**good, "fossil-supervisord": ("replacement-id", True, 0)}):
            with self.subTest(changed=changed), self.assertRaisesRegex(ValueError, "services"):
                bootstrap["validate_services"](good, changed)

    def test_existing_project_is_rejected_during_dry_run(self):
        with patch.object(sys, "argv", self.args + ["--dry-run"]), \
             patch.dict(bootstrap, {"host_check": lambda project: {},
                                    "project_exists": lambda env, project: True}):
            with self.assertRaisesRegex(ValueError, "Compose project already exists"):
                bootstrap["main"]()
        self.assertFalse(self.data.exists())

    def test_install_and_rerun_delegate_without_restart(self):
        calls = []
        def run(args, **kwargs):
            calls.append(args[1])
            if args[1] == "install":
                (self.data / "active-release").write_text(str(self.data / "bundles/v1.0.9"))
                (self.data / ".env").write_text("RUSTY_FOSSIL_HOST_PORT='8080'\n")
                (self.data / ".env").chmod(0o600)
            return subprocess.CompletedProcess(args, 0)
        self.invoke("--install", run)
        self.assertEqual(calls, ["preflight", "install", "status"])
        self.assertTrue((self.data / "bootstrap-install.json").is_file())
        self.assertFalse((self.data / "install-pending.json").exists())
        calls.clear()
        original = Path.read_text
        read_paths = set()
        def read(path, *args, **kwargs):
            if path.name in ("bootstrap-install.json", "active-release"):
                self.assertEqual(kwargs.get("encoding"), "utf-8")
                read_paths.add(path.name)
            return original(path, *args, **kwargs)
        with patch.object(Path, "read_text", read):
            self.invoke("--install", run)
        self.assertEqual(read_paths, {"bootstrap-install.json", "active-release"})
        self.assertEqual(calls, ["status"])
        (self.data / "bundles/v1.0.9/compose.yaml").write_text("tampered")
        with self.assertRaisesRegex(ValueError, "differs"):
            self.invoke("--install", run)

    def test_explicit_host_port_is_persisted_for_status_and_rerun(self):
        self.args.extend(["--host-port", "18080"])
        def run(args, **kwargs):
            if args[1] == "install":
                self.assertEqual(kwargs["env"]["RUSTY_FOSSIL_HOST_PORT"], "18080")
                (self.data / ".env").write_text("RUSTY_FOSSIL_HOST_PORT='8080'\n")
                (self.data / ".env").chmod(0o600)
                (self.data / "active-release").write_text(str(self.data / "bundles/v1.0.9"))
            return subprocess.CompletedProcess(args, 0)
        self.invoke("--install", run)
        self.assertEqual((self.data / ".env").read_text(), "RUSTY_FOSSIL_HOST_PORT='18080'\n")
        self.invoke("--install", run)
        self.args[-1] = "18081"
        with self.assertRaisesRegex(ValueError, "differs"):
            self.invoke("--install", run)

    def test_invalid_host_port_is_rejected(self):
        self.args.extend(["--host-port", "0"])
        with self.assertRaisesRegex(ValueError, "port"):
            self.invoke("--dry-run")

    def test_interruption_keeps_journal_and_blocks_retry(self):
        def run(args, **kwargs):
            if args[1] == "install":
                raise subprocess.CalledProcessError(1, args)
            return subprocess.CompletedProcess(args, 0)
        with self.assertRaises(subprocess.CalledProcessError):
            self.invoke("--install", run)
        self.assertTrue((self.data / "install-pending.json").is_file())
        with self.assertRaisesRegex(ValueError, "interrupted"):
            self.invoke("--install", run)
        with patch.object(sys, "argv", self.args + ["--recover"]), contextlib.redirect_stdout(io.StringIO()) as output:
            bootstrap["main"]()
        self.assertIn("No recovery actions", output.getvalue())

    def test_existing_data_or_project_is_never_overwritten(self):
        self.data.mkdir()
        self.data.chmod(0o700)
        (self.data / "existing").write_text("preserve")
        with self.assertRaisesRegex(ValueError, "not empty"):
            self.invoke("--install")
        self.assertEqual((self.data / "existing").read_text(), "preserve")

    def test_shell_entrypoint_rejects_bad_digest(self):
        args = [str(SCRIPT), "--version", "1.0.9", "--manifest-sha256", "0" * 64,
                "--manifest-file", str(MANIFEST), "--archive-file", str(ARCHIVE), "--dry-run"]
        result = subprocess.run(args, text=True, capture_output=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn("SHA-256", result.stderr)


if __name__ == "__main__":
    unittest.main()
