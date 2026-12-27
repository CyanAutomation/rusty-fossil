import test from "node:test";
import assert from "node:assert/strict";
import mock, { MockBudget } from "./mock-provider.mjs";

const key = "a".repeat(64);
const model = "custom-rf-fixture/disposable-test-model";
function setup() {
  const values = new Map();
  const storage = {
    async transaction(fn) {
      return fn({
        async get(name) { return values.get(name); },
        async put(name, value) { values.set(name, value); },
      });
    },
  };
  const budget = new MockBudget({ storage });
  return {
    MOCK_KEY: key, MODEL_ID: model, EXPIRES_AT: String(Date.now() + 60_000),
    MOCK_BUDGET: { idFromName: (name) => name, get: () => budget },
  };
}
function request(body = { model, stream: true, messages: [{ role: "user", content: "fixture" }] }, auth = key) {
  return new Request("https://mock.example/v1/chat/completions", {
    method: "POST", headers: { "x-rf-mock-key": auth, "content-type": "application/json" },
    body: JSON.stringify(body),
  });
}
test("rejects unauthorized, unsupported, expired and non-stream requests", async () => {
  const env = setup();
  assert.equal((await mock.fetch(request(undefined, "wrong"), env)).status, 401);
  assert.equal((await mock.fetch(request({ model: "other", stream: true, messages: [] }), env)).status, 400);
  assert.equal((await mock.fetch(request({ model, stream: false, messages: [] }), env)).status, 400);
  env.EXPIRES_AT = "1";
  assert.equal((await mock.fetch(request(), env)).status, 410);
});
test("returns deterministic tool and final streams and enforces total budget", async () => {
  const env = setup();
  const first = await mock.fetch(request(), env);
  assert.equal(first.status, 200);
  assert.match(await first.text(), /call_fixture_edit/);
  const final = await mock.fetch(request({ model, stream: true, messages: [{ role: "tool", content: "ok" }] }), env);
  assert.match(await final.text(), /Fixture task complete/);
  for (let i = 2; i < 20; i++) assert.equal((await mock.fetch(request(), env)).status, 200);
  assert.equal((await mock.fetch(request(), env)).status, 429);
});

test("accepts the unified gateway's chat completions path with authentication", async () => {
  const env = setup();
  const input = new Request("https://mock.example/chat/completions", {
    method: "POST", headers: { "x-rf-mock-key": key, "content-type": "application/json" },
    body: JSON.stringify({ model, stream: true, messages: [{ role: "user", content: "fixture" }] }),
  });
  assert.equal((await mock.fetch(input, env)).status, 200);
});

test("emits only the targeted v4 portfolio edit", async () => {
  const response = await mock.fetch(request(), setup());
  const events = (await response.text()).split("\n")
    .filter((line) => line.startsWith("data: {"))
    .map((line) => JSON.parse(line.slice(6)));
  const call = events.flatMap((event) => event.choices[0].delta.tool_calls ?? [])[0];
  assert.equal(call.function.name, "edit");
  assert.deepEqual(JSON.parse(call.function.arguments), {
    path: "README.md",
    edits: [{
      oldText: "portfolio-backup/index.html is a single-file, self-contained portfolio fallback.",
      newText: "[portfolio-backup/index.html](portfolio-backup/index.html) is a single-file, self-contained portfolio fallback.",
    }],
  });
});
