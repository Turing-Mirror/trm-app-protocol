use crate::{
    discovery::{registry_dir, write_json, Installation, Running},
    jobs::{JobContext, Jobs},
    model::now,
    ApiError, ApiResult, Manifest, PROTOCOL,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};
use tokio::{net::TcpListener, sync::broadcast};
use tokio_tungstenite::tungstenite::{
    handshake::server::{ErrorResponse, Request, Response},
    Message,
};

pub trait Application: Send + Sync + 'static {
    fn manifest(&self) -> Manifest;
    fn status(&self) -> ApiResult;
    fn resources(&self) -> ApiResult;
    fn query(&self, capability: &str, args: Value) -> ApiResult;
    fn execute(&self, context: JobContext, capability: &str, args: Value) -> ApiResult;
    fn show(&self) -> ApiResult;
    fn quit(&self) -> ApiResult {
        Err(ApiError::new(
            "unsupported",
            "Application exit is unavailable",
        ))
    }
    fn ui_listen(&self, _event: &str, _events: broadcast::Sender<Value>) -> ApiResult {
        Err(ApiError::new("unsupported", "UI events are unavailable"))
    }
    fn ui_file(&self, _path: &str) -> ApiResult {
        Err(ApiError::new("unsupported", "UI media is unavailable"))
    }
    fn ui_attach(&self) -> ApiResult {
        Ok(json!({}))
    }
    fn ui_invoke(&self, _command: &str, _args: Value) -> ApiResult {
        Err(ApiError::new("unsupported", "UI hosting is unavailable"))
    }
}
pub struct Service {
    pub application: Arc<dyn Application>,
    pub installation: Installation,
    pub jobs: Arc<Jobs>,
    pub events: broadcast::Sender<Value>,
    runtime: std::sync::Mutex<Option<Running>>,
}
impl Service {
    pub fn new(
        application: Arc<dyn Application>,
        installation: Installation,
        store: PathBuf,
    ) -> ApiResult<Arc<Self>> {
        let (events, _) = broadcast::channel(256);
        let jobs = Jobs::open(store, events.clone())?;
        Ok(Arc::new(Self {
            application,
            installation,
            jobs,
            events,
            runtime: std::sync::Mutex::new(None),
        }))
    }
    pub fn notify(&self, method: &str, params: Value) {
        let _ = self
            .events
            .send(json!({"jsonrpc":"2.0","method":method,"params":params}));
    }
    pub fn start(self: &Arc<Self>) -> ApiResult<()> {
        self.installation.register()?;
        let server = self.clone();
        std::thread::Builder::new()
            .name("local-api".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(rt) => {
                        if let Err(e) = rt.block_on(server.serve()) {
                            eprintln!("Local API: {e}");
                        }
                    }
                    Err(e) => eprintln!("Local API runtime: {e}"),
                }
            })?;
        Ok(())
    }
    pub fn dispatch(self: &Arc<Self>, method: &str, params: Value) -> ApiResult {
        match method {
            "app.hello" => Ok(
                json!({"protocol":PROTOCOL,"installId":self.installation.install_id,"productId":self.installation.product_id,"version":self.installation.manifest.version}),
            ),
            "app.manifest" => serde_json::to_value(self.application.manifest())
                .map_err(|e| ApiError::new("serialization", e)),
            "app.status" => self.application.status(),
            "app.show" => self.application.show(),
            "app.quit" => {
                if self
                    .jobs
                    .list()
                    .iter()
                    .any(|job| matches!(job.status.as_str(), "queued" | "running"))
                {
                    return Err(ApiError::new(
                        "application_busy",
                        "An operation is still running",
                    ));
                }
                self.application.quit()
            }
            "res.list" => self.application.resources(),
            "res.get" => {
                let id = required(&params, "id")?;
                let resources = self.application.resources()?;
                resources["resources"]
                    .as_array()
                    .and_then(|rows| rows.iter().find(|row| row["id"].as_str() == Some(id)))
                    .cloned()
                    .ok_or_else(|| ApiError::new("resource_missing", id))
            }
            "job.list" => Ok(json!({"jobs":self.jobs.list()})),
            "job.get" => Ok(json!(self.jobs.get(required(&params, "jobId")?)?)),
            "job.cancel" => Ok(json!(self.jobs.cancel(required(&params, "jobId")?)?)),
            "ui.listen" => self
                .application
                .ui_listen(required(&params, "event")?, self.events.clone()),
            "ui.file" => self.application.ui_file(required(&params, "path")?),
            "ui.attach" => self.application.ui_attach(),
            "ui.invoke" => self.application.ui_invoke(
                required(&params, "command")?,
                params.get("args").cloned().unwrap_or(json!({})),
            ),
            "cap.call" => {
                let manifest = self.application.manifest();
                let id = required(&params, "capability")?;
                let cap = manifest
                    .capabilities
                    .iter()
                    .find(|c| c.id == id)
                    .ok_or_else(|| ApiError::new("capability_not_found", id))?;
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                cap.validate(&args)?;
                if cap.kind != "job" {
                    return self.application.query(id, args);
                }
                let client = params
                    .get("clientId")
                    .and_then(Value::as_str)
                    .unwrap_or("local");
                let request = params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let (job, context) = self.jobs.reserve(id, args.clone(), client, request)?;
                if let Some(ctx) = context {
                    let service = self.clone();
                    let capability = id.to_owned();
                    std::thread::spawn(move || {
                        let _guard = service.jobs.gate.lock().unwrap_or_else(|e| e.into_inner());
                        let job_id = ctx.id.clone();
                        let result = ctx
                            .check()
                            .and_then(|()| service.jobs.start(&job_id))
                            .and_then(|()| {
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    service.application.execute(ctx, &capability, args)
                                }))
                                .unwrap_or_else(|_| {
                                    Err(ApiError::new(
                                        "execution_panicked",
                                        "The operation ended unexpectedly",
                                    ))
                                })
                            });
                        service.jobs.finish(&job_id, result);
                    });
                }
                Ok(json!({"jobId":job.id}))
            }
            _ => Err(ApiError::new("method_not_found", method)),
        }
    }
    async fn serve(self: Arc<Self>) -> ApiResult<()> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let record = Running {
            install_id: self.installation.install_id.clone(),
            protocol: PROTOCOL,
            pid: std::process::id(),
            started_at: now(),
            endpoint: format!("ws://127.0.0.1:{}/rpc", listener.local_addr()?.port()),
            token: token.clone(),
        };
        write_json(
            &registry_dir()
                .join("apps")
                .join(format!("{}.json", record.install_id)),
            &record,
        )?;
        *self.runtime.lock().unwrap_or_else(|e| e.into_inner()) = Some(record);
        loop {
            let (stream, peer) = listener.accept().await?;
            if !peer.ip().is_loopback() {
                continue;
            }
            let service = self.clone();
            let expected = format!("Bearer {token}");
            tokio::spawn(async move {
                let authorize =
                    move |req: &Request, response: Response| -> Result<Response, ErrorResponse> {
                        if req.uri().path() != "/rpc"
                            || req.headers().contains_key("origin")
                            || req
                                .headers()
                                .get("authorization")
                                .and_then(|h| h.to_str().ok())
                                != Some(expected.as_str())
                        {
                            return Err(tokio_tungstenite::tungstenite::http::Response::builder()
                                .status(403)
                                .body(Some("Forbidden".into()))
                                .expect("response"));
                        }
                        Ok(response)
                    };
                let Ok(Ok(ws)) = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    tokio_tungstenite::accept_hdr_async(stream, authorize),
                )
                .await
                else {
                    return;
                };
                let (mut writer, mut reader) = ws.split();
                let mut events = service.events.subscribe();
                loop {
                    tokio::select! {
                        incoming=reader.next()=>{
                            let Some(Ok(message))=incoming else{break;};
                            match message {
                                Message::Text(text)=>{
                                    let response=match serde_json::from_str::<Value>(&text) {
                                        Ok(request)=>{
                                            let id=request.get("id").cloned().unwrap_or(Value::Null);
                                            let valid=request.get("jsonrpc").and_then(Value::as_str)==Some("2.0") && request.get("method").is_some_and(Value::is_string);
                                            if !valid {json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"Invalid request"}})} else {
                                                let method=request["method"].as_str().unwrap().to_owned();let params=request.get("params").cloned().unwrap_or(json!({}));let svc=service.clone();
                                                let result=tokio::task::spawn_blocking(move||svc.dispatch(&method,params)).await.unwrap_or_else(|e|Err(ApiError::new("execution_failed",e)));
                                                if request.get("id").is_none(){continue;}
                                                match result {Ok(result)=>json!({"jsonrpc":"2.0","id":id,"result":result}),Err(e)=>json!({"jsonrpc":"2.0","id":id,"error":{"code":if e.code=="method_not_found" {-32601} else if e.code=="invalid_params" {-32602} else {-32000},"message":e.message,"data":{"code":e.code,"details":e.details}}})}
                                            }
                                        },Err(_)=>json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
                                    };
                                    if writer.send(Message::Text(response.to_string().into())).await.is_err(){break;}
                                },Message::Ping(data)=>{if writer.send(Message::Pong(data)).await.is_err(){break;}},Message::Close(_)=>break,_=>{},
                            }
                        },
                        event=events.recv()=>match event {Ok(value)=>{if writer.send(Message::Text(value.to_string().into())).await.is_err(){break;}},Err(broadcast::error::RecvError::Lagged(_))=>{},Err(_)=>break},
                    }
                }
            });
        }
    }
    pub fn remove_running_record(&self) {
        let record = self
            .runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(record) = record {
            if self
                .installation
                .running()
                .is_some_and(|current| current.token == record.token)
            {
                let _ = std::fs::remove_file(
                    registry_dir()
                        .join("apps")
                        .join(format!("{}.json", record.install_id)),
                );
            }
        }
    }
}
fn required<'a>(value: &'a Value, key: &str) -> ApiResult<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::invalid(format!("{key} is required")))
}
