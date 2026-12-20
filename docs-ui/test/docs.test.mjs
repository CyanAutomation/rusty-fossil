import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";
import vm from "node:vm";

const docsUiDirectory = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const html = await readFile(resolve(docsUiDirectory, "../crates/rusty-fossil/static/docs.html"), "utf8");
const bundlePath = resolve(docsUiDirectory, "../crates/rusty-fossil/static/docs.js");

class FakeElement {
  constructor(tagName) {
    this.tagName = tagName;
    this.children = [];
    this.className = "";
    this.hidden = false;
    this.textContent = "";
  }

  append(...children) {
    this.children.push(...children);
  }

  replaceChildren(...children) {
    this.children = children;
  }
}

async function runRenderer(fetchImplementation) {
  const root = new FakeElement("main");
  const status = new FakeElement("p");
  const document = {
    createElement: (tagName) => new FakeElement(tagName),
    querySelector: (selector) => ({ "#api-docs": root, "#load-status": status })[selector] ?? null,
  };
  const bundle = await readFile(bundlePath, "utf8");

  vm.runInNewContext(bundle, { document, fetch: fetchImplementation });
  await new Promise((resolveNextTurn) => setImmediate(resolveNextTurn));

  return { root, status };
}

test("the live status is separate from the rendered API reference", () => {
  assert.match(html, /<p id="load-status" role="status">Loading API documentation…<\/p>/);
  assert.match(html, /<main id="api-docs"><\/main>/);
  assert.doesNotMatch(html, /aria-live=/i);
});

test("successful rendering clears the status and leaves the reference outside it", async () => {
  const { root, status } = await runRenderer(async () => ({
    ok: true,
    json: async () => ({
      info: { title: "Example API", version: "1.0" },
      paths: { "/example": { get: { summary: "Read example", responses: {} } } },
    }),
  }));

  assert.equal(root.children.length, 2);
  assert.equal(root.children[1].tagName, "article");
  assert.equal(status.textContent, "");
  assert.equal(status.hidden, true);
});

test("a pending fetch has a concise loading status", async () => {
  const { root, status } = await runRenderer(() => new Promise(() => {}));

  assert.equal(root.children.length, 0);
  assert.equal(status.textContent, "Loading API documentation…");
  assert.equal(status.hidden, false);
});

test("a fetch failure announces only a short status message", async () => {
  const { root, status } = await runRenderer(async () => ({ ok: false, status: 503 }));

  assert.equal(root.children.length, 0);
  assert.equal(status.textContent, "Could not load API documentation.");
  assert.equal(status.className, "error");
  assert.equal(status.hidden, false);
});

test("long route paths and code examples can wrap on narrow screens", () => {
  assert.match(html, /\.route-heading\s*\{[^}]*flex-wrap:\s*wrap;/s);
  assert.match(html, /\.route-heading code, pre\s*\{[^}]*overflow-wrap:\s*anywhere;/s);
});
