//! A worker pod no node has room for: told from every other `Pending` pod,
//! and given the time it waited back on its Job's deadline.

use cctui_proto::api::worker_jobs::{NoRoom, NodeRoom, RoomWait};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Pod, PodCondition};
use k8s_openapi::jiff::Timestamp;
use kube::api::{ListParams, Patch, PatchParams};
use serde_json::{Value, json};

use super::{LABEL_ORIGIN, Spawner};

/// A pod still without room after this long is given up.
const NO_ROOM_FAILURE_SECS: i64 = 4 * 3600;

/// How far ahead a waiting Job's deadline is moved, on top of its run time.
const DEADLINE_SLACK_SECS: i64 = 3600;
/// Less than this on top of its run time, and it is moved again.
const DEADLINE_MIN_SLACK_SECS: i64 = 600;

/// The `activeDeadlineSeconds` a Job was created with, kept while it waits.
const ANNOTATION_RUN_SECONDS: &str = "cctui.dev/run-seconds";

/// Where a pod without room stands.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Room {
    Waiting(RoomWait),
    GivenUp(NoRoom),
}

fn scheduled(pod: &Pod) -> Option<&PodCondition> {
    pod.status.as_ref()?.conditions.as_ref()?.iter().find(|c| c.type_ == "PodScheduled")
}

/// What the scheduler says the nodes have too little of, sorted.
///
/// Its message counts the nodes per reason. A node the pod may not use at all
/// is named beside the full one, so one shortage is enough.
fn shortages(message: &str) -> Vec<NodeRoom> {
    let nodes = message.split("preemption:").next().unwrap_or_default();
    [
        (NodeRoom::Memory, ["Insufficient memory", "node.kubernetes.io/memory-pressure"]),
        (NodeRoom::Cpu, ["Insufficient cpu", "Insufficient cpu"]),
        (NodeRoom::Disk, ["Insufficient ephemeral-storage", "node.kubernetes.io/disk-pressure"]),
    ]
    .into_iter()
    .filter(|(_, words)| words.iter().any(|w| nodes.contains(w)))
    .map(|(room, _)| room)
    .collect()
}

pub(super) fn of_pod(pod: &Pod, now: Timestamp) -> Option<Room> {
    let condition = scheduled(pod)?;
    if condition.status != "False" || condition.reason.as_deref() != Some("Unschedulable") {
        return None;
    }
    let rooms = shortages(condition.message.as_deref()?);
    if rooms.is_empty() {
        return None;
    }
    let since = pod.metadata.creation_timestamp.as_ref()?.0;
    let waited = now.duration_since(since).as_secs();
    Some(if waited >= NO_ROOM_FAILURE_SECS {
        Room::GivenUp(NoRoom { rooms, minutes: waited / 60 })
    } else {
        let since = chrono::DateTime::from_timestamp(since.as_second(), 0)?;
        Room::Waiting(RoomWait { rooms, since })
    })
}

/// How long the pod has been `Pending` for anything but room: from the moment
/// it got a node, else from its creation.
pub(super) fn pending_secs(pod: &Pod, now: Timestamp) -> Option<i64> {
    let created = pod.metadata.creation_timestamp.as_ref()?.0;
    let on_node = scheduled(pod)
        .filter(|c| c.status == "True")
        .and_then(|c| c.last_transition_time.as_ref())
        .map(|t| t.0);
    Some(now.duration_since(on_node.map_or(created, |at| at.max(created))).as_secs())
}

/// The change to a Job's deadline that keeps the wait for room out of its run
/// time. The cluster counts the deadline from the Job's start, waiting included.
fn deadline_patch(job: &Job, pod: &Pod, now: Timestamp) -> Option<Value> {
    let deadline = job.spec.as_ref()?.active_deadline_seconds?;
    let start = job.status.as_ref()?.start_time.as_ref()?.0;
    let kept = job
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(ANNOTATION_RUN_SECONDS))
        .and_then(|v| v.parse::<i64>().ok());
    let wanted = if matches!(of_pod(pod, now), Some(Room::Waiting(_))) {
        let run = kept.unwrap_or(deadline);
        let waited = now.duration_since(start).as_secs();
        if kept.is_some() && deadline - waited >= run + DEADLINE_MIN_SLACK_SECS {
            return None;
        }
        waited + run + DEADLINE_SLACK_SECS
    } else {
        let on_node =
            scheduled(pod).filter(|c| c.status == "True")?.last_transition_time.as_ref()?;
        kept? + on_node.0.duration_since(start).as_secs().max(0)
    };
    (wanted != deadline).then(|| {
        json!({
            "metadata": { "annotations": {
                ANNOTATION_RUN_SECONDS: kept.unwrap_or(deadline).to_string()
            } },
            "spec": { "activeDeadlineSeconds": wanted },
        })
    })
}

fn owns(job: &Job, pod: &Pod) -> bool {
    let uid = pod
        .metadata
        .labels
        .as_ref()
        .and_then(|l| l.get("batch.kubernetes.io/controller-uid"))
        .map(String::as_str);
    uid.is_some() && uid == job.metadata.uid.as_deref()
}

impl Spawner {
    /// Move the deadlines of Jobs that wait, or waited, for room. The ones
    /// still waiting are returned: their registration must not lapse.
    pub(super) async fn keep_waiting_jobs<'a>(&self, running: &[&'a Job]) -> Vec<&'a Job> {
        if running.is_empty() {
            return Vec::new();
        }
        let lp = ListParams::default().labels(&format!("{LABEL_ORIGIN}=cctui-kube-dispatcher"));
        let pods = match self.pods().list(&lp).await {
            Ok(pods) => pods.items,
            Err(e) => {
                tracing::warn!(error = %e, "listing worker pods failed");
                return Vec::new();
            }
        };
        let now = Timestamp::now();
        let mut waiting = Vec::new();
        for job in running.iter().copied() {
            let Some(pod) = pods.iter().find(|pod| owns(job, pod)) else { continue };
            if matches!(of_pod(pod, now), Some(Room::Waiting(_))) {
                waiting.push(job);
            }
            let Some(patch) = deadline_patch(job, pod, now) else { continue };
            let name = job.metadata.name.as_deref().unwrap_or_default();
            match self.jobs().patch(name, &PatchParams::default(), &Patch::Merge(patch)).await {
                Ok(_) => tracing::info!(job = %name, "deadline moved by the wait for room"),
                Err(e) => tracing::warn!(job = %name, error = %e, "moving the deadline failed"),
            }
        }
        waiting
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::spawn) const FULL: &str = "0/3 nodes are available: 1 Insufficient memory, \
        2 node(s) didn't match Pod's node affinity/selector. preemption: 0/3 nodes are available: \
        1 No preemption victims found for incoming pod, 2 Preemption is not helpful for scheduling.";

    pub(in crate::spawn) fn ago(secs: i64) -> String {
        Timestamp::from_second(Timestamp::now().as_second() - secs).unwrap().to_string()
    }

    pub(in crate::spawn) fn unscheduled(created: i64, message: &str) -> Pod {
        serde_json::from_value(json!({
            "metadata": { "name": "w-1", "creationTimestamp": ago(created),
                          "labels": { "batch.kubernetes.io/controller-uid": "u-1" } },
            "spec": { "containers": [] },
            "status": { "phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": message, "lastTransitionTime": ago(created)
            }]}
        }))
        .unwrap()
    }

    pub(in crate::spawn) fn on_a_node(created: i64, scheduled: i64, phase: &str) -> Pod {
        serde_json::from_value(json!({
            "metadata": { "name": "w-1", "creationTimestamp": ago(created),
                          "labels": { "batch.kubernetes.io/controller-uid": "u-1" } },
            "spec": { "containers": [] },
            "status": { "phase": phase, "conditions": [{
                "type": "PodScheduled", "status": "True", "lastTransitionTime": ago(scheduled)
            }]}
        }))
        .unwrap()
    }

    #[test]
    fn only_a_shortage_of_memory_cpu_or_disk_is_no_room() {
        for (message, want) in [
            (FULL, vec![NodeRoom::Memory]),
            (
                "0/1 nodes are available: 1 Insufficient cpu, 1 Insufficient memory.",
                vec![NodeRoom::Memory, NodeRoom::Cpu],
            ),
            ("0/1 nodes are available: 1 Insufficient ephemeral-storage.", vec![NodeRoom::Disk]),
            (
                "0/1 nodes are available: 1 node(s) had untolerated taint \
                 {node.kubernetes.io/disk-pressure: }.",
                vec![NodeRoom::Disk],
            ),
            (
                "0/3 nodes are available: 3 node(s) didn't match Pod's node affinity/selector.",
                vec![],
            ),
            ("0/1 nodes are available: 1 Insufficient nvidia.com/gpu.", vec![]),
            ("0/1 nodes are available: 1 node(s) had untolerated taint {dedicated: db}.", vec![]),
            ("0/1 nodes are available: pod has unbound immediate PersistentVolumeClaims.", vec![]),
            (
                "0/1 nodes are available: 1 Too many pods. preemption: 1 Insufficient memory.",
                vec![],
            ),
        ] {
            assert_eq!(shortages(message), want, "{message}");
        }
    }

    #[test]
    fn a_pod_waits_for_room_for_hours_then_is_given_up() {
        let now = Timestamp::now();
        let Some(Room::Waiting(wait)) = of_pod(&unscheduled(3 * 3600, FULL), now) else {
            panic!("three hours is a wait");
        };
        assert_eq!(wait.rooms, [NodeRoom::Memory]);
        assert_eq!(wait.since.timestamp(), now.as_second() - 3 * 3600);
        assert_eq!(
            of_pod(&unscheduled(4 * 3600 + 5, FULL), now),
            Some(Room::GivenUp(NoRoom { rooms: vec![NodeRoom::Memory], minutes: 240 }))
        );
        assert_eq!(of_pod(&on_a_node(9000, 10, "Pending"), now), None, "it has its node");
    }

    fn job(deadline: i64, run: Option<i64>, started: i64) -> Job {
        let annotations =
            run.map_or_else(|| json!({}), |run| json!({ ANNOTATION_RUN_SECONDS: run.to_string() }));
        serde_json::from_value(json!({
            "metadata": { "name": "w", "uid": "u-1", "annotations": annotations },
            "spec": { "activeDeadlineSeconds": deadline, "template": {} },
            "status": { "startTime": ago(started) },
        }))
        .unwrap()
    }

    #[test]
    fn the_wait_for_room_never_eats_the_run_time() {
        let now = Timestamp::now();
        let patched = |job: &Job, pod: &Pod| {
            deadline_patch(job, pod, now).map(|p| {
                (
                    p["spec"]["activeDeadlineSeconds"].as_i64().unwrap(),
                    p["metadata"]["annotations"][ANNOTATION_RUN_SECONDS]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                )
            })
        };
        let waiting = unscheduled(20, FULL);
        assert_eq!(patched(&job(1800, None, 20), &waiting), Some((5420, "1800".into())));
        assert_eq!(patched(&job(5420, Some(1800), 60), &waiting), None, "enough ahead");
        assert_eq!(
            patched(&job(5420, Some(1800), 3500), &unscheduled(3500, FULL)),
            Some((8900, "1800".into())),
            "moved again before it runs out"
        );
        let started = on_a_node(3600, 100, "Running");
        assert_eq!(
            patched(&job(8900, Some(1800), 3600), &started),
            Some((5300, "1800".into())),
            "the run time counts from the node on"
        );
        assert_eq!(patched(&job(5300, Some(1800), 3600), &started), None);
        assert_eq!(patched(&job(1800, None, 3600), &started), None, "a Job that never waited");
        let wrong = "0/1 nodes are available: 1 node(s) didn't match Pod's node affinity/selector.";
        assert_eq!(patched(&job(1800, None, 20), &unscheduled(20, wrong)), None);
    }
}
