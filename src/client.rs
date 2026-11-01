use crate::{
    discovery::{Installation, Running},
    ApiError, ApiResult, PROTOCOL,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::time::Duration;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

pub async fn call(record: &Running, method: &str, params: Value) -> ApiResult {
    if !record.endpoint.starts_with("ws://127.0.0.1:") {
        return Err(ApiError::new(
            "endpoint_invalid",
            "Only loopback endpoints are supported",
        ));
    }
    let mut request = record
        .endpoint
        .clone()
        .into_client_request()
        .map_err(|e| ApiError::invalid(e))?;
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", record.token)
            .parse()
            .map_err(|_| ApiError::new("token_invalid", "Invalid runtime token"))?,
    );
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| ApiError::new("connect_timeout", "Application did not respond"))?
    .map_err(|e| ApiError::new("connect_failed", e))?;
    let id = uuid::Uuid::new_v4().to_string();
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            .to_string()
            .into(),
    ))
    .await
    .map_err(|e| ApiError::new("connection_lost", e))?;
    let response = tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(message) = ws.next().await {
            let message = message.map_err(|e| ApiError::new("connection_lost", e))?;
            if let Message::Text(text) = message {
                let value: Value = serde_json::from_str(&text)
                    .map_err(|e| ApiError::new("response_invalid", e))?;
                if value.get("id").and_then(Value::as_str) != Some(id.as_str()) {
                    continue;
                }
                if let Some(error) = value.get("error") {
                    return Err(ApiError {
                        code: error["data"]["code"].as_str().unwrap_or("rpc_error").into(),
                        message: error["message"].as_str().unwrap_or("RPC failed").into(),
                        details: error["data"]["details"].clone(),
                    });
                }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
        }
        Err(ApiError::new("connection_lost", "Application disconnected"))
    })
    .await
    .map_err(|_| {
        ApiError::new(
            "request_timeout",
            "The request timed out; submitted jobs continue running",
        )
    })?;
    let _ = ws.close(None).await;
    response
}
pub async fn probe(installation: &Installation) -> ApiResult<Running> {
    let record = installation
        .running()
        .ok_or_else(|| ApiError::new("not_running", "Application is not running"))?;
    let hello = call(&record, "app.hello", json!({})).await?;
    if hello["installId"] != installation.install_id
        || hello["productId"] != installation.product_id
        || hello["protocol"] != PROTOCOL
    {
        return Err(ApiError::new(
            "identity_mismatch",
            "Runtime identity does not match the installation",
        ));
    }
    Ok(record)
}
pub async fn ensure_running(installation: &Installation) -> ApiResult<Running> {
    if let Ok(record) = probe(installation).await {
        return Ok(record);
    }
    let mut cmd = std::process::Command::new(&installation.executable);
    cmd.arg("--headless")
        .arg("--product-root")
        .arg(&installation.root)
        .current_dir(&installation.root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn()?;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Ok(record) = probe(installation).await {
            return Ok(record);
        }
    }
    Err(ApiError::new(
        "startup_timeout",
        "Application did not publish a usable runtime",
    ))
}

/// Subscribe to application events; dropping the receiver closes the connection.
pub async fn subscribe(record: &Running) -> ApiResult<tokio::sync::mpsc::Receiver<Value>> {
    if !record.endpoint.starts_with("ws://127.0.0.1:") {
        return Err(ApiError::new(
            "endpoint_invalid",
            "Only loopback endpoints are supported",
        ));
    }
    let mut request = record
        .endpoint
        .clone()
        .into_client_request()
        .map_err(ApiError::invalid)?;
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", record.token)
            .parse()
            .map_err(|_| ApiError::new("token_invalid", "Invalid token"))?,
    );
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| ApiError::new("connect_timeout", "Application did not respond"))?
    .map_err(|e| ApiError::new("connect_failed", e))?;
    let (sender, receiver) = tokio::sync::mpsc::channel(256);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=sender.closed()=>{let _=ws.close(None).await;break;},
                incoming=ws.next()=>{match incoming {Some(Ok(Message::Text(text)))=>{if let Ok(event)=serde_json::from_str::<Value>(&text){if event.get("method").is_some() && sender.send(event).await.is_err(){break;}}},Some(Ok(Message::Ping(data)))=>{let _=ws.send(Message::Pong(data)).await;},Some(Ok(Message::Close(_)))|None|Some(Err(_))=>break,_=>{}}}
            }
        }
    });
    Ok(receiver)
}
