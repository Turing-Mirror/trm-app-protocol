use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const PROTOCOL: u32 = 1;
pub type ApiResult<T = Value> = Result<T, ApiError>;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub details: Value,
}
impl ApiError {
    pub fn new(code: &str, message: impl ToString) -> Self {
        Self {
            code: code.into(),
            message: message.to_string(),
            details: Value::Null,
        }
    }
    pub fn invalid(message: impl ToString) -> Self {
        Self::new("invalid_params", message)
    }
    pub fn canceled() -> Self {
        Self::new("canceled", "Operation canceled")
    }
}
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for ApiError {}
impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        Self::new("io_error", e)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capability {
    pub id: String,
    pub description: String,
    pub kind: String,
    pub contract_version: u32,
    pub input_schema: Value,
    pub result_schema: Value,
    #[serde(default)]
    pub effects: Vec<String>,
    #[serde(default)]
    pub cancelable: bool,
}
impl Capability {
    pub fn validate(&self, args: &Value) -> ApiResult<()> {
        let validator = jsonschema::validator_for(&self.input_schema)
            .map_err(|e| ApiError::new("schema_invalid", e))?;
        validator
            .validate(args)
            .map_err(|e| ApiError::invalid(e.to_string()))
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub product_id: String,
    pub name: String,
    pub version: String,
    pub protocol: u32,
    pub channel: String,
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub ui: Option<Value>,
}
pub fn now() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
pub fn job_output_schema() -> Value {
    json!({"type":"object","properties":{"jobId":{"type":"string"}},"required":["jobId"]})
}

pub fn audio_result_schema(roles: &[&str]) -> Value {
    json!({"type":"object","required":["jobId","artifacts"],"properties":{"jobId":{"type":"string"},"artifacts":{"type":"array","minItems":1,"items":{"type":"object","required":["id","role","path","format","sampleRate","channels","duration"],"properties":{"id":{"type":"string"},"role":{"type":"string"},"path":{"type":"string","x-trm-kind":"file","x-trm-media":"audio"},"format":{"type":"string"},"sampleRate":{"type":"integer","minimum":1},"channels":{"type":"integer","minimum":1},"duration":{"type":"number","minimum":0}}}}},"x-trm-outputs":roles.iter().map(|role|json!({"id":role,"role":role,"type":"audio"})).collect::<Vec<_>>()})
}
