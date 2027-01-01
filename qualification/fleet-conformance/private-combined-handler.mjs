import { privateCombinedRoute } from "./private-combined-route.mjs";
import { readRegistrySnapshot } from "./private-registry-readback.mjs";

const CONTROL_HEADER = "x-rf-fixture-control";
const EVENT_KINDS = new Set(["claim", "completed"]);
const RUN_STATUSES = new Set(["admitting", "queued", "claimed", "running", "completed", "failed",
  "cancel_requested", "cancelled", "admission_failed"]);
const RUN_EVENT_TYPES = new Set(["run.admitting", "run.queued", "run.claimed", "run.started",
  "run.completed", "run.failed", "run.cancel_requested", "run.cancelled", "run.admission_failed",
  "run.claim_expired", "run.progress", "worker.heartbeat", "stage.changed", "artifacts.uploaded"]);
const DENIED = () => new Response(null, { status: 403 });
const UNAVAILABLE = () => Response.json({ error: { code: "FIXTURE_READBACK_UNAVAILABLE" } }, { status: 503 });

function hasControlToken(request, env) {
  return typeof env.RF_FIXTURE_CONTROL === "string" && env.RF_FIXTURE_CONTROL.length > 0
    && request.headers.get(CONTROL_HEADER) === env.RF_FIXTURE_CONTROL;
}

function validCounter(value) {
  return Number.isSafeInteger(value) && value >= 0;
}

function validEventRow(row, seen) {
  return Boolean(row) && EVENT_KINDS.has(row.kind) && !seen.has(row.kind)
    && validCounter(row.attempts) && validCounter(row.logical_requests)
    && validCounter(row.logical_runs) && row.logical_requests <= row.attempts
    && row.logical_runs <= row.attempts;
}

function sanitizeEventRows(rows) {
  if (!Array.isArray(rows)) return null;
  const seen = new Set();
  const events = [];
  for (const row of rows) {
    if (!validEventRow(row, seen)) return null;
    seen.add(row.kind);
    events.push({ kind: row.kind, attempts: row.attempts,
      logicalRequests: row.logical_requests, logicalRuns: row.logical_runs });
  }
  return events;
}

async function combinedStatus(db) {
  const [eventResult, control] = await Promise.all([
    db.prepare(`SELECT kind, COUNT(*) AS attempts,
        COUNT(DISTINCT request_id) AS logical_requests,
        COUNT(DISTINCT run_id) AS logical_runs
      FROM rf_combined_events GROUP BY kind`).all(),
    db.prepare("SELECT hold_claim, completion_lost FROM rf_combined_control WHERE id = 1").first(),
  ]);
  const events = sanitizeEventRows(eventResult?.results);
  if (!events || !control || ![0, 1].includes(control.hold_claim)
    || ![0, 1].includes(control.completion_lost)) return null;
  return { schemaVersion: 1, control: { claimHeld: control.hold_claim === 1,
    completionResponseLost: control.completion_lost === 1 }, events };
}

async function registrySnapshot(db, nodeId) {
  try {
    return Response.json(await readRegistrySnapshot(db, nodeId));
  } catch {
    return UNAVAILABLE();
  }
}

async function combinedResult(db, runId) {
  const [run, eventResult, publications] = await Promise.all([
    db.prepare("SELECT status FROM runs WHERE id = ?").bind(runId).first(),
    db.prepare("SELECT type, COUNT(*) AS count FROM run_events WHERE run_id = ? GROUP BY type")
      .bind(runId).all(),
    db.prepare(`SELECT (SELECT COUNT(*) FROM publication_intents WHERE run_id = ?)
        + (SELECT COUNT(*) FROM publications WHERE run_id = ?) AS count`).bind(runId, runId).first(),
  ]);
  const events = sanitizeResultEvents(eventResult?.results);
  if (!validResultValues(run, events, publications)) return null;
  return { schemaVersion: 1, runStatus: run?.status ?? null, events, publicationCount: publications.count };
}

function validResultValues(run, events, publications) {
  return (run === null || RUN_STATUSES.has(run?.status)) && events !== null
    && validCounter(publications?.count);
}

function sanitizeResultEvents(rows) {
  if (!Array.isArray(rows)) return null;
  const events = [];
  const seen = new Set();
  for (const row of rows) {
    if (!row || !RUN_EVENT_TYPES.has(row.type) || seen.has(row.type) || !validCounter(row.count)) return null;
    seen.add(row.type);
    events.push({ type: row.type, count: row.count });
  }
  return events;
}

async function safeReadback(read) {
  try {
    const value = await read();
    return value ? Response.json(value) : UNAVAILABLE();
  } catch {
    return UNAVAILABLE();
  }
}

async function authorizedControl(route, request, env, context, combined, url) {
  if (route === "health") return Response.json({ schemaVersion: 1, fixture: "private-combined" });
  if (route === "registry") return registrySnapshot(env.DB, url.pathname.split("/").at(-1));
  if (route === "status") return safeReadback(() => combinedStatus(env.DB));
  if (route === "result") {
    return safeReadback(() => combinedResult(env.DB, url.pathname.split("/").at(-1)));
  }
  // Receipt is a token-gated read forwarded to the pinned fixture's read-only handler.
  if (route === "receipt") return combined.fetch(request, env, context);
  return combined.fetch(request, env, context);
}

function forwardWorker(request, env, context, combined) {
  if (!request.headers.get("x-fleet-signature") || request.headers.has("authorization")) {
    return new Response(null, { status: 401 });
  }
  return combined.fetch(request, env, context);
}

/** Apply the local-only route, token and redaction policy before the fault worker. */
export async function handlePrivateCombinedRequest(request, env, context, combined) {
  if (env.SOYUZ_ENVIRONMENT !== "development") return DENIED();
  const url = new URL(request.url);
  const route = privateCombinedRoute(url, request.method, env.RF_PRIVATE_COMBINED_PORT);
  if (route === "deny") return new Response(null, { status: 404 });
  if (route === "worker") return forwardWorker(request, env, context, combined);
  if (!hasControlToken(request, env)) return DENIED();
  return authorizedControl(route, request, env, context, combined, url);
}
