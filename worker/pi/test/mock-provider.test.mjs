import assert from "node:assert/strict";
import test from "node:test";
import { completionResponse, FIXTURE_CONTENT } from "./mock-provider.mjs";

test("mock inference returns a real Pi write tool call and never edits files", () => {
  const chunks = completionResponse({ messages: [] });
  const toolCall = chunks[1].choices[0].delta.tool_calls[0];
  assert.equal(toolCall.function.name, "write");
  assert.deepEqual(JSON.parse(toolCall.function.arguments), {
    path: "README.md",
    content: FIXTURE_CONTENT,
  });
  assert.equal(chunks[2].choices[0].finish_reason, "tool_calls");
});

test("mock inference can return the exact staged Testacoda README bytes", () => {
  const expectedReadme = "# Testacoda\n\nUpdated README.\n";
  const chunks = completionResponse({ messages: [] }, "write", expectedReadme);
  const toolCall = chunks[1].choices[0].delta.tool_calls[0];
  assert.deepEqual(JSON.parse(toolCall.function.arguments), {
    path: "README.md",
    content: expectedReadme,
  });
});

test("mock inference can return an incomplete no-tool stream", () => {
  const chunks = completionResponse({ messages: [] }, "no-tool");
  assert.equal(
    chunks.some((chunk) => chunk.choices[0].delta.tool_calls),
    false,
  );
  assert.equal(chunks.at(-1).choices[0].finish_reason, "stop");
});

test("mock inference returns its final answer after Pi sends a tool result", () => {
  const chunks = completionResponse({ messages: [{ role: "tool" }] });
  assert.equal(chunks.at(-1).choices[0].finish_reason, "stop");
  assert.equal(chunks[0].choices[0].delta.content, "Fixture task complete.");
});
