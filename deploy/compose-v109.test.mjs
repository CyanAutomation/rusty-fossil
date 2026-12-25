import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

const bundle = "deploy/compose/v1.0.9";
const archive = "deploy/compose/releases/rusty-fossil-compose-v1.0.9.tar.gz";
const read = (path) => readFileSync(path, "utf8");

test("v1.0.9 binds the reviewed runtime to its embedded worker", () => {
  const lock = JSON.parse(read(`${bundle}/bundle.lock.json`));
  const worker = read("crates/fossil-storage/src/pi-worker-release-image.txt").trim();
  assert.equal(lock.sourceCommit, "ecd1727a5b4da2da6c13e0932fc306a4092f829a");
  assert.equal(lock.images.runtime.reference, "cyanautomation/rusty-fossil@sha256:4138da3069526e060a8830e979f335005950671ccdaa01a07b1db0462ef4384e");
  assert.equal(lock.images.runtime.platformDigests["linux/arm64"], "sha256:99aa8ccf38b307a50ce2d6d2479da99af8a633e5afdea41420410eda61edce30");
  assert.equal(lock.images.piWorker.reference, worker);
  assert.equal(lock.images.runtime.trustedPiWorkerReference, worker);
  assert.equal(read(`${bundle}/pi-worker-image`).trim(), worker);
  assert.equal(lock.images.piWorker.platformDigests["linux/arm64"], "sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45");
  assert.equal(lock.execution.queueIntake, "paused");
  assert.equal(lock.execution.supervisorMode, "disabled");
  assert.equal(lock.rollbackBundle.version, "1.0.7");
});

test("CI syntax-checks the v1.0.9 release helper", () => {
  const workflow = read(".github/workflows/ci.yml");
  assert.match(workflow, /^\s*bash -n deploy\/compose\/v1\.0\.9\/fossil-release\.sh$/m);
});

test("candidate documentation links the publication for the pinned worker", () => {
  const lock = JSON.parse(read(`${bundle}/bundle.lock.json`));
  const doc = read("docs/RELEASE-1.0.9-CANDIDATE.md");
  assert.ok(doc.includes(`[pinned worker publication](${lock.images.piWorker.workflowRun})`));
});

test("Pi supervisor uses fixed dedicated paths that also exist on the Docker host", () => {
  const compose = read(`${bundle}/compose.pi.yaml`);
  const supervisor = compose.split("\n  fossil-supervisord:\n")[1]?.split("\nsecrets:\n")[0];
  assert.ok(supervisor);
  for (const path of ["/srv/rusty-fossil-pi/workspaces", "/srv/rusty-fossil-pi/gateway-ca.pem"]) {
    assert.ok(supervisor.includes(`source: ${path}\n`));
    assert.ok(supervisor.includes(`target: ${path}\n`));
  }
  assert.ok(supervisor.includes("FOSSIL_SUPERVISOR_PI_WORKSPACE_ROOT: /srv/rusty-fossil-pi/workspaces\n"));
  assert.ok(supervisor.includes("FOSSIL_SUPERVISOR_GATEWAY_CA_FILE: /srv/rusty-fossil-pi/gateway-ca.pem\n"));
  assert.match(compose, /fossil_gateway_tls_certificate:\n    file: \/srv\/rusty-fossil-pi\/gateway-ca\.pem\n/);
  assert.doesNotMatch(supervisor, /target: \$\{/);
});

test("rendered Pi overlay ignores unsafe host-path overrides and stays disabled", () => {
  const env = {
    ...process.env,
    RUSTY_FOSSIL_UID: "1000", RUSTY_FOSSIL_GID: "1000", DOCKER_GID: "999",
    RUSTY_FOSSIL_HOST_STATE_DIR: "/tmp/rf-state", RUSTY_FOSSIL_RUNTIME_DIR: "/tmp/rf-run",
    SOYUZ_API_ORIGIN: "https://example.invalid", SOYUZ_WORKER_ID: "fixture",
    SOYUZ_WORKER_API_TOKEN_HOST_FILE: "/tmp/soyuz-token",
    FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE: "/tmp/ipc-token",
    FOSSIL_GATEWAY_UID: "1000", FOSSIL_GATEWAY_GID: "1000",
    FOSSIL_GATEWAY_ENDPOINT: "https://example.invalid", FOSSIL_GATEWAY_MODEL: "fixture",
    FOSSIL_GATEWAY_HOST_STATE_DIR: "/tmp/gateway-state",
    FOSSIL_GATEWAY_AUTH_TOKEN_HOST_FILE: "/tmp/gateway-token",
    FOSSIL_GATEWAY_SIGNING_KEY_HOST_FILE: "/tmp/signing-key",
    FOSSIL_GATEWAY_TLS_KEY_HOST_FILE: "/tmp/tls-key",
    FOSSIL_SUPERVISOR_WORKSPACES_HOST_DIR: "/etc",
    FOSSIL_GATEWAY_TLS_CERT_HOST_FILE: "/proc",
    FOSSIL_SUPERVISOR_EXECUTION_MODE: "disabled", FOSSIL_SUPERVISOR_IMAGE: "",
  };
  const config = JSON.parse(execFileSync("docker", [
    "compose", "--project-directory", bundle, "-p", "rf-v109-test", "--profile", "pi-pilot",
    "-f", `${bundle}/compose.yaml`, "-f", `${bundle}/compose.pi.yaml`, "config", "--format", "json",
  ], { env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }));
  const supervisor = config.services["fossil-supervisord"];
  assert.equal(config.services["rusty-fossil"].environment.RUSTY_FOSSIL_QUEUE_INTAKE, "paused");
  assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_EXECUTION_MODE, "disabled");
  assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_PI_WORKSPACE_ROOT, "/srv/rusty-fossil-pi/workspaces");
  assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_GATEWAY_CA_FILE, "/srv/rusty-fossil-pi/gateway-ca.pem");
  for (const path of ["/srv/rusty-fossil-pi/workspaces", "/srv/rusty-fossil-pi/gateway-ca.pem"]) {
    assert.ok(supervisor.volumes.some((volume) => volume.type === "bind" && volume.source === path && volume.target === path));
  }
  assert.ok(supervisor.volumes.some((volume) => volume.target === "/srv/rusty-fossil-pi/gateway-ca.pem" && volume.read_only));
});

test("v1.0.9 archive matches the reviewed files and modes", () => {
  const hash = createHash("sha256").update(readFileSync(archive)).digest("hex");
  assert.equal(read(`${archive}.sha256`), `${hash}  rusty-fossil-compose-v1.0.9.tar.gz\n`);
  const temp = mkdtempSync(join(tmpdir(), "rf-v109-"));
  try {
    execFileSync("tar", ["-xzf", archive, "-C", temp]);
    const files = readdirSync(bundle).sort();
    assert.deepEqual(readdirSync(join(temp, "v1.0.9")).sort(), files);
    for (const file of files) {
      assert.deepEqual(readFileSync(join(temp, "v1.0.9", file)), readFileSync(join(bundle, file)));
      assert.equal(statSync(join(temp, "v1.0.9", file)).mode & 0o777, statSync(join(bundle, file)).mode & 0o777);
    }
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});

test("release helper rejects an insecure credential before Docker or host writes", () => {
  const temp = mkdtempSync(join(tmpdir(), "rf-v109-helper-"));
  try {
    const credential = join(temp, "credential");
    const docker = join(temp, "docker");
    writeFileSync(credential, "synthetic-token", { mode: 0o644 });
    chmodSync(credential, 0o644);
    writeFileSync(docker, "#!/bin/sh\nexit 99\n", { mode: 0o755 });
    const result = spawnSync("bash", [`${bundle}/fossil-release.sh`, "install", "--soyuz-endpoint", "https://soyuz.example.test", "--worker-id", "test-worker", "--credential-file", credential], {
      encoding: "utf8", env: { ...process.env, HOME: temp, DOCKER_BIN: docker, RUSTY_FOSSIL_RELEASE_DATA_DIR: join(temp, "data") },
    });
    assert.notEqual(result.status, 0);
    assert.match(result.stderr + result.stdout, /permissions must be 0400 or 0600/);
    assert.doesNotMatch(result.stderr + result.stdout, /synthetic-token/);
    assert.deepEqual(readdirSync(temp).sort(), ["credential", "docker"]);
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});
