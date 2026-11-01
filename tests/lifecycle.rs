use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use trm_app_protocol::{
    discovery::{registry_dir, Installation},
    jobs::JobContext,
    *,
};
struct Example {
    calls: AtomicUsize,
}
impl Application for Example {
    fn manifest(&self) -> Manifest {
        serde_json::from_value(json!({"productId":"example.audio","name":"Example Audio","version":"1","protocol":1,"channel":"test","capabilities":[{"id":"audio.render","description":"Render test data","kind":"job","contractVersion":1,"inputSchema":{"type":"object","properties":{"steps":{"type":"integer","minimum":1,"maximum":100}},"required":["steps"],"additionalProperties":false},"resultSchema":{"type":"object"},"cancelable":true}]})).unwrap()
    }
    fn status(&self) -> ApiResult {
        Ok(json!({"ready":true}))
    }
    fn resources(&self) -> ApiResult {
        Ok(json!({"resources":[]}))
    }
    fn query(&self, _: &str, _: Value) -> ApiResult {
        Ok(json!({}))
    }
    fn show(&self) -> ApiResult {
        Ok(json!({}))
    }
    fn execute(&self, context: JobContext, _: &str, args: Value) -> ApiResult {
        self.calls.fetch_add(1, Ordering::SeqCst);
        for step in 0..args["steps"].as_u64().unwrap() {
            context.check()?;
            context.progress(json!({"done":step,"total":args["steps"]}));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(json!({"complete":true}))
    }
}
#[tokio::test]
async fn standalone_transport_and_persistent_jobs() {
    let folder = std::env::temp_dir().join(format!("app-api-test-{}", uuid::Uuid::new_v4()));
    std::env::set_var("TRM_REGISTRY_DIR", folder.join("registry"));
    let application = Arc::new(Example {
        calls: AtomicUsize::new(0),
    });
    let installation = Installation::new(
        application.manifest(),
        std::env::current_exe().unwrap(),
        folder.clone(),
        None,
    );
    let store = folder.join("jobs.json");
    let service = Service::new(application.clone(), installation.clone(), store.clone()).unwrap();
    service.start().unwrap();
    let record = loop {
        if let Ok(record) = client::probe(&installation).await {
            break record;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert_eq!(
        client::call(&record, "app.status", json!({}))
            .await
            .unwrap()["ready"],
        true
    );
    let mut forged = record.clone();
    forged.token = "invalid".into();
    assert!(client::call(&forged, "app.status", json!({}))
        .await
        .is_err());
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut browser = record.endpoint.clone().into_client_request().unwrap();
    browser.headers_mut().insert(
        "authorization",
        format!("Bearer {}", record.token).parse().unwrap(),
    );
    browser
        .headers_mut()
        .insert("origin", "https://example.com".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(browser).await.is_err());
    let invalid = client::call(
        &record,
        "cap.call",
        json!({"capability":"audio.render","arguments":{"steps":0}}),
    )
    .await
    .unwrap_err();
    assert_eq!(invalid.code, "invalid_params");
    let request = json!({"capability":"audio.render","arguments":{"steps":5},"clientId":"test","requestId":"once"});
    let one = client::call(&record, "cap.call", request.clone())
        .await
        .unwrap();
    let two = client::call(&record, "cap.call", request).await.unwrap();
    assert_eq!(one, two);
    let id = one["jobId"].as_str().unwrap();
    loop {
        let job = service.jobs.get(id).unwrap();
        if job.status == "done" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    assert_eq!(application.calls.load(Ordering::SeqCst), 1);
    let second = client::call(
        &record,
        "cap.call",
        json!({"capability":"audio.render","arguments":{"steps":100}}),
    )
    .await
    .unwrap();
    let id2 = second["jobId"].as_str().unwrap();
    client::call(&record, "job.cancel", json!({"jobId":id2}))
        .await
        .unwrap();
    loop {
        let job = service.jobs.get(id2).unwrap();
        if job.status == "canceled" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    assert_eq!(service.jobs.get(id).unwrap().status, "done");
    let reopened = jobs::Jobs::open(store, service.events.clone()).unwrap();
    assert_eq!(reopened.get(id).unwrap().result.unwrap()["complete"], true);
    assert!(registry_dir()
        .join("installed")
        .join(format!("{}.json", installation.install_id))
        .is_file());
    service.remove_running_record();
    assert!(installation.running().is_none());
}
#[test]
fn interrupted_jobs_are_not_reported_as_resumed() {
    let path = std::env::temp_dir().join(format!("app-jobs-{}.json", uuid::Uuid::new_v4()));
    let (events, _) = tokio::sync::broadcast::channel(8);
    let jobs = jobs::Jobs::open(path.clone(), events.clone()).unwrap();
    let (job, _) = jobs.reserve("task", json!({}), "test", None).unwrap();
    jobs.start(&job.id).unwrap();
    drop(jobs);
    let restarted = jobs::Jobs::open(path, events).unwrap();
    let job = restarted.get(&job.id).unwrap();
    assert_eq!(job.status, "failed");
    assert_eq!(job.error.unwrap().code, "interrupted");
}
