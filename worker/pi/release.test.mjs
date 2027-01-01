import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import test from "node:test";
import { parse, stringify } from "yaml";

const AUDIT = "npm audit --omit=dev --audit-level=high --package-lock-only --ignore-scripts";
const TESTS = "node --test worker/pi/worker.test.mjs worker/pi/release.test.mjs";
const INSTALL = "npm ci --omit=dev --ignore-scripts --no-audit --no-fund";
const PI_VERSION = "1.12.0";
const MAIN = "github.ref == 'refs/heads/main'";
const GUARD = "set -euo pipefail\nif [[ \"$GITHUB_REF\" != \"refs/heads/main\" ]]; then\n  echo \"::error::Pi worker releases require main\"\n  exit 1\nfi\n";

function workflow(source) {
  return parse(source, { version: "1.2", uniqueKeys: true });
}

function onlyKeys(value, allowed, label) {
  assert.ok(value && typeof value === "object" && !Array.isArray(value), label);
  for (const key of Object.keys(value)) {
    assert.ok(allowed.includes(key), `${label}: unexpected ${key}`);
  }
}

function checkAudit(job) {
  assert.ok(job, "missing audit job");
  assert.equal(job.if, undefined, "audit job must not skip");
  assert.equal(job["continue-on-error"], undefined, "audit job must fail closed");
  const steps = job.steps.filter(step => step.run === AUDIT);
  assert.equal(steps.length, 1, "one locked production audit is required");
  const [step] = steps;
  assert.equal(step["working-directory"], "worker/pi");
  assert.equal(step.if, undefined, "audit step must not skip");
  assert.equal(step["continue-on-error"], undefined, "audit step must fail closed");
}

function checkRelease(release) {
  onlyKeys(release, ["name", "on", "permissions", "jobs"], "release workflow");
  assert.deepEqual(release.on, { push: { branches: ["main"] }, workflow_dispatch: null });
  assert.deepEqual(release.permissions, { contents: "read" });
  onlyKeys(release.jobs, ["preflight", "publish-worker"], "release jobs");
  const preflight = release.jobs.preflight;
  onlyKeys(preflight, ["name", "runs-on", "steps"], "credential-free preflight");
  assert.equal(preflight["runs-on"], "ubuntu-latest");
  checkAudit(preflight);
  // Allow only reviewed actions and commands; reject extra credential paths,
  // environments, conditional steps, and arbitrary commands.
  const [gate, checkout, setup, audit, install, tests] = preflight.steps;
  assert.equal(preflight.steps.length, 6);
  assert.deepEqual(gate, { name: "Require main branch", shell: "bash", run: GUARD });
  assert.deepEqual(checkout, { uses: "actions/checkout@v7", with: { "persist-credentials": false } });
  assert.deepEqual(setup, { uses: "actions/setup-node@v7", with: { "node-version": "22.19.0" } });
  assert.deepEqual(audit, { name: "Audit npm production lockfile", "working-directory": "worker/pi", run: AUDIT });
  assert.deepEqual(install, { name: "Install locked runtime without lifecycle scripts", "working-directory": "worker/pi", run: INSTALL });
  assert.deepEqual(tests, { name: "Verify wrapper and release policy", run: TESTS });

  const publish = release.jobs["publish-worker"];
  assert.ok(publish, "missing publish job");
  assert.equal(publish.needs, "preflight");
  assert.equal(publish.if, MAIN);
  assert.equal(publish.environment, "docker");
  assert.deepEqual(publish.concurrency, { group: "rusty-fossil-pi-worker-publish", queue: "max" });
  const meta = publish.steps.find(step => step.id === "meta");
  assert.ok(meta.uses.startsWith("docker/metadata-action@"));
  assert.equal(meta.with.images, "cyanautomation/rusty-fossil-pi-worker");
  assert.equal(meta.with.tags.trim(), "type=sha,prefix=sha-,format=long");
  const build = publish.steps.find(step => step.id === "build");
  assert.ok(build.uses.startsWith("docker/build-push-action@"));
  assert.equal(build.with.file, "worker/pi/Dockerfile.pi-worker");
  assert.equal(build.with.platforms, "linux/amd64,linux/arm64");
  assert.equal(build.with.push, true);
  assert.equal(build.with.sbom, true);
  assert.equal(build.with.provenance, "mode=max");
  const verify = publish.steps.find(step => step.name === "Verify the published worker runtime on both platforms");
  assert.equal(verify.env.IMAGE_DIGEST, "${{ steps.build.outputs.digest }}");
  for (const required of ["docker run", "--network none", "--read-only", "--cap-drop ALL", "/opt/pi/node_modules/ws/package.json", "GITHUB_STEP_SUMMARY"]) {
    assert.ok(verify.run.includes(required), `missing digest verification: ${required}`);
  }
  assert.match(verify.run, /--entrypoint git \"\$image\" --version/);
  assert.match(verify.run, /linux\/amd64/);
  assert.match(verify.run, /linux\/arm64/);
  const promote = publish.steps.at(-1);
  assert.equal(publish.steps.at(-2), verify);
  assert.equal(promote.name, "Promote the verified worker to latest");
  assert.equal(promote.if, undefined, "the default success gate must remain in effect");
  assert.equal(promote["continue-on-error"], undefined);
  assert.deepEqual(promote.env, { GH_TOKEN: "${{ github.token }}", IMAGE_DIGEST: "${{ steps.build.outputs.digest }}" });
  assert.ok(promote.run.includes("git/ref/heads/main"));
  assert.ok(promote.run.includes('[[ "$GITHUB_SHA" != "$main_sha" ]]'));
  assert.ok(promote.run.includes('docker buildx imagetools create --tag "$image:latest" "$image@$IMAGE_DIGEST"'));
}

const ci = workflow(readFileSync(new URL("../../.github/workflows/ci.yml", import.meta.url), "utf8"));
const release = workflow(readFileSync(new URL("../../.github/workflows/publish-pi-worker.yml", import.meta.url), "utf8"));

test("Pi npm audit fails closed in CI and release preflight", () => {
  checkAudit(ci.jobs["pi-dependency-audit"]);
  checkAudit(release.jobs.preflight);
});

test("Pi release is main-only, gated, separately tagged and digest-verified", () => checkRelease(release));

test("Pi worker image includes Git for repository-aware editing", () => {
  const dockerfile = readFileSync(
    new URL("./Dockerfile.pi-worker", import.meta.url),
    "utf8",
  );
  assert.match(dockerfile, /apt-get install --no-install-recommends -y git/);
  assert.match(dockerfile, /git --version/);
  assert.match(dockerfile, /GIT_OPTIONAL_LOCKS=0/);
});

test("Pi worker applies the shared-workspace umask before starting Pi", () => {
  const worker = readFileSync(new URL("./worker.mjs", import.meta.url), "utf8");
  assert.match(worker, /async function main\(\) \{\s*process\.umask\(0o007\);/);
});

test("native Pi pilot can use a pinned worker digest without replacing shared fixture tags", () => {
  const runner = readFileSync(new URL("./test/run-docker-pilot.sh", import.meta.url), "utf8");
  const compose = readFileSync(new URL("../../docker-compose.pi-pilot-test.yml", import.meta.url), "utf8");
  assert.match(runner, /FOSSIL_PI_PILOT_WORKER_IMAGE/);
  assert.match(runner, /docker pull --platform linux\/arm64/);
  assert.match(runner, /FOSSIL_PI_PILOT_GATEWAY_IMAGE/);
  assert.match(runner, /FOSSIL_PI_PILOT_MOCK_IMAGE/);
  assert.match(runner, /PI_PILOT_REQUIRE_NATIVE_ARM64/);
  assert.match(runner, /for temporary_image in \"\$gateway_image_tag\" \"\$mock_image_tag\"/);
  assert.match(runner, /docker image rm \"\$temporary_image\"/);
  assert.match(compose, /image: \$\{FOSSIL_PI_PILOT_MOCK_IMAGE:/);
  assert.match(compose, /image: \$\{FOSSIL_PI_PILOT_GATEWAY_IMAGE:/);
});

test("the compiled Pi approval matches the reviewed Docker Hub worker artifact", () => {
  const sourcePin = readFileSync(
    new URL("../../crates/fossil-storage/src/pi-worker-release-image.txt", import.meta.url),
    "utf8",
  );
  const inventory = JSON.parse(
    readFileSync(new URL("../../deploy/compose/v1.0.6/bundle.lock.json", import.meta.url), "utf8"),
  );
  const worker = inventory.images.piWorker;
  const publish = release.jobs["publish-worker"].steps.find(step => step.id === "meta");
  const repository = `docker.io/${publish.with.images}`;
  assert.match(sourcePin, /^docker\.io\/cyanautomation\/rusty-fossil-pi-worker@sha256:[a-f0-9]{64}\n$/);
  assert.equal(sourcePin, `${worker.reference}\n`);
  assert.equal(worker.publishedRepository, repository);
  assert.equal(worker.sourceCommit, "923ebebcd56431d8ab9116fb82149b503727d479");
  assert.equal(inventory.images.runtime.sourceCommit, "2c39763d527f7e9f60fa33cf7413072f1d32927a");
  assert.deepEqual(worker.platforms, ["linux/amd64", "linux/arm64"]);
  assert.equal(worker.executionEnabled, false, "v1.0.6 remains an execution-gated candidate");
});


test("equivalent YAML formatting and reordered jobs preserve the release contract", () => {
  const reordered = structuredClone(release);
  reordered.jobs = { "publish-worker": reordered.jobs["publish-worker"], preflight: reordered.jobs.preflight };
  checkRelease(workflow("# alternate formatting\n" + stringify(reordered, { indent: 4 })));
  checkRelease(workflow(JSON.stringify(reordered)));
});

const unsafeChanges = [
  ["silent non-main skip", w => { w.jobs.preflight.if = MAIN; }],
  ["missing preflight", w => { delete w.jobs.preflight; }],
  ["preflight environment", w => { w.jobs.preflight.environment = "docker"; }],
  ["preflight registry login", w => { w.jobs.preflight.steps.push({ uses: "docker/login-action@v4" }); }],
  ["alternate registry secret", w => { w.jobs.preflight.steps[2].env = { PASSWORD: "${{ secrets.REGISTRY_PASSWORD }}" }; }],
  ["workflow-wide secret", w => { w.env = { PASSWORD: "${{ secrets.REGISTRY_PASSWORD }}" }; }],
  ["checkout credentials persisted", w => { w.jobs.preflight.steps[1].with["persist-credentials"] = true; }],
  ["conditional audit", w => { w.jobs.preflight.steps[3].if = "false"; }],
  ["ignored audit failure", w => { w.jobs.preflight.steps[3]["continue-on-error"] = true; }],
  ["missing dependency", w => { delete w.jobs["publish-worker"].needs; }],
  ["publishing off main", w => { delete w.jobs["publish-worker"].if; }],
  ["unsupported dispatch filter", w => { w.on.workflow_dispatch = { branches: ["main"] }; }],
  ["PR publishing trigger", w => { w.on.pull_request = null; }],
];

for (const [label, mutate] of unsafeChanges) {
  test(`release policy rejects ${label}`, () => {
    const changed = structuredClone(release);
    mutate(changed);
    assert.throws(() => checkRelease(workflow(stringify(changed))));
  });
}

test("main guard exits successfully only for main, without checkout or registry access", () => {
  const gate = release.jobs.preflight.steps[0];
  for (const [ref, status] of [["refs/heads/main", 0], ["refs/heads/feature", 1], ["refs/tags/v1", 1], ["refs/pull/43/merge", 1], ["", 1]]) {
    const result = spawnSync("bash", ["-c", gate.run], { encoding: "utf8", env: { ...process.env, GITHUB_REF: ref } });
    assert.ifError(result.error);
    assert.equal(result.status, status, ref);
    if (status !== 0) assert.ok(result.stdout.includes("Pi worker releases require main"));
  }
});

// Temporary same-major overrides for GHSA-ghv9-86vm-4v8m and the three minimatch advisories.
function checkPatchedGraph(manifest, lock) {
  for (const [name, version] of Object.entries({ "cross-spawn": "7.1.2", minimatch: "11.0.8" })) {
    assert.equal(manifest.overrides?.[name], version, `${name}: missing security override`);
    const entries = Object.entries(lock.packages).filter(
      ([key]) => key.endsWith(`/node_modules/${name}`) || key === `node_modules/${name}`,
    );
    assert.ok(entries.length > 0, `${name}: no locked resolution`);
    for (const [key, pkg] of entries) {
      assert.equal(pkg.version, version, `${key}: unexpected locked version`);
      assert.match(pkg.integrity, /^sha512-/, `${key}: missing integrity hash`);
    }
  }
  assert.equal(
    lock.packages["node_modules/@isaacs/nonrecursive-glob-match"]?.version,
    "1.1.14",
    "minimatch must retain the patched helper resolution",
  );
  assert.equal(manifest.version, PI_VERSION, "the private install manifest must identify the bundled Pi runtime");
  assert.equal(lock.version, PI_VERSION, "the lockfile root must identify the bundled Pi runtime");
  assert.equal(lock.packages[""]?.version, PI_VERSION, "the lockfile package root must identify the bundled Pi runtime");
  assert.equal(manifest.dependencies["@earendil-works/pi-coding-agent"], PI_VERSION);
  assert.equal(lock.packages["node_modules/@earendil-works/pi-coding-agent"]?.version, PI_VERSION);
  assert.equal(lock.packages["node_modules/semver"]?.version, "7.8.6");
}

test("locks audited dependency pins with Pi pinned exactly to 1.12.0", () => {
  checkPatchedGraph(
    JSON.parse(readFileSync(new URL("package.json", import.meta.url), "utf8")),
    JSON.parse(readFileSync(new URL("package-lock.json", import.meta.url), "utf8")),
  );
});

test("installed patched dependencies retain Linux spawning and glob matching", async () => {
  const { createRequire } = await import("node:module");
  const { default: assert } = await import("node:assert/strict");
  const require = createRequire(import.meta.url);
  const spawn = require("cross-spawn");
  const { minimatch } = require("minimatch");
  assert.equal(require("cross-spawn/package.json").version, "7.1.2");
  assert.equal(require("minimatch/package.json").version, "11.0.8");
  const result = spawn.sync(process.execPath, ["-e", "process.stdout.write('ok')"], { encoding: "utf8" });
  assert.equal(result.status, 0);
  assert.equal(result.stdout, "ok");
  assert.equal(minimatch("src/nested/example.ts", "src/**/*.ts"), true);
  assert.equal(minimatch("src/nested/example.js", "src/**/*.ts"), false);
});
