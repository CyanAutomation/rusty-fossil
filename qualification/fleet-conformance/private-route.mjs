// Used only by the temporary local Wrangler fixture. Never deploy this worker.
const runId = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
const runRead = new RegExp(`^/v1/worker/runs/${runId}$`);
const runAction = new RegExp(`^/v1/worker/runs/${runId}/(started|events|completed|failed|cancelled)$`);
const receipt = new RegExp(`^/__rf/receipt/${runId}$`);
const expireClaim = new RegExp(`^/__rf/expire-claim/${runId}$`);
const registryRead = /^\/__rf\/registry\/[a-zA-Z0-9_-]{1,64}$/;
const operatorAction = /^\/__rf\/operator\/[a-zA-Z0-9_-]{1,64}$/;
const expireRotation = /^\/__rf\/expire-rotation\/[a-zA-Z0-9_-]{1,64}$/;
const PRIVATE_PORTS = new Set(["443", "8443"]);

const ROUTES_BY_METHOD = new Map([
  ["GET", [
    ["/health", "health"],
    ["/__rf/metrics", "control"],
    [runRead, "worker"],
    [receipt, "control"],
    [registryRead, "control"],
  ]],
  ["POST", [
    ["/v1/worker/fleet/enroll", "worker"],
    ["/v1/worker/fleet/heartbeat", "worker"],
    ["/v1/worker/fleet/rotate-request", "worker"],
    ["/v1/worker/assignments/claim", "worker"],
    [runAction, "worker"],
    ["/__rf/submit", "control"],
    ["/__rf/reconcile", "control"],
    [operatorAction, "control"],
    [expireRotation, "control"],
    [expireClaim, "control"],
  ]],
]);

function matchesPrivateOrigin(url, port) {
  return url.protocol === "https:" && url.hostname === "soyuz-fixture.test"
    && PRIVATE_PORTS.has(port) && (url.port || "443") === port
    && !url.username && !url.password && !url.search && !url.hash;
}

function matchesPath(path, expected) {
  if (typeof expected === "string") return path === expected;
  return expected.test(path);
}

function routeForMethod(method, path) {
  const routes = ROUTES_BY_METHOD.get(method) ?? [];
  for (const [expected, kind] of routes) {
    if (matchesPath(path, expected)) return kind;
  }
  return "deny";
}

export function privateRoute(url, method, port = "443") {
  if (!matchesPrivateOrigin(url, port)) return "deny";
  return routeForMethod(method, url.pathname);
}
