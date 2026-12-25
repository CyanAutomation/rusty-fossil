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
