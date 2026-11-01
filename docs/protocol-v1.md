# Protocol v1

## Discovery

Each application registers an installation after launch or with --register-api. The root is %APPDATA%\TuringMirror on Windows and $XDG_DATA_HOME/TuringMirror on Linux (default ~/.local/share/TuringMirror). TRM_REGISTRY_DIR overrides the registry for tests.

installed/<installId>.json contains product ID, channel, executable, product root, frontend directory and manifest. installId is derived from product ID, channel and executable path. Paths are case folded only on Windows. Copying an installation to another path creates a distinct identity. Readers ignore missing executables.

apps/<installId>.json contains the current PID, start time, loopback endpoint, protocol version and a random bearer token. Treat this file as a local credential; do not log it or expose it to a web page. Use app.hello to verify a running record. A stale PID or record alone does not establish liveness.

Start a dormant application with --headless --product-root <registered root>. This mode leaves the native UI dormant. app.show opens it on demand. --print-api-manifest prints the current capability contract without starting the service.

## JSON-RPC

The server binds a randomly allocated port on 127.0.0.1. Connect to ws://127.0.0.1:<port>/rpc using an Authorization: Bearer <token> header. Browser Origin headers are rejected. A desktop host keeps this credential in its native process and exposes an explicit bridge to its frontend.

Every request uses JSON-RPC 2.0. Example:

    {"jsonrpc":"2.0","id":"request-1","method":"cap.call","params":{"capability":"audio.mix","clientId":"my-script","requestId":"mix-1","arguments":{"tracks":[{"path":"C:/Audio/vocal.wav","gainDb":-2},{"path":"C:/Audio/accompaniment.wav","gainDb":-5}],"format":"wav"}}}

| Method | Result |
| --- | --- |
| app.hello | Protocol, installation, product and version identity |
| app.manifest | Capability input/result JSON Schemas, effects and UI metadata |
| app.status | Application-specific readiness and engine status |
| app.show | Show the native window |
| app.quit | Exit when no API job is pending or running |
| res.list | Actual local resources; normalized entries use id, kind, name, value, metadata |
| res.get | One normalized resource by id |
| cap.call | Query result, or a jobId for a job |
| job.get | A job by jobId |
| job.list | Persistent job history |
| job.cancel | Cancellation request and current job state |

Inputs are checked against JSON Schema. x-trm-kind identifies a file, directory or resource selector. x-trm-resource identifies the corresponding resource kind. x-trm-outputs describes artifact roles that can be connected to another operation. x-trm-default-items describes the initial size of an editable array.

A job transitions from queued to running, then done, failed or canceled. cancelRequested is separate from terminal status. Canceling one API job never means canceling another UI or API operation. Jobs within one application are serialized. A disconnected client does not cancel a job.

Reusing the same clientId and requestId with identical arguments returns the existing job. Reusing that key with different arguments fails with request_conflict. Incomplete jobs found after a process restart become failed with interrupted; completed jobs remain queryable.

Audio results contain actual output paths, roles, format, sample rate, channels, duration and codec obtained from the application's audio probe. A file name alone is not evidence of successful output.

Notifications include job.progress, job.done and optional ui.event. Progress notifications can be lost across a disconnect; job.get is the recovery source. API errors expose a stable symbolic code under JSON-RPC error.data.code.

## MCP

Each application ships a separate executable next to its main executable. Configure an MCP client to run that executable with stdio transport. The bridge identifies its associated installation; --install <id> selects a registered instance and --app <executable> selects a specific executable.

Capability IDs become tool names by replacing dots with underscores. Input schemas, contract version, effects and final result schema originate in the same application manifest. Jobs return their ID immediately. Call job_get until a terminal status, then use the returned artifacts.

Maintenance tools are app_status, resources_list, jobs_list, job_get and job_cancel. Generic UI commands are outside the MCP tool surface. Standard output carries only MCP messages; diagnostics use standard error.

No online account, other product or central application is required. The running application and its worker own inference and output files.
