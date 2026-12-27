// Synthetic provider for the isolated v1.0.12 released-image qualification.
// This Worker never calls an external service.
const MAX_BYTES = 1024 * 1024;
const REQUEST_BUDGET = 20;

async function equalSecret(actual, expected) {
  if (!actual || !expected) return false;
  const encode = (value) => new TextEncoder().encode(value);
  const [left, right] = await Promise.all([actual, expected].map((value) => crypto.subtle.digest("SHA-256", encode(value))));
  const a = new Uint8Array(left);
  const b = new Uint8Array(right);
  let difference = 0;
  for (let i = 0; i < a.length; i++) difference |= a[i] ^ b[i];
  return difference === 0;
}

async function readLimitedBytes(reader) {
  const chunks = [];
  let length = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    length += value.length;
    if (length > MAX_BYTES) {
      await reader.cancel();
      throw new Error("body too large");
    }
    chunks.push(value);
  }
  const bytes = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) { bytes.set(chunk, offset); offset += chunk.length; }
  return bytes;
}

async function readBody(request) {
  const reader = request.body?.getReader();
  if (!reader) throw new Error("missing body");
  return JSON.parse(new TextDecoder().decode(await readLimitedBytes(reader)));
}

function stream(body) {
  const hasToolResult = body.messages.some((message) => message?.role === "tool");
  const chunk = (delta, finish_reason = null) => ({
    id: hasToolResult ? "chatcmpl-fixture-final" : "chatcmpl-fixture-tool",
    object: "chat.completion.chunk", created: 1, model: body.model,
    choices: [{ index: 0, delta, finish_reason }],
  });
  const chunks = hasToolResult
    ? [chunk({ content: "Fixture task complete." }), chunk({}, "stop")]
    : [chunk({ role: "assistant" }), chunk({ tool_calls: [{
      index: 0, id: "call_fixture_edit", type: "function",
      function: { name: "edit", arguments: JSON.stringify({
        path: "README.md", edits: [{
          oldText: "portfolio-backup/index.html is a single-file, self-contained portfolio fallback.",
          newText: "[portfolio-backup/index.html](portfolio-backup/index.html) is a single-file, self-contained portfolio fallback.",
        }],
      }) },
    }] }), chunk({}, "tool_calls")];
  return chunks.map((item) => "data: " + JSON.stringify(item) + "\n\n").join("") + "data: [DONE]\n\n";
}

export class MockBudget {
  constructor(state) { this.storage = state.storage; }
  async fetch() {
    const allowed = await this.storage.transaction(async (transaction) => {
      const count = (await transaction.get("count")) ?? 0;
      if (count >= REQUEST_BUDGET) return false;
      await transaction.put("count", count + 1);
      return true;
    });
    return new Response(null, { status: allowed ? 204 : 429 });
  }
}

function validRoute(request) {
  const url = new URL(request.url);
  return request.method === "POST" && url.protocol === "https:"
    && ["/chat/completions", "/v1/chat/completions"].includes(url.pathname) && !url.search;
}

function validBody(body, model) {
  if (!model || typeof model !== "string") return false;
  const bareModel = model.split("/").slice(1).join("/");
  return [model, bareModel].includes(body?.model) && body.stream === true
    && Array.isArray(body.messages) && body.messages.length <= 1024;
}

export default {
  async fetch(request, env) {
    if (!validRoute(request)) return new Response(null, { status: 404 });
    if (!(await equalSecret(request.headers.get("x-rf-mock-key"), env.MOCK_KEY))) {
      return new Response(null, { status: 401 });
    }
    const expiry = Number(env.EXPIRES_AT);
    if (!Number.isSafeInteger(expiry) || Date.now() >= expiry) return new Response(null, { status: 410 });
    let body;
    try { body = await readBody(request); } catch { return new Response(null, { status: 400 }); }
    if (!validBody(body, env.MODEL_ID)) return new Response(null, { status: 400 });
    const budget = env.MOCK_BUDGET.get(env.MOCK_BUDGET.idFromName("qualification"));
    if ((await budget.fetch("https://budget.internal/consume")).status !== 204) {
      return new Response(null, { status: 429 });
    }
    return new Response(stream(body), { headers: { "content-type": "text/event-stream", "cache-control": "no-store" } });
  },
};
