use crate::{discovery::write_json, model::now, ApiError, ApiResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tokio::sync::broadcast;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub capability: String,
    pub arguments: Value,
    pub client_id: String,
    pub request_id: Option<String>,
    pub status: String,
    pub created_at: u128,
    pub updated_at: u128,
    pub progress: Value,
    pub result: Option<Value>,
    pub error: Option<ApiError>,
    pub cancel_requested: bool,
}
struct State {
    jobs: BTreeMap<String, Job>,
    cancel: HashMap<String, Arc<AtomicBool>>,
}
pub struct Jobs {
    state: Mutex<State>,
    file: PathBuf,
    pub(crate) gate: Mutex<()>,
    events: broadcast::Sender<Value>,
}
#[derive(Clone)]
pub struct JobContext {
    pub id: String,
    pub canceled: Arc<AtomicBool>,
    jobs: Arc<Jobs>,
}
impl JobContext {
    pub fn check(&self) -> ApiResult<()> {
        if self.canceled.load(Ordering::Acquire) {
            Err(ApiError::canceled())
        } else {
            Ok(())
        }
    }
    pub fn progress(&self, value: Value) {
        let mut state = self.jobs.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = state.jobs.get_mut(&self.id) {
            job.progress = value.clone();
            job.updated_at = now();
        }
        let _ = self.jobs.events.send(json!({"jsonrpc":"2.0","method":"job.progress","params":{"jobId":self.id,"progress":value}}));
    }
}
impl Jobs {
    pub fn open(file: PathBuf, events: broadcast::Sender<Value>) -> ApiResult<Arc<Self>> {
        let mut jobs: BTreeMap<String, Job> = match std::fs::read(&file) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| ApiError::new("job_store_invalid", e))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        for job in jobs.values_mut() {
            if matches!(job.status.as_str(), "queued" | "running") {
                job.status = "failed".into();
                job.updated_at = now();
                job.error = Some(ApiError::new(
                    "interrupted",
                    "The application stopped before the job completed",
                ));
            }
        }
        write_json(&file, &jobs)?;
        Ok(Arc::new(Self {
            state: Mutex::new(State {
                jobs,
                cancel: HashMap::new(),
            }),
            file,
            gate: Mutex::new(()),
            events,
        }))
    }
    pub fn list(&self) -> Vec<Job> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .values()
            .cloned()
            .collect()
    }
    pub fn get(&self, id: &str) -> ApiResult<Job> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .get(id)
            .cloned()
            .ok_or_else(|| ApiError::new("job_not_found", id))
    }
    pub fn reserve(
        self: &Arc<Self>,
        capability: &str,
        args: Value,
        client: &str,
        request: Option<String>,
    ) -> ApiResult<(Job, Option<JobContext>)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = &request {
            if let Some(job) = state
                .jobs
                .values()
                .find(|j| j.client_id == client && j.request_id.as_ref() == Some(key))
            {
                if job.capability != capability || job.arguments != args {
                    return Err(ApiError::new(
                        "request_conflict",
                        "Request ID was already used with different arguments",
                    ));
                }
                return Ok((job.clone(), None));
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let job = Job {
            id: id.clone(),
            capability: capability.into(),
            arguments: args,
            client_id: client.into(),
            request_id: request,
            status: "queued".into(),
            created_at: now(),
            updated_at: now(),
            progress: Value::Null,
            result: None,
            error: None,
            cancel_requested: false,
        };
        let canceled = Arc::new(AtomicBool::new(false));
        state.jobs.insert(id.clone(), job.clone());
        if let Err(e) = write_json(&self.file, &state.jobs) {
            state.jobs.remove(&id);
            return Err(e);
        }
        state.cancel.insert(id.clone(), canceled.clone());
        Ok((
            job,
            Some(JobContext {
                id,
                canceled,
                jobs: self.clone(),
            }),
        ))
    }
    pub fn start(&self, id: &str) -> ApiResult<()> {
        self.change(id, |job| {
            if job.status == "canceled" {
                return Err(ApiError::canceled());
            }
            job.status = "running".into();
            Ok(())
        })
    }
    pub fn finish(&self, id: &str, result: ApiResult) {
        let updated = self.change(id, |job| {
            match result {
                Ok(value) => {
                    job.status = "done".into();
                    job.result = Some(value);
                }
                Err(e) => {
                    job.status = if e.code == "canceled" {
                        "canceled"
                    } else {
                        "failed"
                    }
                    .into();
                    job.error = Some(e);
                }
            }
            Ok(())
        });
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel
            .remove(id);
        let params = match updated {
            Ok(()) => json!({"job":self.get(id).ok()}),
            Err(e) => json!({"jobId":id,"error":e}),
        };
        let _ = self
            .events
            .send(json!({"jsonrpc":"2.0","method":"job.done","params":params}));
    }
    pub fn cancel(&self, id: &str) -> ApiResult<Job> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(flag) = state.cancel.get(id) {
            flag.store(true, Ordering::Release);
        }
        let job = state
            .jobs
            .get_mut(id)
            .ok_or_else(|| ApiError::new("job_not_found", id))?;
        if matches!(job.status.as_str(), "queued" | "running") {
            job.cancel_requested = true;
            job.updated_at = now();
            if job.status == "queued" {
                job.status = "canceled".into();
                job.error = Some(ApiError::canceled());
            }
        }
        let result = job.clone();
        write_json(&self.file, &state.jobs)?;
        Ok(result)
    }
    fn change(&self, id: &str, edit: impl FnOnce(&mut Job) -> ApiResult<()>) -> ApiResult<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let job = state
            .jobs
            .get_mut(id)
            .ok_or_else(|| ApiError::new("job_not_found", id))?;
        edit(job)?;
        job.updated_at = now();
        write_json(&self.file, &state.jobs)
    }
}
