import { readFile } from "node:fs/promises";

// Tauri installs non-writable globals in Windows child frames. Hosted frontends
// select their own transport at the API boundary without replacing native IPC.
export function hostedRuntime(source) {
  return source.replace(/\bwindow\.__TAURI_INTERNALS__\b/g, "(window.__TRM_HOST__?.internals ?? window.__TAURI_INTERNALS__)")
    .replace(/\bwindow\.__TAURI_EVENT_PLUGIN_INTERNALS__\b/g, "(window.__TRM_HOST__?.events ?? window.__TAURI_EVENT_PLUGIN_INTERNALS__)");
}
const apiModule = /[/\\]@tauri-apps[/\\]api[/\\].*\.js$/;
export function trmHostAdapter() {
  return {
    name: "trm-host-runtime",
    enforce: "pre",
    transform(source, id) {
      if (!apiModule.test(id.split("?")[0])) return null;
      return { code: hostedRuntime(source), map: null };
    },
    config() {
      return { optimizeDeps: { esbuildOptions: { plugins: [{
        name: "trm-host-runtime",
        setup(build) {
          build.onLoad({ filter: apiModule }, async ({ path }) => ({ contents: hostedRuntime(await readFile(path, "utf8")), loader: "js" }));
        },
      }] } } };
    },
  };
}
