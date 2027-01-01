// Method-scoped routes for the disposable local combined fixture only.
const UUID = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
const REGISTRY_READ = /^\/__rf\/registry\/[A-Za-z0-9_-]{1,64}$/;
const FENCED_RUN_READ = new RegExp(`^/v1/worker/runs/${UUID}$`);
const SIGNED_RUN_WRITES = new RegExp(`^/v1/worker/runs/${UUID}/(?:started|events|completed)$`);
const SIGNED_FLEET_ROUTES = [
  ["/v1/worker/fleet/enroll", "worker"],
  ["/v1/worker/fleet/heartbeat", "worker"],
];
const RECEIPT = new RegExp(`^/__rf/receipt/${UUID}$`);
const RESULT = new RegExp(`^/__rf/combined/result/${UUID}$`);
const OPERATOR = /^\/__rf\/operator\/[A-Za-z0-9_-]{1,64}$/;
const PRIVATE_HOST = "soyuz-fixture.test";
const ROUTES_BY_METHOD = new Map([
  ["GET", [
    ["/health", "health"],
    ["/__rf/combined/status", "status"],
    [REGISTRY_READ, "registry"],
    [FENCED_RUN_READ, "worker"],
    [RECEIPT, "receipt"],
    [RESULT, "result"],
  ]],
  ["POST", [
    ["/__rf/combined/release", "release"],
    ["/__rf/submit", "fixture-control"],
    [OPERATOR, "fixture-control"],
    ...SIGNED_FLEET_ROUTES,
    ["/v1/worker/assignments/claim", "worker"],
    [SIGNED_RUN_WRITES, "worker"],
  ]],
]);

function exactOrigin(url, configuredPort) {
  return url.protocol === "https:" && url.hostname === PRIVATE_HOST
    && configuredPort === "18443" && url.port === configuredPort
    && !url.username && !url.password && !url.search && !url.hash;
}

function matchesPath(path, expected) {
  return typeof expected === "string" ? path === expected : expected.test(path);
}

function routeForMethod(method, path) {
  const route = ROUTES_BY_METHOD.get(method)?.find(([expected]) => matchesPath(path, expected));
  return route?.[1] ?? "deny";
}

export function privateCombinedRoute(url, method, configuredPort) {
  if (!exactOrigin(url, configuredPort)) return "deny";
  return routeForMethod(method, url.pathname);
}
