//! Independent local application API. No account or orchestration application is required.
pub mod client;
pub mod discovery;
pub mod jobs;
#[cfg(feature = "lan")]
pub mod lan;
pub mod model;
#[expect(
    clippy::result_large_err,
    reason = "tungstenite requires its concrete HTTP ErrorResponse in the handshake callback"
)]
pub mod server;
pub use model::*;
pub use server::{Application, Service};
#[cfg(feature = "codegen")]
pub mod codegen;
pub mod mcp;

/// Deserialize command arguments with the same camelCase convention as desktop IPC.
pub fn argument<T: serde::de::DeserializeOwned>(
    args: &serde_json::Value,
    name: &str,
) -> ApiResult<T> {
    let mut camel = String::new();
    let mut upper = false;
    for ch in name.chars() {
        if ch == '_' {
            upper = true;
        } else if upper {
            camel.extend(ch.to_uppercase());
            upper = false;
        } else {
            camel.push(ch);
        }
    }
    serde_json::from_value(
        args.get(&camel)
            .or_else(|| args.get(name))
            .cloned()
            .unwrap_or(serde_json::Value::Null),
    )
    .map_err(|e| ApiError::invalid(format!("{name}: {e}")))
}

pub mod media;

/// Browser adapter injected by a native host before the application frontend.
pub const HOST_SCRIPT: &str = include_str!("../web/host.js");
