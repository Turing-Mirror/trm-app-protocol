# TRM App Protocol

A small, account-independent local application API for native tools and agents. Applications own their models, jobs, outputs and frontend. The protocol provides discovery, authenticated loopback JSON-RPC, persistent jobs, a bundled stdio MCP bridge and an optional frontend host adapter.

- [Protocol v1](docs/protocol-v1.md)
- [Frontend hosting](docs/hosting-v1.md)
- [LAN pairing and control](docs/lan-v1.md)
- [MCP smoke client](examples/mcp-smoke.mjs)

The Rust library uses the official RMCP SDK. A bridge starts only its associated application. There is no shared daemon or online sign-in requirement.

Build and test with cargo test. Enable the codegen feature only for an application's build dependency when generating its Tauri command adapter.
