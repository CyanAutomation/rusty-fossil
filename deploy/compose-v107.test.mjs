import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const bundle = join(root, "deploy/compose/v1.0.7");
const archive = join(root, "deploy/compose/releases/rusty-fossil-compose-v1.0.7.tar.gz");
const lock = JSON.parse(readFileSync(join(bundle, "bundle.lock.json"), "utf8"));

test("v1.0.7 refuses an unavailable Docker socket before persisting host configuration", () => {
  const temp = mkdtempSync(join(tmpdir(), "rf-v107-socket-"));
  try {
    const token = join(temp, "soyuz-token");
    writeFileSync(token, "synthetic-test-token", { mode: 0o600 });
    for (const socket of [join(temp, "missing.sock"), token]) {
      const data = join(temp, socket === token ? "regular-file" : "missing");
      const result = spawnSync("bash", [
        join(bundle, "fossil-release.sh"), "install", "--data-dir", data,
        "--soyuz-endpoint", "https://example.invalid", "--worker-id", "fixture",
        "--credential-file", token,
      ], {
        encoding: "utf8",
        env: { ...process.env, HOME: temp, DOCKER_SOCKET_PATH: socket, DOCKER_BIN: join(temp, "no-docker") },
      });
      assert.notEqual(result.status, 0);
      assert.match(result.stderr, /Docker socket/i);
      assert.equal(existsSync(join(data, ".env")), false);
      assert.equal(existsSync(join(data, "state")), false);
      assert.equal(existsSync(join(temp, "secrets")), false);
    }
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});

test("v1.0.7 requires a resolvable non-root socket group", async (t) => {
  const temp = mkdtempSync("/tmp/rf-sock-");
  const socket = join(temp, "docker.sock");
  const server = createServer();
  try {
    try {
      await new Promise((resolve, reject) => {
        server.once("error", reject);
        server.listen(socket, resolve);
      });
    } catch (error) {
      if (["EPERM", "EACCES"].includes(error.code)) {
        t.skip("Unix socket creation is unavailable in this environment");
        return;
      }
      throw error;
    }
    const token = join(temp, "soyuz-token");
    writeFileSync(token, "synthetic-test-token", { mode: 0o600 });
    const bin = join(temp, "bin");
    mkdirSync(bin);
    writeFileSync(join(bin, "stat"), `#!/bin/bash
if [[ \"\${!#}\" == \"$TEST_SOCKET\" ]]; then
  [[ \"$TEST_SOCKET_GROUP\" != fail ]] || exit 1
  printf '%s\\n' \"$TEST_SOCKET_GROUP\"
else
  exec /usr/bin/stat \"$@\"
fi
`, { mode: 0o755 });
    for (const group of ["fail", "0", "1234"]) {
      const data = join(temp, `data-${group}`);
      const result = spawnSync("bash", [
        join(bundle, "fossil-release.sh"), "install", "--data-dir", data,
        "--soyuz-endpoint", "https://example.invalid", "--worker-id", "fixture",
        "--credential-file", token,
      ], {
        encoding: "utf8",
        env: { ...process.env, HOME: temp, PATH: `${bin}:${process.env.PATH}`, DOCKER_SOCKET_PATH: socket,
          DOCKER_BIN: join(temp, "no-docker"), TEST_SOCKET: socket, TEST_SOCKET_GROUP: group },
      });
      assert.notEqual(result.status, 0); // Docker is deliberately unavailable.
      if (group === "1234") {
        assert.match(readFileSync(join(data, ".env"), "utf8"), /DOCKER_GID='1234'/);
      } else {
        assert.match(result.stderr, /Docker socket group|Docker socket must have a non-root group/);
        assert.equal(existsSync(join(data, ".env")), false);
        assert.equal(existsSync(join(data, "state")), false);
      }
    }
  } finally {
    if (server.listening) await new Promise((resolve) => server.close(resolve));
    rmSync(temp, { recursive: true, force: true });
  }
});

function files(dir, prefix = "") {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const name = prefix ? `${prefix}/${entry.name}` : entry.name;
    return entry.isDirectory() ? files(join(dir, entry.name), name) : [name];
  }).sort();
}

test("v1.0.7 archive matches the versioned files and checksum", () => {
  const hash = createHash("sha256").update(readFileSync(archive)).digest("hex");
  assert.equal(readFileSync(`${archive}.sha256`, "utf8"), `${hash}  ${basename(archive)}\n`);
  const temp = mkdtempSync(join(tmpdir(), "rf-v107-archive-"));
  try {
    execFileSync("tar", ["-xzf", archive, "-C", temp]);
    const extracted = join(temp, "v1.0.7");
    assert.deepEqual(files(extracted), files(bundle));
    for (const name of files(bundle)) {
      assert.deepEqual(readFileSync(join(extracted, name)), readFileSync(join(bundle, name)));
      assert.equal(statSync(join(extracted, name)).mode & 0o777, statSync(join(bundle, name)).mode & 0o777);
    }
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});

test("v1.0.7 pins the published runtime and its trusted worker", () => {
  assert.equal(lock.bundleVersion, "1.0.7");
  assert.equal(readFileSync(join(bundle, "release.version"), "utf8").trim(), "1.0.7");
  const worker = readFileSync(join(root, "crates/fossil-storage/src/pi-worker-release-image.txt"), "utf8").trim();
  assert.match(worker, /^docker\.io\/cyanautomation\/rusty-fossil-pi-worker@sha256:[a-f0-9]{64}$/);
  assert.equal(lock.images.piWorker.reference, worker);
  assert.equal(lock.images.runtime.trustedPiWorkerReference, worker);
  assert.equal(readFileSync(join(bundle, "pi-worker-image"), "utf8").trim(), worker);
  for (const image of [lock.images.runtime, lock.images.piWorker]) {
    assert.match(image.reference, /@sha256:[a-f0-9]{64}$/);
    for (const platform of ["linux/amd64", "linux/arm64"]) {
      assert.match(image.platformDigests[platform], /^sha256:[a-f0-9]{64}$/);
    }
  }
  assert.equal(lock.releaseEvidence.runtimePublish.reference, lock.images.runtime.reference);
  assert.equal(lock.releaseEvidence.runtimePublish.arm64ChildDigest, lock.images.runtime.platformDigests["linux/arm64"]);
  assert.equal(lock.releaseEvidence.piWorkerPublish.arm64ChildDigest, lock.images.piWorker.platformDigests["linux/arm64"]);
});

test("v1.0.7 renders host CA and workspace paths and an isolated broker network", () => {
  const temp = mkdtempSync(join(tmpdir(), "rf-v107-compose-"));
  try {
    const workspace = join(temp, "workspaces");
    const ca = join(temp, "ca.pem");
    mkdirSync(workspace);
    writeFileSync(ca, "");
    const env = {
      ...process.env,
      RUSTY_FOSSIL_UID: "1000", RUSTY_FOSSIL_GID: "1000", DOCKER_GID: "999",
      RUSTY_FOSSIL_HOST_STATE_DIR: join(temp, "state"), RUSTY_FOSSIL_RUNTIME_DIR: join(temp, "run"),
      SOYUZ_API_ORIGIN: "https://example.invalid", SOYUZ_WORKER_ID: "fixture",
      SOYUZ_WORKER_API_TOKEN_HOST_FILE: join(temp, "soyuz-token"),
      FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE: join(temp, "ipc-token"),
      FOSSIL_GATEWAY_UID: "1000", FOSSIL_GATEWAY_GID: "1000",
      FOSSIL_GATEWAY_ENDPOINT: "https://example.invalid", FOSSIL_GATEWAY_MODEL: "fixture",
      FOSSIL_GATEWAY_HOST_STATE_DIR: join(temp, "gateway-state"),
      FOSSIL_GATEWAY_AUTH_TOKEN_HOST_FILE: join(temp, "gateway-token"),
      FOSSIL_GATEWAY_SIGNING_KEY_HOST_FILE: join(temp, "signing-key"),
      FOSSIL_GATEWAY_TLS_CERT_HOST_FILE: ca, FOSSIL_GATEWAY_TLS_KEY_HOST_FILE: join(temp, "tls-key"),
      FOSSIL_SUPERVISOR_WORKSPACES_HOST_DIR: workspace,
      FOSSIL_SUPERVISOR_PI_WORKER_NETWORK: "rf-v107-test-worker",
      FOSSIL_SUPERVISOR_EXECUTION_MODE: "disabled", FOSSIL_SUPERVISOR_IMAGE: "",
    };
    const config = JSON.parse(execFileSync("docker", [
      "compose", "--project-directory", bundle, "-p", "rf-v107-test", "--profile", "pi-pilot",
      "-f", join(bundle, "compose.yaml"), "-f", join(bundle, "compose.pi.yaml"),
      "config", "--format", "json",
    ], { env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }));
    const controller = config.services["rusty-fossil"];
    const supervisor = config.services["fossil-supervisord"];
    const broker = config.services["fossil-gateway-broker"];
    for (const service of [controller, supervisor, broker]) assert.equal(service.image, lock.images.runtime.reference);
    assert.equal(controller.environment.RUSTY_FOSSIL_QUEUE_INTAKE, "paused");
    assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_EXECUTION_MODE, "disabled");
    assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_PI_WORKSPACE_ROOT, workspace);
    assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_GATEWAY_CA_FILE, ca);
    for (const path of [workspace, ca]) {
      assert.ok(supervisor.volumes.some((v) => v.type === "bind" && v.source === path && v.target === path));
    }
    assert.ok(supervisor.volumes.some((v) => v.target === ca && v.read_only));
    assert.equal(controller.volumes.some((v) => v.target === "/var/run/docker.sock"), false);
    assert.equal(supervisor.volumes.filter((v) => v.target === "/var/run/docker.sock").length, 1);
    assert.equal(config.networks.pi_worker_internal.internal, true);
    assert.equal(config.networks.pi_worker_internal.driver_opts["com.docker.network.bridge.gateway_mode_ipv4"], "isolated");
    assert.equal(config.networks.pi_worker_internal.driver_opts["com.docker.network.bridge.gateway_mode_ipv6"], "isolated");
    assert.deepEqual(Object.keys(broker.networks).sort(), ["pi_worker_internal", "supervisor_egress"]);
    assert.equal(Object.hasOwn(controller.networks, "pi_worker_internal"), false);
    assert.equal(Object.hasOwn(supervisor.networks, "pi_worker_internal"), false);
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});
