import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";
import { hostedRuntime, trmHostAdapter } from "./vite.js";
const script = readFileSync(new URL("./host.js", import.meta.url), "utf8");

test("hosted invokes, files and callbacks do not use injected readonly native IPC", async () => {
  const messages = [], handlers = new Map();
  const native = { invoke: () => { throw Error("Wrong application"); } };
  const parent = { postMessage: msg => messages.push(msg) };
  const window = { parent, __TRM_HOST_BOOT__: { parentOrigin: "http://parent.localhost", session: "s", window: "tool-convert", assetBase: "http://files/" }, addEventListener: (name, fn) => handlers.set(name, fn), removeEventListener: name => handlers.delete(name) };
  Object.defineProperty(window, "__TAURI_INTERNALS__", { value: native });
  Object.defineProperty(window, "__TAURI_EVENT_PLUGIN_INTERNALS__", { value: {} });
  vm.runInNewContext(script, { window, document: { documentElement: { dataset: {} } }, setTimeout, clearTimeout, devicePixelRatio: 1, innerWidth: 800, innerHeight: 600, location: {} });
  assert.equal(window.__TAURI_INTERNALS__, native);
  const port = { start() {}, postMessage(msg) { messages.push(msg); queueMicrotask(() => port.onmessage({ data: { type: "result", id: msg.id, result: ["actual voice"] } })); } };
  handlers.get("message")({ source: parent, origin: "http://parent.localhost", data: { type: "trm-host-connect", session: "s" }, ports: [port] });
  const call = new Function("window", hostedRuntime("return window.__TAURI_INTERNALS__.invoke('voices_list');"));
  assert.deepEqual(await call(window), ["actual voice"]);
  assert.equal(messages.at(-1).command, "voices_list");
  assert.equal(window.__TRM_HOST__.internals.metadata.currentWindow.label, "tool-convert");
  assert.equal(window.__TRM_HOST__.internals.convertFileSrc("a b.wav"), "http://files/a%20b.wav");
  let delivered;
  const callback = window.__TRM_HOST__.internals.transformCallback(e => delivered = e.payload);
  await window.__TRM_HOST__.internals.invoke("plugin:event|listen", { event: "progress", handler: callback });
  port.onmessage({ data: { type: "event", event: "progress", payload: 42 } });
  assert.equal(delivered, 42);
});

test("unhosted application API keeps its original transport", async () => {
  const invoke = new Function("window", hostedRuntime("return window.__TAURI_INTERNALS__.invoke('status');"));
  assert.equal(await invoke({ __TAURI_INTERNALS__: { invoke: () => "native" } }), "native");
  assert.equal(trmHostAdapter().transform("window.__TAURI_INTERNALS__", "/app/src/example.js"), null);
  assert.match(trmHostAdapter().transform("window.__TAURI_INTERNALS__", "C:/app/node_modules/@tauri-apps/api/core.js").code, /__TRM_HOST__/);
});
