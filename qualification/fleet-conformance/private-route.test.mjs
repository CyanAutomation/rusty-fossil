import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { privateRoute } from "./private-route.mjs";
import { handlePrivateRequest } from "./private-handler.mjs";
import { readRegistrySnapshot } from "./private-registry-readback.mjs";

const run = "018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02";
const route = (path, method = "GET", host = "soyuz-fixture.test") =>
  privateRoute(new URL(`https://${host}${path}`), method);

test("only the reserved HTTPS origin exposes signed fixture routes", () => {
  assert.equal(route("/v1/worker/fleet/enroll", "POST"), "worker");
  assert.equal(route("/v1/worker/fleet/heartbeat", "POST"), "worker");
  assert.equal(route("/v1/worker/fleet/rotate-request", "POST"), "worker");
  assert.equal(route("/v1/worker/assignments/claim", "POST"), "worker");
  assert.equal(route(`/v1/worker/runs/${run}`), "worker");
  for (const action of ["started", "events", "completed", "failed", "cancelled"]) {
    assert.equal(route(`/v1/worker/runs/${run}/${action}`, "POST"), "worker");
  }
  assert.equal(route("/health"), "health");
  for (const [path, method, host] of [
    ["/v1/runs", "POST"], ["/dashboard/api/fleet", "GET"],
    [`/v1/worker/runs/${run}/publication-intents`, "POST"],
    ["/v1/worker/fleet/enroll", "GET"],
    ["/v1/worker/runs/not-a-uuid", "GET"],
    ["/__rf/submit", "POST", "example.com"],
    ["/health", "GET", "soyuz-fixture.test.example.com"],
  ]) assert.equal(route(path, method, host), "deny");
  assert.equal(privateRoute(new URL("http://soyuz-fixture.test/health"), "GET"), "deny");
  assert.equal(privateRoute(new URL("https://soyuz-fixture.test:8443/health"), "GET"), "deny");
  assert.equal(route("/health?unexpected=1"), "deny");
});

test("operator controls are separately classified for secret verification", () => {
  assert.equal(route("/__rf/submit", "POST"), "control");
  assert.equal(route("/__rf/operator/lab_arm_2", "POST"), "control");
  assert.equal(route(`/__rf/receipt/${run}`), "control");
  assert.equal(route("/__rf/registry/lab_arm_1"), "control");
  assert.equal(route("/__rf/registry/lab_arm_1", "POST"), "deny");
  assert.equal(route("/__rf/registry/invalid.node"), "deny");
  assert.equal(route("/__rf/combined/status"), "deny");
  assert.equal(route("/__rf/unknown", "POST"), "deny");
});

test("each fixture path is allowed only for its declared method", () => {
  const routes = [
    ["/health", "GET", "health"],
    ["/v1/worker/fleet/heartbeat", "POST", "worker"],
    [`/v1/worker/runs/${run}`, "GET", "worker"],
    [`/v1/worker/runs/${run}/completed`, "POST", "worker"],
    ["/__rf/metrics", "GET", "control"],
    ["/__rf/submit", "POST", "control"],
    ["/__rf/registry/lab_arm_1", "GET", "control"],
  ];

  for (const [path, method, expected] of routes) {
    assert.equal(route(path, method), expected, `${method} ${path}`);
    assert.equal(route(path, method === "GET" ? "POST" : "GET"), "deny", `${path} wrong method`);
  }
  for (const method of ["HEAD", "PUT", "PATCH", "DELETE", "OPTIONS"]) {
    assert.equal(route("/health", method), "deny", `${method} /health`);
  }
});

test("the configured unprivileged origin is exact", () => {
  const alternate = new URL("https://soyuz-fixture.test:8443/health");
  assert.equal(privateRoute(alternate, "GET", "8443"), "health");
  assert.equal(privateRoute(alternate, "GET", "443"), "deny");
  assert.equal(privateRoute(new URL("https://soyuz-fixture.test/health"), "GET", "8443"), "deny");
  assert.equal(privateRoute(new URL("https://soyuz-fixture.test:9443/health"), "GET", "9443"), "deny");
  for (const url of [
    new URL("https://example.test/health"),
    new URL("https://soyuz-fixture.test.example.com/health"),
    new URL("https://user@soyuz-fixture.test/health"),
    new URL("https://user:secret@soyuz-fixture.test/health"),
    new URL("https://soyuz-fixture.test/health#fragment"),
  ]) assert.equal(privateRoute(url, "GET"), "deny", url.href);
});

test("controls require a private token and signed requests preserve their URL", async () => {
  const env = { SOYUZ_ENVIRONMENT: "development", RF_FIXTURE_CONTROL: "local-only" };
  const seen = [];
  const fixture = { fetch: async request => {
    seen.push(request.url);
    return new Response("ok");
  } };
  const call = (path, headers = {}, environment = env) => handlePrivateRequest(
    new Request(`https://soyuz-fixture.test${path}`, { method: "POST", headers }),
    environment, {}, fixture);
  assert.equal((await call("/__rf/submit")).status, 403);
  assert.equal((await call("/__rf/submit", { "x-rf-fixture-control": "wrong" })).status, 403);
  assert.equal((await call("/__rf/submit", { "x-rf-fixture-control": "local-only" })).status, 200);
  assert.equal(seen.pop(), "https://127.0.0.1/__rf/submit");
  assert.equal((await call("/v1/worker/fleet/heartbeat")).status, 401);
  assert.equal((await call("/v1/worker/fleet/heartbeat", {
    "x-fleet-signature": "test", authorization: "Bearer test",
  })).status, 401);
  assert.equal((await call("/v1/worker/fleet/heartbeat", { "x-fleet-signature": "test" })).status, 200);
  assert.equal(seen.pop(), "https://soyuz-fixture.test/v1/worker/fleet/heartbeat");
  assert.equal((await call("/__rf/submit", { "x-rf-fixture-control": "local-only" },
    { ...env, SOYUZ_ENVIRONMENT: "production" })).status, 403);
});

test("registry readback control authenticates before calling the fixture", async () => {
  const env = { SOYUZ_ENVIRONMENT: "development", RF_FIXTURE_CONTROL: "local-only" };
  const seen = [];
  const fixture = { fetch: async request => {
    seen.push(request.url);
    return Response.json({ schemaVersion: 1, node: null });
  } };
  const request = headers => handlePrivateRequest(
    new Request("https://soyuz-fixture.test/__rf/registry/lab_arm_1", { headers }), env, {}, fixture);

  assert.equal((await request({})).status, 403);
  assert.equal((await request({ "x-rf-fixture-control": "wrong" })).status, 403);
  assert.deepEqual(seen, []);

  const response = await request({ "x-rf-fixture-control": "local-only" });
  assert.equal(response.status, 200);
  assert.equal(seen.pop(), "https://127.0.0.1/__rf/registry/lab_arm_1");
});

function fakeD1(row) {
  const observed = { statements: [], bound: [], writes: 0 };
  return {
    observed,
    db: {
      prepare(sql) {
        observed.statements.push(sql);
        return {
          bind(...values) {
            observed.bound.push(values);
            return {
              async first() { return row; },
              async run() { observed.writes += 1; throw new Error("readback must not write"); },
            };
          },
        };
      },
    },
  };
}

function pendingRow(overrides = {}) {
  return {
    node_id: "lab_arm_1",
    generation: 1,
    public_key: "33".repeat(32),
    state: "pending",
    capacity: 0,
    enrollment_expires_at: 1,
    last_heartbeat_at: null,
    reported_active: 0,
    remote_assignment_count: 0,
    ...overrides,
  };
}

test("readback matches a synthetic pending expired identity without exposing key material", async () => {
  const nodeId = "lab_arm_1";
  const publicKey = "11".repeat(32);
  const now = Date.UTC(2027, 0, 1, 0, 0, 0);
  const fixture = fakeD1({
    node_id: nodeId,
    generation: 1,
    public_key: publicKey,
    state: "pending",
    capacity: 0,
    enrollment_expires_at: now - 1_000,
    last_heartbeat_at: null,
    reported_active: 0,
    remote_assignment_count: 0,
  });

  const snapshot = await readRegistrySnapshot(fixture.db, nodeId, now);

  assert.deepEqual(snapshot, {
    schemaVersion: 1,
    node: {
      nodeId,
      generation: 1,
      state: "pending",
      fingerprint: createHash("sha256").update(Buffer.from(publicKey, "hex")).digest("hex"),
      capacity: 0,
      enrollment: {
        status: "pending_expired",
        expiresAt: new Date(now - 1_000).toISOString(),
      },
      lastHeartbeatAt: null,
      reportedActive: false,
      remoteAssignments: 0,
    },
  });
  assert.equal(fixture.observed.bound.length, 1);
  assert.deepEqual(fixture.observed.bound[0], [nodeId]);
  assert.match(fixture.observed.statements[0], /COUNT\(\*\).*FROM runs/s);
  assert.match(fixture.observed.statements[0], /r\.status IN \('claimed', 'running', 'cancel_requested'\)/);
  assert.equal(fixture.observed.writes, 0);
  assert.equal(JSON.stringify(snapshot).includes(publicKey), false);
  assert.equal(JSON.stringify(snapshot).includes("public_key"), false);
});

test("readback reports an enabled synthetic identity and one remote assignment", async () => {
  const nodeId = "lab_arm_1";
  const publicKey = "22".repeat(32);
  const now = Date.UTC(2027, 0, 1, 0, 0, 0);
  const heartbeat = now - 30_000;
  const fixture = fakeD1({
    node_id: nodeId,
    generation: 2,
    public_key: publicKey,
    state: "enabled",
    capacity: 1,
    enrollment_expires_at: null,
    last_heartbeat_at: heartbeat,
    reported_active: 1,
    remote_assignment_count: 1,
  });

  const snapshot = await readRegistrySnapshot(fixture.db, nodeId, now);
  assert.equal(snapshot.node.generation, 2);
  assert.equal(snapshot.node.state, "enabled");
  assert.equal(snapshot.node.capacity, 1);
  assert.deepEqual(snapshot.node.enrollment, { status: "not_pending", expiresAt: null });
  assert.equal(snapshot.node.lastHeartbeatAt, new Date(heartbeat).toISOString());
  assert.equal(snapshot.node.reportedActive, true);
  assert.equal(snapshot.node.remoteAssignments, 1);
  assert.equal(fixture.observed.writes, 0);
});

test("readback fails closed on timestamp values forbidden by the pinned registry schema", async () => {
  const now = Date.UTC(2027, 0, 1, 0, 0, 0);
  const base = {
    node_id: "lab_arm_1",
    generation: 1,
    public_key: "33".repeat(32),
    state: "pending",
    capacity: 0,
    enrollment_expires_at: 0,
    last_heartbeat_at: null,
    reported_active: 0,
    remote_assignment_count: 0,
  };

  for (const row of [
    base,
    { ...base, enrollment_expires_at: null },
    { ...base, state: "enabled", enrollment_expires_at: null, last_heartbeat_at: 0 },
  ]) {
    const fixture = fakeD1(row);
    await assert.rejects(readRegistrySnapshot(fixture.db, row.node_id, now),
      /registry readback row failed validation/);
    assert.equal(fixture.observed.writes, 0);
  }
});

test("readback accepts schema boundaries and rejects invalid registry field boundaries", async () => {
  const maximum = fakeD1(pendingRow({
    generation: 999_999_999,
    capacity: 64,
    enrollment_expires_at: 1,
    last_heartbeat_at: 1,
    reported_active: 1,
  }));
  const boundary = await readRegistrySnapshot(maximum.db, "lab_arm_1", 0);
  assert.equal(boundary.node.generation, 999_999_999);
  assert.equal(boundary.node.capacity, 64);
  assert.deepEqual(boundary.node.enrollment, {
    status: "pending_current",
    expiresAt: new Date(1).toISOString(),
  });
  assert.equal(boundary.node.lastHeartbeatAt, new Date(1).toISOString());

  const invalidRows = [
    [pendingRow({ node_id: "other_node" }), /registry readback row failed validation/],
    [pendingRow({ generation: 0 }), /registry readback row failed validation/],
    [pendingRow({ generation: 1_000_000_000 }), /registry readback row failed validation/],
    [pendingRow({ capacity: -1 }), /registry readback row failed validation/],
    [pendingRow({ capacity: 65 }), /registry readback row failed validation/],
    [pendingRow({ state: "unknown" }), /registry readback row failed validation/],
    [pendingRow({ state: "enabled" }), /registry readback row failed validation/],
    [pendingRow({ public_key: "AA".repeat(32) }), /public_key/],
    [pendingRow({ last_heartbeat_at: -1 }), /registry readback row failed validation/],
    [pendingRow({ reported_active: 2 }), /registry readback row failed validation/],
    [pendingRow({ remote_assignment_count: -1 }), /registry readback row failed validation/],
    [pendingRow({ remote_assignment_count: Number.MAX_SAFE_INTEGER + 1 }), /registry readback row failed validation/],
  ];
  for (const [row, expected] of invalidRows) {
    const fixture = fakeD1(row);
    await assert.rejects(readRegistrySnapshot(fixture.db, "lab_arm_1", 0),
      expected);
    assert.equal(fixture.observed.writes, 0);
  }
});

test("readback rejects malformed node IDs before querying the registry", async () => {
  const fixture = fakeD1(null);
  await assert.rejects(readRegistrySnapshot(fixture.db, "../lab_arm_1", Date.now()), /node ID/i);
  assert.deepEqual(fixture.observed.statements, []);
});
