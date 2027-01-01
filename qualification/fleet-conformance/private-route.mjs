// Used only by the temporary local Wrangler fixture. Never deploy this worker.
const runId = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
const runRead = new RegExp(`^/v1/worker/runs/${runId}$`);
const runAction = new RegExp(`^/v1/worker/runs/${runId}/(started|events|completed|failed|cancelled)$`);
const receipt = new RegExp(`^/__rf/(receipt|expire-claim)/${runId}$`);

function matchesPrivateOrigin(url, port) {
  return url.protocol === "https:" && url.hostname === "soyuz-fixture.test"
    && ["443", "8443"].includes(port) && (url.port || "443") === port
    && !url.username && !url.password && !url.search && !url.hash;
}

export function privateRoute(url, method, port = "443") {
  if (!matchesPrivateOrigin(url, port)) return "deny";
  const path = url.pathname;
  if (method === "GET" && path === "/health") return "health";
  if ((method === "POST" && (
    ["/v1/worker/fleet/enroll", "/v1/worker/fleet/heartbeat",
      "/v1/worker/fleet/rotate-request", "/v1/worker/assignments/claim"].includes(path)
      || runAction.test(path)
  )) || (method === "GET" && runRead.test(path))) return "worker";
  if ((method === "GET" && (["/__rf/metrics"].includes(path) || /^\/__rf\/receipt\//.test(path) && receipt.test(path)))
    || (method === "POST" && (
      ["/__rf/submit", "/__rf/reconcile"].includes(path)
      || /^\/__rf\/operator\/[a-zA-Z0-9_-]{1,64}$/.test(path)
      || /^\/__rf\/expire-rotation\/[a-zA-Z0-9_-]{1,64}$/.test(path)
      || /^\/__rf\/expire-claim\//.test(path) && receipt.test(path)
    )) || (method === "GET" && /^\/__rf\/registry\/[a-zA-Z0-9_-]{1,64}$/.test(path))) return "control";
  return "deny";
}
