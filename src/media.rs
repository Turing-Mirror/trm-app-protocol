use crate::{ApiError, ApiResult};
use serde_json::{json, Value};
use std::{path::Path, process::Command};
fn hidden(exe: &Path) -> Command {
    let mut command = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}
pub fn audio_artifact(ffprobe: &Path, path: &Path, role: &str, id: &str) -> ApiResult {
    if !path.is_file() {
        return Err(ApiError::new("output_missing", path.display()));
    }
    let output = hidden(ffprobe)
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=sample_rate,channels,codec_name,duration:format=duration,format_name",
            "-of",
            "json",
        ])
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Err(ApiError::new(
            "output_invalid",
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    let meta: Value =
        serde_json::from_slice(&output.stdout).map_err(|e| ApiError::new("output_invalid", e))?;
    let stream = meta["streams"]
        .get(0)
        .ok_or_else(|| ApiError::new("output_invalid", "No audio stream"))?;
    let duration = meta["format"]["duration"]
        .as_str()
        .or_else(|| stream["duration"].as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .ok_or_else(|| ApiError::new("output_invalid", "Unknown audio duration"))?;
    let sample_rate = stream["sample_rate"]
        .as_str()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| ApiError::new("output_invalid", "Unknown sample rate"))?;
    Ok(
        json!({"id":id,"role":role,"path":path.canonicalize()?.to_string_lossy(),"format":path.extension().unwrap_or_default().to_string_lossy(),"sampleRate":sample_rate,"channels":stream["channels"],"duration":duration,"codec":stream["codec_name"]}),
    )
}
