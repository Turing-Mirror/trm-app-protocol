use crate::{
    client,
    discovery::{self, Installation},
    model::job_output_schema,
    ApiError, ApiResult, Manifest,
};
use rmcp::{model::*, service::RequestContext, ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Clone)]
pub struct Bridge {
    installation: Installation,
    manifest: Manifest,
}
impl Bridge {
    pub async fn connect(installation: Installation) -> ApiResult<Self> {
        let record = client::ensure_running(&installation).await?;
        let value = client::call(&record, "app.manifest", json!({})).await?;
        let manifest =
            serde_json::from_value(value).map_err(|e| ApiError::new("manifest_invalid", e))?;
        Ok(Self {
            installation,
            manifest,
        })
    }
    fn tools(&self) -> Vec<Tool> {
        let mut entries=self.manifest.capabilities.iter().map(|cap|json!({
            "name":cap.id.replace('.',"_"),"description":cap.description,
            "inputSchema":cap.input_schema,"outputSchema":if cap.kind=="job"{job_output_schema()}else{cap.result_schema.clone()},
            "annotations":{"readOnlyHint":cap.kind=="query","destructiveHint":false,"openWorldHint":false},
            "_meta":{"capability":cap.id,"contractVersion":cap.contract_version,"resultSchema":cap.result_schema}
        })).collect::<Vec<_>>();
        let empty = json!({"type":"object","properties":{},"additionalProperties":false});
        let job = json!({"type":"object","properties":{"jobId":{"type":"string"}},"required":["jobId"],"additionalProperties":false});
        for (name, description, schema) in [
            (
                "app_status",
                "Read application readiness and current engine state",
                empty.clone(),
            ),
            (
                "resources_list",
                "List the application's actual local models and resources",
                empty.clone(),
            ),
            (
                "jobs_list",
                "List persistent jobs, including results from previous connections",
                empty,
            ),
            (
                "job_get",
                "Read a job's progress, final audio artifacts or failure",
                job.clone(),
            ),
            (
                "job_cancel",
                "Request cancellation of one job; inspect job_get for its final state",
                job,
            ),
        ] {
            entries.push(json!({"name":name,"description":description,"inputSchema":schema,"annotations":{"readOnlyHint":name!="job_cancel","destructiveHint":false,"openWorldHint":false}}));
        }
        entries
            .into_iter()
            .map(|value| serde_json::from_value(value).expect("valid generated MCP tool"))
            .collect()
    }
}
impl ServerHandler for Bridge {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(format!("{}-mcp",self.manifest.product_id),self.manifest.version.clone()))
            .with_instructions("Audio operations return a jobId immediately. Use job_get to obtain the final result; a disconnected client does not cancel a job. No online account is required.")
    }
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut result = ListToolsResult::default();
        result.tools = self.tools();
        Ok(result)
    }
    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools().into_iter().find(|t| t.name == name)
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        let (method, params) = match request.name.as_ref() {
            "app_status" => ("app.status", args),
            "resources_list" => ("res.list", args),
            "jobs_list" => ("job.list", args),
            "job_get" => ("job.get", args),
            "job_cancel" => ("job.cancel", args),
            name => {
                let Some(cap) = self
                    .manifest
                    .capabilities
                    .iter()
                    .find(|c| c.id.replace('.', "_") == name)
                else {
                    return Err(ErrorData::invalid_params("Unknown tool", None));
                };
                (
                    "cap.call",
                    json!({"capability":cap.id,"arguments":args,"clientId":"mcp"}),
                )
            }
        };
        let result = async {
            let record = client::ensure_running(&self.installation).await?;
            client::call(&record, method, params).await
        }
        .await;
        Ok(match result {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::structured_error(json!({"error":error})),
        }
        .into())
    }
}

/// Called by each application's bundled executable. It only starts that application.
pub fn run(product_id: &str, app_executable: &str) -> ApiResult<()> {
    let arguments = std::env::args().collect::<Vec<_>>();
    let selected = arguments
        .windows(2)
        .find(|v| v[0] == "--install")
        .map(|v| v[1].as_str());
    let explicit = arguments
        .windows(2)
        .find(|v| v[0] == "--app")
        .map(|v| PathBuf::from(&v[1]));
    let adjacent = std::env::current_exe()?
        .parent()
        .ok_or_else(|| ApiError::invalid("No executable directory"))?
        .join(app_executable);
    let is_explicit = explicit.is_some();
    let executable = explicit.unwrap_or(adjacent);
    let candidates = discovery::installations()
        .into_iter()
        .filter(|i| i.product_id == product_id && selected.is_none_or(|id| i.install_id == id))
        .collect::<Vec<_>>();
    let installation = candidates
        .iter()
        .find(|i| same_executable(&i.executable, &executable))
        .cloned()
        .or_else(|| (!is_explicit && candidates.len() == 1).then(|| candidates[0].clone()));
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let installation=if let Some(value)=installation {value} else {
            if selected.is_some(){return Err(ApiError::new("installation_not_found","The selected installation is not registered"));}
            if !executable.is_file(){return Err(ApiError::new("installation_not_found","Use the bridge bundled with the application, or pass --app with its executable path"));}
            let mut cmd=std::process::Command::new(&executable);cmd.arg("--headless").current_dir(executable.parent().unwrap()).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
            #[cfg(windows)]{use std::os::windows::process::CommandExt;cmd.creation_flags(0x0800_0000);}
            cmd.spawn()?;
            let mut found=None;
            for _ in 0..100 {tokio::time::sleep(std::time::Duration::from_millis(200)).await;found=discovery::installations().into_iter().find(|i|i.product_id==product_id && i.executable==executable);if found.is_some(){break;}}
            found.ok_or_else(||ApiError::new("startup_timeout","The application did not register its installation"))?
        };
        let bridge=Bridge::connect(installation).await?;
        let running=bridge.serve(rmcp::transport::stdio()).await.map_err(|e|ApiError::new("mcp_failed",e))?;
        running.waiting().await.map_err(|e|ApiError::new("mcp_failed",e))?;Ok(())
    })
}

fn same_executable(a: &std::path::Path, b: &std::path::Path) -> bool {
    let a = a
        .canonicalize()
        .unwrap_or_else(|_| a.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let b = b
        .canonicalize()
        .unwrap_or_else(|_| b.to_path_buf())
        .to_string_lossy()
        .into_owned();
    if cfg!(windows) {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}
