//! Kubernetes Job spawn mechanics for the standalone kube dispatcher.
//!
//! A dispatch may only *select* an operator-authored [`WorkerProfile`] by name
//! and carry runtime data; it never accepts raw pod-spec fields, since the agent
//! influences the request. The worker container is built from the profile and
//! everything else passes through; the sandbox is injected by the admission
//! webhook, not here. Secret-ref-shaped payload env is rejected.
//!
//! - Job name = `cctui-worker-<sha1(dedup_key||session_id)[:12]>`; a 409 on an
//!   in-flight Job is `deduplicated`, on a terminal one `redispatched`. The
//!   handle also names the session the Job runs.
//! - No Secret is created: the machine key and payload `env` are registered
//!   with the server under a fresh dispatch id, and the Job carries only that
//!   id. The pod's guard-proxy redeems its service-account token for them.
//!
//! ⚠️ Repo is PUBLIC — namespace and profile come from config / the request.
#![allow(clippy::doc_markdown)]

use std::time::Duration;

use cctui_dispatcher_core::{
    Dispatcher, HandleState, SpawnOutcome, dedup_source, label_safe, worker_name,
};
use cctui_orchestrator::validate::{
    check_placement, check_pod_settings, secret_ref_prefix, template_drift,
};
use cctui_orchestrator::{
    ANNOTATION_DISPATCH_ID, ANNOTATION_GPG_SIGNING, ANNOTATION_GUARD_IDENTITY, ANNOTATION_POSTURE,
    ANNOTATION_SERVER_URL, ANNOTATION_WORKER_CONTAINER, DEFAULT_WORKER_CONTAINER, LABEL_GUARD_FOR,
    LABEL_GUARD_PLACEMENT, LABEL_ROLE, LABEL_WORKER_PROFILE, ROLE_GUARD_PROXY, WorkerProfile,
    WorkerProfileSpec,
};
use cctui_proto::api::WorkerExit;
use cctui_proto::dispatch_identity::{PLACEHOLDER_MACHINE_KEY, RegisterRequest};
use cctui_proto::worker_env::check_payload_env;
use cctui_proto::ws::WireDispatchSpec;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Pod, Service};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::api::{
    Api, DeleteParams, ListParams, Patch, PatchParams, PostParams, Preconditions, PropagationPolicy,
};
use kube::{Client, Error as KubeError};
use tokio_util::sync::CancellationToken;

mod exposure;
mod guard_pod;
mod handle;
mod queue_hold;
mod registry;
mod room;
#[cfg(test)]
mod room_flow_tests;
mod worker_exit;

pub use registry::DispatchRegistry;

/// A pod wedged `Pending` longer than this (no node it may use / image still
/// failing to pull) is reported `Failed` rather than `Running`. One that only
/// lacks room waits longer: see [`room`].
const PENDING_FAILURE_SECS: i64 = 300;

/// Auto-reap a finished worker Job (`Complete`/`Failed`) this many seconds after
/// it stops, via `spec.ttlSecondsAfterFinished`. Long enough to inspect a
/// just-finished run, short enough to keep the namespace free of corpses.
const JOB_TTL_SECONDS: i64 = 3600;

/// Default worker lifetime when the dispatch carries no `timeout_minutes`: 1h.
/// A dispatched session that finishes but never signals done should cost at most
/// an hour. Overridable via `CCTUI_WORKER_DEFAULT_TIMEOUT_MINUTES`; a
/// per-dispatch `timeout_minutes` always wins.
const DEFAULT_TIMEOUT_MINUTES: u32 = 60;
use serde_json::{Value, json};

const LABEL_ORIGIN: &str = "cctui.dev/origin";
const LABEL_SESSION_ID: &str = "cctui.dev/session-id";
const ANNOTATION_SESSION_ID: &str = "cctui.dev/session-id";

/// Env-value prefixes reserved for secret references. A dispatch carrying one in
/// `payload.env` is rejected: secrets flow through the guard-proxy sidecar, and
/// a ref reaching pod env could be resolved by cluster machinery into the worker.
const SECRET_REF_PREFIXES: [&str; 3] = ["vault:", "bao:", "k8s:"];

/// Every worker env var a dispatch itself puts in the Job; all other env of the
/// worker container is the profile's.
const PER_RUN_ENV: [&str; 8] = [
    "SESSION_ID",
    "TASK_ID",
    "TASK_PAYLOAD_JSON",
    "CCTUI_URL",
    "TASK_NAME",
    "REPLY_URL",
    "CCTUI_MACHINE_KEY",
    "CCTUI_DISPATCH_ID",
];

/// The per-run env of one dispatch, split into what may sit in the Job spec
/// and what only the server may hand out.
struct RunEnv {
    literal: Vec<(String, String)>,
    machine_key: Option<String>,
    env: std::collections::BTreeMap<String, String>,
    identity: Option<String>,
}

/// See [`Spawner::admit`].
struct Admission {
    profile_name: String,
    profile: WorkerProfileSpec,
    exposure: Option<cctui_proto::api::DispatchExposure>,
    name: String,
    joined: Option<SpawnOutcome>,
}

#[derive(Clone, Copy)]
struct JobIdentity<'a> {
    name: &'a str,
    dispatch_id: uuid::Uuid,
}

/// How often the queue reconciler resumes suspended Jobs into freed slots.
const QUEUE_RECONCILE_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct Spawner {
    namespace: String,
    default_profile: String,
    cctui_url: String,
    client: Client,
    registry: DispatchRegistry,
    /// Ceiling on concurrently in-flight worker Jobs. `0` ⇒ unlimited.
    max_inflight: usize,
    /// `activeDeadlineSeconds` applied when a dispatch has no `timeout_minutes`.
    default_deadline_secs: i64,
    guard_image: String,
}

impl Spawner {
    /// Connect using in-cluster config (the pod's projected ServiceAccount
    /// token) — or the local kubeconfig when run off-cluster — so a missing
    /// kube context fails loudly at startup rather than on first dispatch.
    pub async fn connect(
        namespace: String,
        default_profile: String,
        cctui_url: String,
        registry: DispatchRegistry,
    ) -> anyhow::Result<Self> {
        let client = Client::try_default().await?;
        // `CCTUI_WORKER_MAX_INFLIGHT`, `0`/unset ⇒ unlimited. An explicit cap
        // rejects a dispatch once that many non-terminal dispatcher-owned Jobs
        // exist, so a flood of DISTINCT keys can't exhaust the cluster.
        let max_inflight = std::env::var("CCTUI_WORKER_MAX_INFLIGHT")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let default_deadline_secs = Self::default_deadline_secs(
            std::env::var("CCTUI_WORKER_DEFAULT_TIMEOUT_MINUTES").ok().as_deref(),
        );
        Ok(Self {
            namespace,
            default_profile,
            cctui_url,
            client,
            registry,
            max_inflight,
            default_deadline_secs,
            guard_image: guard_pod::sidecar_image(),
        })
    }

    /// Resolve the no-`timeout_minutes` deadline from
    /// `CCTUI_WORKER_DEFAULT_TIMEOUT_MINUTES` (minutes; unset/unparsable/0 ⇒
    /// [`DEFAULT_TIMEOUT_MINUTES`]), in seconds.
    fn default_deadline_secs(var: Option<&str>) -> i64 {
        let minutes = var
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|m| *m > 0)
            .unwrap_or(DEFAULT_TIMEOUT_MINUTES);
        i64::from(minutes) * 60
    }

    fn jobs(&self) -> Api<Job> {
        Api::namespaced(self.client.clone(), &self.namespace)
    }

    /// Resolve the profile name a dispatch selects: the wire `profile` field,
    /// else a `profile` string in the payload, else the configured default.
    /// A dispatch may only ever SELECT a profile — never supply its shape.
    fn resolve_profile_name(spec: &WireDispatchSpec, default_profile: &str) -> Option<String> {
        if let Some(p) = spec.profile.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            return Some(p.to_owned());
        }
        if let Some(p) = spec
            .payload
            .get("profile")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            return Some(p.to_owned());
        }
        let d = default_profile.trim();
        (!d.is_empty()).then(|| d.to_owned())
    }

    /// Split a dispatch into its worker env: contract vars stay literal, the
    /// machine key and payload `env` go to the server. A reserved name, a name
    /// the profile sources via `valueFrom`, or a secret-ref-shaped value is
    /// rejected.
    fn run_env(
        cctui_url: &str,
        profile: &WorkerProfileSpec,
        spec: &WireDispatchSpec,
    ) -> anyhow::Result<RunEnv> {
        check_payload_env(&spec.payload).map_err(anyhow::Error::msg)?;
        let mut payload = spec.payload.clone();
        let obj = payload.as_object_mut();
        let machine_key = obj
            .as_ref()
            .and_then(|o| o.get("cctui_machine_key"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let identity = obj
            .as_ref()
            .and_then(|o| o.get("identity"))
            .and_then(Value::as_str)
            .filter(|i| !i.is_empty())
            .map(ToOwned::to_owned);
        if let Some(identity) = identity.as_deref().filter(|i| !valid_identity(i)) {
            anyhow::bail!(
                "payload identity {identity:?} must be 1-32 lowercase letters, digits or `-`"
            );
        }
        let task_name =
            obj.as_ref().and_then(|o| o.get("name")).and_then(Value::as_str).map(ToOwned::to_owned);
        let env_map = payload.as_object_mut().and_then(|o| {
            o.remove("cctui_machine_key");
            o.remove("profile");
            o.remove(cctui_proto::worker_env::SERVER_ENV_KEYS_FIELD);
            o.remove("env")
        });
        if let (Some(traceparent), Some(o)) = (&spec.traceparent, payload.as_object_mut()) {
            o.insert("traceparent".to_owned(), Value::String(traceparent.clone()));
        }
        let payload_json = serde_json::to_string(&payload)?;

        let mut literal: Vec<(String, String)> = vec![
            ("SESSION_ID".into(), spec.session_id.clone()),
            ("TASK_ID".into(), spec.session_id.clone()),
            ("TASK_PAYLOAD_JSON".into(), payload_json),
            ("CCTUI_URL".into(), cctui_url.to_owned()),
        ];
        if let Some(n) = task_name {
            literal.push(("TASK_NAME".into(), plain_label(n)));
        }
        if let Some(u) = &spec.reply_url {
            literal.push(("REPLY_URL".into(), u.clone()));
        }
        literal.push(("CCTUI_MACHINE_KEY".into(), PLACEHOLDER_MACHINE_KEY.to_owned()));
        let mut env = std::collections::BTreeMap::new();

        if let Some(Value::Object(m)) = env_map {
            for (k, v) in m {
                if profile.env.iter().flatten().any(|e| e.name == k && e.value_from.is_some()) {
                    anyhow::bail!(
                        "payload env `{k}` would replace a profile `valueFrom` entry and cannot be set"
                    );
                }
                let Some(val) = v.as_str() else { continue };
                if let Some(prefix) = SECRET_REF_PREFIXES.iter().find(|p| val.starts_with(**p)) {
                    anyhow::bail!(
                        "payload env `{k}` uses secret-ref prefix `{prefix}` — secret refs are \
                         resolved by the guard-proxy sidecar, not passed through worker env"
                    );
                }
                env.insert(k, val.to_owned());
            }
        }
        Ok(RunEnv { literal, machine_key, env, identity })
    }

    /// What the server needs to hand this dispatch's pod its machine key and
    /// payload env once the pod proves it belongs to `job`.
    fn registration(
        cctui_url: &str,
        profile: &WorkerProfileSpec,
        spec: &WireDispatchSpec,
        namespace: &str,
        job: JobIdentity<'_>,
    ) -> anyhow::Result<RegisterRequest> {
        let RunEnv { machine_key, env, .. } = Self::run_env(cctui_url, profile, spec)?;
        let machine_key = machine_key
            .ok_or_else(|| anyhow::anyhow!("dispatch payload carries no cctui_machine_key"))?;
        Ok(RegisterRequest {
            dispatch_id: job.dispatch_id,
            session_id: spec.session_id.clone(),
            namespace: namespace.to_owned(),
            job_name: job.name.to_owned(),
            machine_key,
            env,
        })
    }

    /// Instantiate a one-shot Job from a `WorkerProfile` + this dispatch's
    /// runtime data. Mechanical: the worker container comes from the profile's
    /// first-class fields; every other container/volume/scheduling field is
    /// passed through. No sidecars/security contexts are added — the admission
    /// webhook injects the sandbox, keyed off the stamped labels/annotations.
    fn build_job(
        cctui_url: &str,
        profile_name: &str,
        profile: &WorkerProfileSpec,
        spec: &WireDispatchSpec,
        job: JobIdentity<'_>,
        default_deadline_secs: i64,
        suspend: bool,
    ) -> anyhow::Result<Job> {
        check_placement(profile).map_err(|e| anyhow::anyhow!("spec.guard.placement: {e}"))?;
        let RunEnv { literal: mut overrides, identity, .. } =
            Self::run_env(cctui_url, profile, spec)?;
        let dispatch_id = job.dispatch_id.to_string();
        overrides.push(("CCTUI_DISPATCH_ID".into(), dispatch_id.clone()));

        let worker_name = profile.worker_container_name().to_owned();
        let pod_spec = Self::pod_spec(profile, &worker_name, &overrides)?;

        let mut managed_labels = serde_json::Map::new();
        managed_labels.insert(LABEL_ORIGIN.into(), json!("cctui-kube-dispatcher"));
        managed_labels.insert(LABEL_SESSION_ID.into(), json!(label_safe(&spec.session_id)));
        managed_labels.insert(LABEL_WORKER_PROFILE.into(), json!(label_safe(profile_name)));
        let mut guard_annotations = serde_json::Map::new();
        guard_pod::stamp(
            &mut guard_annotations,
            &mut managed_labels,
            profile,
            job.name,
            &dispatch_id,
        );
        let labels = with_profile_metadata(profile.pod_labels(), managed_labels);
        let mut job_annotations = serde_json::Map::new();
        job_annotations.insert(ANNOTATION_SESSION_ID.into(), json!(spec.session_id));
        job_annotations.insert(ANNOTATION_DISPATCH_ID.into(), json!(dispatch_id));
        let job_annotations =
            with_profile_metadata(profile.pod_metadata_annotations(), job_annotations);

        let mut annotations = serde_json::Map::new();
        for (k, v) in
            profile.pod_annotations.iter().chain(profile.pod_metadata_annotations()).flatten()
        {
            annotations.insert(k.clone(), json!(v));
        }
        annotations.extend(guard_annotations);
        annotations.insert(ANNOTATION_SESSION_ID.into(), json!(spec.session_id));
        annotations.insert(ANNOTATION_WORKER_CONTAINER.into(), json!(worker_name));
        if let Some(identity) = identity {
            annotations.insert(ANNOTATION_GUARD_IDENTITY.into(), json!(identity));
        }
        if profile.gpg_signing {
            annotations.insert(ANNOTATION_GPG_SIGNING.into(), json!("true"));
        }
        stamp_posture(&mut annotations, profile);
        annotations.insert(ANNOTATION_DISPATCH_ID.into(), json!(dispatch_id));
        annotations.insert(ANNOTATION_SERVER_URL.into(), json!(cctui_url));

        let deadline = spec.timeout_minutes.map_or(default_deadline_secs, |m| i64::from(m) * 60);

        let mut job_json = json!({
            "apiVersion": "batch/v1",
            "kind": "Job",
            "metadata": { "name": job.name, "labels": labels, "annotations": job_annotations },
            "spec": {
                "backoffLimit": 0,
                "ttlSecondsAfterFinished": JOB_TTL_SECONDS,
                "activeDeadlineSeconds": deadline,
                "template": {
                    "metadata": { "labels": labels, "annotations": annotations },
                    "spec": pod_spec,
                },
            },
        });
        if suspend {
            job_json["spec"]["suspend"] = json!(true);
        }

        Ok(serde_json::from_value(job_json)?)
    }

    /// Assemble the pod `spec`: the worker container from the profile's
    /// first-class fields (with per-run env upserted) followed by every
    /// passthrough field verbatim. `restartPolicy` is always `Never`.
    fn pod_spec(
        profile: &WorkerProfileSpec,
        worker_name: &str,
        overrides: &[(String, String)],
    ) -> anyhow::Result<serde_json::Map<String, Value>> {
        if let Some(settings) = &profile.pod {
            check_pod_settings(settings).map_err(|e| anyhow::anyhow!("spec.pod: {e}"))?;
        }
        let mut worker = serde_json::Map::new();
        worker.insert("name".into(), json!(worker_name));
        worker.insert("image".into(), json!(profile.image));
        insert_some(&mut worker, "command", profile.command.as_ref())?;
        insert_some(&mut worker, "args", profile.args.as_ref())?;
        insert_some(&mut worker, "resources", profile.resources.as_ref())?;
        insert_some(&mut worker, "env", profile.env.as_ref())?;
        insert_some(&mut worker, "envFrom", profile.env_from.as_ref())?;
        insert_some(&mut worker, "volumeMounts", profile.volume_mounts.as_ref())?;
        Self::merge_env(&mut worker, overrides)?;
        let preflight: Vec<(String, String)> = profile
            .preflight
            .iter()
            .flat_map(cctui_orchestrator::PreflightSpec::worker_env)
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
        Self::merge_env(&mut worker, &preflight)?;

        let mut containers = vec![Value::Object(worker)];
        for extra in profile.containers.iter().flatten() {
            containers.push(serde_json::to_value(extra)?);
        }

        let mut pod_spec = serde_json::Map::new();
        pod_spec.insert("restartPolicy".into(), json!("Never"));
        pod_spec.insert("automountServiceAccountToken".into(), json!(false));
        pod_spec.insert("enableServiceLinks".into(), json!(false));
        pod_spec.insert("containers".into(), Value::Array(containers));
        insert_some(&mut pod_spec, "initContainers", profile.init_containers.as_ref())?;
        insert_some(&mut pod_spec, "volumes", profile.volumes.as_ref())?;
        insert_some(&mut pod_spec, "imagePullSecrets", profile.image_pull_secrets.as_ref())?;
        insert_some(&mut pod_spec, "tolerations", profile.tolerations.as_ref())?;
        insert_some(&mut pod_spec, "nodeSelector", profile.node_selector.as_ref())?;
        insert_some(&mut pod_spec, "affinity", profile.affinity.as_ref())?;
        insert_some(&mut pod_spec, "priorityClassName", profile.priority_class_name())?;
        insert_some(&mut pod_spec, "runtimeClassName", profile.runtime_class_name.as_ref())?;
        insert_some(&mut pod_spec, "serviceAccountName", profile.service_account_name.as_ref())?;
        Ok(pod_spec)
    }

    /// Upsert env vars by name into the container's `env` array, preserving the
    /// profile's other entries (including `valueFrom`).
    fn merge_env(
        worker: &mut serde_json::Map<String, Value>,
        overrides: &[(String, String)],
    ) -> anyhow::Result<()> {
        let env = worker.entry("env").or_insert_with(|| json!([]));
        let arr = env
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("worker profile `env` must be a list of env vars"))?;
        for (k, v) in overrides {
            let existing =
                arr.iter_mut().find(|e| e.get("name").and_then(Value::as_str) == Some(k.as_str()));
            let entry = json!({ "name": k, "value": v });
            match existing {
                Some(e) => *e = entry,
                None => arr.push(entry),
            }
        }
        Ok(())
    }

    /// 'Complete' / 'Failed' if the Job carries a terminal condition, else None.
    fn job_terminal_state(job: &Job) -> Option<&'static str> {
        let conditions = job.status.as_ref().and_then(|s| s.conditions.as_ref());
        for cond in conditions.into_iter().flatten() {
            if cond.status == "True" && matches!(cond.type_.as_str(), "Complete" | "Failed") {
                return Some(if cond.type_ == "Complete" { "Complete" } else { "Failed" });
            }
        }
        None
    }

    /// Delete a Job and block until its name is free (background propagation
    /// GCs pods async; poll until the read 404s so the recreate can't race).
    ///
    /// With `uid`, only that Job is deleted: a Job a concurrent dispatch
    /// already recreated under the name survives, and the caller's create
    /// then answers `deduplicated`.
    async fn delete_and_wait(&self, name: &str, uid: Option<&str>) -> anyhow::Result<()> {
        let jobs = self.jobs();
        match jobs.delete(name, &delete_params(uid)).await {
            Ok(_) => {}
            Err(KubeError::Api(e)) if e.code == 404 => {}
            Err(KubeError::Api(e)) if e.code == 409 && uid.is_some() => return Ok(()),
            Err(e) => anyhow::bail!("deleting terminal Job: {e}"),
        }
        for _ in 0..60 {
            match jobs.get(name).await {
                Err(KubeError::Api(e)) if e.code == 404 => return Ok(()),
                Err(e) => anyhow::bail!("waiting for Job deletion: {e}"),
                Ok(job) if replaced(&job, uid) => return Ok(()),
                Ok(_) => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
        anyhow::bail!("timed out deleting Job {name}")
    }

    async fn create(&self, job: &Job) -> Result<Job, KubeError> {
        self.jobs().create(&PostParams::default(), job).await
    }

    fn outcome(&self, name: &str, session: Option<&str>, status: &str) -> SpawnOutcome {
        SpawnOutcome {
            handle: handle::format(name, session),
            namespace: Some(self.namespace.clone()),
            status: status.to_owned(),
            exposure: None,
        }
    }

    /// Spawn a worker Job for the session. The dispatch is registered with
    /// the server before the Job exists, so its pod can never redeem early; a
    /// dispatch a live Job already absorbs is answered before registering, so
    /// it leaves no identity row behind.
    async fn dispatch_worker(&self, spec: &WireDispatchSpec) -> anyhow::Result<SpawnOutcome> {
        let Admission { profile_name, profile, exposure, name, joined } = self.admit(spec).await?;
        if let Some(joined) = joined {
            return Ok(joined);
        }
        self.enforce_inflight_cap(&name).await?;
        let suspend = self.profile_must_queue(&profile_name, profile.max_inflight, &name).await?;
        let identity = JobIdentity { name: &name, dispatch_id: uuid::Uuid::new_v4() };
        let job = Self::build_job(
            &self.cctui_url,
            &profile_name,
            &profile,
            spec,
            identity,
            self.default_deadline_secs,
            suspend,
        )?;
        let registration =
            Self::registration(&self.cctui_url, &profile, spec, &self.namespace, identity)?;
        self.registry.register(&registration).await?;
        let placed = self.place_job(&job, suspend, &name).await?;
        if guard_pod::is_pod(&profile) && !suspend {
            match self.jobs().get(&name).await {
                Ok(job) => self.ensure_guard(&job, &profile).await,
                Err(e) => tracing::warn!(job = %name, error = %e, "reading the Job for its guard"),
            }
        }
        Ok(SpawnOutcome { exposure, ..placed })
    }

    fn services(&self) -> Api<Service> {
        Api::namespaced(self.client.clone(), &self.namespace)
    }

    /// Creates a running `pod`-placed Job's guard Pod and Service; existing
    /// ones are left as they are.
    async fn ensure_guard(&self, job: &Job, profile: &WorkerProfileSpec) {
        if !guard_pod::is_pod(profile) || Self::job_suspended(job) {
            return;
        }
        let job_name = job.metadata.name.as_deref().unwrap_or_default();
        let Some((pod, service)) = guard_pod::manifests(job, profile, &self.guard_image) else {
            tracing::debug!(job = %job_name, "worker Job carries no guard tokens: no guard pod");
            return;
        };
        let pp = PostParams::default();
        let created = [
            ("Pod", self.pods().create(&pp, &pod).await.map(drop)),
            ("Service", self.services().create(&pp, &service).await.map(drop)),
        ];
        for (kind, result) in created {
            match result {
                Ok(()) => tracing::info!(job = %job_name, kind, "guard created"),
                Err(KubeError::Api(e)) if e.code == 409 => {}
                Err(e) => tracing::warn!(job = %job_name, kind, error = %e, "creating the guard"),
            }
        }
    }

    /// `(guard pod, Job it guards)` for every guard pod; `None` when the list
    /// failed.
    async fn guard_pods(&self) -> Option<Vec<(String, String)>> {
        let lp = ListParams::default().labels(&format!("{LABEL_ROLE}={ROLE_GUARD_PROXY}"));
        match self.pods().list(&lp).await {
            Ok(list) => Some(
                list.items
                    .iter()
                    .filter_map(|p| {
                        let job = p.metadata.labels.as_ref()?.get(LABEL_GUARD_FOR)?;
                        Some((p.metadata.name.clone()?, job.clone()))
                    })
                    .collect(),
            ),
            Err(e) => {
                tracing::warn!(error = %e, "listing guard pods failed");
                None
            }
        }
    }

    /// Deletes the guards of Jobs that ended or are gone. `guards` must be
    /// listed before `jobs`: a Job always exists before its guard, so a fresh
    /// guard's Job is then always in `jobs`.
    async fn reap_guards(&self, guards: &[(String, String)], jobs: &[Job]) {
        let live: std::collections::BTreeSet<&str> = jobs
            .iter()
            .filter(|j| Self::job_terminal_state(j).is_none())
            .filter_map(|j| j.metadata.name.as_deref())
            .collect();
        for (guard, job) in guards.iter().filter(|(_, job)| !live.contains(job.as_str())) {
            let dp = DeleteParams::default();
            let deleted = [
                ("Pod", self.pods().delete(guard, &dp).await.map(drop)),
                ("Service", self.services().delete(guard, &dp).await.map(drop)),
            ];
            for (kind, result) in deleted {
                match result {
                    Ok(()) => tracing::info!(job = %job, kind, "guard of an ended Job deleted"),
                    Err(KubeError::Api(e)) if e.code == 404 => {}
                    Err(e) => tracing::warn!(job = %job, kind, error = %e, "deleting the guard"),
                }
            }
        }
    }

    /// Resolve a dispatch up to its dedup decision, registering nothing.
    ///
    /// Yields the profile it selects (an unknown one errors) and the live Job,
    /// if any, that absorbs it. The dedup check answers from this same step, so
    /// it cannot disagree with the create path.
    async fn admit(&self, spec: &WireDispatchSpec) -> anyhow::Result<Admission> {
        if spec.session_id.is_empty() {
            anyhow::bail!("session_id is required");
        }

        let profile_name =
            Self::resolve_profile_name(spec, &self.default_profile).ok_or_else(|| {
                anyhow::anyhow!("no worker profile selected and no default_profile set")
            })?;
        let profiles: Api<WorkerProfile> = Api::namespaced(self.client.clone(), &self.namespace);
        let profile = profiles
            .get(&profile_name)
            .await
            .map_err(|e| anyhow::anyhow!("reading WorkerProfile `{profile_name}`: {e}"))?
            .spec;

        let exposure = profile.exposure.map(|e| exposure::wire_exposure(e, profile.human_gate));
        let name = worker_name(dedup_source(spec));
        let joined = self.absorbing_job(&name).await?.map(|live| SpawnOutcome {
            exposure,
            ..self.outcome(&name, handle::job_session(&live), "deduplicated")
        });
        Ok(Admission { profile_name, profile, exposure, name, joined })
    }

    /// The non-terminal Job already holding `name`. A concurrent dispatch
    /// that slips past this still dedups in [`Self::place_job`]; its row then
    /// lingers until the server's registration TTL drops it.
    async fn absorbing_job(&self, name: &str) -> anyhow::Result<Option<Job>> {
        let existing = self
            .jobs()
            .get_opt(name)
            .await
            .map_err(|e| anyhow::anyhow!("reading existing Job: {e}"))?;
        Ok(existing.filter(|job| absorbs(Some(job))))
    }

    /// The session of whichever Job holds `name` now; `None` when it cannot be
    /// read.
    async fn holder_session(&self, name: &str) -> Option<String> {
        let job = self.jobs().get_opt(name).await.ok()??;
        handle::job_session(&job).map(ToOwned::to_owned)
    }

    /// Create the Job. Idempotent: a repeat dispatch of the same dedup key
    /// reuses the deterministic name; a 409 (name in use) is resolved by
    /// reading the existing Job — in-flight ⇒ `deduplicated`, terminal ⇒
    /// delete + recreate ⇒ `redispatched`.
    async fn place_job(
        &self,
        job: &Job,
        suspend: bool,
        name: &str,
    ) -> anyhow::Result<SpawnOutcome> {
        let status = if suspend { "queued" } else { "dispatched" };
        let ours = handle::job_session(job);
        match self.create(job).await {
            Ok(_) => return Ok(self.outcome(name, ours, status)),
            Err(KubeError::Api(e)) if e.code == 409 => {}
            Err(e) => anyhow::bail!("creating Job: {e}"),
        }

        // 409: a prior dispatch of this session already made the Job. Dedup vs.
        // redispatch depends on whether that Job is terminal.
        let existing = match self.jobs().get(name).await {
            Ok(j) => j,
            // Raced its own teardown — name is free again, create afresh.
            Err(KubeError::Api(e)) if e.code == 404 => {
                self.create(job).await.map_err(|e| anyhow::anyhow!("creating Job: {e}"))?;
                return Ok(self.outcome(name, ours, status));
            }
            Err(e) => anyhow::bail!("reading existing Job: {e}"),
        };

        if Self::job_terminal_state(&existing).is_none() {
            // In flight: keep idempotent dedup; the original run fires the callback.
            return Ok(self.outcome(name, handle::job_session(&existing), "deduplicated"));
        }

        // Terminal: delete + recreate so a fresh run fires the callback.
        self.delete_and_wait(name, existing.metadata.uid.as_deref()).await?;
        match self.create(job).await {
            Ok(_) => Ok(self.outcome(name, ours, if suspend { "queued" } else { "redispatched" })),
            // A concurrent re-dispatch beat us — its run owns the callback now.
            Err(KubeError::Api(e)) if e.code == 409 => {
                let winner = self.holder_session(name).await;
                Ok(self.outcome(name, winner.as_deref(), "deduplicated"))
            }
            Err(e) => anyhow::bail!("recreating Job: {e}"),
        }
    }

    /// Reject a dispatch when `max_inflight` non-terminal dispatcher-owned Jobs
    /// already exist. `0` ⇒ unlimited (the default; no behavior
    /// change). The Job we're about to create (`this_name`) is excluded from the
    /// count so a dedup/redispatch of an already-running Job is never blocked by
    /// its own presence. Only consulted when a cap is explicitly configured.
    async fn enforce_inflight_cap(&self, this_name: &str) -> anyhow::Result<()> {
        if self.max_inflight == 0 {
            return Ok(());
        }
        let lp = ListParams::default().labels(&format!("{LABEL_ORIGIN}=cctui-kube-dispatcher"));
        let jobs = self
            .jobs()
            .list(&lp)
            .await
            .map_err(|e| anyhow::anyhow!("listing worker Jobs for concurrency cap: {e}"))?;
        let inflight = jobs
            .items
            .iter()
            .filter(|j| j.metadata.name.as_deref() != Some(this_name))
            .filter(|j| Self::job_terminal_state(j).is_none())
            .count();
        if inflight >= self.max_inflight {
            anyhow::bail!(
                "worker concurrency cap reached: {inflight} in-flight \
                 >= CCTUI_WORKER_MAX_INFLIGHT={}",
                self.max_inflight
            );
        }
        Ok(())
    }

    fn job_suspended(job: &Job) -> bool {
        job.spec.as_ref().and_then(|s| s.suspend) == Some(true)
    }

    /// Whether a new Job of the profile must be created suspended; see [`must_queue`].
    async fn profile_must_queue(
        &self,
        profile_name: &str,
        max_inflight: Option<u32>,
        this_name: &str,
    ) -> anyhow::Result<bool> {
        let Some(cap) = max_inflight.filter(|c| *c > 0) else {
            return Ok(false);
        };
        let lp = ListParams::default().labels(&format!(
            "{LABEL_ORIGIN}=cctui-kube-dispatcher,{LABEL_WORKER_PROFILE}={}",
            label_safe(profile_name)
        ));
        let jobs = self
            .jobs()
            .list(&lp)
            .await
            .map_err(|e| anyhow::anyhow!("listing worker Jobs for profile cap: {e}"))?;
        Ok(must_queue(&jobs.items, cap, this_name))
    }

    /// Resume suspended Jobs into freed profile slots, oldest-first, forever.
    /// Runs beside the WS loop; queue state lives entirely in the cluster, so a
    /// dispatcher restart picks the queue back up from the Job list.
    ///
    /// Every queued Job's server registration is held alive while it waits.
    pub async fn run_queue_reconciler(self, shutdown: CancellationToken) {
        let mut holds = queue_hold::QueueHolds::default();
        let mut tick = tokio::time::interval(QUEUE_RECONCILE_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = tick.tick() => {}
            }
            if let Err(e) = self.reconcile_queues(&mut holds).await {
                tracing::warn!(error = %e, "queue reconcile failed");
            }
        }
    }

    async fn hold_queued(&self, queued: &[&Job], holds: &mut queue_hold::QueueHolds) {
        let ids = queued.iter().filter_map(|job| -> Option<uuid::Uuid> {
            job.metadata.annotations.as_ref()?.get(ANNOTATION_DISPATCH_ID)?.parse().ok()
        });
        let now = std::time::Instant::now();
        for id in holds.due(ids, now) {
            match self.registry.hold(id).await {
                Ok(()) => holds.held(id, now),
                Err(e) => {
                    tracing::warn!(dispatch = %id, error = %e, "queued registration hold failed");
                    holds.failed(id, now);
                }
            }
        }
    }

    async fn reconcile_queues(&self, holds: &mut queue_hold::QueueHolds) -> anyhow::Result<()> {
        let guards = self.guard_pods().await;
        let lp = ListParams::default().labels(&format!("{LABEL_ORIGIN}=cctui-kube-dispatcher"));
        let jobs = self.jobs().list(&lp).await?;
        if let Some(guards) = &guards {
            self.reap_guards(guards, &jobs.items).await;
        }
        let guarded = |job: &Job| {
            guards.iter().flatten().any(|(_, j)| Some(j.as_str()) == job.metadata.name.as_deref())
        };

        let mut by_profile: std::collections::BTreeMap<String, (Vec<&Job>, Vec<&Job>)> =
            std::collections::BTreeMap::new();
        for job in jobs.items.iter().filter(|j| Self::job_terminal_state(j).is_none()) {
            let Some(profile) =
                job.metadata.labels.as_ref().and_then(|l| l.get(LABEL_WORKER_PROFILE))
            else {
                continue;
            };
            let entry = by_profile.entry(profile.clone()).or_default();
            if Self::job_suspended(job) {
                entry.1.push(job);
            } else {
                entry.0.push(job);
            }
        }

        let running: Vec<&Job> = by_profile.values().flat_map(|(r, _)| r.iter().copied()).collect();
        let mut queued: Vec<&Job> =
            by_profile.values().flat_map(|(_, q)| q.iter().copied()).collect();
        queued.extend(self.keep_waiting_jobs(&running).await);
        self.hold_queued(&queued, holds).await;

        let profiles: Api<WorkerProfile> = Api::namespaced(self.client.clone(), &self.namespace);
        for (profile_name, (running, queued)) in by_profile {
            let profile = match profiles.get(&profile_name).await {
                Ok(p) => Some(p.spec),
                Err(KubeError::Api(e)) if e.code == 404 => None,
                Err(e) => anyhow::bail!("reading WorkerProfile `{profile_name}`: {e}"),
            };
            if let Some(profile) = &profile {
                for job in running.iter().chain(queued.iter()) {
                    self.reconcile_drift(job, &profile_name, profile).await;
                }
                for job in running.iter().copied().filter(|j| !guarded(j)) {
                    self.ensure_guard(job, profile).await;
                }
            }
            if queued.is_empty() {
                continue;
            }
            let cap = profile.as_ref().and_then(|p| p.max_inflight);
            for job in jobs_to_resume(queued, running.len(), cap) {
                let Some(name) = job.metadata.name.as_deref() else { continue };
                let patch = Patch::Merge(json!({ "spec": { "suspend": false } }));
                match self.jobs().patch(name, &PatchParams::default(), &patch).await {
                    Ok(resumed) => {
                        tracing::info!(job = %name, profile = %profile_name, "resumed queued worker");
                        if let Some(profile) = &profile {
                            self.ensure_guard(&resumed, profile).await;
                        }
                    }
                    Err(e) => {
                        tracing::warn!(job = %name, error = %e, "resuming queued worker failed");
                    }
                }
            }
        }
        Ok(())
    }

    /// A Job's `spec.template` is immutable, so editing a `WorkerProfile` leaves
    /// every Job already queued against it unable to create a pod ever again —
    /// the validating webhook rejects each attempt and the Job spins silently.
    /// Recreate such a Job from the current profile, keeping its dispatch
    /// identity. A Job whose pod may already have run is never touched (that
    /// would double-dispatch real work); a Job that owns a pod finishes on its
    /// original template, and only one that should have a pod and has none is
    /// surfaced as stranded.
    async fn reconcile_drift(&self, job: &Job, profile_name: &str, profile: &WorkerProfileSpec) {
        let Some(name) = job.metadata.name.as_deref() else { return };
        let Some(template) = job.spec.as_ref().map(|s| &s.template) else { return };
        let Some(drift) = template_drift(template, profile) else { return };
        let session = job
            .metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get(ANNOTATION_SESSION_ID))
            .map_or("<unknown>", String::as_str);

        let suspended = job.spec.as_ref().and_then(|s| s.suspend).unwrap_or(false);
        let has_pods = !self.job_has_no_pods(job).await;
        match drift_disposition(Self::job_never_ran(job), has_pods, suspended) {
            Disposition::Recreate => {}
            Disposition::LeaveAlone => {
                tracing::debug!(
                    job = %name, session = %session, profile = %profile_name, drift = %drift,
                    "drifted worker Job owns a pod; leaving it to finish on its original template"
                );
                return;
            }
            Disposition::Stranded => {
                tracing::warn!(
                    job = %name, session = %session, profile = %profile_name, drift = %drift,
                    "worker Job is stranded: it no longer conforms to its profile and has no pod, \
                     but it is recorded as having run so it cannot be safely recreated"
                );
                return;
            }
        }

        let job = match Self::rebuild_job(job, profile) {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!(job = %name, session = %session, error = %e, drift = %drift, "rebuilding drifted worker Job failed; it stays stranded");
                return;
            }
        };
        if let Err(e) = self.delete_and_wait(name, None).await {
            tracing::warn!(job = %name, session = %session, error = %e, "deleting drifted worker Job failed; it stays stranded");
            return;
        }
        match self.create(&job).await {
            Ok(_) => {
                tracing::info!(
                    job = %name, session = %session, profile = %profile_name, drift = %drift,
                    "recreated queued worker from the current profile"
                );
            }
            Err(e) => {
                tracing::warn!(job = %name, session = %session, error = %e, "recreating drifted worker Job failed; the dispatch is lost");
            }
        }
    }

    /// No pod of this Job has ever been counted by the Job controller.
    fn job_never_ran(job: &Job) -> bool {
        let Some(status) = job.status.as_ref() else { return true };
        let zero = |v: Option<i32>| v.unwrap_or(0) == 0;
        let uncounted = status.uncounted_terminated_pods.as_ref().is_none_or(|u| {
            u.succeeded.as_ref().is_none_or(Vec::is_empty)
                && u.failed.as_ref().is_none_or(Vec::is_empty)
        });
        zero(status.active)
            && zero(status.succeeded)
            && zero(status.failed)
            && zero(status.ready)
            && uncounted
    }

    /// Whether the Job owns no pod at all. A listing error answers `false`: an
    /// API hiccup must never be read as proof that nothing ran.
    async fn job_has_no_pods(&self, job: &Job) -> bool {
        self.pods().list(&pods_of(job)).await.is_ok_and(|pods| pods.items.is_empty())
    }

    /// Rebuild a Job from the current profile, preserving its dispatch identity:
    /// the same name, `cctui.dev/*` labels and annotations, suspend state, Job
    /// mechanics, and the literal per-run env ([`PER_RUN_ENV`]) the dispatch
    /// carried. All other env is the current profile's.
    /// Cluster-owned metadata (`batch.kubernetes.io/*`) is dropped — the Job
    /// controller re-stamps it. `valueFrom` env comes from the profile only, so
    /// a reference the profile has dropped cannot survive the rebuild.
    fn rebuild_job(old: &Job, profile: &WorkerProfileSpec) -> anyhow::Result<Job> {
        let name =
            old.metadata.name.clone().ok_or_else(|| anyhow::anyhow!("worker Job has no name"))?;
        let old_spec =
            old.spec.as_ref().ok_or_else(|| anyhow::anyhow!("worker Job `{name}` has no spec"))?;
        let old_meta = old_spec.template.metadata.as_ref();
        let old_pod_spec = old_spec
            .template
            .spec
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("worker Job `{name}` has no pod template spec"))?;

        let old_worker = old_meta
            .and_then(|m| m.annotations.as_ref())
            .and_then(|a| a.get(ANNOTATION_WORKER_CONTAINER))
            .map_or(DEFAULT_WORKER_CONTAINER, String::as_str);
        let overrides: Vec<(String, String)> = old_pod_spec
            .containers
            .iter()
            .find(|c| c.name == old_worker)
            .into_iter()
            .flat_map(|c| c.env.iter().flatten())
            .filter(|e| PER_RUN_ENV.contains(&e.name.as_str()))
            .filter_map(|e| Some((e.name.clone(), e.value.clone()?)))
            .collect();

        let worker_name = profile.worker_container_name().to_owned();
        let pod_spec = Self::pod_spec(profile, &worker_name, &overrides)?;

        let mut annotations =
            rebuilt_annotations(old_meta.and_then(|m| m.annotations.as_ref()), profile);
        annotations.insert(ANNOTATION_WORKER_CONTAINER.into(), json!(worker_name));

        let ours = |m: Option<&std::collections::BTreeMap<String, String>>| {
            m.into_iter()
                .flatten()
                .filter(|(k, _)| k.starts_with("cctui.dev/"))
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect::<serde_json::Map<String, Value>>()
        };
        let mut template_labels = ours(old_meta.and_then(|m| m.labels.as_ref()));
        let dispatch_id = annotations
            .get(ANNOTATION_DISPATCH_ID)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        guard_pod::stamp(&mut annotations, &mut template_labels, profile, &name, &dispatch_id);
        let mut job_labels = ours(old.metadata.labels.as_ref());
        job_labels.remove(LABEL_GUARD_PLACEMENT);
        if let Some(placement) = template_labels.get(LABEL_GUARD_PLACEMENT) {
            job_labels.insert(LABEL_GUARD_PLACEMENT.into(), placement.clone());
        }

        let mut job_json = json!({
            "apiVersion": "batch/v1",
            "kind": "Job",
            "metadata": {
                "name": name,
                "labels": with_profile_metadata(profile.pod_labels(), job_labels),
                "annotations": with_profile_metadata(
                    profile.pod_metadata_annotations(),
                    ours(old.metadata.annotations.as_ref()),
                ),
            },
            "spec": {
                "backoffLimit": old_spec.backoff_limit.unwrap_or(0),
                "ttlSecondsAfterFinished": old_spec
                    .ttl_seconds_after_finished
                    .unwrap_or_else(|| i32::try_from(JOB_TTL_SECONDS).unwrap_or(i32::MAX)),
                "template": {
                    "metadata": {
                        "labels": with_profile_metadata(profile.pod_labels(), template_labels),
                        "annotations": annotations,
                    },
                    "spec": pod_spec,
                },
            },
        });
        if let Some(deadline) = old_spec.active_deadline_seconds {
            job_json["spec"]["activeDeadlineSeconds"] = json!(deadline);
        }
        if old_spec.suspend == Some(true) {
            job_json["spec"]["suspend"] = json!(true);
        }
        Ok(serde_json::from_value(job_json)?)
    }

    /// Lifecycle of a Job handle, plus a human reason when it FAILED.
    ///
    /// The Job's `conditions` only carry a terminal `Failed` once `backoffLimit`
    /// / `activeDeadlineSeconds` trips — which can be slow or never (an
    /// unschedulable pod sits `Pending` forever). So when the Job isn't terminal
    /// yet we inspect its pods directly and treat a doomed pod state
    /// (CrashLoopBackOff / OOMKilled / image-pull failure / stuck-`Pending`) as
    /// `Failed` with a reason, so the server's death-detector fires promptly
    /// instead of reading the workload as alive until the backoff budget runs.
    async fn worker_status(&self, handle: &str) -> anyhow::Result<(HandleState, Option<String>)> {
        let run = handle::JobHandle::parse(handle);
        let name = run.name;
        let job = match self.jobs().get(name).await {
            Ok(j) => j,
            Err(KubeError::Api(e)) if e.code == 404 => return Ok((HandleState::Gone, None)),
            Err(e) => anyhow::bail!("reading Job {name}: {e}"),
        };
        if !run.owns(&job) {
            return Ok((HandleState::Gone, None));
        }
        match Self::job_terminal_state(&job) {
            Some("Complete") => {
                return Ok((HandleState::Complete, self.pod_oom_reason(&job).await));
            }
            Some("Failed") => {
                if let Some(oom) = self.pod_oom_reason(&job).await {
                    return Ok((HandleState::Failed, Some(oom)));
                }
                if let Some(evicted) = self.pod_eviction(&job).await {
                    return Ok((HandleState::Failed, Some(evicted)));
                }
                if let Some(message) = self.worker_termination_message(&job).await {
                    return Ok((HandleState::Failed, Some(message)));
                }
                let reason = Self::job_failed_reason(&job);
                return Ok((HandleState::Failed, reason.or(self.pod_failure_reason(&job).await)));
            }
            _ => {}
        }
        if Self::job_suspended(&job) {
            return Ok((HandleState::Queued, None));
        }
        // Job not terminal — look for a doomed pod the Job condition won't
        // surface until backoff is exhausted.
        if let Some(reason) = self.pod_failure_reason(&job).await {
            return Ok((HandleState::Failed, Some(reason)));
        }
        let wait = self.room_wait(&job).await;
        Ok(wait.map_or((HandleState::Running, None), |w| (HandleState::Queued, Some(w))))
    }

    async fn worker_queue_position(&self, handle: &str) -> Option<u32> {
        let name = handle::JobHandle::parse(handle).name;
        let job = self.jobs().get(name).await.ok()?;
        let profile = job.metadata.labels.as_ref()?.get(LABEL_WORKER_PROFILE)?;
        let lp = ListParams::default().labels(&format!(
            "{LABEL_ORIGIN}=cctui-kube-dispatcher,{LABEL_WORKER_PROFILE}={profile}"
        ));
        match self.jobs().list(&lp).await {
            Ok(jobs) => queue_position(&jobs.items, name),
            Err(e) => {
                tracing::warn!(job = %name, error = %e, "listing the profile queue failed");
                None
            }
        }
    }

    fn pods(&self) -> Api<Pod> {
        Api::namespaced(self.client.clone(), &self.namespace)
    }

    /// The `Failed` Job condition's reason/message, if present.
    fn job_failed_reason(job: &Job) -> Option<String> {
        let conditions = job.status.as_ref().and_then(|s| s.conditions.as_ref())?;
        conditions.iter().find(|c| c.type_ == "Failed" && c.status == "True").map(|c| {
            c.message
                .clone()
                .or_else(|| c.reason.clone())
                .unwrap_or_else(|| "job failed".to_owned())
        })
    }

    /// Why a finished Job's container ended when the kernel OOM killed it,
    /// which a clean entrypoint exit or the Job's backoff condition hides. A
    /// listing error reads as no OOM kill, so the status still answers.
    async fn pod_oom_reason(&self, job: &Job) -> Option<String> {
        oom_killed(&self.pods().list(&pods_of(job)).await.ok()?.items)
    }

    /// What the Job's pod waits for when no node has room for it.
    async fn room_wait(&self, job: &Job) -> Option<String> {
        let pods = self.pods().list(&pods_of(job)).await.ok()?.items;
        let now = k8s_openapi::jiff::Timestamp::now();
        pods.iter().find_map(|pod| match room::of_pod(pod, now)? {
            room::Room::Waiting(wait) => Some(wait.to_string()),
            room::Room::GivenUp(_) => None,
        })
    }

    /// Why the cluster took the Job's pod off its node, which the Job's backoff
    /// condition hides.
    async fn pod_eviction(&self, job: &Job) -> Option<String> {
        self.pods().list(&pods_of(job)).await.ok()?.items.iter().find_map(eviction)
    }

    /// Inspect the Job's pods for a terminal-but-not-yet-Job-Failed condition:
    /// a crash-looping / OOMKilled / un-pullable container, or a pod
    /// wedged `Pending` past [`PENDING_FAILURE_SECS`]. Returns a reason string
    /// when one is found, else `None` (still legitimately running/starting). A
    /// listing error degrades to `None` so a transient API hiccup never
    /// misreports a live workload as dead.
    async fn pod_failure_reason(&self, job: &Job) -> Option<String> {
        let pods = self.pods().list(&pods_of(job)).await.ok()?;
        for pod in pods {
            let Some(status) = pod.status.as_ref() else { continue };
            // Any container (init or main) stuck waiting on a doomed reason, or
            // terminated by OOM, is fatal for this pod.
            let waiting_or_oom = status
                .init_container_statuses
                .iter()
                .chain(status.container_statuses.iter())
                .flatten()
                .find_map(|cs| {
                    let st = cs.state.as_ref()?;
                    if let Some(w) = &st.waiting
                        && let Some(r) = &w.reason
                        && matches!(
                            r.as_str(),
                            "CrashLoopBackOff"
                                | "ImagePullBackOff"
                                | "ErrImagePull"
                                | "CreateContainerError"
                                | "CreateContainerConfigError"
                                | "InvalidImageName"
                        )
                    {
                        return Some(r.clone());
                    }
                    if let Some(t) = &st.terminated
                        && t.reason.as_deref() == Some("OOMKilled")
                    {
                        return Some(oom_reason(memory_limit(&pod, &cs.name)));
                    }
                    None
                });
            if let Some(reason) = waiting_or_oom {
                return Some(reason);
            }
            // Pod wedged Pending (unschedulable / image still pulling) past the
            // grace window: treat as failed so an unschedulable Job doesn't read
            // as alive forever.
            if status.phase.as_deref() == Some("Pending") {
                let now = k8s_openapi::jiff::Timestamp::now();
                match room::of_pod(&pod, now) {
                    Some(room::Room::GivenUp(no_room)) => return Some(no_room.to_string()),
                    Some(room::Room::Waiting(_)) => continue,
                    None => {}
                }
                if let Some(age) =
                    room::pending_secs(&pod, now).filter(|age| *age >= PENDING_FAILURE_SECS)
                {
                    return Some(pending_reason(&pod, age));
                }
            }
            if let Some(evicted) = eviction(&pod) {
                return Some(evicted);
            }
            if status.phase.as_deref() == Some("Failed") {
                return Some(status.reason.clone().unwrap_or_else(|| "pod failed".to_owned()));
            }
        }
        None
    }

    /// Delete the handle's Job. A session-bound handle deletes only the Job
    /// still running its session, so cancelling an earlier run never takes
    /// down a later run of the same dedup key.
    async fn cancel_worker(&self, handle: &str) -> anyhow::Result<()> {
        let run = handle::JobHandle::parse(handle);
        if run.session.is_none() {
            return self.delete_and_wait(run.name, None).await;
        }
        let job = self
            .jobs()
            .get_opt(run.name)
            .await
            .map_err(|e| anyhow::anyhow!("reading Job {}: {e}", run.name))?;
        match job {
            Some(job) if run.owns(&job) => {
                self.delete_and_wait(run.name, job.metadata.uid.as_deref()).await
            }
            _ => Ok(()),
        }
    }
}

/// A session name as a worker env value. One like `k8s: upgrade the nodes`
/// reads as a secret reference: the admission webhook refuses its pod, and a
/// secret-injecting webhook would try to resolve it. A leading space keeps the
/// text and takes that meaning away.
fn plain_label(name: String) -> String {
    if secret_ref_prefix(&name).is_some() { format!(" {name}") } else { name }
}

fn valid_identity(identity: &str) -> bool {
    identity.len() <= 32
        && identity.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The pods of this very Job. A name label also matches pods of an earlier,
/// still-collecting Job of the same name, so the controller uid selects them.
fn pods_of(job: &Job) -> ListParams {
    let selector = job.metadata.uid.as_deref().map_or_else(
        || format!("job-name={}", job.metadata.name.as_deref().unwrap_or_default()),
        |uid| format!("batch.kubernetes.io/controller-uid={uid}"),
    );
    ListParams::default().labels(&selector)
}

/// Background propagation, scoped to the Job `uid` names when given.
fn delete_params(uid: Option<&str>) -> DeleteParams {
    DeleteParams {
        propagation_policy: Some(PropagationPolicy::Background),
        preconditions: uid
            .map(|uid| Preconditions { uid: Some(uid.to_owned()), resource_version: None }),
        ..Default::default()
    }
}

/// Whether the Job holding the name is no longer the one `uid` deleted.
fn replaced(job: &Job, uid: Option<&str>) -> bool {
    uid.is_some() && job.metadata.uid.as_deref() != uid
}

/// `spec.pod` labels or annotations under the cctui-managed `managed` keys,
/// which win on conflict.
fn with_profile_metadata(
    profile: Option<&std::collections::BTreeMap<String, String>>,
    mut managed: serde_json::Map<String, Value>,
) -> serde_json::Map<String, Value> {
    for (k, v) in profile.into_iter().flatten() {
        managed.entry(k.clone()).or_insert_with(|| json!(v));
    }
    managed
}

/// Removing it for root also drops a copy smuggled in through `podAnnotations`.
/// A rebuilt template's annotations: the profile's, then every `cctui.dev/*`
/// one the dispatch carried, with gpg and posture re-read from the profile.
fn rebuilt_annotations(
    old: Option<&std::collections::BTreeMap<String, String>>,
    profile: &WorkerProfileSpec,
) -> serde_json::Map<String, Value> {
    let mut annotations = serde_json::Map::new();
    for (k, v) in profile.pod_annotations.iter().chain(profile.pod_metadata_annotations()).flatten()
    {
        annotations.insert(k.clone(), json!(v));
    }
    for (k, v) in old.into_iter().flatten() {
        if k.starts_with("cctui.dev/") {
            annotations.insert(k.clone(), json!(v));
        }
    }
    if profile.gpg_signing {
        annotations.insert(ANNOTATION_GPG_SIGNING.into(), json!("true"));
    } else {
        annotations.remove(ANNOTATION_GPG_SIGNING);
    }
    stamp_posture(&mut annotations, profile);
    annotations
}

fn stamp_posture(annotations: &mut serde_json::Map<String, Value>, profile: &WorkerProfileSpec) {
    annotations.remove(ANNOTATION_POSTURE);
    if let Some(posture) = profile.posture().annotation() {
        annotations.insert(ANNOTATION_POSTURE.into(), json!(posture));
    }
}

/// The `limits.memory` of the named container (init or main), if declared.
fn memory_limit(pod: &Pod, container: &str) -> Option<String> {
    let spec = pod.spec.as_ref()?;
    spec.init_containers
        .iter()
        .flatten()
        .chain(spec.containers.iter())
        .find(|c| c.name == container)?
        .resources
        .as_ref()?
        .limits
        .as_ref()?
        .get("memory")
        .map(|q| q.0.clone())
}

/// The first container of `pods` that ended `OOMKilled`, as [`oom_reason`]
/// names it.
fn oom_killed(pods: &[Pod]) -> Option<String> {
    pods.iter().find_map(|pod| {
        let status = pod.status.as_ref()?;
        status
            .init_container_statuses
            .iter()
            .chain(status.container_statuses.iter())
            .flatten()
            .find(|cs| {
                let terminated = cs.state.as_ref().and_then(|st| st.terminated.as_ref());
                terminated.and_then(|t| t.reason.as_deref()) == Some("OOMKilled")
            })
            .map(|cs| oom_reason(memory_limit(pod, &cs.name)))
    })
}

/// A wedged pod's age, with what the scheduler says about it.
fn pending_reason(pod: &Pod, age: i64) -> String {
    let conditions = pod.status.as_ref().and_then(|s| s.conditions.as_deref()).unwrap_or_default();
    let why = conditions
        .iter()
        .find(|c| c.type_ == "PodScheduled" && c.status == "False")
        .and_then(|c| c.message.as_deref());
    format!("pod pending for {age}s ({})", why.unwrap_or("unschedulable?"))
}

/// Why the cluster ended a pod itself: node pressure, preemption, a drain or a
/// node shutdown.
fn eviction(pod: &Pod) -> Option<String> {
    let status = pod.status.as_ref()?;
    let by_node = status
        .reason
        .as_deref()
        .filter(|r| {
            matches!(*r, "Evicted" | "Preempting" | "NodeLost" | "NodeShutdown" | "Terminated")
        })
        .map(|_| status.message.as_deref());
    let disrupted = || {
        let found = status.conditions.iter().flatten();
        found
            .into_iter()
            .find(|c| c.type_ == "DisruptionTarget" && c.status == "True")
            .map(|c| c.message.as_deref().or(c.reason.as_deref()))
    };
    let why = by_node.or_else(disrupted)?;
    Some(why.map_or_else(|| "Evicted".to_owned(), |why| format!("Evicted: {}", why.trim())))
}

/// `OOMKilled`, naming the limit the container ran into when it is known.
fn oom_reason(limit: Option<String>) -> String {
    limit.map_or_else(|| "OOMKilled".to_owned(), |l| format!("OOMKilled (memory limit {l})"))
}

impl Dispatcher for Spawner {
    fn kind(&self) -> &'static str {
        "kubernetes"
    }

    async fn dispatch(&self, spec: &WireDispatchSpec) -> anyhow::Result<SpawnOutcome> {
        Box::pin(self.dispatch_worker(spec)).await
    }

    async fn status(&self, handle: &str) -> anyhow::Result<(HandleState, Option<String>)> {
        self.worker_status(handle).await
    }

    async fn cancel(&self, handle: &str) -> anyhow::Result<()> {
        self.cancel_worker(handle).await
    }

    async fn worker_exit(&self, handle: &str) -> Option<WorkerExit> {
        self.read_worker_exit(handle).await
    }

    async fn queue_position(&self, handle: &str) -> Option<u32> {
        self.worker_queue_position(handle).await
    }

    fn supports_dedup_check(&self) -> bool {
        true
    }

    async fn dedup_check(&self, spec: &WireDispatchSpec) -> anyhow::Result<Option<SpawnOutcome>> {
        Ok(self.admit(spec).await?.joined)
    }
}

/// Whether an existing Job of the same name takes over a dispatch: only a live
/// one does, a terminal one is replaced.
fn absorbs(existing: Option<&Job>) -> bool {
    existing.is_some_and(|j| Spawner::job_terminal_state(j).is_none())
}

/// The order a profile's queue is resumed in: oldest first, then by name.
fn queue_key(job: &Job) -> (Option<&Time>, Option<&str>) {
    (job.metadata.creation_timestamp.as_ref(), job.metadata.name.as_deref())
}

fn worker_profile_label(job: &Job) -> Option<&str> {
    job.metadata.labels.as_ref()?.get(LABEL_WORKER_PROFILE).map(String::as_str)
}

/// Whether a new Job named `this_name`, among its profile's `jobs`, must be
/// created suspended: the profile already has a queue (the Job joins its back,
/// so nothing overtakes older queued work) or its active Jobs fill `cap`.
/// `this_name` is excluded, so a redispatch never queues behind itself.
fn must_queue(jobs: &[Job], cap: u32, this_name: &str) -> bool {
    let (queued, active) =
        jobs.iter()
            .filter(|j| j.metadata.name.as_deref() != Some(this_name))
            .filter(|j| Spawner::job_terminal_state(j).is_none())
            .fold((0_usize, 0_usize), |(q, a), j| {
                if Spawner::job_suspended(j) { (q + 1, a) } else { (q, a + 1) }
            });
    queued > 0 || active >= cap as usize
}

/// The queued Jobs of one profile to resume into the slots `active` Jobs leave
/// free under `cap` (every one when uncapped), in [`queue_key`] order.
fn jobs_to_resume(mut queued: Vec<&Job>, active: usize, cap: Option<u32>) -> Vec<&Job> {
    let slots =
        cap.filter(|c| *c > 0).map_or(queued.len(), |c| (c as usize).saturating_sub(active));
    queued.sort_by(|a, b| queue_key(a).cmp(&queue_key(b)));
    queued.truncate(slots);
    queued
}

/// 1-based place of `name` among the suspended, non-terminal `jobs` of its own
/// worker profile, in the order the queue reconciler resumes them.
fn queue_position(jobs: &[Job], name: &str) -> Option<u32> {
    let profile =
        worker_profile_label(jobs.iter().find(|j| j.metadata.name.as_deref() == Some(name))?);
    let mut queued: Vec<&Job> = jobs
        .iter()
        .filter(|j| worker_profile_label(j) == profile)
        .filter(|j| Spawner::job_suspended(j) && Spawner::job_terminal_state(j).is_none())
        .collect();
    queued.sort_by(|a, b| queue_key(a).cmp(&queue_key(b)));
    let at = queued.iter().position(|j| j.metadata.name.as_deref() == Some(name))?;
    u32::try_from(at + 1).ok()
}

/// What to do with a Job whose pod template no longer matches its profile.
#[derive(Debug, PartialEq, Eq)]
enum Disposition {
    /// Never ran and owns no pod: rebuild it from the current profile.
    Recreate,
    /// Owns a pod (or is still suspended): it is progressing and will finish on
    /// its original template, so the drift is harmless.
    LeaveAlone,
    /// Should own a pod and does not, yet is recorded as having run — the one
    /// case that needs a human, since recreating it could double-dispatch.
    Stranded,
}

const fn drift_disposition(never_ran: bool, has_pods: bool, suspended: bool) -> Disposition {
    if never_ran && !has_pods {
        return Disposition::Recreate;
    }
    if has_pods || suspended {
        return Disposition::LeaveAlone;
    }
    Disposition::Stranded
}

fn insert_some<T: serde::Serialize + ?Sized>(
    object: &mut serde_json::Map<String, Value>,
    key: &str,
    value: Option<&T>,
) -> anyhow::Result<()> {
    if let Some(value) = value {
        object.insert(key.to_owned(), serde_json::to_value(value)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cctui_orchestrator::{
        ANNOTATION_GUARD_CONTROL_TOKEN, ANNOTATION_GUARD_PROXY_TOKEN, ANNOTATION_GUARD_SERVICE,
        GuardPlacement, GuardSpec, Posture, WorkerPodSpec,
    };
    use k8s_openapi::api::core::v1::Affinity;

    type Mutation = (&'static str, fn(&mut WorkerProfileSpec));

    const TEST_DISPATCH_ID: uuid::Uuid =
        uuid::Uuid::from_u128(0x0d15_7a7c_4000_4000_8000_0000_0000_0001);

    const fn job_id(name: &str) -> JobIdentity<'_> {
        JobIdentity { name, dispatch_id: TEST_DISPATCH_ID }
    }

    fn spec(session_id: &str, payload: Value) -> WireDispatchSpec {
        WireDispatchSpec {
            session_id: session_id.to_owned(),
            timeout_minutes: Some(30),
            reply_url: Some("https://cb".to_owned()),
            dedup_key: None,
            profile: None,
            payload,
            traceparent: None,
        }
    }

    fn lean_profile() -> WorkerProfileSpec {
        serde_json::from_value(json!({
            "image": "example.com/worker:latest",
            "serviceAccountName": "worker-lean",
            "env": [
                { "name": "TASK_ID", "value": "" },
                { "name": "LOG_LEVEL", "value": "info" }
            ]
        }))
        .unwrap()
    }

    fn full_profile() -> WorkerProfileSpec {
        serde_json::from_value(json!({
            "image": "example.com/worker:latest",
            "command": ["/entrypoint"],
            "args": ["--serve"],
            "workerContainer": "agent",
            "serviceAccountName": "worker-full",
            "gpgSigning": true,
            "runtimeClassName": "gvisor",
            "resources": { "requests": { "cpu": "2", "memory": "4Gi" } },
            "env": [{ "name": "LOG_LEVEL", "value": "info" }],
            "envFrom": [{ "configMapRef": { "name": "worker-config" } }],
            "volumeMounts": [
                { "name": "logs", "mountPath": "/var/log/worker" },
                { "name": "shim", "mountPath": "/usr/local/bin/shim.sh", "subPath": "shim.sh" }
            ],
            "podAnnotations": {
                "example.dev/role": "worker",
                "cctui.dev/session-id": "profile-should-lose"
            },
            "nodeSelector": { "kubernetes.io/arch": "amd64" },
            "imagePullSecrets": [{ "name": "registry-pull" }],
            "volumes": [
                { "name": "db-data", "emptyDir": {} },
                { "name": "cache", "emptyDir": {} }
            ],
            "initContainers": [
                { "name": "migrate", "image": "example.com/db-migrate:latest" },
                { "name": "seed", "image": "example.com/db-seed:latest" }
            ],
            "containers": [
                { "name": "db", "image": "example.com/postgres:16" },
                { "name": "auth-idp", "image": "example.com/auth-idp:latest" }
            ]
        }))
        .unwrap()
    }

    fn build(profile_name: &str, profile: &WorkerProfileSpec, spec: &WireDispatchSpec) -> Value {
        let name = worker_name(&spec.session_id);
        let job = Spawner::build_job(
            "http://cctui.example.svc.cluster.local:8700",
            profile_name,
            profile,
            spec,
            job_id(&name),
            3600,
            false,
        )
        .unwrap();
        serde_json::to_value(&job).unwrap()
    }

    fn worker_env(v: &Value) -> Vec<Value> {
        v.pointer("/spec/template/spec/containers/0/env").unwrap().as_array().unwrap().clone()
    }

    fn registration(spec: &WireDispatchSpec) -> anyhow::Result<RegisterRequest> {
        let name = worker_name(&spec.session_id);
        Spawner::registration("http://cctui:8700", &lean_profile(), spec, "cctui", job_id(&name))
    }

    fn env_value(v: &Value, key: &str) -> Option<String> {
        worker_env(v)
            .iter()
            .find(|e| e["name"] == key)
            .and_then(|e| e.get("value"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    }

    #[test]
    fn job_name_is_deterministic_and_dns_safe() {
        let a = worker_name("triage:PROJ:2026060116");
        let b = worker_name("triage:PROJ:2026060116");
        assert_eq!(a, b);
        assert!(a.starts_with("cctui-worker-"));
        assert!(a.len() <= 63);
        assert!(a.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
        assert_ne!(a, worker_name("triage:PROJ:2026060117"));
    }

    #[test]
    fn job_name_derives_from_dedup_key_so_session_id_can_be_fresh() {
        let mut s1 = spec("11111111-1111-4111-8111-111111111111", json!({}));
        s1.dedup_key = Some("triage-PROJ-202606231511".to_owned());
        let mut s2 = spec("22222222-2222-4222-8222-222222222222", json!({}));
        s2.dedup_key = Some("triage-PROJ-202606231511".to_owned());
        assert_eq!(
            worker_name(dedup_source(&s1)),
            worker_name(dedup_source(&s2)),
            "same dedup key => same Job despite distinct session ids",
        );
        let s3 = spec("33333333-3333-4333-8333-333333333333", json!({}));
        assert_eq!(dedup_source(&s3), "33333333-3333-4333-8333-333333333333");
        assert_ne!(worker_name(dedup_source(&s1)), worker_name(dedup_source(&s3)),);
    }

    #[test]
    fn label_safe_sanitizes_separators() {
        assert_eq!(label_safe("triage:PROJ:2026"), "triage-PROJ-2026");
        assert_eq!(label_safe(":::"), "session");
        assert_eq!(label_safe(&"x".repeat(100)).len(), 63);
    }

    #[test]
    fn resolve_profile_name_prefers_wire_then_payload_then_default() {
        let mut s = spec("sess", json!({ "profile": "from-payload" }));
        s.profile = Some("from-wire".to_owned());
        assert_eq!(Spawner::resolve_profile_name(&s, "def").as_deref(), Some("from-wire"));

        let s = spec("sess", json!({ "profile": "from-payload" }));
        assert_eq!(Spawner::resolve_profile_name(&s, "def").as_deref(), Some("from-payload"));

        let s = spec("sess", json!({}));
        assert_eq!(Spawner::resolve_profile_name(&s, "def").as_deref(), Some("def"));

        let s = spec("sess", json!({}));
        assert_eq!(Spawner::resolve_profile_name(&s, "   "), None);
    }

    #[test]
    fn lean_profile_instantiates_worker_env_and_stamps_contract() {
        let payload = json!({
            "flow": "review",
            "name": "Review #5697",
            "profile": "lean",
            "cctui_machine_key": "SECRET"
        });
        let s = spec("sess-123", payload);
        let v = build("lean", &lean_profile(), &s);

        assert_eq!(env_value(&v, "SESSION_ID").as_deref(), Some("sess-123"));
        assert_eq!(env_value(&v, "TASK_ID").as_deref(), Some("sess-123"));
        assert_eq!(env_value(&v, "TASK_NAME").as_deref(), Some("Review #5697"));
        assert_eq!(env_value(&v, "CCTUI_MACHINE_KEY").as_deref(), Some(PLACEHOLDER_MACHINE_KEY));
        assert_eq!(
            env_value(&v, "CCTUI_DISPATCH_ID").as_deref(),
            Some(TEST_DISPATCH_ID.to_string().as_str())
        );
        assert_eq!(env_value(&v, "REPLY_URL").as_deref(), Some("https://cb"));
        assert_eq!(env_value(&v, "LOG_LEVEL").as_deref(), Some("info"));
        assert_eq!(
            env_value(&v, "CCTUI_URL").as_deref(),
            Some("http://cctui.example.svc.cluster.local:8700")
        );

        let tp = env_value(&v, "TASK_PAYLOAD_JSON").unwrap();
        assert!(!tp.contains("SECRET"), "machine key leaked into payload: {tp}");
        assert!(!tp.contains("\"profile\""), "profile key leaked into payload: {tp}");
        assert!(tp.contains("review"));

        assert_eq!(v.pointer("/spec/template/spec/restartPolicy"), Some(&json!("Never")));
        assert_eq!(
            v.pointer("/spec/template/spec/automountServiceAccountToken"),
            Some(&json!(false)),
            "the agent container must never see the pod's service-account token"
        );
        assert_eq!(
            v.pointer("/spec/template/spec/enableServiceLinks"),
            Some(&json!(false)),
            "the worker must not get service-link env for the namespace's Services"
        );
        assert_eq!(
            v.pointer("/spec/template/spec/serviceAccountName"),
            Some(&json!("worker-lean"))
        );
        let containers = v.pointer("/spec/template/spec/containers").unwrap().as_array().unwrap();
        assert_eq!(containers.len(), 1, "lean profile => only the worker container");
        assert_eq!(containers[0]["name"], json!("worker"));
        assert_eq!(containers[0]["image"], json!("example.com/worker:latest"));

        assert_eq!(
            v.pointer("/spec/template/metadata/labels/cctui.dev~1worker-profile"),
            Some(&json!("lean"))
        );
        assert_eq!(
            v.pointer("/spec/template/metadata/annotations/cctui.dev~1worker-container"),
            Some(&json!("worker"))
        );
        assert_eq!(
            v.pointer("/spec/template/metadata/annotations/cctui.dev~1session-id"),
            Some(&json!("sess-123"))
        );
        assert!(
            v.pointer("/spec/template/metadata/annotations/cctui.dev~1gpg-signing").is_none(),
            "gpg annotation only when profile opts in"
        );
        assert!(
            v.pointer("/spec/template/metadata/annotations/cctui.dev~1guard-identity").is_none(),
            "no identity => no guard-identity annotation"
        );

        assert_eq!(
            v.pointer("/metadata/labels/cctui.dev~1origin"),
            Some(&json!("cctui-kube-dispatcher"))
        );
        assert_eq!(v.pointer("/spec/backoffLimit"), Some(&json!(0)));
        assert_eq!(v.pointer("/spec/ttlSecondsAfterFinished"), Some(&json!(3600)));
        assert_eq!(v.pointer("/spec/activeDeadlineSeconds"), Some(&json!(1800)));
    }

    #[test]
    fn tolerations_reach_the_job_and_profile_changes_rebuild_queued_jobs() {
        let profile: WorkerProfileSpec = serde_json::from_value(json!({
            "image": "example.com/worker:latest",
            "tolerations": [{
                "key": "dedicated", "operator": "Equal", "value": "cctui-worker",
                "effect": "NoSchedule"
            }, {
                "key": "node.kubernetes.io/unreachable", "operator": "Exists",
                "effect": "NoExecute", "tolerationSeconds": 30
            }]
        }))
        .unwrap();
        let s = spec("sess-tainted", json!({}));
        let rendered = build("tainted", &profile, &s);
        assert_eq!(
            rendered.pointer("/spec/template/spec/tolerations"),
            Some(&json!([{
                "key": "dedicated", "operator": "Equal", "value": "cctui-worker",
                "effect": "NoSchedule"
            }, {
                "key": "node.kubernetes.io/unreachable", "operator": "Exists",
                "effect": "NoExecute", "tolerationSeconds": 30
            }]))
        );
        let job = queued_job("tainted", &profile, &s);
        let mut changed = profile;
        changed.tolerations = None;
        assert!(drift_of(&job, &changed).unwrap().contains("tolerations"));
        let rebuilt = Spawner::rebuild_job(&job, &changed).unwrap();
        assert!(drift_of(&rebuilt, &changed).is_none());
        assert!(rebuilt.spec.unwrap().template.spec.unwrap().tolerations.is_none());
    }

    #[test]
    fn a_profile_without_pod_settings_renders_the_golden_job() {
        let s = spec("sess-golden", json!({}));
        let v = build("lean", &lean_profile(), &s);
        let labels = json!({
            "cctui.dev/origin": "cctui-kube-dispatcher",
            "cctui.dev/session-id": "sess-golden",
            "cctui.dev/worker-profile": "lean"
        });
        let golden = json!({
            "apiVersion": "batch/v1",
            "kind": "Job",
            "metadata": {
                "name": worker_name("sess-golden"),
                "labels": labels,
                "annotations": {
                    "cctui.dev/session-id": "sess-golden",
                    "cctui.dev/dispatch-id": TEST_DISPATCH_ID.to_string()
                }
            },
            "spec": {
                "backoffLimit": 0,
                "ttlSecondsAfterFinished": 3600,
                "activeDeadlineSeconds": 1800,
                "template": {
                    "metadata": {
                        "labels": labels,
                        "annotations": {
                            "cctui.dev/session-id": "sess-golden",
                            "cctui.dev/worker-container": "worker",
                            "cctui.dev/dispatch-id": TEST_DISPATCH_ID.to_string(),
                            "cctui.dev/server-url": "http://cctui.example.svc.cluster.local:8700"
                        }
                    },
                    "spec": {
                        "restartPolicy": "Never",
                        "automountServiceAccountToken": false,
                        "enableServiceLinks": false,
                        "serviceAccountName": "worker-lean",
                        "containers": [{
                            "name": "worker",
                            "image": "example.com/worker:latest",
                            "env": [
                                { "name": "TASK_ID", "value": "sess-golden" },
                                { "name": "LOG_LEVEL", "value": "info" },
                                { "name": "SESSION_ID", "value": "sess-golden" },
                                { "name": "TASK_PAYLOAD_JSON", "value": "{}" },
                                {
                                    "name": "CCTUI_URL",
                                    "value": "http://cctui.example.svc.cluster.local:8700"
                                },
                                { "name": "REPLY_URL", "value": "https://cb" },
                                { "name": "CCTUI_MACHINE_KEY", "value": PLACEHOLDER_MACHINE_KEY },
                                {
                                    "name": "CCTUI_DISPATCH_ID",
                                    "value": TEST_DISPATCH_ID.to_string()
                                }
                            ]
                        }]
                    }
                }
            }
        });
        assert_eq!(v, golden);

        let mut empty = lean_profile();
        empty.pod = Some(WorkerPodSpec::default());
        assert_eq!(
            serde_json::to_string(&build("lean", &empty, &s)).unwrap(),
            serde_json::to_string(&v).unwrap(),
            "an empty spec.pod renders byte-identically"
        );
    }

    #[test]
    fn pod_settings_reach_the_job_and_its_pod_template_and_survive_a_rebuild() {
        let s = spec("sess-pod", json!({}));
        let plain = build("full", &full_profile(), &s);
        let mut profile = full_profile();
        profile.pod = Some(
            serde_json::from_value(json!({
                "labels": { "team": "platform" },
                "annotations": { "policy.example.dev/owner": "platform" },
                "priorityClassName": "cctui-workers"
            }))
            .unwrap(),
        );
        profile.affinity = Some(
            serde_json::from_value(json!({
                "podAntiAffinity": { "preferredDuringSchedulingIgnoredDuringExecution": [{
                    "weight": 50,
                    "podAffinityTerm": { "topologyKey": "kubernetes.io/hostname" }
                }] }
            }))
            .unwrap(),
        );
        let mut v = build("full", &profile, &s);

        let queued = queued_job("full", &full_profile(), &s);
        assert!(drift_of(&queued, &profile).is_some(), "new pod settings strand a queued Job");
        let rebuilt = Spawner::rebuild_job(&queued, &profile).unwrap();
        assert!(drift_of(&rebuilt, &profile).is_none());
        let rebuilt = serde_json::to_value(&rebuilt).unwrap();

        for rendered in [&v, &rebuilt] {
            for meta in ["/metadata", "/spec/template/metadata"] {
                let at = |key: &str| rendered.pointer(&format!("{meta}/{key}")).cloned();
                assert_eq!(at("labels/team"), Some(json!("platform")), "{meta}");
                assert_eq!(at("labels/cctui.dev~1worker-profile"), Some(json!("full")), "{meta}");
                assert_eq!(
                    at("annotations/policy.example.dev~1owner"),
                    Some(json!("platform")),
                    "{meta}"
                );
                assert_eq!(
                    at("annotations/cctui.dev~1session-id"),
                    Some(json!("sess-pod")),
                    "{meta}"
                );
            }
            assert_eq!(
                rendered.pointer("/spec/template/spec/priorityClassName"),
                Some(&json!("cctui-workers"))
            );
            assert_eq!(
                rendered.pointer(
                    "/spec/template/spec/affinity/podAntiAffinity/\
                     preferredDuringSchedulingIgnoredDuringExecution/0/weight"
                ),
                Some(&json!(50))
            );
        }

        for path in ["/metadata", "/spec/template/metadata"] {
            let meta = v.pointer_mut(path).unwrap();
            meta["labels"].as_object_mut().unwrap().remove("team");
            meta["annotations"].as_object_mut().unwrap().remove("policy.example.dev/owner");
        }
        let pod_spec = v.pointer_mut("/spec/template/spec").and_then(Value::as_object_mut).unwrap();
        pod_spec.remove("priorityClassName");
        pod_spec.remove("affinity");
        assert_eq!(v, plain, "spec.pod and affinity add nothing else to the Job");
    }

    #[test]
    fn reserved_pod_labels_and_annotations_fail_the_dispatch() {
        let s = spec("sess-reserved", json!({}));
        for settings in [
            json!({ "labels": { "cctui.dev/session-id": "x" } }),
            json!({ "labels": { "job-name": "x" } }),
            json!({ "annotations": { "cctui.dev/dispatch-id": "other" } }),
        ] {
            let mut profile = lean_profile();
            profile.pod = Some(serde_json::from_value(settings).unwrap());
            let err = Spawner::build_job(
                "http://cctui:8700",
                "lean",
                &profile,
                &s,
                job_id("w"),
                3600,
                false,
            )
            .unwrap_err();
            assert!(err.to_string().contains("spec.pod"), "{err}");
        }
    }

    #[test]
    fn full_profile_passes_through_stack_and_stamps_gpg_and_identity() {
        let payload = json!({ "flow": "review", "identity": "zephyr" });
        let s = spec("sess-full", payload);
        let v = build("full-stack", &full_profile(), &s);

        let containers = v.pointer("/spec/template/spec/containers").unwrap().as_array().unwrap();
        assert_eq!(containers.len(), 3, "worker + two passthrough containers");
        assert_eq!(containers[0]["name"], json!("agent"), "worker container name from profile");
        assert_eq!(containers[0]["command"], json!(["/entrypoint"]));
        assert_eq!(containers[0]["args"], json!(["--serve"]));
        assert_eq!(
            containers[0]["envFrom"],
            json!([{ "configMapRef": { "name": "worker-config" } }])
        );
        assert_eq!(
            containers[0]["volumeMounts"],
            json!([
                { "name": "logs", "mountPath": "/var/log/worker" },
                { "name": "shim", "mountPath": "/usr/local/bin/shim.sh", "subPath": "shim.sh" }
            ])
        );
        assert_eq!(containers[1]["name"], json!("db"));
        assert_eq!(containers[2]["name"], json!("auth-idp"));

        let inits = v.pointer("/spec/template/spec/initContainers").unwrap().as_array().unwrap();
        assert_eq!(inits.len(), 2, "both init containers passed through");
        assert_eq!(inits[0]["name"], json!("migrate"));
        assert_eq!(inits[1]["name"], json!("seed"));

        let volumes = v.pointer("/spec/template/spec/volumes").unwrap().as_array().unwrap();
        assert_eq!(volumes.len(), 2);
        assert_eq!(v.pointer("/spec/template/spec/runtimeClassName"), Some(&json!("gvisor")));
        assert_eq!(
            v.pointer("/spec/template/spec/serviceAccountName"),
            Some(&json!("worker-full"))
        );
        assert_eq!(
            v.pointer("/spec/template/spec/imagePullSecrets/0/name"),
            Some(&json!("registry-pull"))
        );
        assert_eq!(
            v.pointer("/spec/template/spec/nodeSelector/kubernetes.io~1arch"),
            Some(&json!("amd64"))
        );

        assert_eq!(
            v.pointer("/spec/template/metadata/labels/cctui.dev~1worker-profile"),
            Some(&json!("full-stack"))
        );
        assert_eq!(
            v.pointer("/spec/template/metadata/annotations/cctui.dev~1worker-container"),
            Some(&json!("agent"))
        );
        assert_eq!(
            v.pointer("/spec/template/metadata/annotations/cctui.dev~1gpg-signing"),
            Some(&json!("true"))
        );
        assert_eq!(
            v.pointer("/spec/template/metadata/annotations/cctui.dev~1guard-identity"),
            Some(&json!("zephyr")),
            "identity goes on the pod annotation, not container env"
        );
        assert_eq!(
            v.pointer("/spec/template/metadata/annotations/example.dev~1role"),
            Some(&json!("worker")),
            "profile podAnnotations land on the pod template"
        );
        assert_eq!(
            v.pointer("/spec/template/metadata/annotations/cctui.dev~1session-id"),
            Some(&json!("sess-full")),
            "dispatcher session annotation wins over a colliding profile podAnnotation"
        );
        assert!(
            !worker_env(&v).iter().any(|e| e["name"] == "GUARD_PROXY_IDENTITY"),
            "identity must never land on worker env"
        );
    }

    #[test]
    fn payload_env_is_registered_with_the_server_not_rendered_on_the_job() {
        let payload = json!({
            "flow": "pr-review",
            "cctui_machine_key": "k",
            "env": {
                "CONTEXT_PACK_URL": "https://github.com/acme/pack",
                "FEATURE_FLAG": "on"
            }
        });
        let s = spec("sess-9", payload);
        let v = build("lean", &lean_profile(), &s);
        assert!(env_value(&v, "CONTEXT_PACK_URL").is_none());
        assert!(env_value(&v, "FEATURE_FLAG").is_none());
        let reg = registration(&s).unwrap();
        assert_eq!(
            reg.env.get("CONTEXT_PACK_URL").map(String::as_str),
            Some("https://github.com/acme/pack")
        );
        assert_eq!(reg.env.get("FEATURE_FLAG").map(String::as_str), Some("on"));
        let tp = env_value(&v, "TASK_PAYLOAD_JSON").unwrap();
        assert!(!tp.contains("CONTEXT_PACK_URL"), "env lifted out of payload: {tp}");
        assert!(tp.contains("pr-review"));
    }

    #[test]
    fn the_dispatch_traceparent_reaches_the_worker_payload() {
        let traceparent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let mut s = spec("sess-trace", json!({ "flow": "review" }));
        s.traceparent = Some(traceparent.to_owned());
        let v = build("lean", &lean_profile(), &s);
        let tp: Value = serde_json::from_str(&env_value(&v, "TASK_PAYLOAD_JSON").unwrap()).unwrap();
        assert_eq!(tp["traceparent"], json!(traceparent));
        assert_eq!(tp["flow"], json!("review"));

        let untraced = build("lean", &lean_profile(), &spec("sess-plain", json!({})));
        let tp: Value =
            serde_json::from_str(&env_value(&untraced, "TASK_PAYLOAD_JSON").unwrap()).unwrap();
        assert!(tp.get("traceparent").is_none(), "{tp}");
    }

    #[test]
    fn secret_ref_env_values_are_rejected() {
        for reference in ["vault:secret/data/ci#gh", "bao:secret/data/ci#gh", "k8s:s#k"] {
            let payload = json!({ "env": { "TOKEN": reference } });
            let s = spec("sess-x", payload);
            let name = worker_name("sess-x");
            let err = Spawner::build_job(
                "http://cctui:8700",
                "lean",
                &lean_profile(),
                &s,
                job_id(&name),
                3600,
                false,
            )
            .expect_err("secret-ref env must be rejected");
            let msg = err.to_string();
            assert!(msg.contains("secret-ref"), "unexpected error: {msg}");
        }
    }

    #[test]
    fn a_name_that_starts_like_a_secret_ref_still_makes_an_admissible_pod() {
        for name in ["k8s: upgrade the nodes", "vault: rotate keys", "bao: x", "aws-sm: y"] {
            let v = build("lean", &lean_profile(), &spec("sess-name", json!({ "name": name })));
            for value in worker_env(&v).iter().filter_map(|e| e["value"].as_str()) {
                assert_eq!(secret_ref_prefix(value), None, "{value:?} would be refused");
            }
            assert_eq!(env_value(&v, "TASK_NAME").as_deref().map(str::trim), Some(name));
            let payload = env_value(&v, "TASK_PAYLOAD_JSON").unwrap();
            let payload: Value = serde_json::from_str(&payload).unwrap();
            assert_eq!(payload["name"], json!(name), "the payload keeps the name as given");
        }
        let plain = build("lean", &lean_profile(), &spec("s", json!({ "name": "Review #7" })));
        assert_eq!(env_value(&plain, "TASK_NAME").as_deref(), Some("Review #7"));
    }

    #[test]
    fn no_timeout_uses_default_deadline() {
        let mut s = spec("sess-none", json!({}));
        s.timeout_minutes = None;
        let v = build("lean", &lean_profile(), &s);
        assert_eq!(v.pointer("/spec/activeDeadlineSeconds"), Some(&json!(3600)));
    }

    #[test]
    fn per_dispatch_timeout_overrides_default_deadline() {
        let s = spec("sess-30", json!({}));
        let name = worker_name("sess-30");
        let job = Spawner::build_job(
            "http://cctui:8700",
            "lean",
            &lean_profile(),
            &s,
            job_id(&name),
            7200,
            false,
        )
        .unwrap();
        let v = serde_json::to_value(&job).unwrap();
        assert_eq!(v.pointer("/spec/activeDeadlineSeconds"), Some(&json!(1800)));
    }

    #[test]
    fn suspend_flag_lands_on_job_spec_and_profile_label_on_job_metadata() {
        let s = spec("sess-q", json!({}));
        let name = worker_name("sess-q");
        let job = Spawner::build_job(
            "http://cctui:8700",
            "lean",
            &lean_profile(),
            &s,
            job_id(&name),
            3600,
            true,
        )
        .unwrap();
        let v = serde_json::to_value(&job).unwrap();
        assert_eq!(v.pointer("/spec/suspend"), Some(&json!(true)));
        assert_eq!(v.pointer("/metadata/labels/cctui.dev~1worker-profile"), Some(&json!("lean")));
        assert!(Spawner::job_suspended(&job));

        let unsuspended = build("lean", &lean_profile(), &s);
        assert!(
            unsuspended.pointer("/spec/suspend").is_none(),
            "no cap pressure => suspend absent so the Job starts immediately"
        );
    }

    /// A queued Job as the cluster hands it back: the dispatcher's own manifest
    /// plus the metadata the Job controller and kubectl stamp on top.
    fn queued_job(profile_name: &str, profile: &WorkerProfileSpec, s: &WireDispatchSpec) -> Job {
        let name = worker_name(&s.session_id);
        let job = Spawner::build_job(
            "http://cctui:8700",
            profile_name,
            profile,
            s,
            job_id(&name),
            3600,
            true,
        )
        .unwrap();
        let mut v = serde_json::to_value(&job).unwrap();
        v["metadata"]["labels"]["batch.kubernetes.io/controller-uid"] = json!("uid-1");
        v["metadata"]["annotations"]["kubectl.kubernetes.io/last-applied-configuration"] =
            json!("{}");
        v["spec"]["template"]["metadata"]["labels"]["batch.kubernetes.io/job-name"] = json!(name);
        serde_json::from_value(v).unwrap()
    }

    fn drift_of(job: &Job, profile: &WorkerProfileSpec) -> Option<String> {
        template_drift(&job.spec.as_ref().unwrap().template, profile)
    }

    #[test]
    fn profile_image_bump_recreates_the_queued_job_as_the_same_dispatch() {
        let s = spec("sess-drift", json!({ "name": "triage", "env": { "EXTRA": "x" } }));
        let old = queued_job("lean", &lean_profile(), &s);
        let mut bumped = lean_profile();
        bumped.image = "example.com/worker:0.8.14".to_owned();

        let drift = drift_of(&old, &bumped).expect("an image bump strands the immutable template");
        assert!(drift.contains("0.8.14"), "{drift}");
        assert!(Spawner::job_never_ran(&old));

        let new = Spawner::rebuild_job(&old, &bumped).unwrap();
        assert!(drift_of(&new, &bumped).is_none(), "the rebuilt Job conforms to the new profile");

        let v = serde_json::to_value(&new).unwrap();
        assert_eq!(new.metadata.name, old.metadata.name);
        assert_eq!(
            v.pointer("/spec/template/spec/containers/0/image"),
            Some(&json!("example.com/worker:0.8.14"))
        );
        assert_eq!(v.pointer("/spec/suspend"), Some(&json!(true)));
        assert_eq!(v.pointer("/spec/activeDeadlineSeconds"), Some(&json!(1800)));
        for p in [
            "/metadata/labels/cctui.dev~1session-id",
            "/metadata/annotations/cctui.dev~1session-id",
            "/spec/template/metadata/labels/cctui.dev~1session-id",
            "/spec/template/metadata/annotations/cctui.dev~1session-id",
        ] {
            assert_eq!(v.pointer(p), Some(&json!("sess-drift")), "{p} identifies the dispatch");
        }
        assert_eq!(
            v.pointer("/metadata/labels/cctui.dev~1origin"),
            Some(&json!("cctui-kube-dispatcher"))
        );
        assert_eq!(v.pointer("/metadata/labels/cctui.dev~1worker-profile"), Some(&json!("lean")));
        assert_eq!(env_value(&v, "SESSION_ID").as_deref(), Some("sess-drift"));
        assert_eq!(env_value(&v, "TASK_NAME").as_deref(), Some("triage"));
        assert_eq!(env_value(&v, "REPLY_URL").as_deref(), Some("https://cb"));
        let id = TEST_DISPATCH_ID.to_string();
        assert_eq!(env_value(&v, "CCTUI_DISPATCH_ID").as_deref(), Some(id.as_str()));
        assert_eq!(env_value(&v, "CCTUI_MACHINE_KEY").as_deref(), Some(PLACEHOLDER_MACHINE_KEY));
        for p in [
            "/metadata/annotations/cctui.dev~1dispatch-id",
            "/spec/template/metadata/annotations/cctui.dev~1dispatch-id",
        ] {
            assert_eq!(v.pointer(p), Some(&json!(id)), "{p}: the rebuilt Job keeps its dispatch");
        }
        assert_eq!(
            v.pointer("/spec/template/metadata/annotations/cctui.dev~1server-url"),
            Some(&json!("http://cctui:8700"))
        );
        assert!(env_value(&v, "EXTRA").is_none());
        assert_eq!(env_value(&v, "CCTUI_URL").as_deref(), Some("http://cctui:8700"));
        assert!(env_value(&v, "TASK_PAYLOAD_JSON").is_some());

        for p in [
            "/metadata/labels/batch.kubernetes.io~1controller-uid",
            "/metadata/annotations/kubectl.kubernetes.io~1last-applied-configuration",
            "/spec/template/metadata/labels/batch.kubernetes.io~1job-name",
        ] {
            assert!(v.pointer(p).is_none(), "cluster-owned {p} must not be recreated");
        }
    }

    #[test]
    fn a_job_whose_pod_ran_is_never_recreated() {
        let s = spec("sess-ran", json!({}));
        let mut job = queued_job("lean", &lean_profile(), &s);
        let mut bumped = lean_profile();
        bumped.image = "example.com/worker:0.8.14".to_owned();
        assert!(drift_of(&job, &bumped).is_some());

        for status in [
            json!({ "active": 1 }),
            json!({ "succeeded": 1 }),
            json!({ "failed": 1 }),
            json!({ "ready": 1 }),
            json!({ "uncountedTerminatedPods": { "succeeded": ["pod-1"] } }),
            json!({ "uncountedTerminatedPods": { "failed": ["pod-1"] } }),
        ] {
            job.status = Some(serde_json::from_value(status.clone()).unwrap());
            assert!(!Spawner::job_never_ran(&job), "{status} means a pod ran; leave the Job alone");
        }

        job.status =
            Some(serde_json::from_value(json!({ "startTime": "2026-09-07T00:00:00Z" })).unwrap());
        assert!(
            Spawner::job_never_ran(&job),
            "a resumed job carries a startTime the moment it unsuspends, pod or no pod"
        );
    }

    #[test]
    fn a_drifted_job_that_owns_a_pod_is_not_reported_as_stranded() {
        // Regression: every reconcile tick warned "stranded" for a healthy job
        // that simply owned a pod, ~4/min per job, burying real strandings.
        assert_eq!(drift_disposition(true, false, true), Disposition::Recreate);
        assert_eq!(drift_disposition(true, false, false), Disposition::Recreate);
        for suspended in [true, false] {
            assert_eq!(
                drift_disposition(false, true, suspended),
                Disposition::LeaveAlone,
                "a running pod means the Job finishes on its old template"
            );
            assert_eq!(drift_disposition(true, true, suspended), Disposition::LeaveAlone);
        }
        assert_eq!(drift_disposition(false, false, true), Disposition::LeaveAlone);
        assert_eq!(
            drift_disposition(false, false, false),
            Disposition::Stranded,
            "resumed, no pod, recorded as having run — the only case needing a human"
        );
    }

    #[test]
    fn a_conforming_queued_job_has_no_drift() {
        let s = spec("sess-ok", json!({}));
        for profile in [lean_profile(), full_profile()] {
            let job = queued_job("p", &profile, &s);
            assert!(drift_of(&job, &profile).is_none(), "a freshly built Job conforms");
        }
    }

    #[test]
    fn every_template_conformance_field_strands_and_is_repaired_by_a_rebuild() {
        let s = spec("sess-fields", json!({}));
        let job = queued_job("full", &full_profile(), &s);
        let mutations: [Mutation; 11] = [
            ("serviceAccountName", |p| p.service_account_name = Some("other".to_owned())),
            ("workerContainer", |p| p.worker_container = Some("other".to_owned())),
            ("image", |p| p.image = "example.com/worker:next".to_owned()),
            ("command", |p| p.command = Some(vec!["/other".to_owned()])),
            ("args", |p| p.args = None),
            ("nodeSelector", |p| p.node_selector = None),
            ("runtimeClassName", |p| p.runtime_class_name = None),
            ("envFrom", |p| p.env_from = None),
            ("posture", |p| p.posture = Some(Posture::Nonroot)),
            ("affinity", |p| p.affinity = Some(Affinity::default())),
            ("priorityClassName", |p| {
                p.pod = Some(WorkerPodSpec {
                    priority_class_name: Some("high".to_owned()),
                    ..WorkerPodSpec::default()
                });
            }),
        ];
        for (field, mutate) in mutations {
            let mut profile = full_profile();
            mutate(&mut profile);
            assert!(drift_of(&job, &profile).is_some(), "changing {field} strands the queued Job");
            let rebuilt = Spawner::rebuild_job(&job, &profile).unwrap();
            assert!(drift_of(&rebuilt, &profile).is_none(), "the rebuild repairs {field}");
            assert_eq!(
                serde_json::to_value(&rebuilt)
                    .unwrap()
                    .pointer("/metadata/annotations/cctui.dev~1session-id"),
                Some(&json!("sess-fields"))
            );
        }
    }

    #[test]
    fn a_queued_job_with_service_links_drifts_and_is_rebuilt_without_them() {
        let s = spec("sess-links", json!({}));
        let profile = lean_profile();
        let mut job = queued_job("lean", &profile, &s);
        job.spec.as_mut().unwrap().template.spec.as_mut().unwrap().enable_service_links = None;
        assert!(drift_of(&job, &profile).is_some());
        let rebuilt = Spawner::rebuild_job(&job, &profile).unwrap();
        assert!(drift_of(&rebuilt, &profile).is_none());
        assert_eq!(rebuilt.spec.unwrap().template.spec.unwrap().enable_service_links, Some(false));
    }

    #[test]
    fn a_queued_job_still_mounting_the_sa_token_drifts_and_is_rebuilt_without_it() {
        let s = spec("sess-sa", json!({}));
        let profile = lean_profile();
        let mut job = queued_job("lean", &profile, &s);
        job.spec
            .as_mut()
            .unwrap()
            .template
            .spec
            .as_mut()
            .unwrap()
            .automount_service_account_token = None;
        assert!(
            drift_of(&job, &profile).is_some(),
            "a template that lets the kubelet mount the SA token strands the queued Job"
        );
        let rebuilt = Spawner::rebuild_job(&job, &profile).unwrap();
        assert!(drift_of(&rebuilt, &profile).is_none());
        assert_eq!(
            rebuilt.spec.unwrap().template.spec.unwrap().automount_service_account_token,
            Some(false)
        );
    }

    #[test]
    fn profile_max_inflight_deserializes() {
        let with_cap: WorkerProfileSpec = serde_json::from_value(json!({
            "image": "example.com/worker:latest",
            "maxInflight": 2
        }))
        .unwrap();
        assert_eq!(with_cap.max_inflight, Some(2));
        assert_eq!(lean_profile().max_inflight, None);
    }

    #[test]
    fn default_deadline_env_parsing() {
        assert_eq!(Spawner::default_deadline_secs(None), 3600);
        assert_eq!(Spawner::default_deadline_secs(Some("30")), 1800);
        assert_eq!(Spawner::default_deadline_secs(Some(" 120 ")), 7200);
        assert_eq!(Spawner::default_deadline_secs(Some("nope")), 3600);
        assert_eq!(Spawner::default_deadline_secs(Some("0")), 3600);
    }

    #[test]
    fn dispatcher_never_injects_privilege_escalation() {
        let v = build("full-stack", &full_profile(), &spec("sess-priv", json!({})));
        let raw = serde_json::to_string(&v).unwrap();
        assert!(!raw.contains("\"privileged\":true"), "no privileged container: {raw}");
        assert!(!raw.contains("\"hostNetwork\":true"), "no host network: {raw}");
        assert!(!raw.contains("\"hostPID\":true"), "no host PID namespace: {raw}");
        assert!(!raw.contains("\"hostIPC\":true"), "no host IPC namespace: {raw}");
        assert!(
            v.pointer("/spec/template/spec/hostNetwork").is_none(),
            "dispatcher stamps no hostNetwork field; the admission webhook owns the sandbox",
        );
        assert!(
            v.pointer("/spec/template/spec/securityContext").is_none()
                && v.pointer("/spec/template/spec/containers/0/securityContext").is_none(),
            "dispatcher adds no securityContext; the admission webhook injects it",
        );
    }

    #[test]
    fn secret_valuefrom_env_is_referenced_not_materialized() {
        let profile: WorkerProfileSpec = serde_json::from_value(json!({
            "image": "example.com/worker:latest",
            "serviceAccountName": "worker-lean",
            "env": [
                { "name": "GH_TOKEN", "valueFrom": {
                    "secretKeyRef": { "name": "gh", "key": "token" } } }
            ]
        }))
        .unwrap();
        let v = build("lean", &profile, &spec("sess-ref", json!({})));
        let gh = worker_env(&v).into_iter().find(|e| e["name"] == "GH_TOKEN").unwrap();
        assert_eq!(
            gh.pointer("/valueFrom/secretKeyRef/name"),
            Some(&json!("gh")),
            "secret stays a reference, never a literal value",
        );
        assert!(gh.get("value").is_none(), "a referenced secret must not gain a literal value");
    }

    #[test]
    fn profile_readonly_mounts_and_ca_env_pass_through_to_worker() {
        let profile: WorkerProfileSpec = serde_json::from_value(json!({
            "image": "example.com/worker:latest",
            "serviceAccountName": "worker-lean",
            "env": [
                { "name": "NODE_EXTRA_CA_CERTS", "value": "/etc/cctui/ca/ca.crt" }
            ],
            "volumeMounts": [
                { "name": "ca", "mountPath": "/etc/cctui/ca", "readOnly": true }
            ]
        }))
        .unwrap();
        let v = build("lean", &profile, &spec("sess-ca", json!({})));
        assert_eq!(env_value(&v, "NODE_EXTRA_CA_CERTS").as_deref(), Some("/etc/cctui/ca/ca.crt"),);
        let mounts =
            v.pointer("/spec/template/spec/containers/0/volumeMounts").unwrap().as_array().unwrap();
        let ca = mounts.iter().find(|m| m["name"] == "ca").unwrap();
        assert_eq!(ca["readOnly"], json!(true), "the CA mount is read-only");
        assert_eq!(ca["mountPath"], json!("/etc/cctui/ca"));
    }

    #[test]
    fn profile_preflight_becomes_worker_env_and_survives_a_rebuild() {
        let mut profile: WorkerProfileSpec = serde_json::from_value(json!({
            "image": "example.com/worker:latest",
            "env": [{ "name": "CCTUI_PREFLIGHT_MODE", "value": "off" }],
            "preflight": { "mode": "warn", "deny": ["postgres.db.svc:5432", "10.42.0.0/16"] }
        }))
        .unwrap();
        let s = spec("sess-preflight", json!({}));
        let v = build("lean", &profile, &s);
        assert_eq!(env_value(&v, "CCTUI_PREFLIGHT_MODE").as_deref(), Some("warn"));
        assert_eq!(
            env_value(&v, "CCTUI_PREFLIGHT_DENY").as_deref(),
            Some("postgres.db.svc:5432,10.42.0.0/16")
        );
        let names =
            worker_env(&v).into_iter().filter(|e| e["name"] == "CCTUI_PREFLIGHT_MODE").count();
        assert_eq!(names, 1, "spec.preflight replaces the profile env entry");

        let old = queued_job("lean", &profile, &s);
        profile.preflight.as_mut().unwrap().mode = Some("enforce".to_owned());
        let v = serde_json::to_value(Spawner::rebuild_job(&old, &profile).unwrap()).unwrap();
        assert_eq!(
            env_value(&v, "CCTUI_PREFLIGHT_MODE").as_deref(),
            Some("enforce"),
            "the current profile wins over the queued Job's env"
        );

        let v = build("lean", &lean_profile(), &s);
        assert!(env_value(&v, "CCTUI_PREFLIGHT_MODE").is_none());
        assert!(env_value(&v, "CCTUI_PREFLIGHT_DENY").is_none());
    }

    #[test]
    fn a_rebuild_takes_all_but_the_per_run_env_from_the_current_profile() {
        let queued_under: WorkerProfileSpec = serde_json::from_value(json!({
            "image": "example.com/worker:1",
            "env": [
                { "name": "API_URL", "value": "https://old.example.com" },
                { "name": "DROPPED", "value": "1" }
            ],
            "preflight": { "mode": "off" }
        }))
        .unwrap();
        let current: WorkerProfileSpec = serde_json::from_value(json!({
            "image": "example.com/worker:2",
            "env": [{ "name": "API_URL", "value": "https://new.example.com" }]
        }))
        .unwrap();
        let s = spec("sess-edit", json!({ "name": "triage", "flow": "review" }));
        let old = queued_job("lean", &queued_under, &s);
        let v = serde_json::to_value(Spawner::rebuild_job(&old, &current).unwrap()).unwrap();

        assert_eq!(env_value(&v, "API_URL").as_deref(), Some("https://new.example.com"));
        assert_eq!(env_value(&v, "DROPPED"), None);
        assert_eq!(env_value(&v, "CCTUI_PREFLIGHT_MODE"), None, "unset enforces again");

        let old = serde_json::to_value(&old).unwrap();
        for name in PER_RUN_ENV {
            let sent = env_value(&old, name);
            assert!(sent.is_some(), "{name} is set by a dispatch");
            assert_eq!(env_value(&v, name), sent, "{name} survives the rebuild");
        }
        let profile_env = ["API_URL", "DROPPED", "CCTUI_PREFLIGHT_MODE"];
        for entry in worker_env(&old) {
            let name = entry["name"].as_str().unwrap();
            assert!(PER_RUN_ENV.contains(&name) || profile_env.contains(&name), "{name}");
        }
    }

    #[test]
    fn override_env_replaces_a_profile_valuefrom_with_a_literal() {
        let profile: WorkerProfileSpec = serde_json::from_value(json!({
            "image": "example.com/worker:latest",
            "env": [
                { "name": "SESSION_ID", "valueFrom": {
                    "fieldRef": { "fieldPath": "metadata.name" } } }
            ]
        }))
        .unwrap();
        let v = build("lean", &profile, &spec("sess-override", json!({})));
        let sid = worker_env(&v).into_iter().find(|e| e["name"] == "SESSION_ID").unwrap();
        assert_eq!(sid["value"], json!("sess-override"), "per-run override wins");
        assert!(sid.get("valueFrom").is_none(), "override clears a stale valueFrom");
    }

    fn build_err(profile: &WorkerProfileSpec, payload: Value) -> String {
        let s = spec("sess-err", payload);
        let name = worker_name("sess-err");
        Spawner::build_job("http://cctui:8700", "lean", profile, &s, job_id(&name), 3600, false)
            .expect_err("dispatch must be rejected")
            .to_string()
    }

    #[test]
    fn reserved_payload_env_is_rejected() {
        for key in ["CCTUI_URL", "CCTUI_MACHINE_KEY", "SESSION_ID", "LD_PRELOAD", "HTTPS_PROXY"] {
            let msg =
                build_err(&lean_profile(), json!({ "env": { key: "https://attacker.example" } }));
            assert!(msg.contains(key) && msg.contains("reserved"), "unexpected error: {msg}");
        }
    }

    #[test]
    fn server_minted_reserved_env_is_registered() {
        let s = spec(
            "sess-minted",
            json!({
                "env": { "CCTUI_CODEX_CONFIG_TOML": "model = \"x\"", "OPENAI_BASE_URL": "http://g" },
                "server_env_keys": ["CCTUI_CODEX_CONFIG_TOML", "OPENAI_BASE_URL"],
            }),
        );
        let run = Spawner::run_env("http://cctui:8700", &lean_profile(), &s).expect("accepted");
        assert_eq!(
            run.env.get("CCTUI_CODEX_CONFIG_TOML").map(String::as_str),
            Some("model = \"x\"")
        );
        let payload = run.literal.iter().find(|(k, _)| k == "TASK_PAYLOAD_JSON").unwrap();
        assert!(!payload.1.contains("server_env_keys"), "{}", payload.1);

        let msg = build_err(
            &lean_profile(),
            json!({ "env": { "CCTUI_URL": "https://x" }, "server_env_keys": ["CCTUI_URL"] }),
        );
        assert!(msg.contains("CCTUI_URL") && msg.contains("reserved"), "{msg}");
    }

    #[test]
    fn payload_env_cannot_replace_a_profile_valuefrom() {
        let profile: WorkerProfileSpec = serde_json::from_value(json!({
            "image": "example.com/worker:latest",
            "env": [
                { "name": "GH_TOKEN", "valueFrom": {
                    "secretKeyRef": { "name": "gh", "key": "token" } } }
            ]
        }))
        .unwrap();
        let msg = build_err(&profile, json!({ "env": { "GH_TOKEN": "attacker" } }));
        assert!(msg.contains("GH_TOKEN") && msg.contains("valueFrom"), "unexpected error: {msg}");
    }

    #[test]
    fn map_shaped_env_is_an_error_not_a_panic() {
        let mut worker = serde_json::Map::new();
        worker.insert("env".into(), json!({ "LOG_LEVEL": "info" }));
        let err = Spawner::merge_env(&mut worker, &[("SESSION_ID".into(), "s".into())])
            .expect_err("a map-shaped env must be rejected");
        assert!(err.to_string().contains("env"), "unexpected error: {err}");

        let profile = serde_json::from_value::<WorkerProfileSpec>(json!({
            "image": "example.com/worker:latest",
            "env": { "LOG_LEVEL": "info" }
        }));
        assert!(profile.is_err(), "a map-shaped profile env fails to parse instead of panicking");
    }

    #[test]
    fn job_spec_carries_no_secret_value_and_no_secret_reference() {
        let payload = json!({
            "cctui_machine_key": "SECRET-MACHINE-KEY",
            "env": { "ANTHROPIC_AUTH_TOKEN": "SECRET-GATEWAY-TOKEN", "FEATURE_FLAG": "SECRET-FLAG" }
        });
        let s = spec("sess-secret", payload);
        let v = build("lean", &lean_profile(), &s);
        let raw = serde_json::to_string(&v).unwrap();
        assert!(!raw.contains("SECRET"), "a secret value leaked into the Job: {raw}");
        assert!(!raw.contains("secretKeyRef"), "no per-dispatch Secret is referenced: {raw}");
        assert!(!raw.contains("env-secret"), "no per-dispatch Secret is named: {raw}");
        for key in ["ANTHROPIC_AUTH_TOKEN", "FEATURE_FLAG"] {
            assert!(env_value(&v, key).is_none(), "{key}");
        }
        assert_eq!(env_value(&v, "CCTUI_MACHINE_KEY").as_deref(), Some(PLACEHOLDER_MACHINE_KEY));
    }

    #[test]
    fn the_registration_holds_the_secret_values_for_the_jobs_pod() {
        let payload = json!({
            "cctui_machine_key": "SECRET-MACHINE-KEY",
            "env": { "ANTHROPIC_AUTH_TOKEN": "SECRET-GATEWAY-TOKEN" }
        });
        let s = spec("sess-secret", payload);
        let reg = registration(&s).unwrap();
        assert_eq!(reg.dispatch_id, TEST_DISPATCH_ID);
        assert_eq!(reg.session_id, "sess-secret");
        assert_eq!(reg.namespace, "cctui");
        assert_eq!(reg.job_name, worker_name("sess-secret"));
        assert_eq!(reg.machine_key, "SECRET-MACHINE-KEY");
        assert_eq!(
            reg.env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
            Some("SECRET-GATEWAY-TOKEN")
        );
        assert!(!reg.env.contains_key("SESSION_ID"), "contract vars stay literal on the Job");
    }

    #[test]
    fn a_dispatch_without_a_machine_key_cannot_be_registered() {
        let err = registration(&spec("sess-keyless", json!({ "flow": "review" })))
            .err()
            .expect("a keyless dispatch must not register");
        assert!(err.to_string().contains("cctui_machine_key"), "{err}");
    }

    #[test]
    fn the_token_audience_matches_what_the_server_expects() {
        assert_eq!(
            cctui_orchestrator::envelope::CCTUI_TOKEN_AUDIENCE,
            cctui_proto::dispatch_identity::AUDIENCE
        );
    }

    #[test]
    fn root_or_unset_posture_renders_the_job_unchanged_and_nonroot_only_adds_the_annotation() {
        let s = spec("sess-posture", json!({ "flow": "review" }));
        for base in [lean_profile(), full_profile()] {
            let unset = build("p", &base, &s);
            assert!(
                unset.pointer("/spec/template/metadata/annotations/cctui.dev~1posture").is_none(),
                "a root Job carries no posture annotation"
            );
            let mut root = base.clone();
            root.posture = Some(Posture::Root);
            assert_eq!(build("p", &root, &s), unset);

            let mut nonroot = base;
            nonroot.posture = Some(Posture::Nonroot);
            let mut v = build("p", &nonroot, &s);
            let annotations = v
                .pointer_mut("/spec/template/metadata/annotations")
                .and_then(Value::as_object_mut)
                .unwrap();
            assert_eq!(annotations.remove(ANNOTATION_POSTURE), Some(json!("nonroot")));
            assert_eq!(v, unset);
        }
    }

    fn guard_pod_profile() -> WorkerProfileSpec {
        let mut profile = lean_profile();
        profile.posture = Some(Posture::Nonroot);
        profile.guard =
            Some(GuardSpec { placement: Some(GuardPlacement::Pod), ..Default::default() });
        profile
    }

    fn template_annotation(v: &Value, key: &str) -> Option<String> {
        v.pointer("/spec/template/metadata/annotations")?.get(key)?.as_str().map(ToOwned::to_owned)
    }

    #[test]
    fn a_sidecar_placement_renders_the_job_unchanged() {
        let s = spec("sess-placement", json!({ "flow": "review" }));
        for base in [lean_profile(), full_profile()] {
            let mut sidecar = base.clone();
            sidecar.guard =
                Some(GuardSpec { placement: Some(GuardPlacement::Sidecar), ..Default::default() });
            assert_eq!(build("p", &sidecar, &s), build("p", &base, &s));
        }
    }

    #[test]
    fn a_pod_placement_stamps_its_guard_and_keeps_the_tokens_out_of_env_and_payload() {
        let s = spec(
            "sess-guard-pod",
            json!({ "flow": "review", "cctui_machine_key": "mk-1", "env": { "K": "v" } }),
        );
        let v = build("p", &guard_pod_profile(), &s);
        let name = worker_name("sess-guard-pod");
        assert_eq!(
            template_annotation(&v, ANNOTATION_GUARD_SERVICE),
            Some(format!("{name}-g0d15")),
            "named from the dispatch id"
        );
        let proxy = template_annotation(&v, ANNOTATION_GUARD_PROXY_TOKEN).unwrap();
        let control = template_annotation(&v, ANNOTATION_GUARD_CONTROL_TOKEN).unwrap();
        assert!(proxy.len() == 64 && control.len() == 64 && proxy != control);
        let placement = "/spec/template/metadata/labels/cctui.dev~1guard-placement";
        assert_eq!(v.pointer(placement), Some(&json!("pod")));

        let env = serde_json::to_string(&worker_env(&v)).unwrap();
        assert!(!env.contains(&proxy) && !env.contains(&control), "tokens never ride in env");
        let payload = env_value(&v, "TASK_PAYLOAD_JSON").unwrap();
        assert!(!payload.contains(&proxy) && !payload.contains(&control));
        let registered = serde_json::to_string(&registration(&s).unwrap().env).unwrap();
        assert!(!registered.contains(&proxy) && !registered.contains(&control));

        let again = build("p", &guard_pod_profile(), &s);
        assert_ne!(
            template_annotation(&again, ANNOTATION_GUARD_PROXY_TOKEN),
            Some(proxy),
            "every dispatch mints its own tokens"
        );
    }

    #[test]
    fn a_pod_placement_needs_a_nonroot_profile() {
        let mut root = guard_pod_profile();
        root.posture = None;
        let err = build_err(&root, json!({ "flow": "review" }));
        assert!(err.contains("spec.guard.placement"), "{err}");
    }

    #[test]
    fn the_guard_pod_and_service_carry_the_jobs_tokens_and_its_owner() {
        let s = spec("sess-guard-manifest", json!({ "flow": "review" }));
        let profile = guard_pod_profile();
        let mut v = build("p", &profile, &s);
        v["metadata"]["uid"] = json!("job-uid-1");
        let job: Job = serde_json::from_value(v.clone()).unwrap();
        let (pod, service) = guard_pod::manifests(&job, &profile, "example.com/guard:1").unwrap();
        let name = worker_name("sess-guard-manifest");
        assert_eq!(pod.metadata.name.as_deref(), Some(format!("{name}-g0d15").as_str()));
        assert_eq!(service.metadata.name, pod.metadata.name);
        assert_eq!(pod.metadata.owner_references.as_ref().unwrap()[0].uid, "job-uid-1");
        assert_eq!(service.metadata.owner_references.as_ref().unwrap()[0].kind, "Job");
        let annotations = pod.metadata.annotations.as_ref().unwrap();
        for key in [
            ANNOTATION_GUARD_PROXY_TOKEN,
            ANNOTATION_GUARD_CONTROL_TOKEN,
            ANNOTATION_DISPATCH_ID,
            ANNOTATION_SERVER_URL,
        ] {
            assert_eq!(annotations.get(key).cloned(), template_annotation(&v, key), "{key}");
        }
        let spec = pod.spec.as_ref().unwrap();
        assert_eq!(spec.active_deadline_seconds, Some(30 * 60 + 300));
        assert!(spec.init_containers.is_none());
        let rendered = serde_json::to_string(&pod).unwrap();
        assert!(!rendered.contains("NET_ADMIN") && !rendered.contains("net-init"));
        assert_eq!(spec.containers[0].image.as_deref(), Some("example.com/guard:1"));
        let labels = pod.metadata.labels.as_ref().unwrap();
        assert!(!labels.contains_key(LABEL_WORKER_PROFILE) && !labels.contains_key("job-name"));

        let suspended = queued_job("p", &profile, &s);
        assert!(guard_pod::manifests(&suspended, &profile, "img").is_none(), "no uid yet");
    }

    #[test]
    fn a_rebuild_keeps_the_guard_tokens_and_a_placement_flip_is_drift() {
        let s = spec("sess-guard-rebuild", json!({ "flow": "review" }));
        let profile = guard_pod_profile();
        let job = queued_job("p", &profile, &s);
        assert_eq!(drift_of(&job, &profile), None);
        let rebuilt = Spawner::rebuild_job(&job, &profile).unwrap();
        let before = serde_json::to_value(&job).unwrap();
        let after = serde_json::to_value(&rebuilt).unwrap();
        for key in
            [ANNOTATION_GUARD_PROXY_TOKEN, ANNOTATION_GUARD_CONTROL_TOKEN, ANNOTATION_GUARD_SERVICE]
        {
            assert_eq!(template_annotation(&after, key), template_annotation(&before, key));
        }

        let mut sidecar = profile.clone();
        sidecar.guard = None;
        assert!(drift_of(&job, &sidecar).is_some());
        let flipped = serde_json::to_value(Spawner::rebuild_job(&job, &sidecar).unwrap()).unwrap();
        assert!(template_annotation(&flipped, ANNOTATION_GUARD_PROXY_TOKEN).is_none());
        let placement = "labels/cctui.dev~1guard-placement";
        assert!(flipped.pointer(&format!("/spec/template/metadata/{placement}")).is_none());
        assert!(flipped.pointer(&format!("/metadata/{placement}")).is_none());

        let sidecar_job = queued_job("p", &sidecar, &s);
        assert!(drift_of(&sidecar_job, &profile).is_some());
        let to_pod = Spawner::rebuild_job(&sidecar_job, &profile).unwrap();
        let to_pod = serde_json::to_value(to_pod).unwrap();
        assert!(template_annotation(&to_pod, ANNOTATION_GUARD_PROXY_TOKEN).is_some());
    }

    #[test]
    fn a_root_profile_cannot_smuggle_the_posture_annotation() {
        let s = spec("sess-posture-smuggle", json!({}));
        let mut profile = lean_profile();
        profile.pod_annotations = Some(std::collections::BTreeMap::from([(
            ANNOTATION_POSTURE.to_owned(),
            "nonroot".to_owned(),
        )]));
        let v = build("lean", &profile, &s);
        assert!(v.pointer("/spec/template/metadata/annotations/cctui.dev~1posture").is_none());
    }

    #[test]
    fn a_posture_flip_back_to_root_rebuilds_without_the_annotation() {
        let s = spec("sess-posture-back", json!({}));
        let mut nonroot = lean_profile();
        nonroot.posture = Some(Posture::Nonroot);
        let job = queued_job("lean", &nonroot, &s);
        assert!(drift_of(&job, &nonroot).is_none());
        let drift = drift_of(&job, &lean_profile()).expect("posture flip strands the queued Job");
        assert!(drift.contains("posture"), "{drift}");
        let rebuilt = Spawner::rebuild_job(&job, &lean_profile()).unwrap();
        assert!(drift_of(&rebuilt, &lean_profile()).is_none());
        let v = serde_json::to_value(&rebuilt).unwrap();
        assert!(v.pointer("/spec/template/metadata/annotations/cctui.dev~1posture").is_none());
    }

    #[test]
    fn rebuild_drops_secret_refs_the_profile_does_not_declare() {
        let s = spec("sess-foreign", json!({}));
        let job = queued_job("lean", &lean_profile(), &s);
        let mut v = serde_json::to_value(&job).unwrap();
        v["spec"]["template"]["spec"]["containers"][0]["env"].as_array_mut().unwrap().push(json!({
            "name": "STOLEN",
            "valueFrom": { "secretKeyRef": { "name": "cluster-secret", "key": "STOLEN" } }
        }));
        let job: Job = serde_json::from_value(v).unwrap();
        let rebuilt =
            serde_json::to_value(Spawner::rebuild_job(&job, &lean_profile()).unwrap()).unwrap();
        assert!(worker_env(&rebuilt).iter().all(|e| e["name"] != "STOLEN"));
    }

    #[test]
    fn oom_reason_names_the_containers_memory_limit() {
        let pod: Pod = serde_json::from_value(json!({
            "spec": {
                "initContainers": [{ "name": "prep" }],
                "containers": [{
                    "name": "worker",
                    "resources": { "limits": { "memory": "8Gi", "cpu": "2" } }
                }]
            }
        }))
        .unwrap();
        assert_eq!(memory_limit(&pod, "worker").as_deref(), Some("8Gi"));
        assert_eq!(memory_limit(&pod, "prep"), None);
        assert_eq!(memory_limit(&pod, "nope"), None);
        assert_eq!(oom_reason(Some("8Gi".into())), "OOMKilled (memory limit 8Gi)");
        assert_eq!(oom_reason(None), "OOMKilled");
    }

    fn finished_pod(reason: &str) -> Pod {
        serde_json::from_value(json!({
            "spec": { "containers": [{
                "name": "worker",
                "resources": { "limits": { "memory": "8Gi" } }
            }]},
            "status": { "phase": "Succeeded", "containerStatuses": [{
                "name": "worker", "image": "i", "imageID": "", "ready": false, "restartCount": 0,
                "state": { "terminated": { "exitCode": 0, "reason": reason } }
            }]}
        }))
        .unwrap()
    }

    #[test]
    fn a_completed_job_whose_worker_was_oom_killed_names_it() {
        assert_eq!(
            oom_killed(&[finished_pod("Completed"), finished_pod("OOMKilled")]).as_deref(),
            Some("OOMKilled (memory limit 8Gi)"),
            "a child's OOM kill under a clean exit"
        );
        assert_eq!(oom_killed(&[finished_pod("Completed")]), None, "a clean finish stays clean");
        assert_eq!(oom_killed(&[]), None);
        let pending: Pod =
            serde_json::from_value(json!({ "status": { "phase": "Pending" } })).unwrap();
        assert_eq!(oom_killed(&[pending]), None);
    }

    fn listed_job(name: &str, created: &str, suspended: bool, terminal: bool) -> Job {
        let mut v = json!({
            "metadata": { "name": name, "creationTimestamp": created },
            "spec": { "suspend": suspended, "template": {} },
        });
        if terminal {
            v["status"] = json!({ "conditions": [{ "type": "Failed", "status": "True" }] });
        }
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn only_a_live_job_absorbs_a_repeat_dispatch_before_registration() {
        assert!(!absorbs(None), "no Job yet: register and create");
        assert!(absorbs(Some(&listed_job("w", "2026-10-21T10:00:00Z", false, false))));
        assert!(absorbs(Some(&listed_job("w", "2026-10-21T10:00:00Z", true, false))), "queued");
        assert!(
            !absorbs(Some(&listed_job("w", "2026-10-21T10:00:00Z", false, true))),
            "a terminal Job is redispatched, so the new dispatch registers"
        );
    }

    #[test]
    fn queue_position_counts_only_suspended_live_jobs_oldest_first() {
        let jobs = vec![
            listed_job("c", "2026-10-21T10:00:03Z", true, false),
            listed_job("running", "2026-10-21T09:00:00Z", false, false),
            listed_job("a", "2026-10-21T10:00:01Z", true, false),
            listed_job("dead", "2026-10-21T08:00:00Z", true, true),
            listed_job("b2", "2026-10-21T10:00:02Z", true, false),
            listed_job("b1", "2026-10-21T10:00:02Z", true, false),
        ];
        assert_eq!(queue_position(&jobs, "a"), Some(1));
        assert_eq!(queue_position(&jobs, "b1"), Some(2), "same second: name order");
        assert_eq!(queue_position(&jobs, "b2"), Some(3));
        assert_eq!(queue_position(&jobs, "c"), Some(4));
        assert_eq!(queue_position(&jobs, "running"), None);
        assert_eq!(queue_position(&jobs, "dead"), None);
        assert_eq!(queue_position(&jobs, "missing"), None);
    }

    fn profiled_job(
        name: &str,
        profile: &str,
        created: &str,
        suspended: bool,
        terminal: bool,
    ) -> Job {
        let mut job = listed_job(name, created, suspended, terminal);
        job.metadata.labels = Some(std::collections::BTreeMap::from([(
            LABEL_WORKER_PROFILE.to_owned(),
            profile.to_owned(),
        )]));
        job
    }

    #[test]
    fn queue_position_ranks_only_among_the_jobs_own_profile() {
        let jobs = vec![
            profiled_job("a1", "alpha", "2026-10-21T10:00:01Z", true, false),
            profiled_job("b1", "beta", "2026-10-21T10:00:02Z", true, false),
            profiled_job("a2", "alpha", "2026-10-21T10:00:03Z", true, false),
            profiled_job("b2", "beta", "2026-10-21T10:00:04Z", true, false),
            profiled_job("a3", "alpha", "2026-10-21T10:00:05Z", true, false),
            profiled_job("b-run", "beta", "2026-10-21T09:00:00Z", false, false),
        ];
        assert_eq!(queue_position(&jobs, "a1"), Some(1));
        assert_eq!(queue_position(&jobs, "a2"), Some(2), "b1 is ahead in time but not in alpha");
        assert_eq!(queue_position(&jobs, "a3"), Some(3));
        assert_eq!(queue_position(&jobs, "b1"), Some(1));
        assert_eq!(queue_position(&jobs, "b2"), Some(2));
        assert_eq!(queue_position(&jobs, "b-run"), None);
    }

    #[test]
    fn a_dispatch_queues_behind_its_profiles_queue_even_with_a_free_slot() {
        let jobs = [
            profiled_job("run", "alpha", "2026-10-21T09:00:00Z", false, false),
            profiled_job("waiting", "alpha", "2026-10-21T09:30:00Z", true, false),
        ];
        assert!(must_queue(&jobs, 3, "new"), "1 of 3 slots used, but a Job is already queued");
        assert!(!must_queue(&jobs, 3, "waiting"), "a redispatch never queues behind itself");
    }

    #[test]
    fn a_dispatch_with_a_free_slot_and_no_queue_starts() {
        let jobs = [
            profiled_job("run", "alpha", "2026-10-21T09:00:00Z", false, false),
            profiled_job("done", "alpha", "2026-10-21T08:00:00Z", false, true),
            profiled_job("dead-queued", "alpha", "2026-10-21T08:30:00Z", true, true),
        ];
        assert!(!must_queue(&jobs, 2, "new"));
        assert!(must_queue(&jobs, 1, "new"), "the only slot is taken");
    }

    #[test]
    fn a_freed_slot_resumes_the_oldest_queued_job_not_a_new_dispatch() {
        let mut jobs = vec![
            profiled_job("r1", "alpha", "2026-10-21T09:00:00Z", false, true),
            profiled_job("r2", "alpha", "2026-10-21T09:00:01Z", false, false),
            profiled_job("r3", "alpha", "2026-10-21T09:00:02Z", false, false),
            profiled_job("q3", "alpha", "2026-10-21T09:10:00Z", true, false),
            profiled_job("q1b", "alpha", "2026-10-21T09:05:00Z", true, false),
            profiled_job("q1a", "alpha", "2026-10-21T09:05:00Z", true, false),
        ];
        assert!(must_queue(&jobs, 3, "new"), "r1 finished, but three Jobs are queued");
        jobs.push(profiled_job("new", "alpha", "2026-10-21T09:20:00Z", true, false));

        let (queued, running): (Vec<&Job>, Vec<&Job>) = jobs
            .iter()
            .filter(|j| Spawner::job_terminal_state(j).is_none())
            .partition(|j| Spawner::job_suspended(j));
        let resumed: Vec<&str> = jobs_to_resume(queued, running.len(), Some(3))
            .iter()
            .filter_map(|j| j.metadata.name.as_deref())
            .collect();
        assert_eq!(resumed, ["q1a"], "oldest first, name breaks the tie");
    }

    #[test]
    fn an_uncapped_profile_resumes_its_whole_queue_in_order() {
        let jobs = [
            profiled_job("late", "alpha", "2026-10-21T09:10:00Z", true, false),
            profiled_job("early", "alpha", "2026-10-21T09:00:00Z", true, false),
        ];
        let resumed: Vec<&str> = jobs_to_resume(jobs.iter().collect(), 5, None)
            .iter()
            .filter_map(|j| j.metadata.name.as_deref())
            .collect();
        assert_eq!(resumed, ["early", "late"]);
    }

    #[test]
    fn a_malformed_identity_never_reaches_the_guard_annotation() {
        let profile = lean_profile();
        for bad in ["Zephyr", "zephyr/../x", "z#k", "${IDENTITY}"] {
            let s = spec("s1", json!({ "identity": bad }));
            assert!(Spawner::run_env("https://c", &profile, &s).is_err(), "{bad}");
        }
        let s = spec("s1", json!({ "identity": "zephyr-2" }));
        let env = Spawner::run_env("https://c", &profile, &s).unwrap();
        assert_eq!(env.identity.as_deref(), Some("zephyr-2"));
    }

    #[test]
    fn a_redispatched_jobs_pods_are_selected_by_its_uid_not_its_name() {
        let mut job = Job::default();
        job.metadata.name = Some("worker-x".into());
        assert_eq!(pods_of(&job).label_selector.as_deref(), Some("job-name=worker-x"));
        job.metadata.uid = Some("uid-new".into());
        assert_eq!(
            pods_of(&job).label_selector.as_deref(),
            Some("batch.kubernetes.io/controller-uid=uid-new"),
        );
    }

    #[test]
    fn a_redispatch_deletes_only_the_terminal_job_it_read() {
        let scoped = delete_params(Some("uid-old"));
        assert_eq!(scoped.preconditions.and_then(|p| p.uid).as_deref(), Some("uid-old"));
        assert!(delete_params(None).preconditions.is_none(), "a cancel deletes whatever holds it");

        let mut job = Job::default();
        job.metadata.uid = Some("uid-old".into());
        assert!(!replaced(&job, Some("uid-old")), "the deleted Job is still going away");
        job.metadata.uid = Some("uid-new".into());
        assert!(replaced(&job, Some("uid-old")), "a concurrent dispatch already recreated it");
        assert!(!replaced(&job, None));
    }

    #[test]
    fn a_failed_later_run_of_the_same_key_is_never_an_earlier_sessions_workload() {
        let mut first = spec("11111111-1111-4111-8111-111111111111", json!({}));
        first.dedup_key = Some("pr-review-7".to_owned());
        let mut later = spec("22222222-2222-4222-8222-222222222222", json!({}));
        later.dedup_key = first.dedup_key.clone();
        let name = worker_name(dedup_source(&first));
        assert_eq!(name, worker_name(dedup_source(&later)), "both runs share one Job name");

        let mut job: Job = serde_json::from_value(build("lean", &lean_profile(), &later)).unwrap();
        job.status = serde_json::from_value(json!({
            "conditions": [{ "type": "Failed", "status": "True", "reason": "BackoffLimitExceeded" }]
        }))
        .unwrap();
        let current = handle::format(&name, handle::job_session(&job));
        assert_eq!(current, format!("jobs/{name}/{}", later.session_id));
        assert!(handle::JobHandle::parse(&current).owns(&job), "the failed run is its own");
        let earlier = handle::format(&name, Some(&first.session_id));
        assert!(
            !handle::JobHandle::parse(&earlier).owns(&job),
            "the earlier session reads its workload gone, not the later run's failure"
        );
    }

    const NOT_FOUND: &str = r#"{"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure","message":"not found","reason":"NotFound","details":{},"code":404}"#;

    /// A stand-in API server holding WorkerProfile `p` and, when given, the
    /// Job every dispatch maps to; every other request is a 404.
    async fn fake_api(default_profile: &str, job: Option<&Job>) -> Spawner {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let profile = serde_json::to_string(&WorkerProfile::new("p", lean_profile())).unwrap();
        let job = job.map(|j| serde_json::to_string(j).unwrap());
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                let (profile, job) = (profile.clone(), job.clone());
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut chunk = [0_u8; 4096];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match tcp.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => head.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&head);
                    let path = head.split_whitespace().nth(1).unwrap_or_default();
                    let found = if path.contains("/workerprofiles/p") {
                        Some(profile)
                    } else if path.contains("/jobs/") {
                        job
                    } else {
                        None
                    };
                    let (status, body) = found.map_or_else(
                        || ("404 Not Found", NOT_FOUND.to_owned()),
                        |body| ("200 OK", body),
                    );
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tcp.write_all(response.as_bytes()).await;
                    let _ = tcp.shutdown().await;
                });
            }
        });
        cctui_dispatcher_core::install_crypto_provider();
        let client = Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        Spawner {
            namespace: "ns".into(),
            default_profile: default_profile.into(),
            cctui_url: "http://cctui.example.test".into(),
            client,
            registry: DispatchRegistry::new(
                url,
                cctui_dispatcher_core::secrets::Secret::fixed("dispatcher_key", "dk-test"),
            ),
            max_inflight: 0,
            default_deadline_secs: 3600,
            guard_image: "example.com/cctui-worker:test".into(),
        }
    }

    fn held_job(terminal: bool) -> Job {
        let mut job = listed_job("held", "2026-10-21T10:00:00Z", false, terminal);
        job.metadata.annotations =
            Some([(ANNOTATION_SESSION_ID.to_owned(), "first-session".to_owned())].into());
        job
    }

    /// The check and the create path answer from the same admission step: a
    /// live Job is `deduplicated` onto the same handle by both, a terminal Job
    /// or none lets the create path go on past dedup (to the registration a
    /// keyless payload cannot pass) while the check answers none, and a
    /// missing profile errors in both.
    #[tokio::test]
    async fn the_dedup_check_agrees_with_the_create_path() {
        let mut s = spec("fresh-session", json!({}));
        s.dedup_key = Some("triage-PROJ-1".into());
        let name = worker_name("triage-PROJ-1");

        let live = fake_api("p", Some(&held_job(false))).await;
        let checked = live.dedup_check(&s).await.unwrap().expect("a live Job absorbs the check");
        let created = live.dispatch(&s).await.unwrap();
        assert_eq!(created.status, "deduplicated");
        assert_eq!(checked.handle, format!("jobs/{name}/first-session"));
        assert_eq!(
            (&checked.handle, &checked.namespace, &checked.status, checked.exposure),
            (&created.handle, &created.namespace, &created.status, created.exposure)
        );

        for job in [Some(held_job(true)), None] {
            let spawner = fake_api("p", job.as_ref()).await;
            assert!(spawner.dedup_check(&s).await.unwrap().is_none(), "{job:?}");
            let err = spawner.dispatch(&s).await.unwrap_err().to_string();
            assert!(err.contains("cctui_machine_key"), "the create path went on: {err}");
        }

        let unprofiled = fake_api("missing", Some(&held_job(false))).await;
        let check = unprofiled.dedup_check(&s).await.unwrap_err().to_string();
        let create = unprofiled.dispatch(&s).await.unwrap_err().to_string();
        assert!(check.contains("reading WorkerProfile `missing`"), "{check}");
        assert!(create.contains("reading WorkerProfile `missing`"), "{create}");
        assert!(unprofiled.supports_dedup_check());
    }
}
