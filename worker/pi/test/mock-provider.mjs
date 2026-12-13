import { createServer } from "node:http";
import { readFileSync } from "node:fs";

export const FIXTURE_CONTENT =
  "# Pi fixture\n\nChanged by the real Pi tool call.\n";

export function completionResponse(body, mode = "write", expectedReadme = FIXTURE_CONTENT) {
  const hasToolResult = Array.isArray(body.messages)
    && body.messages.some((message) => message.role === "tool");
  if (mode === "no-tool" || hasToolResult) {
    return [
      {
        id: "chatcmpl-fixture-final",
        object: "chat.completion.chunk",
        created: 1,
        model: "gateway/disposable-test-model",
        choices: [{ index: 0, delta: { content: "Fixture task complete." }, finish_reason: null }],
      },
      {
        id: "chatcmpl-fixture-final",
        object: "chat.completion.chunk",
        created: 1,
        model: "gateway/disposable-test-model",
        choices: [{ index: 0, delta: {}, finish_reason: "stop" }],
      },
    ];
  }
  if (mode !== "write") throw new Error("unsupported mock mode");
  return [
    {
      id: "chatcmpl-fixture-tool",
      object: "chat.completion.chunk",
      created: 1,
      model: "gateway/disposable-test-model",
      choices: [{ index: 0, delta: { role: "assistant" }, finish_reason: null }],
    },
    {
      id: "chatcmpl-fixture-tool",
      object: "chat.completion.chunk",
      created: 1,
      model: "gateway/disposable-test-model",
      choices: [{
        index: 0,
        delta: {
          tool_calls: [{
            index: 0,
            id: "call_fixture_write",
            type: "function",
            function: {
              name: "write",
              arguments: JSON.stringify({ path: "README.md", content: expectedReadme }),
            },
          }],
        },
        finish_reason: null,
      }],
    },
    {
      id: "chatcmpl-fixture-tool",
      object: "chat.completion.chunk",
      created: 1,
      model: "gateway/disposable-test-model",
      choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }],
    },
  ];
}

export function startMockProvider({
  host = "0.0.0.0",
  port = 8788,
  mode = process.env.MOCK_MODE ?? "write",
  responseDelayMillis = Number(process.env.MOCK_RESPONSE_DELAY_MILLIS ?? "0"),
  expectedReadme = process.env.MOCK_EXPECTED_README_FILE
    ? readFileSync(process.env.MOCK_EXPECTED_README_FILE, "utf8")
    : FIXTURE_CONTENT,
  authToken = process.env.MOCK_AUTH_TOKEN_FILE
    ? readFileSync(process.env.MOCK_AUTH_TOKEN_FILE, "utf8").trim()
    : undefined,
} = {}) {
  if (!Number.isSafeInteger(responseDelayMillis) || responseDelayMillis < 0 || responseDelayMillis > 5000) {
    throw new Error("mock response delay must be an integer from 0 to 5000 milliseconds");
  }
  const server = createServer(async (request, response) => {
    if (request.method === "GET" && request.url === "/healthz") {
      response.writeHead(200).end("ok");
      return;
    }
    if (request.method !== "POST" || request.url !== "/v1/chat/completions") {
      response.writeHead(404).end();
      return;
    }
    if (
      !authToken
      || request.headers["cf-aig-authorization"] !== "Bearer " + authToken
    ) {
      console.info("mock-provider: rejected request with invalid broker authorization");
      response.writeHead(401).end();
      return;
    }
    const chunks = [];
    let size = 0;
    for await (const chunk of request) {
      size += chunk.length;
      if (size > 1024 * 1024) {
        response.writeHead(413).end();
        return;
      }
      chunks.push(chunk);
    }
    if (mode === "hold") return;
    let body;
    try {
      body = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      if (body.model !== "gateway/disposable-test-model" || body.stream !== true) {
        throw new Error("invalid mock request");
      }
    } catch {
      console.info("mock-provider: rejected request with invalid model or stream settings");
      response.writeHead(400).end();
      return;
    }
    console.info(
      `mock-provider: accepted model=${body.model} mode=${mode} tool_result=${body.messages.some((message) => message.role === "tool")}`,
    );
    if (responseDelayMillis > 0) {
      await new Promise((resolve) => setTimeout(resolve, responseDelayMillis));
    }
    const events = completionResponse(body, mode, expectedReadme);
    response.writeHead(200, {
      "content-type": "text/event-stream",
      "cache-control": "no-cache",
      connection: "close",
    });
    for (const event of events) response.write("data: " + JSON.stringify(event) + "\n\n");
    response.end("data: [DONE]\n\n");
  });
  server.listen(port, host);
  return server;
}

if (process.argv[1] && new URL(import.meta.url).pathname === process.argv[1]) {
  const server = startMockProvider();
  for (const signal of ["SIGINT", "SIGTERM"]) {
    process.on(signal, () => server.close(() => process.exit(0)));
  }
}
