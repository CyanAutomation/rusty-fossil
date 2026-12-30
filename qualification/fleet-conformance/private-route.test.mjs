import assert from "node:assert/strict";
import test from "node:test";
import { privateRoute } from "./private-route.mjs";
import { handlePrivateRequest } from "./private-handler.mjs";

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
  assert.equal(route("/__rf/unknown", "POST"), "deny");
});

test("the configured unprivileged origin is exact", () => {
  const alternate = new URL("https://soyuz-fixture.test:8443/health");
  assert.equal(privateRoute(alternate, "GET", "8443"), "health");
  assert.equal(privateRoute(alternate, "GET", "443"), "deny");
  assert.equal(privateRoute(new URL("https://soyuz-fixture.test/health"), "GET", "8443"), "deny");
  assert.equal(privateRoute(new URL("https://soyuz-fixture.test:9443/health"), "GET", "9443"), "deny");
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
