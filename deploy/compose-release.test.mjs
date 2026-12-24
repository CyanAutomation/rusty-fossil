import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync, spawnSync } from "node:child_process";
import {
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

const repositoryRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const bundleDirectory = join(repositoryRoot, "deploy/compose/v1.0.6");
const bundleArchive = join(repositoryRoot, "deploy/compose/releases/rusty-fossil-compose-v1.0.6.tar.gz");
const bundleArchiveChecksum = `${bundleArchive}.sha256`;
const releaseScript = join(bundleDirectory, "fossil-release.sh");

function relativeFiles(root, prefix = "") {
  return readdirSync(root, { withFileTypes: true }).flatMap((entry) => {
    const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (entry.isDirectory()) return relativeFiles(join(root, entry.name), relative);
    return [relative];
  }).sort();
}

function fixture() {
  const root = mkdtempSync(join(tmpdir(), "rusty-fossil-release-"));
  const home = join(root, "home");
  const bin = join(root, "bin");
  const log = join(root, "docker-calls.log");
  mkdirSync(home, { recursive: true });
  mkdirSync(bin, { recursive: true });

  const docker = join(bin, "docker");
  writeFileSync(
    docker,
    `#!/bin/sh
set -eu
printf '%s\\n' "$*" >> "$DOCKER_CALL_LOG"
case "$1:$2" in
  compose:version) printf 'Docker Compose version v2.35.1\\n' ;;
  info:--format) printf 'arm64\\n' ;;
  pull:--platform) exit 0 ;;
  image:inspect) printf 'linux/arm64\\n' ;;
  compose:*) exit 0 ;;
  *) exit 64 ;;
esac
`,
    { mode: 0o755 },
  );
  chmodSync(docker, 0o755);

  const curl = join(bin, "curl");
  writeFileSync(
    curl,
    `#!/bin/sh
set -eu
case "$*" in
  */health*) printf '{"status":"ok"}\\n' ;;
  */ready*) printf '{"status":"ready","executionReady":false}\\n' ;;
  *) exit 22 ;;
esac
`,
    { mode: 0o755 },
  );
  chmodSync(curl, 0o755);

  const credential = join(root, "soyuz-token");
  writeFileSync(credential, "test-soyuz-credential-0123456789\n", { mode: 0o400 });
  chmodSync(credential, 0o400);

  const env = {
    ...process.env,
    HOME: home,
    PATH: `${bin}:${process.env.PATH}`,
    DOCKER_CALL_LOG: log,
    RUSTY_FOSSIL_RELEASE_DATA_DIR: join(home, ".local/share/rusty-fossil"),
  };

  return {
    root,
    home,
    dataDirectory: env.RUSTY_FOSSIL_RELEASE_DATA_DIR,
    credential,
    log,
    env,
    cleanup: () => rmSync(root, { recursive: true, force: true }),
  };
}

function runRelease(f, ...args) {
  return spawnSync("bash", [releaseScript, ...args], {
    cwd: bundleDirectory,
    env: f.env,
    encoding: "utf8",
  });
}

function readEnv(file, key) {
  const line = readFileSync(file, "utf8")
    .split(/\r?\n/)
    .find((entry) => entry.startsWith(`${key}=`));
  assert.ok(line, `expected ${key} in ${file}`);
  let value = line.slice(key.length + 1);
  if (value.startsWith("'") && value.endsWith("'")) value = value.slice(1, -1).replaceAll("\\'", "'");
  return value;
}

const unusableSoyuzTokenFiles = [
  ["empty token", Buffer.alloc(0)],
  ["whitespace-only token", Buffer.from(" \t\r\n")],
  ["token with internal ASCII whitespace", Buffer.from("never-print-this-soyuz-token value")],
  ["token with internal Unicode whitespace", Buffer.from("never-print-this-soyuz-token\u00a0value")],
  ["token exceeding the runtime byte limit", Buffer.from(`never-print-this-soyuz-token${"x".repeat(4097 - "never-print-this-soyuz-token".length)}`)],
  ["invalid UTF-8 token", Buffer.concat([Buffer.from("never-print-this-soyuz-token"), Buffer.from([0xff])])],
];

test("read-only preflight reports every missing Soyuz input without writing", () => {
  const f = fixture();
  try {
    const result = runRelease(f, "preflight");
    assert.notEqual(result.status, 0);
    assert.match(result.stdout, /SOYUZ_API_ORIGIN/);
    assert.match(result.stdout, /SOYUZ_WORKER_ID/);
    assert.match(result.stdout, /SOYUZ_WORKER_API_TOKEN_HOST_FILE/);
    assert.equal(existsSync(f.dataDirectory), false, "preflight must not create install state");
    assert.equal(existsSync(join(f.home, "secrets")), false, "preflight must not create secrets");
    const calls = existsSync(f.log) ? readFileSync(f.log, "utf8") : "";
    assert.doesNotMatch(calls, /pull| up |restart|down|prune/, "preflight must be read-only");
  } finally {
    f.cleanup();
  }
});

for (const [description, contents] of unusableSoyuzTokenFiles) {
  test(`preflight rejects ${description} without exposing it or starting containers`, () => {
    const f = fixture();
    try {
      const install = runRelease(
        f,
        "install",
        "--soyuz-endpoint",
        "https://soyuz.example.test",
        "--worker-id",
        "test-worker-1",
        "--credential-file",
        f.credential,
      );
      assert.equal(install.status, 0, install.stderr || install.stdout);

      chmodSync(f.credential, 0o600);
      writeFileSync(f.credential, contents);
      chmodSync(f.credential, 0o400);
      const envFile = join(f.dataDirectory, ".env");
      const envBefore = readFileSync(envFile, "utf8");
      const ipcFile = join(f.home, "secrets/fossil_supervisor_ipc_token");
      const ipcBefore = readFileSync(ipcFile);
      writeFileSync(f.log, "");

      const result = runRelease(f, "preflight");
      const output = `${result.stdout}${result.stderr}`;
      assert.equal(result.status, 2, output);
      assert.match(output, /INVALID SOYUZ_WORKER_API_TOKEN_HOST_FILE/);
      assert.doesNotMatch(output, /never-print-this-soyuz-token/);
      assert.equal(readFileSync(envFile, "utf8"), envBefore);
      assert.deepEqual(readFileSync(ipcFile), ipcBefore);
      const calls = readFileSync(f.log, "utf8");
      assert.doesNotMatch(calls, /compose .*\b(pull|up|restart|down)\b/);
    } finally {
      f.cleanup();
    }
  });

  test(`fresh install rejects ${description} before writing host state or starting containers`, () => {
    const f = fixture();
    try {
      chmodSync(f.credential, 0o600);
      writeFileSync(f.credential, contents);
      chmodSync(f.credential, 0o400);

      const result = runRelease(
        f,
        "install",
        "--soyuz-endpoint",
        "https://soyuz.example.test",
        "--worker-id",
        "test-worker-1",
        "--credential-file",
        f.credential,
      );
      const output = `${result.stdout}${result.stderr}`;
      assert.notEqual(result.status, 0, output);
      assert.match(output, /SOYUZ_WORKER_API_TOKEN_HOST_FILE/);
      assert.doesNotMatch(output, /never-print-this-soyuz-token/);
      assert.equal(existsSync(f.dataDirectory), false);
      assert.equal(existsSync(join(f.home, "secrets")), false);
      assert.equal(existsSync(f.log), false, "invalid credentials must be rejected before Docker is called");
    } finally {
      f.cleanup();
    }
  });
}

test("install accepts valid UTF-8 tokens with only runtime-trimmable edge whitespace", () => {
  const f = fixture();
  try {
    const token = "\u00a0valid-soyuz-token\u2003";
    chmodSync(f.credential, 0o600);
    writeFileSync(f.credential, token);
    chmodSync(f.credential, 0o400);

    const result = runRelease(
      f,
      "install",
      "--soyuz-endpoint",
      "https://soyuz.example.test",
      "--worker-id",
      "test-worker-1",
      "--credential-file",
      f.credential,
    );
    assert.equal(result.status, 0, result.stderr || result.stdout);
    assert.doesNotMatch(`${result.stdout}${result.stderr}`, /valid-soyuz-token/);
  } finally {
    f.cleanup();
  }
});

test("install accepts a token file at the runtime's 4096-byte limit", () => {
  const f = fixture();
  try {
    const token = `${"x".repeat(4095)}\n`;
    assert.equal(Buffer.byteLength(token), 4096);
    chmodSync(f.credential, 0o600);
    writeFileSync(f.credential, token);
    chmodSync(f.credential, 0o400);

    const result = runRelease(
      f,
      "install",
      "--soyuz-endpoint",
      "https://soyuz.example.test",
      "--worker-id",
      "test-worker-1",
      "--credential-file",
      f.credential,
    );
    assert.equal(result.status, 0, result.stderr || result.stdout);
    assert.doesNotMatch(`${result.stdout}${result.stderr}`, /x{80}/);
  } finally {
    f.cleanup();
  }
});

test("bundle Compose pins both images, pauses Queue, disables execution, and confines Docker access", () => {
  const f = fixture();
  try {
    const ipc = join(f.root, "ipc-token");
    const state = join(f.root, "state");
    const runtime = join(f.root, "run");
    const envFile = join(f.root, "compose.env");
    writeFileSync(ipc, "test-ipc-token-012345678901234567890123456789\n", { mode: 0o400 });
    mkdirSync(state);
    mkdirSync(runtime);
    writeFileSync(
      envFile,
      [
        "RUSTY_FOSSIL_UID=64001",
        "RUSTY_FOSSIL_GID=64001",
        "DOCKER_GID=64003",
        `RUSTY_FOSSIL_HOST_STATE_DIR=${state}`,
        `RUSTY_FOSSIL_RUNTIME_DIR=${runtime}`,
        `DOCKER_SOCKET_PATH=${join(f.root, "docker.sock")}`,
        "RUSTY_FOSSIL_HOST_PORT=8080",
        "SOYUZ_API_ORIGIN=https://soyuz.example.test",
        "SOYUZ_WORKER_ID=compose-test-worker",
        `SOYUZ_WORKER_API_TOKEN_HOST_FILE=${f.credential}`,
        `FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE=${ipc}`,
      ].join("\n") + "\n",
    );

    // Use real Compose to validate the rendered model; the fixture's docker stub only drives helper lifecycle calls.
    const rendered = execFileSync(
      "docker",
      [
        "compose",
        "--project-directory",
        bundleDirectory,
        "--env-file",
        envFile,
        "-f",
        join(bundleDirectory, "compose.yaml"),
        "config",
        "--format",
        "json",
      ],
      { cwd: bundleDirectory, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
    );
    const config = JSON.parse(rendered);
    const controller = config.services["rusty-fossil"];
    const supervisor = config.services["fossil-supervisord"];
    assert.equal(controller.image, supervisor.image);
    assert.match(controller.image, /^cyanautomation\/rusty-fossil@sha256:[a-f0-9]{64}$/);
    assert.equal(controller.build, undefined);
    assert.equal(supervisor.build, undefined);
    assert.deepEqual(controller.tmpfs, ["/tmp:rw,noexec,nosuid,nodev,size=16m"]);
    assert.deepEqual(supervisor.tmpfs, ["/tmp:rw,noexec,nosuid,nodev,size=16m"]);
    assert.equal(controller.environment.RUSTY_FOSSIL_QUEUE_INTAKE, "paused");
    assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_EXECUTION_MODE, "disabled");
    assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_IMAGE, "");
    assert.equal(controller.volumes.some((volume) => volume.target === "/var/run/docker.sock"), false);
    assert.equal(supervisor.volumes.filter((volume) => volume.target === "/var/run/docker.sock").length, 1);
    assert.equal(controller.environment.SENKU_CLIENT_TOKEN_FILE, undefined);
    assert.equal(controller.environment.CLOUDFLARE_QUEUE_TOKEN_FILE, undefined);
    assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_SCENARIO, undefined);

    const lock = JSON.parse(readFileSync(join(bundleDirectory, "bundle.lock.json"), "utf8"));
    assert.equal(controller.image, lock.images.runtime.reference);
    const releaseVersion = readFileSync(join(bundleDirectory, "release.version"), "utf8").trim();
    assert.equal(lock.bundleVersion, releaseVersion, "the bundle lock must identify the exact release version");
    assert.match(lock.images.piWorker.reference, /^docker\.io\/cyanautomation\/rusty-fossil-pi-worker@sha256:[a-f0-9]{64}$/);
    assert.deepEqual(lock.images.piWorker.platforms, ["linux/amd64", "linux/arm64"]);
    assert.equal(lock.execution.enabled, false);
    assert.equal(lock.execution.piWorkerPulledAtInstall, true);
    assert.equal(lock.execution.queueIntake, "paused");
    assert.equal(lock.execution.supervisorMode, "disabled");
  } finally {
    f.cleanup();
  }
});

test("the versioned release helper is executable", () => {
  assert.notEqual(statSync(releaseScript).mode & 0o111, 0, "the documented ./fossil-release.sh command must run after extraction");
});

test("the published runtime image build uses default Cargo features", () => {
  const dockerfile = readFileSync(join(repositoryRoot, "Dockerfile"), "utf8");
  assert.match(dockerfile, /cargo build --locked --release --workspace/);
  assert.doesNotMatch(dockerfile, /--features\s/);
});

test("the single-download release archive exactly matches the versioned bundle", () => {
  const archiveSha256 = createHash("sha256").update(readFileSync(bundleArchive)).digest("hex");
  assert.equal(
    readFileSync(bundleArchiveChecksum, "utf8"),
    `${archiveSha256}  ${basename(bundleArchive)}\n`,
  );
  const extraction = mkdtempSync(join(tmpdir(), "rusty-fossil-bundle-"));
  try {
    execFileSync("tar", ["-xzf", bundleArchive, "-C", extraction]);
    const extracted = join(extraction, "v1.0.6");
    const expected = relativeFiles(bundleDirectory);
    assert.deepEqual(relativeFiles(extracted), expected);
    for (const file of expected) {
      assert.deepEqual(readFileSync(join(extracted, file)), readFileSync(join(bundleDirectory, file)));
    }
  } finally {
    rmSync(extraction, { recursive: true, force: true });
  }
});

test("the runtime trusts the exact Git-verified Pi image recorded by the release bundle", () => {
  const trustedWorkerImage = readFileSync(
    join(repositoryRoot, "crates/fossil-storage/src/pi-worker-release-image.txt"),
    "utf8",
  ).trim();
  const lock = JSON.parse(readFileSync(join(bundleDirectory, "bundle.lock.json"), "utf8"));
  const worker = lock.images.piWorker;
  const expectedReference =
    "docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597";

  assert.equal(trustedWorkerImage, expectedReference);
  assert.equal(worker.reference, expectedReference);
  assert.equal(worker.sourceCommit, "923ebebcd56431d8ab9116fb82149b503727d479");
  assert.equal(
    worker.workflowRun,
    "https://github.com/CyanAutomation/rusty-fossil/actions/runs/51191100261",
  );
  assert.equal(
    worker.workflowJob,
    "https://github.com/CyanAutomation/rusty-fossil/runs/158110302537",
  );
  assert.equal(worker.provenance, "BuildKit mode=max");
  assert.equal(worker.sbom, true);
  assert.equal(
    worker.platformDigests["linux/arm64"],
    "sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45",
  );
  assert.equal(lock.images.runtime.trustedPiWorkerReference, expectedReference);
  assert.equal(lock.bundleVersion, "1.0.6");
  assert.equal(
    lock.releaseStatus,
    "candidate_published_arm64_compose_install_verified_execution_disabled",
  );
  assert.equal(
    lock.images.runtime.reference,
    "cyanautomation/rusty-fossil@sha256:248e13fda6193554ddf6054d808bcecd0c5e897b726db100309441159f613b3b",
  );
  assert.equal(lock.images.runtime.sourceCommit, "2c39763d527f7e9f60fa33cf7413072f1d32927a");
  assert.deepEqual(lock.images.runtime.platformDigests, {
    "linux/amd64": "sha256:1d36ce2bd5108fb82a0366f31561455f6e7a1150e6f595ef2801198f42ffb89a",
    "linux/arm64": "sha256:bc3fe8e9e37ab7b01c23eefba99f5472401a6539af5fed2d7dc9405a171319af",
  });
  for (const image of [lock.images.runtime, lock.images.piWorker]) {
    for (const digest of Object.values(image.platformDigests)) {
      assert.match(digest, /^sha256:[a-f0-9]{64}$/, "platform child digests must be full SHA-256 values");
    }
  }
  assert.equal(lock.releaseEvidence.sourceCommit, "2c39763d527f7e9f60fa33cf7413072f1d32927a");
  assert.equal(
    lock.releaseEvidence.mainRustCi.run,
    "https://github.com/CyanAutomation/rusty-fossil/actions/runs/51438793806",
  );
  assert.equal(lock.releaseEvidence.mainRustCi.conclusion, "success");
  assert.equal(
    lock.releaseEvidence.runtimePublish.run,
    "https://github.com/CyanAutomation/rusty-fossil/actions/runs/51438793809",
  );
  assert.equal(lock.releaseEvidence.runtimePublish.conclusion, "success");
  assert.equal(lock.releaseEvidence.runtimePublish.reference, lock.images.runtime.reference);
  assert.equal(
    lock.releaseEvidence.runtimePublish.arm64ChildDigest,
    "sha256:bc3fe8e9e37ab7b01c23eefba99f5472401a6539af5fed2d7dc9405a171319af",
  );
  assert.equal(
    lock.releaseEvidence.runtimePublish.amd64ChildDigest,
    "sha256:1d36ce2bd5108fb82a0366f31561455f6e7a1150e6f595ef2801198f42ffb89a",
  );
  assert.equal(lock.releaseEvidence.piWorkerPublish.conclusion, "success");
  assert.equal(lock.releaseEvidence.piWorkerPublish.reference, expectedReference);
  assert.equal(
    lock.releaseEvidence.piWorkerPublish.amd64ChildDigest,
    lock.images.piWorker.platformDigests["linux/amd64"],
  );
  assert.equal(lock.releaseEvidence.agentlabComposeInstall.result, "passed");
  assert.equal(lock.releaseEvidence.agentlabComposeInstall.platform, "linux/arm64");
  assert.equal(lock.releaseEvidence.agentlabComposeInstall.runtimeReference, lock.images.runtime.reference);
  assert.equal(lock.releaseEvidence.agentlabComposeInstall.piWorkerReference, expectedReference);
  assert.equal(lock.releaseEvidence.agentlabComposeInstall.health, "ok");
  assert.equal(lock.releaseEvidence.agentlabComposeInstall.ready, true);
  assert.equal(lock.releaseEvidence.agentlabComposeInstall.executionReady, false);
  assert.equal(lock.releaseEvidence.agentlabComposeInstall.queueIntakeActive, false);
  assert.equal(lock.releaseEvidence.agentlabComposeInstall.supervisorRestarts, 0);
  assert.equal(lock.releaseEvidence.agentlabComposeInstall.workerLaunches, 0);
  assert.match(lock.knownExecutionBlockers.join("\n"), /Cloudflare Queue qualification remains pending separate approval/);
  assert.equal(lock.rollbackBundle.version, "1.0.5");
  assert.equal(lock.rollbackBundle.path, "../v1.0.5");
  const rollbackBundlePath = resolve(bundleDirectory, lock.rollbackBundle.path);
  assert.equal(existsSync(join(rollbackBundlePath, "compose.yaml")), true);
  assert.equal(existsSync(join(rollbackBundlePath, "release.version")), true);
  assert.equal(existsSync(join(rollbackBundlePath, "state-format")), true);
  assert.equal(lock.execution.queueIntake, "paused");
  assert.equal(lock.execution.supervisorMode, "disabled");
  assert.deepEqual(lock.images.runtime.platforms, ["linux/amd64", "linux/arm64"]);
  assert.equal(lock.images.runtime.provenance, "BuildKit SLSA mode=max");
  assert.equal(lock.images.runtime.sbom, "SPDX-2.3");
});

test("install pre-pulls the exact Pi worker for the Docker Engine architecture", () => {
  const f = fixture();
  try {
    const result = runRelease(
      f,
      "install",
      "--soyuz-endpoint",
      "https://soyuz.example.test",
      "--worker-id",
      "test-worker-1",
      "--credential-file",
      f.credential,
    );
    assert.equal(result.status, 0, result.stderr || result.stdout);
    assert.match(result.stdout, /pinned Pi worker is cached/);
    const calls = readFileSync(f.log, "utf8");
    assert.match(
      calls,
      /pull --platform linux\/arm64 docker\.io\/cyanautomation\/rusty-fossil-pi-worker@sha256:a6c3dac7394760453107a2eb8a139248239849509031599fc57035a7a1d8b597/,
    );
    assert.match(calls, /compose .*pull rusty-fossil fossil-supervisord/);
    assert.match(calls, /compose .*up -d --no-build rusty-fossil fossil-supervisord/);
  } finally {
    f.cleanup();
  }
});

test("activation preflight stays read-only and names external gates", () => {
  const f = fixture();
  try {
    const install = runRelease(
      f,
      "install",
      "--soyuz-endpoint",
      "https://soyuz.example.test",
      "--worker-id",
      "test-worker-1",
      "--credential-file",
      f.credential,
    );
    assert.equal(install.status, 0, install.stderr || install.stdout);
    const logPath = f.log;
    const before = readFileSync(logPath, "utf8");
    const result = runRelease(f, "activation-preflight");
    assert.equal(result.status, 2, result.stdout || result.stderr);
    assert.match(result.stdout, /Pinned Pi worker: cached for linux\/arm64/);
    assert.match(result.stdout, /Queue intake: paused; supervisor execution: disabled/);
    assert.match(result.stdout, /dedicated Queue, empty backlog, single poller/);
    const newCalls = readFileSync(logPath, "utf8").slice(before.length);
    assert.doesNotMatch(newCalls, /compose .*\b(pull|up|restart|down|prune)\b|^pull /m);
  } finally {
    f.cleanup();
  }
});

test("install rejects a Soyuz URL with an API path before writing host files", () => {
  const f = fixture();
  try {
    const result = runRelease(
      f,
      "install",
      "--soyuz-endpoint",
      "https://soyuz.example.test/api",
      "--worker-id",
      "test-worker-1",
      "--credential-file",
      f.credential,
    );
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /HTTPS origin/);
    assert.equal(existsSync(f.dataDirectory), false);
    assert.equal(existsSync(join(f.home, "secrets")), false);
  } finally {
    f.cleanup();
  }
});

test("install and upgrades round-trip quoted host paths", () => {
  const f = fixture();
  try {
    const dataDirectory = join(f.root, "operator's\\data");
    f.env.RUSTY_FOSSIL_RELEASE_DATA_DIR = dataDirectory;
    const install = runRelease(
      f,
      "install",
      "--soyuz-endpoint",
      "https://soyuz.example.test",
      "--worker-id",
      "test-worker-1",
      "--credential-file",
      f.credential,
    );
    assert.equal(install.status, 0, install.stderr || install.stdout);
    const canonicalDataDirectory = realpathSync(dataDirectory);

    const rendered = execFileSync(
      "docker",
      [
        "compose",
        "--project-directory",
        bundleDirectory,
        "--env-file",
        join(dataDirectory, ".env"),
        "-f",
        join(bundleDirectory, "compose.yaml"),
        "config",
        "--format",
        "json",
      ],
      { cwd: bundleDirectory, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
    );
    const config = JSON.parse(rendered);
    assert.equal(
      config.services["rusty-fossil"].volumes.find((volume) => volume.target === "/var/lib/rusty-fossil").source,
      join(canonicalDataDirectory, "state"),
      "Docker Compose must decode the same quoted path written by install",
    );

    const upgrade = runRelease(f, "upgrade", "--bundle", bundleDirectory);
    assert.equal(upgrade.status, 0, upgrade.stderr || upgrade.stdout);
    assert.ok(
      upgrade.stdout.includes(join(canonicalDataDirectory, "state")),
      "the value written to Compose env must round-trip to its original host path",
    );
  } finally {
    f.cleanup();
  }
});

test("install, rerun, status, restart, compatible upgrade, and rollback preserve host state", () => {
  const f = fixture();
  try {
    mkdirSync(join(f.dataDirectory, "state"), { recursive: true, mode: 0o775 });
    mkdirSync(join(f.dataDirectory, "run"), { recursive: true, mode: 0o775 });
    chmodSync(join(f.dataDirectory, "state"), 0o775);
    chmodSync(join(f.dataDirectory, "run"), 0o775);
    const install = runRelease(
      f,
      "install",
      "--soyuz-endpoint",
      "https://soyuz.example.test",
      "--worker-id",
      "test-worker-1",
      "--credential-file",
      f.credential,
    );
    assert.equal(install.status, 0, install.stderr || install.stdout);

    const envFile = join(f.dataDirectory, ".env");
    const ipcFile = join(f.home, "secrets/fossil_supervisor_ipc_token");
    assert.equal(readEnv(envFile, "SOYUZ_API_ORIGIN"), "https://soyuz.example.test");
    assert.equal(readEnv(envFile, "SOYUZ_WORKER_ID"), "test-worker-1");
    assert.equal(readEnv(envFile, "SOYUZ_WORKER_API_TOKEN_HOST_FILE"), f.credential);
    assert.equal(readEnv(envFile, "FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE"), ipcFile);
    assert.equal(statSync(ipcFile).mode & 0o777, 0o400);
    assert.equal(statSync(join(f.dataDirectory, "state")).mode & 0o777, 0o700);
    assert.equal(statSync(join(f.dataDirectory, "run")).mode & 0o777, 0o700);
    const firstIpcSecret = readFileSync(ipcFile, "utf8");
    assert.match(firstIpcSecret.trim(), /^[A-Za-z0-9+/=]{40,64}$/);

    mkdirSync(join(f.dataDirectory, "state"), { recursive: true });
    const marker = join(f.dataDirectory, "state/disposable-state-marker");
    writeFileSync(marker, "preserve-compatible-state\n");

    const rerun = runRelease(f, "install");
    assert.equal(rerun.status, 0, rerun.stderr || rerun.stdout);
    assert.equal(readFileSync(ipcFile, "utf8"), firstIpcSecret, "rerun must reuse the same host-only IPC token");

    const status = runRelease(f, "status");
    assert.equal(status.status, 0, status.stderr || status.stdout);
    assert.match(status.stdout, /Service health/);
    assert.match(status.stdout, /Execution readiness/);
    assert.match(status.stdout, /executionReady.:false/);

    const misplacedBundleOption = runRelease(f, "status", "--bundle", join(f.root, "not-a-bundle"));
    assert.notEqual(misplacedBundleOption.status, 0, "status must reject the upgrade-only --bundle option");
    assert.match(misplacedBundleOption.stderr, /status takes no additional options/);

    const restart = runRelease(f, "restart");
    assert.equal(restart.status, 0, restart.stderr || restart.stdout);

    const compatibleBundle = join(f.root, "v1.0.4");
    cpSync(bundleDirectory, compatibleBundle, { recursive: true });
    writeFileSync(join(compatibleBundle, "release.version"), "1.0.4\n");
    const compatibleLock = JSON.parse(readFileSync(join(compatibleBundle, "bundle.lock.json"), "utf8"));
    compatibleLock.bundleVersion = "1.0.4";
    writeFileSync(join(compatibleBundle, "bundle.lock.json"), `${JSON.stringify(compatibleLock, null, 2)}\n`);
    const upgrade = runRelease(f, "upgrade", "--bundle", compatibleBundle);
    assert.equal(upgrade.status, 0, upgrade.stderr || upgrade.stdout);
    assert.equal(readFileSync(join(f.dataDirectory, "active-release"), "utf8").trim(), realpathSync(compatibleBundle));

    const rollback = runRelease(f, "rollback", "--bundle", bundleDirectory);
    assert.equal(rollback.status, 0, rollback.stderr || rollback.stdout);
    assert.equal(readFileSync(join(f.dataDirectory, "active-release"), "utf8").trim(), realpathSync(bundleDirectory));
    assert.equal(readFileSync(marker, "utf8"), "preserve-compatible-state\n");
    assert.equal(readFileSync(ipcFile, "utf8"), firstIpcSecret);

    const calls = readFileSync(f.log, "utf8");
    assert.match(calls, /compose .*pull rusty-fossil fossil-supervisord/);
    assert.match(calls, /compose .*up -d --no-build rusty-fossil fossil-supervisord/);
    assert.match(calls, /compose .*restart rusty-fossil fossil-supervisord/);
    assert.doesNotMatch(calls, /down -v|prune/);
    assert.equal(readdirSync(join(f.dataDirectory, "state")).includes("disposable-state-marker"), true);
  } finally {
    f.cleanup();
  }
});

test("rerun refuses to replace a missing IPC secret after installation", () => {
  const f = fixture();
  try {
    const first = runRelease(
      f,
      "install",
      "--soyuz-endpoint",
      "https://soyuz.example.test",
      "--worker-id",
      "test-worker-1",
      "--credential-file",
      f.credential,
    );
    assert.equal(first.status, 0, first.stderr || first.stdout);

    const ipcFile = join(f.home, "secrets/fossil_supervisor_ipc_token");
    rmSync(ipcFile);
    const rerun = runRelease(f, "install");
    assert.notEqual(rerun.status, 0);
    assert.match(rerun.stderr, /refusing to replace|refusing to generate/i);
    assert.equal(existsSync(ipcFile), false, "an existing install must not silently rotate its IPC secret");
  } finally {
    f.cleanup();
  }
});

test("Pi supervisor uses the host workspace path for worker bind mounts", () => {
  const compose = readFileSync(join(repositoryRoot, "docker-compose.pi.yml"), "utf8");
  const supervisor = compose.split("\n  fossil-supervisord:\n")[1]?.split("\nsecrets:\n")[0];
  assert.ok(supervisor, "Pi supervisor configuration must exist");
  const hostPath = "${FOSSIL_SUPERVISOR_WORKSPACES_HOST_DIR}";
  assert.ok(supervisor.includes(`      FOSSIL_SUPERVISOR_PI_WORKSPACE_ROOT: ${hostPath}\n`));
  assert.match(supervisor, /source: \$\{FOSSIL_SUPERVISOR_WORKSPACES_HOST_DIR:\?[^}\n]+\}\n        target: \$\{FOSSIL_SUPERVISOR_WORKSPACES_HOST_DIR\}\n        bind:\n          create_host_path: false/);
});
