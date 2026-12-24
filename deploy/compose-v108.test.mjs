import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

const bundle = "deploy/compose/v1.0.8";
const archive = "deploy/compose/releases/rusty-fossil-compose-v1.0.8.tar.gz";
const read = (path) => readFileSync(path, "utf8");

test("v1.0.8 pins the main runtime and the worker embedded in that source", () => {
  const lock = JSON.parse(read(`${bundle}/bundle.lock.json`));
  const worker = read("crates/fossil-storage/src/pi-worker-release-image.txt").trim();
  assert.equal(lock.sourceCommit, "8d2a0aca1f7fa6b7549f35731d20a4f420f2e93f");
  assert.equal(lock.images.runtime.reference, "cyanautomation/rusty-fossil@sha256:5b4920148befba1e691f9aae1f055af3cf26728385842bc7ae827dc91386125f");
  assert.equal(lock.images.runtime.platformDigests["linux/arm64"], "sha256:82f0f5805f9d4470fe7cc2b8a53d463fadd38f58b2395fa09df2aece7a9f0d44");
  assert.equal(lock.images.piWorker.reference, worker);
  assert.equal(lock.images.runtime.trustedPiWorkerReference, worker);
  assert.equal(read(`${bundle}/pi-worker-image`).trim(), worker);
  assert.equal(lock.images.piWorker.platformDigests["linux/arm64"], "sha256:b128ed59ea36d4dc5554eb260c499de95177f4cef6595dad2dba228562666f45");
  assert.equal(lock.rollbackBundle.version, "1.0.7");
  assert.equal(lock.execution.queueIntake, "paused");
  assert.equal(lock.execution.supervisorMode, "disabled");
});

test("v1.0.8 archive contains exactly the versioned bytes and modes", () => {
  const hash = createHash("sha256").update(readFileSync(archive)).digest("hex");
  assert.equal(read(`${archive}.sha256`), `${hash}  rusty-fossil-compose-v1.0.8.tar.gz\n`);
  const temp = mkdtempSync(join(tmpdir(), "rf-v108-"));
  try {
    execFileSync("tar", ["-xzf", archive, "-C", temp]);
    const files = readdirSync(bundle).sort();
    assert.deepEqual(readdirSync(join(temp, "v1.0.8")).sort(), files);
    for (const file of files) {
      assert.deepEqual(readFileSync(join(temp, "v1.0.8", file)), readFileSync(join(bundle, file)));
      assert.equal(statSync(join(temp, "v1.0.8", file)).mode & 0o777, statSync(join(bundle, file)).mode & 0o777);
    }
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});
