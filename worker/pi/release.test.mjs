import { readFileSync } from "node:fs";
import test from "node:test";

function auditContract(ci,release) {
  const audit = /(?:^|\n)  pi-dependency-audit:\n([\s\S]*?)(?=\n  [\w-]+:|\s*$)/.exec(ci)?.[1] ?? "";
  if (!/working-directory: worker\/pi/.test(audit) || !/run: npm audit --omit=dev --audit-level=high --package-lock-only --ignore-scripts(?:\n|$)/.test(audit)) throw new Error("CI must audit the locked production Pi dependencies at high severity");
  if (/continue-on-error:|(?:\|\||&&)\s*true/.test(audit)) throw new Error("CI audit must fail closed");
  const preflight=/(?:^|\n)  preflight:\n([\s\S]*?)(?=\n  [\w-]+:|\s*$)/.exec(release)?.[1]??"";
  if (!/working-directory: worker\/pi/.test(preflight) || !/run: npm audit --omit=dev --audit-level=high --package-lock-only --ignore-scripts(?:\n|$)/.test(preflight) || /continue-on-error:/.test(preflight)) throw new Error("Release preflight must audit independently");
  if (!/node --test worker\/pi\/worker\.test\.mjs worker\/pi\/release\.test\.mjs/.test(preflight)) throw new Error("Release preflight must run wrapper and release tests");
}

function publishContract(ci,release) {
  if (!release) throw new Error("Dedicated Pi worker publishing workflow is missing");
  if (!/\n  push:\n    branches:\n      - main\n  workflow_dispatch:\n/.test(release) || /(?:^|\n)  pull_request(?:_target)?:/.test(release)) throw new Error("Release may only be triggered by trusted main pushes or manual dispatch");
  const publish=/(?:^|\n)  publish-worker:\n([\s\S]*)/.exec(release)?.[1]??"";
  if (!/needs: preflight/.test(publish) || !/if: github\.ref == 'refs\/heads\/main'/.test(publish)) throw new Error("Publication must be gated by successful preflight and main ref");
  if (!/environment: docker/.test(publish) || !/images: cyanautomation\/rusty-fossil-pi-worker/.test(publish) || !/type=sha,prefix=sha-,format=long/.test(publish) || /type=raw|type=ref|:latest/.test(publish)) throw new Error("Publish only a separate full-SHA tagged worker");
  if (!/file: worker\/pi\/Dockerfile\.pi-worker/.test(publish) || !/platforms: linux\/amd64,linux\/arm64/.test(publish) || !/push: true/.test(publish) || !/sbom: true/.test(publish) || !/provenance: mode=max/.test(publish)) throw new Error("Release must publish the attested multi-platform Pi image");
  if (!/steps\.build\.outputs\.digest/.test(publish) || !/docker run/.test(publish) || !/--network none/.test(publish) || !/\/opt\/pi\/node_modules\/ws\/package\.json/.test(publish) || !/GITHUB_STEP_SUMMARY/.test(publish)) throw new Error("Release must verify installed ws by digest and report the digest");
  if (/docker\/login-action|DOCKERHUB_TOKEN/.test(release.split("\n  publish-worker:")[0])) throw new Error("Preflight must not access registry credentials");
}

const ci = readFileSync(new URL("../../.github/workflows/ci.yml", import.meta.url), "utf8");
let release = "";
try { release = readFileSync(new URL("../../.github/workflows/publish-pi-worker.yml", import.meta.url), "utf8"); } catch (error) { if (error.code !== "ENOENT") throw error; }

test("Pi npm audit fails closed in CI and release preflight", () => auditContract(ci, release));
test("Pi release is main-only, gated, separately tagged and digest-verified", () => publishContract(ci, release));

// Temporary same-major overrides for GHSA-ghv9-86vm-4v8m and the three minimatch advisories.
function checkPatchedGraph(manifest,lock) {
  for(const [name,version] of Object.entries({"cross-spawn":"7.1.2","minimatch":"11.0.8"})){
    if(manifest.overrides?.[name]!==version)throw new Error(`${name}: missing security override ${version}`);
    const entries=Object.entries(lock.packages).filter(([key])=>key.endsWith(`/node_modules/${name}`)||key===`node_modules/${name}`);
    if(entries.length===0||entries.some(([,pkg])=>pkg.version!==version||!/^sha512-/.test(pkg.integrity)))throw new Error(`${name}: unexpected locked resolution`);
  }
  if(lock.packages["node_modules/@isaacs/nonrecursive-glob-match"].version!=="1.1.0")throw new Error("minimatch requires the patched helper resolution");
  if(manifest.dependencies["@earendil-works/pi-coding-agent"]!=="1.6.0"||lock.packages["node_modules/@earendil-works/pi-coding-agent"].version!=="1.6.0")throw new Error("Pi must remain pinned");
}

test("locks patched security overrides without changing Pi 1.6.0", () => {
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
