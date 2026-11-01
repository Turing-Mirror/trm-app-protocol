# Frontend hosting v1

The host renders the application's own built frontend. The frontend's ordinary Tauri invokes and events use an injected adapter; the existing native command implementations remain the source of behavior.

The manifest's ui object advertises protocol version, entry document, adapter, initial windows and optional windowCommands. A window command describes either a fixed tool kind or the argument containing that kind.

The native host authenticates to the application API and owns the session. It serves frontend assets from the registered directory and authorizes media through ui.file. No application API bearer token reaches the iframe. The iframe uses a MessageChannel handshake bound to the expected parent origin and session ID.

ui.attach hides the native window. ui.invoke calls the generated application command dispatcher. ui.listen forwards application events. ui.file resolves a media path only after the application's existing asset scope permits it. The host must implement media byte ranges for seeking and preserve the original hash routes.

The shared web/host.js adapter handles callback IDs, Tauri events, file URL conversion and basic embedded window properties. A host forwards new tool windows into its own window container using windowCommands. Native titlebar controls may be hidden under [data-trm-host="embedded"]; product navigation and content are retained.

A disconnected session must report its state and offer reconnection. Closing a frontend session does not cancel a background job. Application-specific window geometry commands and native dialogs remain application-owned; hosts should verify each supported tool window against the actual frontend.

This version does not promise migration of arbitrary unsaved frontend memory between independently mounted native and hosted views. Persistent settings and jobs remain owned by the application.

## Frontend build integration

Install this repository's JavaScript package at a fixed public commit, and add `trmHostAdapter()` from `trm-app-protocol/vite` to Vite plugins. It selects the session transport inside the Tauri JavaScript API modules for both production builds and development dependency optimization. Without a host session it uses the original native API.

The host script exposes `window.__TRM_HOST__`; it does not overwrite native Tauri globals. On Windows these globals and their methods are read-only even in child frames. A frontend built without the adapter can send commands to the wrong application, so registration alone is not a hosted UI acceptance test. Verify real resources, events, file selection and every advertised tool window in an actual WebView.

Run `npm run test:web` for readonly-global, invocation, event, media and independent runtime coverage.
