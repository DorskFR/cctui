//! A worker job on a full node, against a stand-in cluster that keeps its Job
//! and its pod.

use std::sync::{Arc, Mutex};

use cctui_dispatcher_core::{Dispatcher, HandleState};
use cctui_orchestrator::WorkerProfile;
use cctui_proto::ws::WireDispatchSpec;
use k8s_openapi::api::core::v1::Pod;
use kube::Client;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::queue_hold::QueueHolds;
use super::room::tests::{FULL, ago, on_a_node, unscheduled};
use super::{DispatchRegistry, Spawner};

#[derive(Default)]
struct Cluster {
    job: Option<Value>,
    pod: Option<Pod>,
    started: i64,
    created: usize,
    deleted: usize,
    held: usize,
}

impl Cluster {
    fn answer(&mut self, method: &str, path: &str, body: &[u8]) -> Option<Value> {
        let list = |items: Vec<Value>| Some(json!({ "metadata": {}, "items": items }));
        if path.contains("/workerprofiles/p") {
            let spec = serde_json::from_value(json!({ "image": "example.com/worker:1" })).unwrap();
            return serde_json::to_value(WorkerProfile::new("p", spec)).ok();
        }
        if path.contains("/dispatch/") {
            self.held += usize::from(path.ends_with("/hold"));
            return Some(json!({}));
        }
        if path.contains("/pods") {
            return list(self.pod.iter().map(|p| serde_json::to_value(p).unwrap()).collect());
        }
        if !path.contains("/jobs") {
            return None;
        }
        match method {
            "POST" => {
                let mut job: Value = serde_json::from_slice(body).unwrap();
                job["metadata"]["uid"] = json!("u-1");
                job["metadata"]["creationTimestamp"] = json!(ago(self.started));
                job["status"] = json!({ "active": 1, "startTime": ago(self.started) });
                self.created += 1;
                self.job = Some(job);
            }
            "PATCH" => {
                let change: Value = serde_json::from_slice(body).unwrap();
                let job = self.job.as_mut()?;
                for (k, v) in change["metadata"]["annotations"].as_object().into_iter().flatten() {
                    job["metadata"]["annotations"][k] = v.clone();
                }
                for (k, v) in change["spec"].as_object().into_iter().flatten() {
                    job["spec"][k] = v.clone();
                }
            }
            "DELETE" => {
                self.deleted += 1;
                self.pod = None;
                return self.job.take();
            }
            _ if path.contains("/jobs?") => return list(self.job.iter().cloned().collect()),
            _ => {}
        }
        self.job.clone()
    }
}

async fn serve(cluster: Arc<Mutex<Cluster>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let cluster = cluster.clone();
            tokio::spawn(async move {
                let (mut seen, mut chunk) = (Vec::new(), [0_u8; 4096]);
                let (head, body) = loop {
                    match tcp.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => seen.extend_from_slice(&chunk[..n]),
                    }
                    let Some(at) = seen.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                    let head = String::from_utf8_lossy(&seen[..at]).to_lowercase();
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: ")?.parse::<usize>().ok());
                    if seen.len() >= at + 4 + length.unwrap_or(0) {
                        let raw = String::from_utf8_lossy(&seen[..at]).into_owned();
                        break (raw, seen[at + 4..].to_vec());
                    }
                };
                let mut words = head.split_whitespace();
                let (method, path) = (words.next().unwrap(), words.next().unwrap());
                let found = cluster.lock().unwrap().answer(method, path, &body);
                let status = if found.is_some() { "200 OK" } else { "404 Not Found" };
                let body = found.unwrap_or_else(|| {
                    json!({ "kind": "Status", "apiVersion": "v1", "metadata": {},
                            "status": "Failure", "message": "not found", "reason": "NotFound",
                            "code": 404 })
                });
                let body = body.to_string();
                let answer = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tcp.write_all(answer.as_bytes()).await;
                let _ = tcp.shutdown().await;
            });
        }
    });
    url
}

async fn spawner(cluster: &Arc<Mutex<Cluster>>) -> Spawner {
    let url = serve(cluster.clone()).await;
    cctui_dispatcher_core::install_crypto_provider();
    Spawner {
        namespace: "ns".into(),
        default_profile: "p".into(),
        cctui_url: "http://cctui.example.test".into(),
        client: Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap(),
        registry: DispatchRegistry::new(
            url,
            cctui_dispatcher_core::secrets::Secret::fixed("dispatcher_key", "dk-test"),
        ),
        max_inflight: 0,
        default_deadline_secs: 1800,
        guard_image: "example.com/worker:test".into(),
    }
}

fn dispatch(session: &str) -> WireDispatchSpec {
    WireDispatchSpec {
        session_id: session.into(),
        timeout_minutes: None,
        reply_url: None,
        dedup_key: Some("triage-1".into()),
        profile: None,
        payload: json!({ "cctui_machine_key": "mk" }),
        traceparent: None,
    }
}

fn set_pod(cluster: &Arc<Mutex<Cluster>>, pod: Pod) {
    cluster.lock().unwrap().pod = Some(pod);
}

#[tokio::test]
async fn a_job_without_room_waits_and_starts_once_when_there_is_room() {
    let cluster = Arc::new(Mutex::new(Cluster { started: 7200, ..Default::default() }));
    let (one, two) = (spawner(&cluster).await, spawner(&cluster).await);
    let run = one.dispatch(&dispatch("s-1")).await.unwrap();
    assert_eq!(run.status, "dispatched");

    set_pod(&cluster, unscheduled(7200, FULL));
    let (state, why) = one.status(&run.handle).await.unwrap();
    assert_eq!(state, HandleState::Queued, "{why:?}");
    let why = why.unwrap();
    assert!(why.starts_with("waiting for memory since "), "{why}");

    for spawner in [&one, &two] {
        spawner.reconcile_queues(&mut QueueHolds::default()).await.unwrap();
    }
    assert_eq!(cluster.lock().unwrap().held, 2, "its registration is kept alive");
    let again = two.dispatch(&dispatch("s-2")).await.unwrap();
    assert_eq!((again.status.as_str(), &again.handle), ("deduplicated", &run.handle));

    set_pod(&cluster, on_a_node(7200, 0, "Running"));
    for spawner in [&one, &two] {
        spawner.reconcile_queues(&mut QueueHolds::default()).await.unwrap();
        assert_eq!(spawner.status(&run.handle).await.unwrap(), (HandleState::Running, None));
    }
    let (created, deleted, job) = {
        let mut cluster = cluster.lock().unwrap();
        (cluster.created, cluster.deleted, cluster.job.take().unwrap())
    };
    assert_eq!((created, deleted), (1, 0), "one job, started once");
    let deadline = job["spec"]["activeDeadlineSeconds"].as_i64().unwrap();
    assert!(
        (9000..=9002).contains(&deadline),
        "7200 s of waiting and all of its 1800 s: {deadline}"
    );
}

#[tokio::test]
async fn hours_without_room_end_the_wait_with_its_reason() {
    let cluster = Arc::new(Mutex::new(Cluster { started: 15000, ..Default::default() }));
    let spawner = spawner(&cluster).await;
    let run = spawner.dispatch(&dispatch("s-1")).await.unwrap();
    set_pod(&cluster, unscheduled(15000, FULL));
    assert_eq!(
        spawner.status(&run.handle).await.unwrap(),
        (HandleState::Failed, Some("no room for memory in 250 minutes".into()))
    );
}

#[tokio::test]
async fn a_wrong_node_an_unpullable_image_and_a_stuck_pod_fail_as_before() {
    let cluster = Arc::new(Mutex::new(Cluster { started: 400, ..Default::default() }));
    let spawner = spawner(&cluster).await;
    let run = spawner.dispatch(&dispatch("s-1")).await.unwrap();
    let wrong_node =
        "0/3 nodes are available: 3 node(s) didn't match Pod's node affinity/selector.";
    let mut unpullable = on_a_node(20, 20, "Pending");
    unpullable.status.as_mut().unwrap().container_statuses = serde_json::from_value(json!([{
        "name": "worker", "image": "i", "imageID": "", "ready": false, "restartCount": 0,
        "state": { "waiting": { "reason": "ImagePullBackOff" } }
    }]))
    .unwrap();
    for (pod, want) in [
        (unscheduled(200, wrong_node), None),
        (unscheduled(400, wrong_node), Some(wrong_node)),
        (unpullable, Some("ImagePullBackOff")),
        (on_a_node(400, 400, "Pending"), Some("pod pending for ")),
        (on_a_node(7200, 20, "Pending"), None),
    ] {
        set_pod(&cluster, pod);
        let (state, why) = spawner.status(&run.handle).await.unwrap();
        match want {
            None => assert_eq!((state, why), (HandleState::Running, None)),
            Some(want) => {
                assert_eq!(state, HandleState::Failed);
                assert!(why.as_deref().unwrap_or_default().contains(want), "{why:?}");
            }
        }
    }
}

#[tokio::test]
async fn an_evicted_pod_is_named_behind_the_jobs_backoff() {
    let cluster = Arc::new(Mutex::new(Cluster { started: 400, ..Default::default() }));
    let spawner = spawner(&cluster).await;
    let run = spawner.dispatch(&dispatch("s-1")).await.unwrap();
    cluster.lock().unwrap().job.as_mut().unwrap()["status"]["conditions"] = json!([{
        "type": "Failed", "status": "True", "reason": "BackoffLimitExceeded",
        "message": "Job has reached the specified backoff limit"
    }]);
    let mut pod = on_a_node(400, 400, "Failed");
    let status = pod.status.as_mut().unwrap();
    status.reason = Some("Evicted".into());
    status.message = Some("The node was low on resource: memory. ".into());
    set_pod(&cluster, pod);
    assert_eq!(
        spawner.status(&run.handle).await.unwrap(),
        (HandleState::Failed, Some("Evicted: The node was low on resource: memory.".into()))
    );

    let mut drained = on_a_node(400, 400, "Failed");
    drained.status.as_mut().unwrap().conditions = serde_json::from_value(json!([{
        "type": "DisruptionTarget", "status": "True", "reason": "EvictionByEvictionAPI"
    }]))
    .unwrap();
    set_pod(&cluster, drained);
    assert_eq!(
        spawner.status(&run.handle).await.unwrap(),
        (HandleState::Failed, Some("Evicted: EvictionByEvictionAPI".into()))
    );
}
