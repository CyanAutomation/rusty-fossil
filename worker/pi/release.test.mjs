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
