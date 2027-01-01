import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { handlePrivateCombinedRequest } from "./private-combined-handler.mjs";
import { privateCombinedRoute } from "./private-combined-route.mjs";

const port = "18443";
const token = "synthetic-control-token";
const origin = `https://soyuz-fixture.test:${port}`;
const claimPath = "/v1/worker/assignments/claim";
const fencedRunPath = "/v1/worker/runs/018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02";
const startedPath = `${fencedRunPath}/started`;
const eventsPath = `${fencedRunPath}/events`;
const completionPath = `${fencedRunPath}/completed`;
const enrollmentPath = "/v1/worker/fleet/enroll";
const heartbeatPath = "/v1/worker/fleet/heartbeat";
const request = (path, method = "GET", headers = {}) => new Request(`${origin}${path}`, { method, headers });

test("private combined route requires its exact TLS host and dedicated port", () => {
  assert.equal(privateCombinedRoute(new URL(`${origin}/health`), "GET", port), "health");
  assert.equal(privateCombinedRoute(new URL(`${origin}/__rf/combined/status`), "GET", port), "status");
  assert.equal(privateCombinedRoute(new URL(`${origin}/__rf/registry/lab_arm_1`), "GET", port), "registry");
  assert.equal(privateCombinedRoute(new URL(`${origin}/__rf/combined/result/018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02`), "GET", port), "result");
  assert.equal(privateCombinedRoute(new URL(`${origin}/__rf/receipt/018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02`), "GET", port), "receipt");
  assert.equal(privateCombinedRoute(new URL(`${origin}/__rf/combined/release`), "POST", port), "release");
  assert.equal(privateCombinedRoute(new URL(`${origin}/__rf/submit`), "POST", port), "fixture-control");
  assert.equal(privateCombinedRoute(new URL(`${origin}/__rf/operator/lab_arm_1`), "POST", port), "fixture-control");
  assert.equal(privateCombinedRoute(new URL(`${origin}${claimPath}`), "POST", port), "worker");
  assert.equal(privateCombinedRoute(new URL(`${origin}${fencedRunPath}`), "GET", port), "worker");
  assert.equal(privateCombinedRoute(new URL(`${origin}${startedPath}`), "POST", port), "worker");
  assert.equal(privateCombinedRoute(new URL(`${origin}${eventsPath}`), "POST", port), "worker");
  assert.equal(privateCombinedRoute(new URL(`${origin}${completionPath}`), "POST", port), "worker");
  assert.equal(privateCombinedRoute(new URL(`${origin}${enrollmentPath}`), "POST", port), "worker");
  assert.equal(privateCombinedRoute(new URL(`${origin}${heartbeatPath}`), "POST", port), "worker");

  for (const [url, method, configuredPort] of [
    [`http://soyuz-fixture.test:${port}/health`, "GET", port],
    [`https://soyuz-fixture.test/health`, "GET", port],
    [`https://soyuz-fixture.test:8443/health`, "GET", port],
    [`https://other.test:${port}/health`, "GET", port],
    [`https://user@soyuz-fixture.test:${port}/health`, "GET", port],
    [`${origin}/health?check=1`, "GET", port],
    [`${origin}/health#fragment`, "GET", port],
    [`${origin}/__rf/combined/status`, "POST", port],
    [`${origin}/__rf/combined/release`, "GET", port],
    [`${origin}/__rf/receipt/018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02`, "POST", port],
    [`${origin}/__rf/combined/result/not-a-uuid`, "GET", port],
    [`${origin}/__rf/receipt/not-a-uuid`, "GET", port],
    [`${origin}/__rf/registry/lab.arm_1`, "GET", port],
    [`${origin}/v1/worker/assignments/claim`, "GET", port],
    [`${origin}${fencedRunPath}`, "POST", port],
    [`${origin}${startedPath}`, "GET", port],
    [`${origin}${eventsPath}`, "GET", port],
    [`${origin}${fencedRunPath}/extra`, "GET", port],
    [`${origin}${enrollmentPath}`, "GET", port],
    [`${origin}${heartbeatPath}`, "GET", port],
    [`${origin}/v1/worker/fleet/rotate-request`, "POST", port],
    [`${origin}/__rf/unknown`, "POST", port],
    [`${origin}/health`, "GET", "18444"],
  ]) assert.equal(privateCombinedRoute(new URL(url), method, configuredPort), "deny", `${method} ${url}`);

  for (const method of ["HEAD", "PUT", "PATCH", "DELETE", "OPTIONS"]) {
    assert.equal(privateCombinedRoute(new URL(`${origin}/health`), method, port), "deny");
  }
});

function fakeDb() {
  const observed = { reads: 0, writes: 0, statements: [] };
  const key = "a4".repeat(32);
  const db = {
    prepare(sql) {
      observed.statements.push(sql);
        async function first() {
          observed.reads += 1;
          if (sql.includes("rf_combined_control")) return { hold_claim: 1, completion_lost: 0 };
          if (sql.includes("SELECT status FROM runs")) return { status: "completed" };
          if (sql.includes("publication_intents")) return { count: 0 };
          return {
            node_id: "lab_arm_1", generation: 3, public_key: key, state: "enabled",
            capacity: 1, enrollment_expires_at: null, last_heartbeat_at: 1_800_000_000_000,
            reported_active: 1, remote_assignment_count: 1,
          };
        }
      return {
          bind() { return { first, all: async () => ({
            results: sql.includes("FROM run_events") ? [{ type: "run.completed", count: 1 }] : [],
          }) }; },
        async all() {
          observed.reads += 1;
          if (sql.includes("rf_combined_events")) {
            return { results: [{ kind: "claim", attempts: 2, logical_requests: 1, logical_runs: 1 }] };
          }
            if (sql.includes("FROM run_events")) return { results: [{ type: "run.completed", count: 1 }] };
          return { results: [] };
        },
          first,
        async run() { observed.writes += 1; return { success: true }; },
      };
    },
  };
  return { db, observed, key };
}

test("authorization denies control and worker requests before reads, writes, or forwarding", async () => {
  const fake = fakeDb();
  const forwarded = [];
  const env = { SOYUZ_ENVIRONMENT: "development", RF_PRIVATE_COMBINED_PORT: port,
    RF_FIXTURE_CONTROL: token, DB: fake.db };
  const combined = { async fetch(req) { forwarded.push(req.url); return Response.json({ ok: true }); } };
  const call = (req, currentEnv = env) => handlePrivateCombinedRequest(req, currentEnv, {}, combined);

  assert.equal((await call(request("/__rf/combined/status"))).status, 403);
  assert.equal((await call(request(
    "/__rf/receipt/018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02",
  ))).status, 403);
  assert.equal((await call(request("/__rf/combined/release", "POST", {
    "x-rf-fixture-control": "wrong",
  }))).status, 403);
  assert.equal((await call(request("/__rf/registry/lab_arm_1"), { ...env, SOYUZ_ENVIRONMENT: "production" })).status, 403);
  assert.equal((await call(request(claimPath, "POST"))).status, 401);
  assert.equal((await call(request(enrollmentPath, "POST"))).status, 401);
  assert.equal((await call(request(heartbeatPath, "POST"))).status, 401);
  assert.equal((await call(request(fencedRunPath, "GET"))).status, 401);
  assert.equal((await call(request(startedPath, "POST"))).status, 401);
  assert.equal((await call(request(claimPath, "POST", {
    "x-fleet-signature": "synthetic", authorization: "Bearer synthetic",
  }))).status, 401);
  assert.equal((await call(request("/__rf/combined/release", "GET", {
    "x-rf-fixture-control": token,
  }))).status, 404);
  assert.equal(fake.observed.reads, 0);
  assert.equal(fake.observed.writes, 0);
  assert.deepEqual(forwarded, []);
});

test("combined status is read-only and exposes replay counts without identifiers", async () => {
  const fake = fakeDb();
  const env = { SOYUZ_ENVIRONMENT: "development", RF_PRIVATE_COMBINED_PORT: port,
    RF_FIXTURE_CONTROL: token, DB: fake.db };
  const response = await handlePrivateCombinedRequest(request("/__rf/combined/status", "GET", {
    "x-rf-fixture-control": token,
  }), env, {}, { async fetch() { assert.fail("status must not call the worker"); } });

  assert.equal(response.status, 200);
  const body = await response.json();
  assert.deepEqual(body, {
    schemaVersion: 1,
    control: { claimHeld: true, completionResponseLost: false },
    events: [{ kind: "claim", attempts: 2, logicalRequests: 1, logicalRuns: 1 }],
  });
  const serialized = JSON.stringify(body);
  assert.equal(serialized.includes("request_id"), false);
  assert.equal(serialized.includes("run_id"), false);
  assert.equal(serialized.includes("018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02"), false);
  assert.equal(serialized.includes(token), false);
  assert.equal(fake.observed.writes, 0);
  assert.equal(fake.observed.statements.length, 2);
  assert.match(fake.observed.statements[0], /COUNT\(DISTINCT request_id\)/);
  assert.match(fake.observed.statements[0], /COUNT\(DISTINCT run_id\)/);
});

test("registry route returns the validated synthetic projection without the public key", async () => {
  const fake = fakeDb();
  const env = { SOYUZ_ENVIRONMENT: "development", RF_PRIVATE_COMBINED_PORT: port,
    RF_FIXTURE_CONTROL: token, DB: fake.db };
  const response = await handlePrivateCombinedRequest(request("/__rf/registry/lab_arm_1", "GET", {
    "x-rf-fixture-control": token,
  }), env, {}, { async fetch() { assert.fail("registry readback must not call the worker"); } });

  assert.equal(response.status, 200);
  const body = await response.json();
  assert.equal(body.node.nodeId, "lab_arm_1");
  assert.equal(body.node.generation, 3);
  assert.equal(body.node.state, "enabled");
  assert.equal(body.node.capacity, 1);
  assert.equal(body.node.remoteAssignments, 1);
  assert.equal(body.node.fingerprint, createHash("sha256").update(Buffer.from(fake.key, "hex")).digest("hex"));
  assert.equal(JSON.stringify(body).includes(fake.key), false);
  assert.equal(JSON.stringify(body).includes("public_key"), false);
  assert.equal(fake.observed.writes, 0);
});

test("result control returns bounded lifecycle evidence without the run identifier", async () => {
  const fake = fakeDb();
  const env = { SOYUZ_ENVIRONMENT: "development", RF_PRIVATE_COMBINED_PORT: port,
    RF_FIXTURE_CONTROL: token, DB: fake.db };
  const response = await handlePrivateCombinedRequest(request(
    "/__rf/combined/result/018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02", "GET", {
      "x-rf-fixture-control": token,
    }), env, {}, { async fetch() { assert.fail("result readback must not call the worker"); } });

  assert.equal(response.status, 200);
  const body = await response.json();
  assert.deepEqual(body, {
    schemaVersion: 1, runStatus: "completed",
    events: [{ type: "run.completed", count: 1 }], publicationCount: 0,
  });
  assert.equal(JSON.stringify(body).includes("018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02"), false);
  assert.equal(JSON.stringify(body).includes("run_id"), false);
  assert.equal(fake.observed.writes, 0);
});

test("fixture controls are forwarded and only approved signed worker URLs pass", async () => {
  const fake = fakeDb();
  const forwarded = [];
  const env = { SOYUZ_ENVIRONMENT: "development", RF_PRIVATE_COMBINED_PORT: port,
    RF_FIXTURE_CONTROL: token, DB: fake.db };
  const combined = { async fetch(req) { forwarded.push(req.url); return Response.json({ ok: true }); } };

  const release = await handlePrivateCombinedRequest(request("/__rf/combined/release", "POST", {
    "x-rf-fixture-control": token,
  }), env, {}, combined);
  assert.equal(release.status, 200);
  assert.equal(forwarded.pop(), `${origin}/__rf/combined/release`);

  const worker = await handlePrivateCombinedRequest(request(claimPath, "POST", {
    "x-fleet-signature": "synthetic-signed-request",
  }), env, {}, combined);
  assert.equal(worker.status, 200);
  assert.equal(forwarded.pop(), `${origin}${claimPath}`);

  const fencedRead = await handlePrivateCombinedRequest(request(fencedRunPath, "GET", {
    "x-fleet-signature": "synthetic-signed-request",
  }), env, {}, combined);
  assert.equal(fencedRead.status, 200);
  assert.equal(forwarded.pop(), `${origin}${fencedRunPath}`);

  for (const path of [startedPath, eventsPath]) {
    const response = await handlePrivateCombinedRequest(request(path, "POST", {
      "x-fleet-signature": "synthetic-signed-request",
    }), env, {}, combined);
    assert.equal(response.status, 200);
    assert.equal(forwarded.pop(), `${origin}${path}`);
  }

  for (const path of [enrollmentPath, heartbeatPath]) {
    const response = await handlePrivateCombinedRequest(request(path, "POST", {
      "x-fleet-signature": "synthetic-signed-request",
    }), env, {}, combined);
    assert.equal(response.status, 200);
    assert.equal(forwarded.pop(), `${origin}${path}`);
  }
  assert.equal(fake.observed.writes, 0);
});

test("receipt is token-gated and forwarded to the pinned read-only fixture handler", async () => {
  const fake = fakeDb();
  const forwarded = [];
  const env = { SOYUZ_ENVIRONMENT: "development", RF_PRIVATE_COMBINED_PORT: port,
    RF_FIXTURE_CONTROL: token, DB: fake.db };
  const combined = { async fetch(req) {
    forwarded.push(req.url);
    return Response.json({ received: false, events: [] });
  } };
  const path = "/__rf/receipt/018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02";

  const denied = await handlePrivateCombinedRequest(request(path), env, {}, combined);
  assert.equal(denied.status, 403);
  assert.deepEqual(forwarded, []);

  const response = await handlePrivateCombinedRequest(request(path, "GET", {
    "x-rf-fixture-control": token,
  }), env, {}, combined);
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { received: false, events: [] });
  assert.deepEqual(forwarded, [`${origin}${path}`]);
  assert.equal(fake.observed.writes, 0);
});
