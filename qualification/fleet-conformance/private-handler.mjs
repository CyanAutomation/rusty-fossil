import { privateRoute } from "./private-route.mjs";

// Wrangler serves this wrapper locally. The control token stays on the Mac.
export async function handlePrivateRequest(request, env, context, fixture) {
  if (env.SOYUZ_ENVIRONMENT !== "development") return new Response(null, { status: 403 });
  const url = new URL(request.url);
  const route = privateRoute(url, request.method, env.RF_PRIVATE_HTTPS_PORT);
  if (route === "deny") return new Response(null, { status: 404 });
  if (route === "worker" && (!request.headers.get("x-fleet-signature")
    || request.headers.has("authorization"))) return new Response(null, { status: 401 });
  if (route === "control") {
    if (!env.RF_FIXTURE_CONTROL
      || request.headers.get("x-rf-fixture-control") !== env.RF_FIXTURE_CONTROL) {
      return new Response(null, { status: 403 });
    }
    // The existing control handler accepts loopback URLs only. Worker requests
    // retain their original URL because the signature covers the full URL.
    url.hostname = "127.0.0.1";
    return fixture.fetch(new Request(url, request), env, context);
  }
  return fixture.fetch(request, env, context);
}
