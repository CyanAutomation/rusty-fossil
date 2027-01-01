import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { Readable, Writable } from "node:stream";
import { chmod, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";
import {
  MAX_TASK_PROMPT_BYTES,
  GATEWAY_CA_CERT_PATH,
  GATEWAY_TOKEN_PATH,
  TASK_PROMPT_PATH,
  buildPiModelsConfig,
  buildPiInvocation,
  buildPiEnvironment,
  formatPiStreamSeal,
  forwardPiStdout,
  parseTaskPrompt,
  readGatewayTokenFile,
  readTaskPromptFile,
} from "./worker.mjs";

const workerDirectory = new URL(".", import.meta.url);
const PI_VERSION = "1.12.0";
const PI_PACKAGE_NAMES = [
  "@earendil-works/pi-agent-core",
  "@earendil-works/pi-ai",
  "@earendil-works/pi-codemode",
  "@earendil-works/pi-coding-agent",
  "@earendil-works/pi-mcp",
  "@earendil-works/pi-schema",
  "@earendil-works/pi-telemetry",
  "@earendil-works/pi-tui",
];

function assertLockedPiPackage(name, entry) {
  assert.ok(entry, `${name} must have a lockfile entry`);
  assert.equal(entry.version, PI_VERSION, `${name} must stay in the selected Pi release`);
  assert.match(entry.integrity, /^sha512-/, `${name} must have a pinned tarball integrity`);
}

test("accepts a bounded UTF-8 task prompt without normalizing it", () => {
  const prompt = "Fix the test. Preserve this line.\nAnd this line: π";
  assert.equal(parseTaskPrompt(Buffer.from(prompt, "utf8")), prompt);
});

test("rejects empty, oversized, and invalid UTF-8 prompts", () => {
  assert.throws(() => parseTaskPrompt(Buffer.alloc(0)), /invalid task prompt/);
  assert.throws(
    () => parseTaskPrompt(Buffer.alloc(MAX_TASK_PROMPT_BYTES + 1, 0x61)),
    /invalid task prompt/,
  );
  assert.throws(() => parseTaskPrompt(Buffer.from([0xff, 0xfe])), /invalid task prompt/);
});

test("reads a bounded prompt from an immutable payload file", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "rusty-fossil-pi-prompt-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const promptPath = join(directory, "prompt.txt");
  const prompt = "Fix one test. Keep this exact line.\nπ";
  await writeFile(promptPath, Buffer.from(prompt, "utf8"), { mode: 0o400 });

  assert.equal(TASK_PROMPT_PATH, "/run/fossil/task-prompt.txt");
  assert.equal(await readTaskPromptFile(promptPath), prompt);
});

test("rejects oversized, empty, invalid UTF-8, and symlink payload files", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "rusty-fossil-pi-prompt-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const promptPath = join(directory, "prompt.txt");

  await writeFile(promptPath, Buffer.alloc(MAX_TASK_PROMPT_BYTES + 1, 0x61));
  await chmod(promptPath, 0o444);
  await assert.rejects(readTaskPromptFile(promptPath), /invalid task prompt/);
  await chmod(promptPath, 0o600);
  await writeFile(promptPath, Buffer.alloc(0));
  await chmod(promptPath, 0o444);
  await assert.rejects(readTaskPromptFile(promptPath), /invalid task prompt/);
  await chmod(promptPath, 0o600);
  await writeFile(promptPath, Buffer.from([0xff, 0xfe]));
  await chmod(promptPath, 0o444);
  await assert.rejects(readTaskPromptFile(promptPath), /invalid task prompt/);

  const targetPath = join(directory, "target.txt");
  await writeFile(targetPath, "do not follow links", { mode: 0o444 });
  await rm(promptPath);
  await symlink(targetPath, promptPath);
  await assert.rejects(readTaskPromptFile(promptPath));
});

test("reads a bounded run-scoped gateway token from an immutable payload file", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "rusty-fossil-pi-gateway-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const tokenPath = join(directory, "gateway-token.txt");
  const token = "run-token-" + "a".repeat(48);
  await writeFile(tokenPath, token, { mode: 0o400 });

  assert.equal(GATEWAY_TOKEN_PATH, "/run/fossil/gateway-token");
  assert.equal(await readGatewayTokenFile(tokenPath), token);
});

test("rejects writable, oversized, malformed, empty, and symlink gateway tokens", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "rusty-fossil-pi-gateway-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const tokenPath = join(directory, "gateway-token.txt");

  await writeFile(tokenPath, "run-token-" + "a".repeat(48), { mode: 0o600 });
  await assert.rejects(readGatewayTokenFile(tokenPath), /invalid gateway token/);
  await writeFile(tokenPath, "run-token-" + "a".repeat(600), { mode: 0o444 });
  await assert.rejects(readGatewayTokenFile(tokenPath), /invalid gateway token/);
  await writeFile(tokenPath, "run-token-" + "a".repeat(47) + "!", { mode: 0o444 });
  await assert.rejects(readGatewayTokenFile(tokenPath), /invalid gateway token/);
  await writeFile(tokenPath, "", { mode: 0o444 });
  await assert.rejects(readGatewayTokenFile(tokenPath), /invalid gateway token/);

  const targetPath = join(directory, "target.txt");
  await writeFile(targetPath, "run-token-" + "a".repeat(48), { mode: 0o444 });
  await rm(tokenPath);
  await symlink(targetPath, tokenPath);
  await assert.rejects(readGatewayTokenFile(tokenPath));
});

test("writes a static OpenAI-compatible Pi model behind the fixed broker", () => {
  const model = "workers-ai/@cf/meta/disposable-test-model";
  const token = "run-token-" + "a".repeat(48);
  assert.deepEqual(buildPiModelsConfig(model, token), {
    providers: {
      "fossil-gateway": {
        baseUrl: "https://fossil-gateway:8787/v1",
        apiKey: token,
        authHeader: true,
        api: "openai-completions",
        models: [
          {
            id: model,
            name: model,
            reasoning: false,
            input: ["text"],
          },
        ],
      },
    },
  });
  assert.equal(GATEWAY_CA_CERT_PATH, "/run/fossil/gateway-ca.pem");
  assert.throws(() => buildPiModelsConfig(model, "short"), /invalid gateway token/);
});

test("builds a fixed Pi JSON-mode invocation without a shell or prompt argument", () => {
  const invocation = buildPiInvocation("gateway/disposable-test-model");
  assert.equal(invocation.file, "/opt/pi/node_modules/.bin/pi");
  assert.deepEqual(invocation.args, [
    "--mode",
    "json",
    "--no-session",
    "--no-mcp",
    "--no-extensions",
    "--no-approve",
    "--no-context-files",
    "--tools",
    "read,bash,edit,write",
    "--provider",
    "fossil-gateway",
    "--model",
    "gateway/disposable-test-model",
  ]);
  assert.equal(invocation.shell, false);
  assert.ok(!invocation.args.join(" ").includes("task prompt"));
});

test("starts Pi with the broker CA and a minimal environment", () => {
  const environment = buildPiEnvironment("gateway/disposable-test-model");
  assert.deepEqual(environment, {
    CI: "true",
    HOME: "/tmp/pi-home",
    NODE_EXTRA_CA_CERTS: GATEWAY_CA_CERT_PATH,
    PATH: "/opt/pi/node_modules/.bin:/usr/local/bin:/usr/bin:/bin",
    PI_CODING_AGENT_DIR: "/tmp/pi-agent",
    PI_SKIP_VERSION_CHECK: "1",
    TMPDIR: "/tmp",
    FOSSIL_PI_MODEL: "gateway/disposable-test-model",
  });
  assert.equal("OPENAI_API_KEY" in environment, false);
  assert.equal("ANTHROPIC_API_KEY" in environment, false);
  assert.equal("PI_TELEMETRY" in environment, false);
});

test("seals the exact bounded Pi stdout bytes with a strict SHA-256 record", () => {
  const digest = createHash("sha256").update("abc").digest("hex");
  assert.equal(
    formatPiStreamSeal(3, digest),
    "RUSTY_FOSSIL_PI_STREAM_V1 3 ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
  );
  assert.throws(() => formatPiStreamSeal(0, digest), /invalid Pi stream seal/);
  assert.throws(() => formatPiStreamSeal(3, "not-a-digest"), /invalid Pi stream seal/);
});

test("forwards Pi stdout byte-for-byte and returns a matching stream seal", async () => {
  const captured = [];
  const output = new Writable({
    write(chunk, _encoding, callback) {
      captured.push(Buffer.from(chunk));
      callback();
    },
  });
  const seal = await forwardPiStdout(
    Readable.from([Buffer.from([0x7b, 0x7d]), Buffer.from([0x0a])]),
    output,
  );

  const forwarded = Buffer.concat(captured);
  assert.deepEqual(forwarded, Buffer.from("{}\n"));
  assert.equal(seal.byteCount, forwarded.length);
  assert.equal(seal.sha256, createHash("sha256").update(forwarded).digest("hex"));
});

test("rejects empty and malformed model identifiers", () => {
  assert.throws(() => buildPiInvocation(""), /invalid Pi model/);
  assert.throws(() => buildPiInvocation("model with spaces"), /invalid Pi model/);
  assert.throws(() => buildPiInvocation("--help"), /invalid Pi model/);
});

test("reports missing Pi lock entries with a package-specific assertion", () => {
  const missingName = "@earendil-works/pi-mcp";
  assert.throws(() => assertLockedPiPackage(missingName, undefined), {
    name: "AssertionError",
    message: `${missingName} must have a lockfile entry`,
  });
});

test("pins the package and complete Pi package graph to 1.12.0", async () => {
  const manifest = JSON.parse(await readFile(new URL("package.json", workerDirectory), "utf8"));
  const lock = JSON.parse(await readFile(new URL("package-lock.json", workerDirectory), "utf8"));

  assert.equal(manifest.dependencies["@earendil-works/pi-coding-agent"], PI_VERSION);
  assert.equal(manifest.version, PI_VERSION, "the private install manifest must identify the bundled Pi runtime");
  assert.equal(manifest.engines.node, ">=22.19.0");
  assert.equal(lock.lockfileVersion, 3);
  assert.equal(lock.name, manifest.name);
  assert.equal(lock.version, PI_VERSION, "the lockfile root must identify the bundled Pi runtime");
  assert.equal(lock.packages[""]?.version, PI_VERSION, "the lockfile package root must identify the bundled Pi runtime");
  assert.equal(lock.packages[""]["dependencies"]["@earendil-works/pi-coding-agent"], PI_VERSION);
  assert.ok(
    Object.values(lock.packages)
      .filter((pkg) => pkg.resolved?.startsWith("https://registry.npmjs.org/"))
      .every((pkg) => /^sha512-/.test(pkg.integrity)),
    "every registry dependency must have an integrity hash",
  );
  for (const name of PI_PACKAGE_NAMES) {
    assertLockedPiPackage(name, lock.packages[`node_modules/${name}`]);
  }

  const semver = lock.packages["node_modules/semver"];
  assert.equal(semver?.version, "7.8.6", "Pi 1.12.0 must include the fixed semver release");
  assert.match(semver.integrity, /^sha512-/);
  assert.equal(lock.packages["node_modules/@isaacs/nonrecursive-glob-match"]?.version, "1.1.14");
});

test("the installed Pi executable is exactly version 1.12.0", () => {
  const pi = fileURLToPath(new URL("node_modules/.bin/pi", workerDirectory));
  const result = spawnSync(pi, ["--version"], { encoding: "utf8" });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout.trim(), PI_VERSION);
});

test("pins a multiarch Node image and runs the worker without root", async () => {
  const dockerfile = await readFile(new URL("Dockerfile.pi-worker", workerDirectory), "utf8");

  assert.match(dockerfile, /^FROM node:26-bookworm-slim@sha256:[a-f0-9]{64}/m);
  assert.match(dockerfile, /^FROM node:26-bookworm-slim@sha256:[a-f0-9]{64} AS dependencies$/m);
  assert.match(dockerfile, /^FROM node:26-bookworm-slim@sha256:[a-f0-9]{64} AS worker$/m);
  assert.match(dockerfile, /^USER 65532:65532$/m);
  assert.match(dockerfile, /npm ci --omit=dev/);
  assert.match(dockerfile, /apt-get install --no-install-recommends -y git/);
  assert.match(dockerfile, /rm -rf \/var\/lib\/apt\/lists/);
  assert.match(dockerfile, /git --version/);
  assert.doesNotMatch(dockerfile, /apt-get (?:upgrade|dist-upgrade)/);
  assert.match(dockerfile, /mkdir -p [^\n]*\/run\/fossil/);
  assert.match(dockerfile, /touch \/run\/fossil\/task-prompt\.txt/);
  assert.match(dockerfile, /\/run\/fossil\/gateway-token/);
  assert.match(dockerfile, /\/run\/fossil\/gateway-ca\.pem/);
  assert.match(dockerfile, /chown -R 65532:65532 [^\n]*\/run\/fossil/);
  assert.doesNotMatch(dockerfile, /\bnode:latest\b/);
});
