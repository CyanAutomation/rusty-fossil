import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from test_bootstrap import ROOT, bootstrap


VERSION = "1.0.13"
BUNDLE = ROOT / "deploy/compose/v1.0.13"
ARCHIVE = ROOT / "deploy/compose/releases/rusty-fossil-compose-v1.0.13.tar.gz"
MANIFEST = ROOT / "deploy/bootstrap/manifests/v1.0.13.json"
RUNTIME = "cyanautomation/rusty-fossil@sha256:22a58021a2752de87588f24844793e3f01aa012feea393e9ac3837341ab0b3e6"
WORKER = "docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597"


def write_env(path, values):
    path.write_text("".join(f"{key}='{value}'\n" for key, value in values.items()), encoding="utf-8")
    path.chmod(0o600)


class CandidateV1013Tests(unittest.TestCase):
    def test_candidate_pins_current_runtime_and_its_exact_compatible_worker(self):
        lock = json.loads((BUNDLE / "bundle.lock.json").read_text(encoding="utf-8"))
        worker_pin = (ROOT / "crates/fossil-storage/src/pi-worker-release-image.txt").read_text().strip()
        self.assertEqual(lock["bundleVersion"], VERSION)
        self.assertEqual(lock["sourceCommit"], "4461d1d253c4aeaaec08988f80905d5881db64ac")
        self.assertEqual(lock["stateFormat"], "rusty-fossil-sqlite-v10")
        self.assertEqual(lock["images"]["runtime"]["reference"], RUNTIME)
        self.assertEqual(lock["images"]["runtime"]["trustedPiWorkerReference"], WORKER)
        self.assertEqual(lock["images"]["piWorker"]["reference"], WORKER)
        self.assertEqual(worker_pin, WORKER)
        self.assertEqual(lock["images"]["runtime"]["platformDigests"], {
            "linux/amd64": "sha256:6bae79725c16a2b32cd14672ef6b2f6a9558e0e9e0f9e58b370d6469853a896a",
            "linux/arm64": "sha256:52a69f59f0dbdb1d02e40d68241bff8d48add7e2f125f552873de27a4fc18f79",
        })
        self.assertEqual(lock["images"]["piWorker"]["platformDigests"], {
            "linux/amd64": "sha256:90d5f5c8203a858fdb256c26d61659d71362a07474039865b006ca4015c7b37f",
            "linux/arm64": "sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45",
        })
        self.assertEqual(lock["latestMainPiWorkerPublication"]["reference"],
                         "docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:c46bc66a28cd5ab63f00fe8b39cf6cc59fbe1b08013f2376d927f599bff4550e")
        self.assertEqual(lock["latestMainPiWorkerPublication"]["sourceCommit"],
                         "4461d1d253c4aeaaec08988f80905d5881db64ac")
        self.assertIn("not used", lock["latestMainPiWorkerPublication"]["note"])
        self.assertEqual(lock["execution"]["enabled"], False)
        self.assertEqual(lock["execution"]["queueIntake"], "paused")

    def test_qualification_candidate_requires_unique_project_name_with_clear_message(self):
        sha = hashlib.sha256(MANIFEST.read_bytes()).hexdigest()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            args = ["bootstrap", "--version", VERSION, "--manifest-sha256", sha,
                    "--manifest-file", str(MANIFEST), "--archive-file", str(ARCHIVE),
                    "--data-dir", str(root / "data"),
                    "--soyuz-endpoint", "https://soyuz.example.invalid", "--worker-id", "fixture-node",
                    "--transport", "managed-fleet", "--fleet-generation", "1",
                    "--dry-run", "--allow-candidate"]
            with patch.object(sys, "argv", args), redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(ValueError, "candidate qualification requires a unique Compose project name"):
                    bootstrap["main"]()

    def test_local_candidate_mode_rejects_nonlocal_candidate_manifest(self):
        result = subprocess.run(
            ["bash", str(BUNDLE / "fossil-release.sh"), "install", "--local-candidate", "--allow-candidate"],
            env={**os.environ, "HOME": "/tmp/rf-v1013-local-candidate-test"},
            text=True, capture_output=True, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--local-candidate requires releaseStatus candidate_local_arm64", result.stderr)

    def test_conformance_cpu_accounting_validates_worker_pid_before_proc_access(self):
        script = (ROOT / "qualification/fleet-conformance/run.sh").read_text(encoding="utf-8")
        self.assertIn('[[ "$worker_node_pid" =~ ^[1-9][0-9]*$ ]] ||', script)
        self.assertIn("refusing CPU accounting", script)

    def test_stock_pi_compose_has_host_side_ca_source_and_matching_broker_key_mount(self):
        pi = (BUNDLE / "compose.pi.yaml").read_text(encoding="utf-8")
        self.assertIn("FOSSIL_SUPERVISOR_GATEWAY_CA_FILE: ${FOSSIL_PI_HOST_ROOT", pi)
        self.assertIn("source: ${FOSSIL_PI_HOST_ROOT:?Set an isolated absolute Pi host root}/gateway-ca.pem", pi)
        self.assertIn("target: ${FOSSIL_PI_HOST_ROOT:?Set an isolated absolute Pi host root}/gateway-ca.pem", pi)
        self.assertIn("FOSSIL_GATEWAY_SIGNING_KEY_FILE: /run/secrets/fossil_gateway_broker_signing_key", pi)
        self.assertIn("- fossil_gateway_broker_signing_key", pi)
        self.assertIn("FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE: /run/secrets/fossil_supervisor_signing_key", pi)
        self.assertNotIn("target: /run/rusty-fossil/gateway-ca.pem", pi)

    def test_managed_fleet_compose_has_signed_transport_and_no_bearer_mount(self):
        managed = (BUNDLE / "compose.managed-fleet.yaml").read_text(encoding="utf-8")
        self.assertIn("RUSTY_FOSSIL_MANAGED_FLEET_ENABLED: \"true\"", managed)
        self.assertIn("SOYUZ_FLEET_IDENTITY_FILE:", managed)
        self.assertIn("SOYUZ_FLEET_GENERATION:", managed)
        self.assertNotIn("SOYUZ_WORKER_API_TOKEN_FILE", managed)
        self.assertNotIn("soyuz_worker_api_token", managed)
        self.assertIn("RUSTY_FOSSIL_QUEUE_INTAKE: paused", managed)
        self.assertIn("FOSSIL_SUPERVISOR_EXECUTION_MODE: disabled", managed)

    def test_compose_renders_component_specific_mounts_for_both_transports(self):
        if not shutil_which("docker"):
            self.skipTest("Docker Compose is unavailable")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            pi_root = root / "pi-host"
            pi_root.mkdir()
            key_dir = root / "secrets"
            key_dir.mkdir()
            for name in ("token", "ipc", "gateway-token", "broker-key", "supervisor-key", "tls-key"):
                key = key_dir / name
                key.write_text("fixture-secret", encoding="utf-8")
                key.chmod(0o600)
            ca = pi_root / "gateway-ca.pem"
            ca.write_text("fixture public certificate", encoding="utf-8")
            state = root / "state"
            runtime = root / "run"
            gateway_state = root / "gateway-state"
            for directory in (state, runtime, gateway_state):
                directory.mkdir(mode=0o700)
            (state / "fleet-identity").mkdir(mode=0o700)
            identity = state / "fleet-identity" / "agentlab-1.pk8"
            identity.write_text("fixture-key", encoding="utf-8")
            identity.chmod(0o600)
            common = {
                "RUSTY_FOSSIL_UID": "65532", "RUSTY_FOSSIL_GID": "65532", "DOCKER_GID": "999",
                "DOCKER_SOCKET_PATH": "/var/run/docker.sock", "RUSTY_FOSSIL_HOST_STATE_DIR": str(state),
                "RUSTY_FOSSIL_RUNTIME_DIR": str(runtime), "RUSTY_FOSSIL_HOST_PORT": "18080",
                "SOYUZ_API_ORIGIN": "https://soyuz.example.invalid", "SOYUZ_WORKER_ID": "agentlab",
                "SOYUZ_WORKER_API_TOKEN_HOST_FILE": str(key_dir / "token"),
                "FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE": str(key_dir / "ipc"),
                "FOSSIL_PI_HOST_ROOT": str(pi_root), "FOSSIL_GATEWAY_HOST_STATE_DIR": str(gateway_state),
                "FOSSIL_GATEWAY_ENDPOINT": "https://gateway.example.invalid/v1", "FOSSIL_GATEWAY_MODEL": "fixture",
                "FOSSIL_GATEWAY_AUTH_TOKEN_HOST_FILE": str(key_dir / "gateway-token"),
                "FOSSIL_GATEWAY_SIGNING_KEY_HOST_FILE": str(key_dir / "broker-key"),
                "FOSSIL_SUPERVISOR_SIGNING_KEY_HOST_FILE": str(key_dir / "supervisor-key"),
                "FOSSIL_GATEWAY_TLS_KEY_HOST_FILE": str(key_dir / "tls-key"),
                "FOSSIL_SUPERVISOR_PI_WORKER_NETWORK": "rf-fixture-worker",
                "SOYUZ_FLEET_GENERATION": "1",
                "FOSSIL_GATEWAY_UID": "65532", "FOSSIL_GATEWAY_GID": "65532",
                "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED": "true",
            }
            default_env = root / "default.env"
            write_env(default_env, {**common, "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED": "false"})
            default_render = json.loads(subprocess.check_output([
                "docker", "compose", "--project-name", "rf-fixture-default", "--project-directory", str(BUNDLE),
                "--env-file", str(default_env), "-f", str(BUNDLE / "compose.yaml"), "config", "--format", "json",
            ], cwd=ROOT, text=True))
            self.assertNotIn("fossil-gateway-broker", default_render["services"])
            self.assertEqual(default_render["services"]["rusty-fossil"]["environment"][
                "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED"], "false")
            self.assertEqual(default_render["services"]["rusty-fossil"]["environment"][
                "RUSTY_FOSSIL_QUEUE_INTAKE"], "paused")
            self.assertEqual(default_render["services"]["fossil-supervisord"]["environment"][
                "FOSSIL_SUPERVISOR_EXECUTION_MODE"], "disabled")
            for transport in ("direct", "managed"):
                env_file = root / f"{transport}.env"
                values = {**common, "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED": "false" if transport == "direct" else "true"}
                write_env(env_file, values)
                compose_file = "compose.yaml" if transport == "direct" else "compose.managed-fleet.yaml"
                args = ["docker", "compose", "--project-name", "rf-fixture", "--project-directory", str(BUNDLE),
                        "--env-file", str(env_file), "-f", str(BUNDLE / compose_file),
                        "-f", str(BUNDLE / "compose.pi.yaml"), "--profile", "pi-pilot", "config", "--format", "json"]
                rendered = json.loads(subprocess.check_output(args, cwd=ROOT, text=True))
                services = rendered["services"]
                supervisor = services["fossil-supervisord"]
                broker = services["fossil-gateway-broker"]
                host_ca = str(pi_root / "gateway-ca.pem")
                ca_mount = next(v for v in supervisor["volumes"] if v["target"] == host_ca)
                self.assertEqual(ca_mount["source"], host_ca)
                self.assertEqual(supervisor["environment"]["FOSSIL_SUPERVISOR_GATEWAY_CA_FILE"], host_ca)
                self.assertEqual(broker["environment"]["FOSSIL_GATEWAY_SIGNING_KEY_FILE"],
                                 "/run/secrets/fossil_gateway_broker_signing_key")
                broker_secret_names = [s["source"] for s in broker["secrets"]]
                self.assertEqual(set(broker_secret_names), {
                    "fossil_gateway_auth_token", "fossil_gateway_broker_signing_key",
                    "fossil_gateway_tls_certificate", "fossil_gateway_tls_private_key",
                })
                self.assertEqual(supervisor["environment"]["FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE"],
                                 "/run/secrets/fossil_supervisor_signing_key")
                self.assertIn("fossil_supervisor_signing_key", [s["source"] for s in supervisor["secrets"]])
                self.assertNotIn("fossil_supervisor_signing_key", [s["source"] for s in broker["secrets"]])
                self.assertEqual(rendered["secrets"]["fossil_gateway_tls_certificate"]["file"], host_ca)
                self.assertEqual(rendered["secrets"]["fossil_gateway_broker_signing_key"]["file"],
                                 str(key_dir / "broker-key"))
                self.assertEqual(rendered["secrets"]["fossil_supervisor_signing_key"]["file"],
                                 str(key_dir / "supervisor-key"))
                self.assertNotIn("/var/lib/rusty-fossil", " ".join(v["source"] for v in broker["volumes"]))
                self.assertEqual(supervisor["environment"]["FOSSIL_SUPERVISOR_EXECUTION_MODE"], "disabled")
                if transport == "managed":
                    self.assertEqual(services["rusty-fossil"]["environment"]["RUSTY_FOSSIL_MANAGED_FLEET_ENABLED"], "true")
                    self.assertNotIn("soyuz_worker_api_token", [s["source"] for s in services["rusty-fossil"]["secrets"]])
                    self.assertNotIn("SOYUZ_WORKER_API_TOKEN_FILE", services["rusty-fossil"]["environment"])
                    self.assertNotIn("SOYUZ_WORKER_API_TOKEN_FILE", supervisor["environment"])
                else:
                    self.assertEqual(services["rusty-fossil"]["environment"]["RUSTY_FOSSIL_MANAGED_FLEET_ENABLED"], "false")
                    self.assertEqual(services["rusty-fossil"]["environment"]["RUSTY_FOSSIL_QUEUE_INTAKE"], "paused")

    def test_bootstrap_managed_install_rerun_checks_without_reinstalling(self):
        sha = hashlib.sha256(MANIFEST.read_bytes()).hexdigest()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            data = root / "data"
            (data / "state").mkdir(mode=0o700, parents=True)
            data.chmod(0o700)
            identity_dir = data / "state" / "fleet-identity"
            identity_dir.mkdir(mode=0o700)
            identity = identity_dir / "fixture-node-1.pk8"
            identity.write_text("fixture-key", encoding="utf-8")
            identity.chmod(0o600)
            args = ["bootstrap", "--version", VERSION, "--manifest-sha256", sha,
                    "--manifest-file", str(MANIFEST), "--archive-file", str(ARCHIVE),
                    "--project-name", "rf-v1013-idempotence", "--data-dir", str(data),
                    "--soyuz-endpoint", "https://soyuz.example.invalid", "--worker-id", "fixture-node",
                    "--transport", "managed-fleet", "--fleet-generation", "1", "--install", "--allow-candidate"]
            calls = []

            def run(command, **kwargs):
                calls.append(command[1])
                if command[1] == "install":
                    (data / ".env").write_text("RUSTY_FOSSIL_HOST_PORT='8080'\n", encoding="utf-8")
                    (data / ".env").chmod(0o600)
                    (data / "active-release").write_text(str(data / "bundles" / ("v" + VERSION)) + "\n", encoding="utf-8")
                return subprocess.CompletedProcess(command, 0, stdout="", stderr="")

            services = {"rusty-fossil": ("controller-id", True, 0),
                        "fossil-supervisord": ("supervisor-id", True, 0)}
            with patch.object(sys, "argv", args), \
                 patch.dict(bootstrap, {"host_check": lambda project: {},
                                        "project_exists": lambda env, project: False,
                                        "local_candidate_check": lambda staged, env, manifest: None,
                                        "service_snapshot": lambda env, project: services}), \
                 patch("socket.socket"), patch("subprocess.run", side_effect=run), patch("time.sleep"), \
                 redirect_stdout(io.StringIO()):
                bootstrap["main"]()
            self.assertEqual(calls, ["preflight", "install", "status"])
            calls.clear()
            with patch.object(sys, "argv", args), \
                 patch.dict(bootstrap, {"host_check": lambda project: {},
                                        "project_exists": lambda env, project: False,
                                        "local_candidate_check": lambda staged, env, manifest: None,
                                        "service_snapshot": lambda env, project: services}), \
                 patch("socket.socket"), patch("subprocess.run", side_effect=run), patch("time.sleep"), \
                 redirect_stdout(io.StringIO()) as output:
                bootstrap["main"]()
            self.assertEqual(calls, ["status"])
            self.assertIn("without restarting services", output.getvalue())

    def test_rollback_accepts_v10_and_refuses_frozen_v8_bundle(self):
        script = BUNDLE / "fossil-release.sh"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            data = root / "data"
            state = data / "state"
            identity_dir = state / "fleet-identity"
            identity_dir.mkdir(mode=0o700, parents=True)
            state.chmod(0o700)
            identity = identity_dir / "fixture-node-1.pk8"
            identity.write_text("fixture-key", encoding="utf-8")
            identity.chmod(0o600)
            runtime = data / "run"
            runtime.mkdir(mode=0o700)
            ipc = root / "ipc-token"
            ipc.write_text("local-test-ipc", encoding="utf-8")
            ipc.chmod(0o400)
            env_file = data / ".env"
            write_env(env_file, {
                "RUSTY_FOSSIL_HOST_STATE_DIR": str(state), "RUSTY_FOSSIL_RUNTIME_DIR": str(runtime),
                "RUSTY_FOSSIL_TRANSPORT": "managed-fleet", "SOYUZ_API_ORIGIN": "https://soyuz.example.invalid",
                "SOYUZ_WORKER_ID": "fixture-node", "SOYUZ_FLEET_GENERATION": "1",
                "FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE": str(ipc),
            })
            log = root / "docker.log"
            docker = root / "docker"
            docker.write_text(
                "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$*\" >> \"$DOCKER_CALL_LOG\"\n"
                "if [ \"$1\" = compose ] && [ \"$2\" = version ]; then echo 'Docker Compose v2.40.3'; exit 0; fi\n"
                "if [ \"$1\" = info ]; then echo arm64; exit 0; fi\n"
                "if [ \"$1\" = image ]; then echo linux/arm64; exit 0; fi\nexit 0\n",
                encoding="utf-8")
            docker.chmod(0o755)
            env = {**os.environ, "HOME": str(root / "home"), "DOCKER_BIN": str(docker),
                   "DOCKER_CALL_LOG": str(log), "RUSTY_FOSSIL_COMPOSE_PROJECT_NAME": "rf-rollback-test"}
            (data / "active-release").write_text(str(BUNDLE) + "\n", encoding="utf-8")
            old = subprocess.run(["bash", str(script), "rollback", "--bundle",
                                  str(ROOT / "deploy/compose/v1.0.12"), "--data-dir", str(data)],
                                 env=env, text=True, capture_output=True)
            self.assertNotEqual(old.returncode, 0)
            self.assertIn("matching state-format", old.stderr)
            self.assertFalse(log.exists())
            safe = root / "v1.0.13-safe"
            shutil.copytree(BUNDLE, safe)
            (safe / "release.version").write_text("1.0.13-safe\n", encoding="utf-8")
            ok = subprocess.run(["bash", str(script), "rollback", "--bundle", str(safe), "--data-dir", str(data)],
                                env=env, text=True, capture_output=True)
            self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
            self.assertEqual((data / "active-release").read_text(encoding="utf-8").strip(), str(safe))
            self.assertIn("rollback bundle 1.0.13-safe", ok.stdout)

    def test_pi_preflight_rejects_missing_wrong_type_symlink_and_bad_secret_mode(self):
        script = BUNDLE / "fossil-release.sh"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            data = root / "data"
            data.mkdir(mode=0o700)
            secrets = root / "secrets"
            secrets.mkdir(mode=0o700)
            pi_root = root / "pi-host"
            pi_root.mkdir(mode=0o700)
            gateway_state = root / "gateway-state"
            gateway_state.mkdir(mode=0o700)
            files = {}
            for name in ("token", "ipc", "gateway-token", "broker-key", "supervisor-key", "tls-key"):
                path = secrets / name
                path.write_text("synthetic-fixture-token", encoding="utf-8")
                path.chmod(0o600)
                files[name] = path
            ca = pi_root / "gateway-ca.pem"
            ca.write_text("fixture certificate", encoding="utf-8")
            ca.chmod(0o644)
            docker = root / "docker"
            docker.write_text("#!/bin/sh\nif [ \"$1\" = compose ]; then exit 0; fi\nif [ \"$1\" = info ]; then echo arm64; exit 0; fi\nexit 1\n", encoding="utf-8")
            docker.chmod(0o755)
            values = {
                "SOYUZ_API_ORIGIN": "https://soyuz.example.invalid", "SOYUZ_WORKER_ID": "fixture-node",
                "SOYUZ_WORKER_API_TOKEN_HOST_FILE": str(files["token"]),
                "FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE": str(files["ipc"]),
                "RUSTY_FOSSIL_TRANSPORT": "direct-pull", "FOSSIL_PI_HOST_ROOT": str(pi_root),
                "FOSSIL_GATEWAY_HOST_STATE_DIR": str(gateway_state),
                "FOSSIL_GATEWAY_AUTH_TOKEN_HOST_FILE": str(files["gateway-token"]),
                "FOSSIL_GATEWAY_SIGNING_KEY_HOST_FILE": str(files["broker-key"]),
                "FOSSIL_SUPERVISOR_SIGNING_KEY_HOST_FILE": str(files["supervisor-key"]),
                "FOSSIL_GATEWAY_TLS_KEY_HOST_FILE": str(files["tls-key"]),
            }
            env_file = data / ".env"
            write_env(env_file, values)
            env = {**os.environ, "HOME": str(root / "home"), "DOCKER_BIN": str(docker)}
            result = subprocess.run(["bash", str(script), "preflight", "--data-dir", str(data), "--pi"],
                                    env=env, text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("Preflight passed", result.stdout)
            for path in files.values():
                path.chmod(0o400)
            result = subprocess.run(["bash", str(script), "preflight", "--data-dir", str(data), "--pi"],
                                    env=env, text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            for path in files.values():
                path.chmod(0o600)
            for kind in ("missing", "wrong-type", "symlink", "bad-mode"):
                target = files["broker-key"]
                original = target.read_bytes()
                original_mode = target.stat().st_mode & 0o777
                if kind == "missing":
                    target.unlink()
                elif kind == "wrong-type":
                    target.unlink()
                    target.mkdir()
                elif kind == "symlink":
                    replacement = secrets / "broker-key-real"
                    target.rename(replacement)
                    target.symlink_to(replacement)
                else:
                    target.chmod(0o644)
                result = subprocess.run(["bash", str(script), "preflight", "--data-dir", str(data), "--pi"],
                                        env=env, text=True, capture_output=True)
                self.assertNotEqual(result.returncode, 0, kind)
                if kind == "bad-mode":
                    self.assertIn("0400 or 0600", result.stdout + result.stderr)
                if target.is_dir():
                    target.rmdir()
                else:
                    target.unlink(missing_ok=True)
                target.write_bytes(original)
                target.chmod(original_mode)

            for kind in ("missing", "wrong-type", "symlink"):
                target = ca
                original = target.read_bytes()
                if kind == "missing":
                    target.unlink()
                elif kind == "wrong-type":
                    target.unlink()
                    target.mkdir()
                else:
                    replacement = pi_root / "gateway-ca-real.pem"
                    target.rename(replacement)
                    target.symlink_to(replacement)
                result = subprocess.run(["bash", str(script), "preflight", "--data-dir", str(data), "--pi"],
                                        env=env, text=True, capture_output=True)
                self.assertNotEqual(result.returncode, 0, f"gateway CA {kind}")
                self.assertIn("FOSSIL_GATEWAY_CA_HOST_FILE", result.stdout + result.stderr)
                if target.is_dir():
                    target.rmdir()
                else:
                    target.unlink(missing_ok=True)
                target.write_bytes(original)
                target.chmod(0o644)

    def test_managed_preflight_rejects_every_bearer_or_queue_credential_reference(self):
        script = BUNDLE / "fossil-release.sh"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            data = root / "data"
            state = data / "state"
            identity_dir = state / "fleet-identity"
            identity_dir.mkdir(mode=0o700, parents=True)
            state.chmod(0o700)
            identity = identity_dir / "fixture-node-1.pk8"
            identity.write_text("fixture-key", encoding="utf-8")
            identity.chmod(0o600)
            ipc = root / "ipc-token"
            ipc.write_text("local-test-ipc", encoding="utf-8")
            ipc.chmod(0o400)
            env_file = data / ".env"
            docker = root / "docker"
            docker.write_text(
                "#!/bin/sh\nif [ \"$1\" = compose ]; then echo 'Docker Compose v2.40.3'; exit 0; fi\n"
                "if [ \"$1\" = info ]; then echo arm64; exit 0; fi\nexit 1\n", encoding="utf-8")
            docker.chmod(0o755)
            base = {
                "RUSTY_FOSSIL_HOST_STATE_DIR": str(state),
                "RUSTY_FOSSIL_RUNTIME_DIR": str(data / "run"),
                "RUSTY_FOSSIL_TRANSPORT": "managed-fleet",
                "SOYUZ_API_ORIGIN": "https://soyuz.example.invalid",
                "SOYUZ_WORKER_ID": "fixture-node", "SOYUZ_FLEET_GENERATION": "1",
                "FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE": str(ipc),
            }
            env = {**os.environ, "HOME": str(root / "home"), "DOCKER_BIN": str(docker)}
            write_env(env_file, base)
            good = subprocess.run(["bash", str(script), "preflight", "--data-dir", str(data)],
                                  env=env, text=True, capture_output=True)
            self.assertEqual(good.returncode, 0, good.stdout + good.stderr)
            for setting in ("SOYUZ_WORKER_API_TOKEN_HOST_FILE", "CLOUDFLARE_QUEUE_TOKEN_HOST_FILE",
                            "SOYUZ_WORKER_API_TOKEN_FILE", "CLOUDFLARE_QUEUE_TOKEN_FILE"):
                write_env(env_file, {**base, setting: str(ipc)})
                result = subprocess.run(["bash", str(script), "preflight", "--data-dir", str(data)],
                                        env=env, text=True, capture_output=True)
                self.assertNotEqual(result.returncode, 0, setting)
                self.assertIn("bearer and Queue credential settings are forbidden", result.stdout)

    def test_actual_bootstrap_entrypoint_accepts_managed_dry_run_without_bearer_file(self):
        manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
        sha = hashlib.sha256(MANIFEST.read_bytes()).hexdigest()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            data = root / "data"
            identity_dir = data / "state" / "fleet-identity"
            data.mkdir(mode=0o700)
            (data / "state").mkdir(mode=0o700)
            identity_dir.mkdir(mode=0o700)
            identity = identity_dir / "fixture-node-1.pk8"
            identity.write_text("fixture-key", encoding="utf-8")
            identity.chmod(0o600)
            args = ["bootstrap", "--version", VERSION, "--manifest-sha256", sha,
                    "--manifest-file", str(MANIFEST), "--archive-file", str(ARCHIVE),
                    "--project-name", "rf-v1013-test", "--data-dir", str(data),
                    "--soyuz-endpoint", "https://soyuz.example.invalid", "--worker-id", "fixture-node",
                    "--transport", "managed-fleet", "--fleet-generation", "1", "--dry-run", "--allow-candidate"]
            with patch.object(sys, "argv", args), \
                 patch.dict(bootstrap, {"host_check": lambda project: {},
                                        "project_exists": lambda env, project: False,
                                        "local_candidate_check": lambda staged, env, manifest: None}), \
                 patch("socket.socket"), redirect_stdout(io.StringIO()) as output:
                bootstrap["main"]()
            self.assertIn("Dry-run passed", output.getvalue())
            self.assertNotIn("credential file", output.getvalue())
            self.assertEqual(identity.read_text(encoding="utf-8"), "fixture-key")
            self.assertFalse((data / "bootstrap-install.json").exists())

    def test_authenticated_archive_matches_candidate_package(self):
        manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
        self.assertEqual(manifest["runtime"], RUNTIME)
        self.assertEqual(manifest["piWorker"], WORKER)
        digest = hashlib.sha256(ARCHIVE.read_bytes()).hexdigest()
        self.assertEqual(manifest["archiveSha256"], digest)
        self.assertEqual((ARCHIVE.with_name(ARCHIVE.name + ".sha256")).read_text(encoding="utf-8"),
                         f"{digest}  {ARCHIVE.name}\n")
        with tempfile.TemporaryDirectory() as temporary:
            extracted = bootstrap["extract"](ARCHIVE, Path(temporary), manifest)
            self.assertEqual({path.name for path in extracted.iterdir()}, {path.name for path in BUNDLE.iterdir()})
            for path in BUNDLE.iterdir():
                self.assertEqual((extracted / path.name).read_bytes(), path.read_bytes())


def shutil_which(command):
    from shutil import which
    return which(command)


if __name__ == "__main__":
    unittest.main()
