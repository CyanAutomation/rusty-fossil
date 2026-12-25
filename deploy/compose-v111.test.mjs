import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

const bundle = "deploy/compose/v1.0.11";
const archive = "deploy/compose/releases/rusty-fossil-compose-v1.0.11.tar.gz";
const read = (path) => readFileSync(path, "utf8");
const lock = JSON.parse(read(`${bundle}/bundle.lock.json`));

test("published candidate binds the reviewed worker and immutable runtime", () => {
  const worker = read("crates/fossil-storage/src/pi-worker-release-image.txt").trim();
  assert.equal(lock.releaseStatus, "candidate_published_qualification_pending");
  assert.match(lock.images.runtime.reference, /^cyanautomation\/rusty-fossil@sha256:[a-f0-9]{64}$/);
  assert.equal(lock.sourceCommit, "c1ab8266e44b69f28ecd3c411d598deb23bfabdb");
  assert.deepEqual(lock.images.runtime.embeddedWorkerVerifiedOn, ["linux/amd64", "linux/arm64"]);
  assert.equal(lock.images.runtime.trustedPiWorkerReference, worker);
  assert.equal(lock.images.piWorker.reference, worker);
  assert.equal(read(`${bundle}/pi-worker-image`).trim(), worker);
  for (const file of ["compose.yaml", "compose.pi.yaml"]) {
    assert.ok(read(`${bundle}/${file}`).includes(lock.images.runtime.reference));
  }
  assert.match(read(`${bundle}/compose.yaml`), /RUSTY_FOSSIL_QUEUE_INTAKE: paused/);
  assert.match(read(`${bundle}/compose.yaml`), /FOSSIL_SUPERVISOR_EXECUTION_MODE: disabled/);
  assert.equal(lock.execution.enabled, false);
});

test("Pi overlay uses separate signing key files and explicit project network", () => {
  const pi = read(`${bundle}/compose.pi.yaml`);
  assert.match(pi, /FOSSIL_GATEWAY_SIGNING_KEY_HOST_FILE/);
  assert.match(pi, /FOSSIL_SUPERVISOR_SIGNING_KEY_HOST_FILE/);
  assert.match(pi, /FOSSIL_SUPERVISOR_PI_WORKER_NETWORK:\?Set a unique project scoped worker network name/);
  assert.match(read(`${bundle}/compose.networks.yaml`), /RUSTY_FOSSIL_PI_WORKER_SUBNET/);
});

test("published candidate archive and bootstrap manifest bind the exact files", () => {
  const digest = createHash("sha256").update(readFileSync(archive)).digest("hex");
  const manifest = JSON.parse(read("deploy/bootstrap/manifests/v1.0.11.json"));
  assert.equal(manifest.archiveSha256, digest);
  assert.equal(manifest.runtime, lock.images.runtime.reference);
  assert.equal(manifest.piWorker, lock.images.piWorker.reference);
  assert.equal(read(`${archive}.sha256`), `${digest}  rusty-fossil-compose-v1.0.11.tar.gz\n`);
  const temp = mkdtempSync(join(tmpdir(), "rf-v111-"));
  try {
    execFileSync("tar", ["-xzf", archive, "-C", temp]);
    assert.deepEqual(readdirSync(join(temp, "v1.0.11")).sort(), readdirSync(bundle).sort());
    for (const file of readdirSync(bundle)) {
      const extracted = join(temp, "v1.0.11", file);
      assert.deepEqual(readFileSync(extracted), readFileSync(join(bundle, file)));
      assert.equal(statSync(extracted).mode & 0o777, statSync(join(bundle, file)).mode & 0o777);
    }
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});
