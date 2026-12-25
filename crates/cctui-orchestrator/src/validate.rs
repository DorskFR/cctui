//! Validating admission webhook: guardrails, not adversarial defense.
//!
//! The profile author (operator) is trusted; these checks catch accidental
//! sandbox breakage, malformed profiles, and the one agent-influenced surface —
//! the dispatch request. Validating webhooks run *after* every mutating webhook,
//! so the pod inspected here already carries the injected envelope.
//!
//! Three families of check run on pods carrying the `cctui.dev/worker-profile`
//! label (pods without it are allowed untouched):
//! 1. structural — exactly one worker container and the envelope marker present;
//! 2. sandbox-defeating footguns on the worker/pod;
//! 3. profile conformance — the pod is exactly what the dispatcher + mutating
//!    webhook would legitimately produce from the named profile, the
//!    profile's `spec.guard` only tunes the guard-proxy within its rules,
//!    nothing in the profile contradicts its `spec.posture`, a `spec.humanGate`
//!    names a gate with a rule set, and, when the operator requires it, a
//!    profile exposed to all three Rule of Two legs names one.

#[cfg(test)]
use crate::LABEL_WORKER_PROFILE;
use crate::envelope::{
    EXTERNAL_GUARD_WORKER_VOLUMES, GUARD_ENV_HUMAN_GATE, GUARD_ENV_IDENTITY,
    GUARD_ENV_PER_DISPATCH, GUARD_PROXY_CONTAINER, NET_INIT_CONTAINER, PROXY_UID, VOL_GPG_AGENT,
    VOL_GUARD_PROXY_CA, VOL_GUARD_PROXY_INJECT, VOL_GUARD_PROXY_SA_TOKEN, VOL_GUARD_STATE,
    VOL_HOME, VOL_OVERLAY, VOL_PROXY_POLICY, WARM_REPO_DIR_ENV, WORKER_UID, has_overlay,
    is_eligible, profile_name, worker_added_caps, worker_envelope_mounts,
};
use crate::{
    ANNOTATION_ENVELOPE_INJECTED, ANNOTATION_GUARD_SERVICE, ANNOTATION_POSTURE,
    ANNOTATION_WORKER_CONTAINER, DEFAULT_WORKER_CONTAINER, EXEC_INTERCEPTION_CAP, GUARD_EXEC_ENV,
    GuardPlacement, GuardSpec, HumanGate, Posture, RESERVED_POD_KEY_PREFIXES, RESERVED_POD_LABELS,
    WorkerPodSpec, WorkerProfileSpec,
};
use k8s_openapi::api::core::v1::{
    Affinity, Container, NodeSelectorTerm, Pod, PodSpec, PodTemplateSpec, SecurityContext,
    Toleration, Volume, VolumeProjection,
};
use std::collections::{BTreeMap, BTreeSet};

const SECRET_REF_PREFIXES: [&str; 4] = ["vault:", "bao:", "k8s:", "aws-sm:"];

/// The secret-reference scheme `value` starts with. A pod whose worker env
/// carries such a literal is refused.
#[must_use]
pub fn secret_ref_prefix(value: &str) -> Option<&'static str> {
    SECRET_REF_PREFIXES.into_iter().find(|prefix| value.starts_with(prefix))
}

const GUARD_ENV_PREFIX: &str = "GUARD_PROXY_";
const GUARD_ENV_ALLOW_PRIVATE_IPS: &str = "GUARD_PROXY_ALLOW_PRIVATE_IPS";
const GUARD_ENV_PRIVATE_ALLOW: &str = "GUARD_PROXY_PRIVATE_ALLOW";

const APPARMOR_ANNOTATION_PREFIX: &str = "container.apparmor.security.beta.kubernetes.io/";

/// Outcome of validating a single pod.
pub enum Decision {
    Allow,
    Deny(String),
}

/// Fetches the `WorkerProfile` a pod was instantiated from. Abstracted so unit
/// tests use an in-memory map while `main` wires an `Api<WorkerProfile>`.
#[async_trait::async_trait]
pub trait ProfileSource: Send + Sync {
    /// The profile's spec, or `None` if it does not exist. `Err` is a lookup
    /// failure (denies fail-closed with the message).
    async fn get(&self, namespace: &str, name: &str) -> anyhow::Result<Option<WorkerProfileSpec>>;
}

fn worker_container_name(pod: &Pod) -> &str {
    pod.metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(ANNOTATION_WORKER_CONTAINER))
        .map_or(DEFAULT_WORKER_CONTAINER, String::as_str)
}

fn is_injected(pod: &Pod) -> bool {
    pod.metadata
        .annotations
        .as_ref()
        .is_some_and(|a| a.get(ANNOTATION_ENVELOPE_INJECTED).map(String::as_str) == Some("true"))
}

/// A [`Decision`] plus the admission warnings returned to the API client.
pub struct Verdict {
    pub decision: Decision,
    pub warnings: Vec<String>,
    /// The admitted pod's profile sets no `spec.exposure`.
    pub exposure_undeclared: bool,
}

impl Verdict {
    const fn decided(decision: Decision) -> Self {
        Self { decision, warnings: Vec::new(), exposure_undeclared: false }
    }
}

/// Admission warning for a pod whose profile sets no `spec.exposure`.
pub const EXPOSURE_UNDECLARED: &str = "exposure undeclared";

/// The operator's human gate settings for admission.
#[derive(Debug, Clone, Default)]
pub struct GateAdmission {
    /// Refuse a profile declaring all three exposures without a gate.
    pub require_gate: bool,
    /// Gates the guard rules define on top of [`HumanGate::BUILT_IN`].
    pub rule_sets: BTreeSet<String>,
}

impl GateAdmission {
    /// Takes the gate names from the guard-proxy gate rules file.
    pub fn with_rules(mut self, json: &str) -> Result<Self, String> {
        let rules: serde_json::Value =
            serde_json::from_str(json).map_err(|e| format!("gate rules: {e}"))?;
        let gates = rules
            .get("gates")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| "gate rules: no `gates` object".to_owned())?;
        self.rule_sets = gates.keys().cloned().collect();
        Ok(self)
    }

    fn knows(&self, gate: HumanGate) -> bool {
        HumanGate::BUILT_IN.contains(&gate) || self.rule_sets.contains(gate.as_str())
    }
}

/// Validate a pod against the guardrails, resolving its profile via `source`.
pub async fn validate(pod: &Pod, namespace: &str, source: &dyn ProfileSource) -> Decision {
    review(pod, namespace, source).await.decision
}

/// [`validate`], keeping the warnings an admitted pod carries.
pub async fn review(pod: &Pod, namespace: &str, source: &dyn ProfileSource) -> Verdict {
    review_gated(pod, namespace, source, &GateAdmission::default()).await
}

/// [`review`] under the operator's gate settings.
pub async fn review_gated(
    pod: &Pod,
    namespace: &str,
    source: &dyn ProfileSource,
    gates: &GateAdmission,
) -> Verdict {
    if !is_eligible(pod) {
        return Verdict::decided(Decision::Allow);
    }
    match validate_inner(pod, namespace, source, gates).await {
        Ok(false) => Verdict::decided(Decision::Allow),
        Ok(true) => Verdict {
            decision: Decision::Allow,
            warnings: vec![format!(
                "WorkerProfile `{}`: {EXPOSURE_UNDECLARED}, set spec.exposure",
                profile_name(pod).unwrap_or_default()
            )],
            exposure_undeclared: true,
        },
        Err(msg) => Verdict::decided(Decision::Deny(msg)),
    }
}

/// `Ok(true)` admits a pod whose profile declares no exposure.
async fn validate_inner(
    pod: &Pod,
    namespace: &str,
    source: &dyn ProfileSource,
    gates: &GateAdmission,
) -> Result<bool, String> {
    let worker_name = worker_container_name(pod).to_owned();
    let spec = pod.spec.as_ref().ok_or_else(|| "profiled pod has no spec".to_owned())?;

    let worker = check_structure(pod, spec, &worker_name)?;
    let annotations = pod.metadata.annotations.as_ref();
    let posture = annotated_posture(annotations)?;
    check_sandbox(spec, worker, &worker_name, posture)?;
    if posture == Posture::Nonroot {
        check_nonroot_worker(worker, &worker_name, annotations)?;
    }

    let name = profile_name(pod).ok_or_else(|| "profiled pod missing profile label".to_owned())?;
    let profile = source.get(namespace, name).await.map_err(|e| {
        format!("cannot resolve WorkerProfile `{name}` in `{namespace}`: {e} (denied fail-closed)")
    })?;
    let profile = profile.ok_or_else(|| {
        format!("WorkerProfile `{name}` not found in `{namespace}` — refusing to admit a pod whose profile is missing")
    })?;

    if let Some(guard) = &profile.guard {
        check_guard(guard).map_err(|e| format!("WorkerProfile `{name}` spec.guard: {e}"))?;
    }
    if let Some(settings) = &profile.pod {
        check_pod_settings(settings)
            .map_err(|e| format!("WorkerProfile `{name}` spec.pod: {e}"))?;
    }
    check_posture(&profile).map_err(|e| format!("WorkerProfile `{name}` spec.posture: {e}"))?;
    check_placement(&profile)
        .map_err(|e| format!("WorkerProfile `{name}` spec.guard.placement: {e}"))?;
    check_exec_capability(worker, &worker_name, &profile)
        .map_err(|e| format!("WorkerProfile `{name}`: {e}"))?;
    check_human_gate(&profile, gates)
        .map_err(|e| format!("WorkerProfile `{name}` spec.humanGate: {e}"))?;
    let undeclared = check_exposure(&profile, gates)
        .map_err(|e| format!("WorkerProfile `{name}` spec.exposure: {e}"))?;
    check_posture_annotation(annotations, &profile)?;
    check_conformance(spec, worker, &worker_name, &profile)?;
    Ok(undeclared)
}

/// Refuse a gate the guard-proxy has no rule set for.
pub fn check_human_gate(profile: &WorkerProfileSpec, gates: &GateAdmission) -> Result<(), String> {
    match profile.human_gate {
        Some(gate) if !gates.knows(gate) => Err(format!(
            "gate `{}` has no rule set: define it in the guard gate rules or use noPush or \
             draftPrOnly",
            gate.as_str()
        )),
        _ => Ok(()),
    }
}

/// Refuse a fully exposed profile its gate cannot bound.
///
/// Full exposure is untrusted input, sensitive data and outward action at
/// once; it is refused behind `outwardHeldForApproval`, or, when the operator
/// requires a gate, behind none. `Ok(true)` means the profile declares no
/// exposure.
pub fn check_exposure(profile: &WorkerProfileSpec, gates: &GateAdmission) -> Result<bool, String> {
    match (profile.exposure, profile.human_gate) {
        (None, _) => Ok(true),
        (Some(exposure), None) if exposure.is_full() && gates.require_gate => {
            Err("untrustedInput, sensitiveData and outward are all true with no spec.humanGate; \
             an unattended agent may hold at most two of the three: set humanGate \
             (noPush, draftPrOnly or a gate the guard rules define) or drop one exposure"
                .to_owned())
        }
        (Some(exposure), Some(gate))
            if exposure.is_full() && gate == HumanGate::OUTWARD_HELD_FOR_APPROVAL =>
        {
            Err("humanGate outwardHeldForApproval is not enforced yet, so it cannot bound \
             untrustedInput, sensitiveData and outward together: use noPush or draftPrOnly, \
             or drop one exposure"
                .to_owned())
        }
        _ => Ok(false),
    }
}

fn annotated_posture(annotations: Option<&BTreeMap<String, String>>) -> Result<Posture, String> {
    let value = annotations.and_then(|a| a.get(ANNOTATION_POSTURE)).map(String::as_str);
    Posture::from_annotation(value).ok_or_else(|| {
        format!(
            "pod annotation `{ANNOTATION_POSTURE}: {}` names no posture (want `nonroot`, or no \
             annotation for `root`)",
            value.unwrap_or_default()
        )
    })
}

/// The pod (or Job template) was rendered for the profile's current posture.
fn check_posture_annotation(
    annotations: Option<&BTreeMap<String, String>>,
    profile: &WorkerProfileSpec,
) -> Result<(), String> {
    let have = annotated_posture(annotations)?;
    let want = profile.posture();
    if have != want {
        return Err(format!(
            "pod was rendered for posture `{}` but the profile's posture is `{}` — it was built \
             before the profile changed",
            have.as_str(),
            want.as_str()
        ));
    }
    Ok(())
}

/// Check that nothing in a profile contradicts its `spec.posture`. `root`
/// adds no rule.
pub fn check_posture(profile: &WorkerProfileSpec) -> Result<(), String> {
    if profile.posture() == Posture::Root {
        return Ok(());
    }
    if profile.exec_interception() {
        return Err(format!(
            "nonroot: env `{GUARD_EXEC_ENV}=1` turns on exec interception, which needs \
             `{EXEC_INTERCEPTION_CAP}` in cctui-guard and a uid {WORKER_UID} worker cannot hold \
             it — use posture root or drop the env"
        ));
    }
    check_no_overlay(profile)?;
    for c in profile.init_containers.iter().flatten().chain(profile.containers.iter().flatten()) {
        check_unprivileged(c)?;
    }
    Ok(())
}

/// A guard pod leaves the worker no root to drop from, so only a nonroot
/// worker may use one.
pub fn check_placement(profile: &WorkerProfileSpec) -> Result<(), String> {
    if profile.guard_placement() == GuardPlacement::Pod && profile.posture() != Posture::Nonroot {
        return Err("`pod` needs `spec.posture: nonroot`".to_owned());
    }
    Ok(())
}

fn check_no_overlay(profile: &WorkerProfileSpec) -> Result<(), String> {
    if profile.env.iter().flatten().any(|e| e.name == WARM_REPO_DIR_ENV) {
        return Err(format!(
            "nonroot: env `{WARM_REPO_DIR_ENV}` selects the overlayfs warm cache, which needs \
             `SYS_ADMIN` — bake the warm repo into the image (`/workspace/.warm-baked`) instead, \
             or use posture root"
        ));
    }
    if profile.volumes.iter().flatten().any(|v| v.name == VOL_OVERLAY) {
        return Err(format!(
            "nonroot: volume `{VOL_OVERLAY}` is the root posture's overlay emptyDir — nonroot has \
             no overlay"
        ));
    }
    if let Some(m) = profile
        .volume_mounts
        .iter()
        .flatten()
        .find(|m| m.name == VOL_OVERLAY || m.mount_path.trim_end_matches('/') == "/overlay")
    {
        return Err(format!(
            "nonroot: volumeMount `{}` at `{}` is the root posture's overlay — nonroot has no \
             overlay",
            m.name, m.mount_path
        ));
    }
    Ok(())
}

/// `SYS_PTRACE` reaches the worker only for a profile that opts into exec
/// interception.
fn check_exec_capability(
    worker: &Container,
    worker_name: &str,
    profile: &WorkerProfileSpec,
) -> Result<(), String> {
    let adds_ptrace = worker
        .security_context
        .as_ref()
        .and_then(|sc| sc.capabilities.as_ref())
        .and_then(|caps| caps.add.as_ref())
        .is_some_and(|add| add.iter().any(|c| c == EXEC_INTERCEPTION_CAP));
    if adds_ptrace && !profile.exec_interception() {
        return Err(format!(
            "worker container `{worker_name}` adds capability `{EXEC_INTERCEPTION_CAP}`, which \
             only a profile opted into exec interception (env `{GUARD_EXEC_ENV}=1`) may hold"
        ));
    }
    Ok(())
}

/// Under nonroot, `net-init` stays the pod's only privileged container.
fn check_unprivileged(c: &Container) -> Result<(), String> {
    let Some(sc) = &c.security_context else { return Ok(()) };
    let name = &c.name;
    if sc.privileged == Some(true) {
        return Err(format!(
            "nonroot: container `{name}` is privileged: true — net-init is the only privileged \
             container"
        ));
    }
    if let Some(cap) =
        sc.capabilities.as_ref().and_then(|caps| caps.add.as_ref()).and_then(|a| a.first())
    {
        return Err(format!(
            "nonroot: container `{name}` adds capability `{cap}` — net-init is the only container \
             with added capabilities"
        ));
    }
    if sc.run_as_user == Some(0) {
        return Err(format!(
            "nonroot: container `{name}` sets runAsUser: 0 — net-init is the only container that \
             runs as root"
        ));
    }
    Ok(())
}

/// The nonroot worker runs with the envelope's restricted `securityContext`.
/// Fields the envelope leaves unset may be API-server defaulted, so they are
/// only checked for weakening values, not compared exactly.
fn check_nonroot_worker(
    worker: &Container,
    worker_name: &str,
    annotations: Option<&BTreeMap<String, String>>,
) -> Result<(), String> {
    let apparmor_key = format!("{APPARMOR_ANNOTATION_PREFIX}{worker_name}");
    if annotations
        .and_then(|a| a.get(&apparmor_key))
        .is_some_and(|v| v.eq_ignore_ascii_case("unconfined"))
    {
        return Err(format!(
            "pod annotation `{apparmor_key}: unconfined` lifts AppArmor from the nonroot worker"
        ));
    }
    if let Some(why) = nonroot_violation(worker.security_context.as_ref()) {
        return Err(format!(
            "worker container `{worker_name}` securityContext is not the nonroot envelope's: {why}"
        ));
    }
    Ok(())
}

fn nonroot_violation(sc: Option<&SecurityContext>) -> Option<&'static str> {
    let Some(sc) = sc else { return Some("no securityContext") };
    let keeps_capabilities = !sc
        .capabilities
        .as_ref()
        .and_then(|c| c.drop.as_ref())
        .is_some_and(|d| d.iter().any(|c| c == "ALL"));
    if sc.run_as_user != Some(WORKER_UID) {
        Some("runAsUser must be 1000")
    } else if sc.run_as_group != Some(WORKER_UID) {
        Some("runAsGroup must be 1000")
    } else if sc.run_as_non_root != Some(true) {
        Some("runAsNonRoot must be true")
    } else if sc.allow_privilege_escalation != Some(false) {
        Some("allowPrivilegeEscalation must be false")
    } else if keeps_capabilities {
        Some("capabilities must drop ALL")
    } else if sc.seccomp_profile.as_ref().map(|p| p.type_.as_str()) != Some("RuntimeDefault") {
        Some("seccompProfile must be RuntimeDefault")
    } else if sc.app_armor_profile.as_ref().is_some_and(|p| p.type_ == "Unconfined") {
        Some("appArmorProfile must not be Unconfined")
    } else if sc.se_linux_options.is_some() {
        Some("seLinuxOptions must be unset")
    } else if sc.proc_mount.as_deref().is_some_and(|m| m != "Default") {
        Some("procMount must be Default")
    } else {
        None
    }
}

/// Check a profile's `spec.guard`.
///
/// `spec.guard.env` may only set `GUARD_PROXY_*` (never the per-dispatch
/// identity), and widening private egress needs `allowPrivateEgress: true`.
/// `cloudIdentity.env` is for the cloud SDK and may set no guard-proxy or
/// per-dispatch variable. Narrowing (zeroing either setting) needs nothing.
/// `envFrom` contents are not visible at admission and stay operator-owned,
/// like `guard-proxy-env`.
pub fn check_guard(guard: &GuardSpec) -> Result<(), String> {
    if guard.cloud_identity.as_ref().is_some_and(|c| c.volume_mounts.is_empty()) {
        return Err("cloudIdentity names no volumeMounts".to_owned());
    }
    if let Some(name) = guard.identity_volumes().find(|n| ENVELOPE_VOLUMES.contains(n)) {
        return Err(format!("cloudIdentity volume `{name}` is an envelope volume"));
    }
    for env in guard.env.iter().flatten() {
        if !env.name.starts_with(GUARD_ENV_PREFIX) {
            return Err(format!(
                "env `{}` is not a `{GUARD_ENV_PREFIX}*` setting — spec.guard only configures \
                 the guard-proxy",
                env.name
            ));
        }
        check_per_dispatch(&env.name)?;
        if !guard.allow_private_egress && widens_private_egress(env) {
            return Err(format!(
                "env `{}` widens private egress — set spec.guard.allowPrivateEgress: true to \
                 make that explicit",
                env.name
            ));
        }
    }
    for env in guard.cloud_identity.iter().flat_map(|c| c.env.iter().flatten()) {
        check_per_dispatch(&env.name).map_err(|e| format!("cloudIdentity {e}"))?;
        if env.name.starts_with(GUARD_ENV_PREFIX) {
            return Err(format!(
                "cloudIdentity env `{}` is a guard-proxy setting — set it in spec.guard.env",
                env.name
            ));
        }
    }
    Ok(())
}

fn check_per_dispatch(name: &str) -> Result<(), String> {
    match name {
        GUARD_ENV_IDENTITY => Err(format!(
            "env `{GUARD_ENV_IDENTITY}` is set per dispatch (`cctui.dev/guard-identity`), not \
             per profile"
        )),
        GUARD_ENV_HUMAN_GATE => {
            Err(format!("env `{GUARD_ENV_HUMAN_GATE}` is set by spec.humanGate"))
        }
        n if GUARD_ENV_PER_DISPATCH.contains(&n) => Err(format!("env `{n}` is set per dispatch")),
        _ => Ok(()),
    }
}

/// Check a profile's `spec.pod`: its labels and annotations may not take a key
/// cctui or the Job controller manages, so they can never shadow a selector.
pub fn check_pod_settings(settings: &WorkerPodSpec) -> Result<(), String> {
    let reserved = |key: &str| RESERVED_POD_KEY_PREFIXES.iter().any(|p| key.starts_with(p));
    if let Some(key) = settings
        .labels
        .iter()
        .flat_map(BTreeMap::keys)
        .find(|k| reserved(k.as_str()) || RESERVED_POD_LABELS.contains(&k.as_str()))
    {
        return Err(format!("label `{key}` is managed by cctui or the Job controller"));
    }
    if let Some(key) =
        settings.annotations.iter().flat_map(BTreeMap::keys).find(|k| reserved(k.as_str()))
    {
        return Err(format!("annotation `{key}` is managed by cctui or the Job controller"));
    }
    Ok(())
}

/// Priority admission stamps the cluster's global default class on a Pod whose
/// template names none, so only an admitted pod may differ from an unset class.
fn check_priority_class(
    spec: &PodSpec,
    profile: &WorkerProfileSpec,
    admitted_pod: bool,
) -> Result<(), String> {
    let want = profile.priority_class_name();
    if spec.priority_class_name.as_deref() == want || admitted_pod && want.is_none() {
        return Ok(());
    }
    Err(format!(
        "priorityClassName `{}` does not match the profile's `{}`",
        spec.priority_class_name.as_deref().unwrap_or("<none>"),
        want.unwrap_or("<none>"),
    ))
}

/// A `valueFrom` on a widening setting can't be read at admission, so it
/// counts as widening.
fn widens_private_egress(env: &k8s_openapi::api::core::v1::EnvVar) -> bool {
    let value = env.value.as_deref().unwrap_or_default().trim();
    match env.name.as_str() {
        GUARD_ENV_ALLOW_PRIVATE_IPS => {
            env.value_from.is_some()
                || matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
        }
        GUARD_ENV_PRIVATE_ALLOW => env.value_from.is_some() || !value.is_empty(),
        _ => false,
    }
}

/// Exactly one worker container, and the envelope marker present (fail-closed
/// pairing with the mutating webhook).
fn check_structure<'a>(
    pod: &Pod,
    spec: &'a PodSpec,
    worker_name: &str,
) -> Result<&'a Container, String> {
    let matches: Vec<&Container> =
        spec.containers.iter().filter(|c| c.name == worker_name).collect();
    match matches.len() {
        0 => {
            return Err(format!(
                "profiled pod names no `{worker_name}` worker container (the \
                 `cctui.dev/worker-container` convention)"
            ));
        }
        1 => {}
        n => {
            return Err(format!(
                "profiled pod has {n} containers named `{worker_name}`; exactly one worker is \
                 required"
            ));
        }
    }
    if !is_injected(pod) {
        return Err(format!(
            "profiled pod is missing the `{ANNOTATION_ENVELOPE_INJECTED}: \"true\"` marker — the \
             mutating webhook did not inject the envelope; refusing to admit an unsandboxed worker"
        ));
    }
    Ok(matches[0])
}

/// Reject sandbox-defeating footguns on the worker container / pod.
fn check_sandbox(
    spec: &PodSpec,
    worker: &Container,
    worker_name: &str,
    posture: Posture,
) -> Result<(), String> {
    if spec.host_pid == Some(true) {
        return Err("pod sets hostPID: true — breaks worker isolation".to_owned());
    }
    if spec.host_ipc == Some(true) {
        return Err("pod sets hostIPC: true — breaks worker isolation".to_owned());
    }
    if spec.host_network == Some(true) {
        return Err(
            "pod sets hostNetwork: true — worker egress must go through the guard-proxy".to_owned()
        );
    }

    if let Some(sc) = &worker.security_context {
        if sc.privileged == Some(true) {
            return Err(format!(
                "worker container `{worker_name}` is privileged: true — a privileged worker \
                 escapes the sandbox"
            ));
        }
        if sc.run_as_user == Some(PROXY_UID) {
            return Err(format!(
                "worker container `{worker_name}` runs as uid {PROXY_UID} — that is the \
                 guard-proxy identity the worker must never assume"
            ));
        }
        if let Some(caps) = &sc.capabilities
            && let Some(add) = &caps.add
        {
            let sanctioned = worker_added_caps(posture);
            let exec_cap = |c: &str| posture == Posture::Root && c == EXEC_INTERCEPTION_CAP;
            if let Some(extra) =
                add.iter().find(|c| !sanctioned.contains(&c.as_str()) && !exec_cap(c.as_str()))
            {
                return Err(format!(
                    "worker container `{worker_name}` adds capability `{extra}` beyond the \
                     sanctioned envelope set {sanctioned:?} of posture {}",
                    posture.as_str()
                ));
            }
        }
    }

    let host_path_vols: BTreeSet<&str> = spec
        .volumes
        .iter()
        .flatten()
        .filter(|v| v.host_path.is_some())
        .map(|v| v.name.as_str())
        .collect();
    if !host_path_vols.is_empty()
        && let Some(mount) =
            worker.volume_mounts.iter().flatten().find(|m| host_path_vols.contains(m.name.as_str()))
    {
        return Err(format!(
            "worker container `{worker_name}` mounts hostPath volume `{}` — host paths must not \
             reach the worker",
            mount.name
        ));
    }
    Ok(())
}

/// The pod is exactly what the dispatcher + mutating webhook produce from
/// `profile`: no raw pod-spec overrides smuggled through the dispatch request.
fn check_conformance(
    spec: &PodSpec,
    worker: &Container,
    worker_name: &str,
    profile: &WorkerProfileSpec,
) -> Result<(), String> {
    check_common_template_conformance(spec, worker, profile)?;
    check_affinity(spec, profile, true)?;
    check_tolerations(spec, profile, true)?;
    check_priority_class(spec, profile, true)?;
    check_name_sets(spec, worker_name, profile)?;
    check_cloud_identity(spec, profile)?;
    check_volumes(spec, profile)?;
    check_worker_mounts(worker, worker_name, profile)?;
    check_worker_env(worker, worker_name, profile)
}

/// The conformance decided entirely by the Job's pod *template*.
///
/// These are the fields the dispatcher fixes at creation, before the envelope is
/// injected. The kube dispatcher calls this to spot a queued Job whose template
/// no longer matches its profile; the field list lives here so the dispatcher's
/// notion of "conformant" cannot drift from the webhook's.
pub fn check_template_conformance(
    spec: &PodSpec,
    worker: &Container,
    profile: &WorkerProfileSpec,
) -> Result<(), String> {
    check_common_template_conformance(spec, worker, profile)?;
    check_affinity(spec, profile, false)?;
    check_tolerations(spec, profile, false)?;
    check_priority_class(spec, profile, false)
}

fn check_common_template_conformance(
    spec: &PodSpec,
    worker: &Container,
    profile: &WorkerProfileSpec,
) -> Result<(), String> {
    let worker_name = worker.name.as_str();
    if spec.automount_service_account_token != Some(false) {
        return Err(
            "pod does not set automountServiceAccountToken: false — the worker must not receive \
             the service-account token (the guard-proxy gets its own projection)"
                .to_owned(),
        );
    }
    if spec.enable_service_links != Some(false) {
        return Err("pod does not set enableServiceLinks: false".to_owned());
    }
    if spec.service_account_name != profile.service_account_name {
        return Err(format!(
            "serviceAccountName `{}` does not match the profile's `{}` — the dispatch must not \
             override the worker identity / secret scope",
            spec.service_account_name.as_deref().unwrap_or("<none>"),
            profile.service_account_name.as_deref().unwrap_or("<none>"),
        ));
    }
    if worker.name != *profile.worker_container_name() {
        return Err(format!(
            "worker container is named `{}` but the profile declares `{}`",
            worker.name,
            profile.worker_container_name()
        ));
    }
    if worker.image.as_deref() != Some(profile.image.as_str()) {
        return Err(format!(
            "worker image `{}` does not match the profile's `{}`",
            worker.image.as_deref().unwrap_or("<none>"),
            profile.image
        ));
    }
    if worker.command != profile.command {
        return Err("worker command does not match the profile".to_owned());
    }
    if worker.args != profile.args {
        return Err("worker args do not match the profile".to_owned());
    }
    if spec.node_selector != profile.node_selector {
        return Err("nodeSelector does not match the profile".to_owned());
    }
    if spec.runtime_class_name != profile.runtime_class_name {
        return Err("runtimeClassName does not match the profile".to_owned());
    }

    check_worker_env_from(worker, worker_name, profile)
}

fn check_affinity(
    spec: &PodSpec,
    profile: &WorkerProfileSpec,
    admitted_pod: bool,
) -> Result<(), String> {
    if spec.affinity == profile.affinity
        || admitted_pod && narrows_affinity(spec.affinity.as_ref(), profile.affinity.as_ref())
    {
        return Ok(());
    }
    Err("affinity does not match the profile".to_owned())
}

/// Cluster admission (a `MutatingAdmissionPolicy` keeping heavy images off
/// some nodes) may AND extra required node-affinity expressions into the pod.
/// Those only shrink the set of nodes the profile allows; anything else is drift.
fn narrows_affinity(have: Option<&Affinity>, want: Option<&Affinity>) -> bool {
    let (have, want) = (have.cloned().unwrap_or_default(), want.cloned().unwrap_or_default());
    if have.pod_affinity != want.pod_affinity || have.pod_anti_affinity != want.pod_anti_affinity {
        return false;
    }
    let (have, want) =
        (have.node_affinity.unwrap_or_default(), want.node_affinity.unwrap_or_default());
    if have.preferred_during_scheduling_ignored_during_execution
        != want.preferred_during_scheduling_ignored_during_execution
    {
        return false;
    }
    match (
        have.required_during_scheduling_ignored_during_execution,
        want.required_during_scheduling_ignored_during_execution,
    ) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(have), Some(want)) => have
            .node_selector_terms
            .iter()
            .all(|term| want.node_selector_terms.iter().any(|allowed| term_implies(term, allowed))),
    }
}

/// Every requirement of `allowed` is also in `term`, so `term` matches a subset.
fn term_implies(term: &NodeSelectorTerm, allowed: &NodeSelectorTerm) -> bool {
    let contains = |have: &Option<Vec<_>>, want: &Option<Vec<_>>| {
        want.iter().flatten().all(|w| have.iter().flatten().any(|h| h == w))
    };
    contains(&term.match_expressions, &allowed.match_expressions)
        && contains(&term.match_fields, &allowed.match_fields)
}

/// Kubernetes defaults an omitted operator to Equal; empty optional strings
/// and list ordering do not change the scheduling permission.
fn same_toleration(have: &Toleration, want: &Toleration) -> bool {
    have.key.as_deref().unwrap_or_default() == want.key.as_deref().unwrap_or_default()
        && have.operator.as_deref().unwrap_or("Equal")
            == want.operator.as_deref().unwrap_or("Equal")
        && have.value.as_deref().unwrap_or_default() == want.value.as_deref().unwrap_or_default()
        && have.effect.as_deref().unwrap_or_default() == want.effect.as_deref().unwrap_or_default()
        && have.toleration_seconds == want.toleration_seconds
}

/// Only Pods get admission defaults. Never permit these additions on a Job
/// template, where they would hide profile drift. Custom admission additions
/// belong in the operator's profile.
fn standard_admission_toleration(t: &Toleration, declared: &[Toleration]) -> bool {
    // The API server skips a node-health default when the profile already
    // covers that taint. An additional, longer duration would widen the policy.
    if declared.iter().any(|expected| {
        (expected.key.as_deref().unwrap_or_default().is_empty() || expected.key == t.key)
            && (expected.effect.as_deref().unwrap_or_default().is_empty()
                || expected.effect == t.effect)
    }) {
        return false;
    }
    if t.operator.as_deref() != Some("Exists") || !t.value.as_deref().unwrap_or_default().is_empty()
    {
        return false;
    }
    match (t.key.as_deref(), t.effect.as_deref()) {
        (
            Some("node.kubernetes.io/not-ready" | "node.kubernetes.io/unreachable"),
            Some("NoExecute"),
        ) => {
            // DefaultTolerationSeconds is configurable on the API server.
            t.toleration_seconds.is_some_and(|seconds| seconds >= 0)
        }
        (Some("node.kubernetes.io/memory-pressure"), Some("NoSchedule")) => {
            t.toleration_seconds.is_none()
        }
        _ => false,
    }
}

fn check_tolerations(
    spec: &PodSpec,
    profile: &WorkerProfileSpec,
    admitted_pod: bool,
) -> Result<(), String> {
    let have = spec.tolerations.as_deref().unwrap_or_default();
    let want = profile.tolerations.as_deref().unwrap_or_default();
    if want.iter().any(|expected| !have.iter().any(|actual| same_toleration(actual, expected))) {
        return Err("tolerations are missing an entry from the profile".to_owned());
    }
    if have.iter().any(|actual| {
        !(want.iter().any(|expected| same_toleration(actual, expected))
            || admitted_pod && standard_admission_toleration(actual, want))
    }) {
        return Err("tolerations include an entry not allowed by the profile".to_owned());
    }
    Ok(())
}

/// Why a Job's immutable pod template no longer conforms to `profile`, or
/// `None` if it still does.
#[must_use]
pub fn template_drift(template: &PodTemplateSpec, profile: &WorkerProfileSpec) -> Option<String> {
    let spec = template.spec.as_ref()?;
    let worker_name = template
        .metadata
        .as_ref()
        .and_then(|m| m.annotations.as_ref())
        .and_then(|a| a.get(ANNOTATION_WORKER_CONTAINER))
        .map_or(DEFAULT_WORKER_CONTAINER, String::as_str);
    let worker = spec.containers.iter().find(|c| c.name == worker_name)?;
    let annotations = template.metadata.as_ref().and_then(|m| m.annotations.as_ref());
    check_template_conformance(spec, worker, profile)
        .and_then(|()| check_posture_annotation(annotations, profile))
        .and_then(|()| check_placement_template(annotations, profile))
        .err()
}

/// A template names its guard Service exactly when the profile places the
/// guard in a pod.
fn check_placement_template(
    annotations: Option<&BTreeMap<String, String>>,
    profile: &WorkerProfileSpec,
) -> Result<(), String> {
    let stamped = annotations.is_some_and(|a| a.contains_key(ANNOTATION_GUARD_SERVICE));
    match (profile.guard_placement() == GuardPlacement::Pod, stamped) {
        (true, false) => Err("the profile now places the guard in a pod".to_owned()),
        (false, true) => Err("the profile no longer places the guard in a pod".to_owned()),
        _ => Ok(()),
    }
}

/// Worker `envFrom` must be exactly the profile's — the envelope never adds
/// `envFrom` to the worker, so any extra source is a raw dispatch override.
fn check_worker_env_from(
    worker: &Container,
    worker_name: &str,
    profile: &WorkerProfileSpec,
) -> Result<(), String> {
    if worker.env_from != profile.env_from {
        return Err(format!(
            "worker container `{worker_name}` envFrom does not match the profile — the dispatch \
             must not add env sources to the worker"
        ));
    }
    Ok(())
}

/// Worker volumeMounts must be exactly the profile's mounts ∪ the envelope's
/// worker mounts (plus the gpg-agent mount under `gpgSigning`). An extra mount
/// is a raw override; a missing one means the envelope didn't land.
fn check_worker_mounts(
    worker: &Container,
    worker_name: &str,
    profile: &WorkerProfileSpec,
) -> Result<(), String> {
    let mut want: BTreeSet<&str> = if profile.guard_placement() == GuardPlacement::Pod {
        EXTERNAL_GUARD_WORKER_VOLUMES.into_iter().collect()
    } else {
        worker_envelope_mounts(profile.posture()).into_iter().collect()
    };
    if profile.gpg_signing && profile.guard_placement() == GuardPlacement::Sidecar {
        want.insert(VOL_GPG_AGENT);
    }
    for m in profile.volume_mounts.iter().flatten() {
        want.insert(m.name.as_str());
    }
    let have: BTreeSet<&str> = worker
        .volume_mounts
        .iter()
        .flatten()
        .map(|m| m.name.as_str())
        .filter(|n| !is_api_server_injected(n))
        .collect();
    if let Some(extra) = have.difference(&want).next() {
        return Err(format!(
            "worker container `{worker_name}` mounts `{extra}` — not part of the profile or the \
             injected envelope (raw override rejected)"
        ));
    }
    if let Some(missing) = want.difference(&have).next() {
        return Err(format!(
            "worker container `{worker_name}` is missing expected volumeMount `{missing}`"
        ));
    }
    Ok(())
}

fn check_name_sets(
    spec: &PodSpec,
    worker_name: &str,
    profile: &WorkerProfileSpec,
) -> Result<(), String> {
    let mut want_containers: BTreeSet<&str> = BTreeSet::new();
    want_containers.insert(worker_name);
    for c in profile.containers.iter().flatten() {
        want_containers.insert(c.name.as_str());
    }
    let have_containers: BTreeSet<&str> = spec.containers.iter().map(|c| c.name.as_str()).collect();
    diff_names("container", &want_containers, &have_containers)?;

    let mut want_inits: BTreeSet<&str> = BTreeSet::new();
    if profile.guard_placement() == GuardPlacement::Sidecar {
        want_inits.insert(NET_INIT_CONTAINER);
        want_inits.insert(GUARD_PROXY_CONTAINER);
    }
    for c in profile.init_containers.iter().flatten() {
        want_inits.insert(c.name.as_str());
    }
    let have_inits: BTreeSet<&str> =
        spec.init_containers.iter().flatten().map(|c| c.name.as_str()).collect();
    diff_names("initContainer", &want_inits, &have_inits)
}

const ENVELOPE_VOLUMES: [&str; 8] = [
    VOL_HOME,
    VOL_OVERLAY,
    VOL_GUARD_STATE,
    VOL_PROXY_POLICY,
    VOL_GUARD_PROXY_INJECT,
    VOL_GUARD_PROXY_CA,
    VOL_GUARD_PROXY_SA_TOKEN,
    VOL_GPG_AGENT,
];

fn check_volumes(spec: &PodSpec, profile: &WorkerProfileSpec) -> Result<(), String> {
    let mut want: BTreeSet<&str> = if profile.guard_placement() == GuardPlacement::Pod {
        EXTERNAL_GUARD_WORKER_VOLUMES.into_iter().collect()
    } else {
        let mut sidecar: BTreeSet<&str> =
            ENVELOPE_VOLUMES.into_iter().filter(|v| *v != VOL_GPG_AGENT).collect();
        if !has_overlay(profile.posture()) {
            sidecar.remove(VOL_OVERLAY);
        }
        if profile.gpg_signing {
            sidecar.insert(VOL_GPG_AGENT);
        }
        sidecar
    };
    for v in profile.volumes.iter().flatten() {
        want.insert(v.name.as_str());
    }
    let identity: BTreeSet<&str> =
        profile.guard.iter().flat_map(GuardSpec::identity_volumes).collect();
    let have: BTreeSet<&str> = spec
        .volumes
        .iter()
        .flatten()
        .map(|v| v.name.as_str())
        .filter(|n| !is_api_server_injected(n) && !identity.contains(n))
        .collect();
    diff_names("volume", &want, &have)
}

/// A cloud identity volume is injected by the identity webhook (absent until
/// it runs), must be a token source, and only the guard-proxy may mount it.
fn check_cloud_identity(spec: &PodSpec, profile: &WorkerProfileSpec) -> Result<(), String> {
    let identity: BTreeSet<&str> =
        profile.guard.iter().flat_map(GuardSpec::identity_volumes).collect();
    for volume in spec.volumes.iter().flatten().filter(|v| identity.contains(v.name.as_str())) {
        if !is_identity_token_source(volume) {
            return Err(format!(
                "cloud identity volume `{}` is not a projected service-account token or a \
                 read-only CSI volume",
                volume.name
            ));
        }
    }
    let holder = spec
        .containers
        .iter()
        .chain(spec.init_containers.iter().flatten())
        .filter(|c| c.name != GUARD_PROXY_CONTAINER)
        .find_map(|c| {
            c.volume_mounts
                .iter()
                .flatten()
                .find(|m| identity.contains(m.name.as_str()))
                .map(|m| (c.name.as_str(), m.name.as_str()))
        });
    if let Some((container, volume)) = holder {
        return Err(format!(
            "container `{container}` mounts cloud identity volume `{volume}` — only \
             `{GUARD_PROXY_CONTAINER}` may hold it; have the identity webhook skip `{container}` \
             (e.g. `eks.amazonaws.com/skip-containers` in podAnnotations)"
        ));
    }
    Ok(())
}

fn is_identity_token_source(volume: &Volume) -> bool {
    let token_only = |s: &VolumeProjection| {
        s.service_account_token.is_some()
            && *s
                == VolumeProjection {
                    service_account_token: s.service_account_token.clone(),
                    ..VolumeProjection::default()
                }
    };
    let projected_token = volume.projected.as_ref().is_some_and(|p| {
        p.sources.as_ref().is_some_and(|s| !s.is_empty() && s.iter().all(token_only))
    });
    let read_only_csi = volume.csi.as_ref().is_some_and(|c| c.read_only == Some(true));
    let only_that_source = *volume
        == Volume {
            name: volume.name.clone(),
            projected: volume.projected.clone(),
            csi: volume.csi.clone(),
            ..Volume::default()
        };
    (projected_token || read_only_csi) && only_that_source
}

/// Projected SA-token volume/mounts the API server itself adds during
/// admission — exempt from raw-override rejection.
fn is_api_server_injected(name: &str) -> bool {
    name.starts_with("kube-api-access-")
}

fn diff_names(kind: &str, want: &BTreeSet<&str>, have: &BTreeSet<&str>) -> Result<(), String> {
    if let Some(extra) = have.difference(want).next() {
        return Err(format!(
            "unexpected {kind} `{extra}` — not part of the profile or the injected envelope (raw \
             override rejected)"
        ));
    }
    if let Some(missing) = want.difference(have).next() {
        return Err(format!("expected {kind} `{missing}` is absent from the pod"));
    }
    Ok(())
}

/// Payload env is agent-influenced by design, so env *names* are not policed.
/// Instead: reject `valueFrom` refs the profile itself does not declare (no
/// mounting cluster secrets via env) other than the pod's own per-dispatch env
/// Secret, and reject secret-ref-shaped literals.
fn check_worker_env(
    worker: &Container,
    worker_name: &str,
    profile: &WorkerProfileSpec,
) -> Result<(), String> {
    for env in worker.env.iter().flatten() {
        if let Some(value_from) = &env.value_from {
            // fieldRef/resourceFieldRef reach only the pod's own metadata, so
            // they stay exempt from the cluster-data smuggling check.
            let smuggled = match (&value_from.secret_key_ref, &value_from.config_map_key_ref) {
                (Some(sk), _) => !profile.env.iter().flatten().any(|p| {
                    p.name == env.name
                        && p.value_from
                            .as_ref()
                            .and_then(|v| v.secret_key_ref.as_ref())
                            .is_some_and(|d| d.name == sk.name && d.key == sk.key)
                }),
                (None, Some(ck)) => !profile.env.iter().flatten().any(|p| {
                    p.name == env.name
                        && p.value_from
                            .as_ref()
                            .and_then(|v| v.config_map_key_ref.as_ref())
                            .is_some_and(|d| d.name == ck.name && d.key == ck.key)
                }),
                (None, None) => false,
            };
            if smuggled {
                return Err(format!(
                    "worker env `{}` uses a valueFrom reference not present in the profile — the \
                     dispatch must not mount cluster secrets into `{worker_name}`",
                    env.name
                ));
            }
        }
        if let Some(value) = &env.value
            && let Some(prefix) = secret_ref_prefix(value)
        {
            return Err(format!(
                "worker env `{}` is a secret-ref-shaped literal (`{prefix}…`) — secret refs are \
                 resolved by the guard-proxy, never passed through worker env",
                env.name
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::{self, EnvelopeConfig, default_sidecar_image};
    use std::collections::HashMap;

    struct MapSource(HashMap<String, WorkerProfileSpec>);

    #[async_trait::async_trait]
    impl ProfileSource for MapSource {
        async fn get(
            &self,
            _namespace: &str,
            name: &str,
        ) -> anyhow::Result<Option<WorkerProfileSpec>> {
            Ok(self.0.get(name).cloned())
        }
    }

    fn source(name: &str, profile: WorkerProfileSpec) -> MapSource {
        let mut m = HashMap::new();
        m.insert(name.to_owned(), profile);
        MapSource(m)
    }

    fn lean_profile() -> WorkerProfileSpec {
        serde_json::from_value(serde_json::json!({
            "image": "registry.example.com/worker:latest",
            "serviceAccountName": "worker-lean",
            "env": [{ "name": "LOG_LEVEL", "value": "info" }],
        }))
        .unwrap()
    }

    /// Instantiate a pod the way `spawn.rs` does, then apply the mutating
    /// envelope — a faithful, admissible pod.
    fn dispatched_pod(profile_name: &str, profile: &WorkerProfileSpec) -> Pod {
        let worker_name = profile.worker_container_name();
        let mut worker = serde_json::Map::new();
        worker.insert("name".into(), serde_json::json!(worker_name));
        worker.insert("image".into(), serde_json::json!(profile.image));
        if let Some(command) = &profile.command {
            worker.insert("command".into(), serde_json::to_value(command).unwrap());
        }
        if let Some(args) = &profile.args {
            worker.insert("args".into(), serde_json::to_value(args).unwrap());
        }
        let mut env: Vec<serde_json::Value> =
            profile.env.iter().flatten().map(|e| serde_json::to_value(e).unwrap()).collect();
        env.push(serde_json::json!({ "name": "SESSION_ID", "value": "s1" }));
        env.push(serde_json::json!({ "name": "TASK_ID", "value": "s1" }));
        worker.insert("env".into(), serde_json::Value::Array(env));
        if let Some(env_from) = &profile.env_from {
            worker.insert("envFrom".into(), serde_json::to_value(env_from).unwrap());
        }
        if let Some(mounts) = &profile.volume_mounts {
            worker.insert("volumeMounts".into(), serde_json::to_value(mounts).unwrap());
        }

        let mut containers = vec![serde_json::Value::Object(worker)];
        for c in profile.containers.iter().flatten() {
            containers.push(serde_json::to_value(c).unwrap());
        }

        let mut pod_spec = serde_json::Map::new();
        pod_spec.insert("restartPolicy".into(), serde_json::json!("Never"));
        pod_spec.insert("automountServiceAccountToken".into(), serde_json::json!(false));
        pod_spec.insert("enableServiceLinks".into(), serde_json::json!(false));
        pod_spec.insert("containers".into(), serde_json::Value::Array(containers));
        if let Some(init) = &profile.init_containers {
            pod_spec.insert("initContainers".into(), serde_json::to_value(init).unwrap());
        }
        if let Some(volumes) = &profile.volumes {
            pod_spec.insert("volumes".into(), serde_json::to_value(volumes).unwrap());
        }
        if let Some(tolerations) = &profile.tolerations {
            pod_spec.insert("tolerations".into(), serde_json::to_value(tolerations).unwrap());
        }
        if let Some(ns) = &profile.node_selector {
            pod_spec.insert("nodeSelector".into(), serde_json::to_value(ns).unwrap());
        }
        if let Some(affinity) = &profile.affinity {
            pod_spec.insert("affinity".into(), serde_json::to_value(affinity).unwrap());
        }
        if let Some(pc) = profile.priority_class_name() {
            pod_spec.insert("priorityClassName".into(), serde_json::json!(pc));
        }
        if let Some(rc) = &profile.runtime_class_name {
            pod_spec.insert("runtimeClassName".into(), serde_json::json!(rc));
        }
        if let Some(sa) = &profile.service_account_name {
            pod_spec.insert("serviceAccountName".into(), serde_json::json!(sa));
        }

        let mut annotations = serde_json::Map::new();
        for (k, v) in
            profile.pod_annotations.iter().chain(profile.pod_metadata_annotations()).flatten()
        {
            annotations.insert(k.clone(), serde_json::json!(v));
        }
        annotations.insert(ANNOTATION_WORKER_CONTAINER.into(), serde_json::json!(worker_name));
        let mut labels: serde_json::Map<String, serde_json::Value> = profile
            .pod_labels()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), serde_json::json!(v)))
            .collect();
        labels.insert(LABEL_WORKER_PROFILE.into(), serde_json::json!(profile_name));
        if profile.gpg_signing {
            annotations.insert(crate::ANNOTATION_GPG_SIGNING.into(), serde_json::json!("true"));
        }
        if let Some(posture) = profile.posture().annotation() {
            annotations.insert(ANNOTATION_POSTURE.into(), serde_json::json!(posture));
        }

        let pod: Pod = serde_json::from_value(serde_json::json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": "worker-pod",
                "namespace": "workers",
                "labels": labels,
                "annotations": annotations,
            },
            "spec": pod_spec,
        }))
        .unwrap();

        let cfg = EnvelopeConfig {
            sidecar_image: default_sidecar_image(),
            worker_container: worker_name.to_owned(),
            guard_identity: None,
            gpg: profile.gpg_signing,
            guard: profile.guard.clone(),
            posture: profile.posture(),
            dispatched: false,
            exec_interception: profile.exec_interception(),
            human_gate: profile.human_gate,
            dns_resolver: envelope::DEFAULT_DNS_RESOLVER.to_owned(),
            sidecar_resources: profile.sidecar_resources.clone(),
        };
        envelope::inject(&pod, &cfg)
    }

    fn worker_mut(pod: &mut Pod) -> &mut Container {
        let name = worker_container_name(pod).to_owned();
        pod.spec.as_mut().unwrap().containers.iter_mut().find(|c| c.name == name).unwrap()
    }

    async fn decide(pod: &Pod, src: &dyn ProfileSource) -> Decision {
        validate(pod, "workers", src).await
    }

    fn deny_msg(d: Decision) -> String {
        match d {
            Decision::Deny(m) => m,
            Decision::Allow => panic!("expected Deny, got Allow"),
        }
    }

    #[tokio::test]
    async fn faithful_dispatched_pod_is_allowed() {
        let pod = dispatched_pod("lean", &lean_profile());
        let src = source("lean", lean_profile());
        assert!(matches!(decide(&pod, &src).await, Decision::Allow));
    }

    fn guard_pod_profile(posture: &str) -> WorkerProfileSpec {
        let mut profile = lean_profile();
        profile.posture = serde_json::from_value(serde_json::json!(posture)).unwrap();
        profile.guard =
            Some(GuardSpec { placement: Some(GuardPlacement::Pod), ..GuardSpec::default() });
        profile
    }

    #[tokio::test]
    async fn a_pod_placed_guard_worker_is_allowed_without_net_init_or_sidecar() {
        let profile = guard_pod_profile("nonroot");
        let pod = dispatched_pod("canary", &profile);
        assert!(matches!(decide(&pod, &source("canary", profile)).await, Decision::Allow));
    }

    #[test]
    fn the_guard_pod_example_profile_is_admissible() {
        let profile: crate::WorkerProfile = serde_norway::from_str(include_str!(
            "../../../deploy/examples/guard-pod/workerprofile.yaml"
        ))
        .unwrap();
        assert_eq!(profile.spec.guard_placement(), GuardPlacement::Pod);
        assert_eq!(check_placement(&profile.spec), Ok(()));
        assert_eq!(check_posture(&profile.spec), Ok(()));
    }

    #[tokio::test]
    async fn a_pod_placed_guard_needs_a_nonroot_worker() {
        let profile = guard_pod_profile("root");
        assert!(check_placement(&profile).is_err());
        let pod = dispatched_pod("canary", &profile);
        let msg = deny_msg(decide(&pod, &source("canary", profile)).await);
        assert!(msg.contains("spec.guard.placement"), "{msg}");
    }

    #[tokio::test]
    async fn a_sidecar_pod_does_not_pass_for_a_pod_placed_profile_or_back() {
        let pod_profile = guard_pod_profile("nonroot");
        let mut sidecar_profile = pod_profile.clone();
        sidecar_profile.guard = None;
        let sidecar_pod = dispatched_pod("canary", &sidecar_profile);
        let msg = deny_msg(decide(&sidecar_pod, &source("canary", pod_profile.clone())).await);
        assert!(msg.contains("unexpected"), "{msg}");
        let external_pod = dispatched_pod("canary", &pod_profile);
        let msg = deny_msg(decide(&external_pod, &source("canary", sidecar_profile)).await);
        assert!(msg.contains("absent") || msg.contains("unexpected"), "{msg}");
    }

    #[tokio::test]
    async fn a_pod_that_automounts_the_sa_token_is_denied() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        pod.spec.as_mut().unwrap().automount_service_account_token = None;
        let src = source("lean", lean_profile());
        let msg = deny_msg(decide(&pod, &src).await);
        assert!(msg.contains("automountServiceAccountToken"), "{msg}");
    }

    #[tokio::test]
    async fn a_pod_with_service_links_is_denied() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        pod.spec.as_mut().unwrap().enable_service_links = None;
        let src = source("lean", lean_profile());
        let msg = deny_msg(decide(&pod, &src).await);
        assert!(msg.contains("enableServiceLinks"), "{msg}");
    }

    #[tokio::test]
    async fn api_server_injected_sa_token_volume_is_tolerated() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        let spec = pod.spec.as_mut().unwrap();
        spec.volumes.get_or_insert_default().push(k8s_openapi::api::core::v1::Volume {
            name: "kube-api-access-hw82n".into(),
            ..Default::default()
        });
        for c in &mut spec.containers {
            c.volume_mounts.get_or_insert_default().push(k8s_openapi::api::core::v1::VolumeMount {
                name: "kube-api-access-hw82n".into(),
                mount_path: "/var/run/secrets/kubernetes.io/serviceaccount".into(),
                ..Default::default()
            });
        }
        let src = source("lean", lean_profile());
        assert!(matches!(decide(&pod, &src).await, Decision::Allow));
    }

    #[test]
    fn template_tolerations_ignore_order_and_defaults_but_detect_missing_entries() {
        let profile: WorkerProfileSpec = serde_json::from_value(serde_json::json!({
            "image": "example.com/worker:latest",
            "tolerations": [
                {"key": "dedicated", "value": "cctui-worker", "effect": "NoSchedule"},
                {"key": "node.kubernetes.io/unreachable", "operator": "Exists", "effect": "NoExecute", "tolerationSeconds": 30}
            ]
        })).unwrap();
        let mut spec = dispatched_pod("tainted", &profile).spec.unwrap();
        let entries = spec.tolerations.as_mut().unwrap();
        entries[0].operator = Some("Equal".into());
        entries.reverse();
        assert!(check_tolerations(&spec, &profile, false).is_ok());
        spec.tolerations.as_mut().unwrap().remove(0);
        assert!(check_tolerations(&spec, &profile, true).unwrap_err().contains("missing"));

        let empty = lean_profile();
        spec.tolerations = Some(vec![]);
        assert!(check_tolerations(&spec, &empty, false).is_ok());
        spec.tolerations = Some(
            serde_json::from_value(serde_json::json!([{
                "key": "node.kubernetes.io/not-ready", "operator": "Exists",
                "effect": "NoExecute", "tolerationSeconds": 300
            }]))
            .unwrap(),
        );
        assert!(check_tolerations(&spec, &empty, true).is_ok());
        assert!(check_tolerations(&spec, &empty, false).is_err());
    }

    #[tokio::test]
    async fn tolerations_cannot_be_added_or_broadened_outside_the_profile() {
        let profile: WorkerProfileSpec = serde_json::from_value(serde_json::json!({
            "image": "example.com/worker:latest",
            "tolerations": [{"key": "dedicated", "value": "cctui-worker", "effect": "NoSchedule"}]
        }))
        .unwrap();
        let mut pod = dispatched_pod("tainted", &profile);
        // Model the API server defaulting Equal and reordering the list.
        pod.spec.as_mut().unwrap().tolerations = Some(serde_json::from_value(serde_json::json!([
            {"key": "dedicated", "operator": "Equal", "value": "cctui-worker", "effect": "NoSchedule"}
        ])).unwrap());
        let src = source("tainted", profile);
        assert!(matches!(decide(&pod, &src).await, Decision::Allow));
        pod.spec.as_mut().unwrap().tolerations.as_mut().unwrap()[0].operator =
            Some("Exists".into());
        assert!(deny_msg(decide(&pod, &src).await).contains("tolerations"));
    }

    #[tokio::test]
    async fn admission_defaults_cannot_broaden_an_explicit_node_health_toleration() {
        let profile: WorkerProfileSpec = serde_json::from_value(serde_json::json!({
            "image": "example.com/worker:latest",
            "tolerations": [{"key": "node.kubernetes.io/unreachable", "operator": "Exists",
                "effect": "NoExecute", "tolerationSeconds": 30}]
        }))
        .unwrap();
        let mut pod = dispatched_pod("bounded", &profile);
        let src = source("bounded", profile);
        assert!(matches!(decide(&pod, &src).await, Decision::Allow));
        pod.spec.as_mut().unwrap().tolerations.as_mut().unwrap().push(
            serde_json::from_value(serde_json::json!({"key": "node.kubernetes.io/unreachable",
                "operator": "Exists", "effect": "NoExecute", "tolerationSeconds": 300}))
            .unwrap(),
        );
        assert!(deny_msg(decide(&pod, &src).await).contains("tolerations"));
    }

    #[tokio::test]
    async fn only_bounded_standard_admission_tolerations_are_allowed() {
        let src = source("lean", lean_profile());
        for (toleration, allowed) in [
            (
                serde_json::json!({"key": "node.kubernetes.io/not-ready", "operator": "Exists", "effect": "NoExecute", "tolerationSeconds": 300}),
                true,
            ),
            (
                serde_json::json!({"key": "node.kubernetes.io/unreachable", "operator": "Exists", "effect": "NoExecute", "tolerationSeconds": 30}),
                true,
            ),
            (
                serde_json::json!({"key": "node.kubernetes.io/memory-pressure", "operator": "Exists", "effect": "NoSchedule"}),
                true,
            ),
            (
                serde_json::json!({"key": "node.kubernetes.io/unreachable", "operator": "Exists", "effect": "NoExecute"}),
                false,
            ),
            (
                serde_json::json!({"key": "dedicated", "operator": "Exists", "effect": "NoSchedule"}),
                false,
            ),
            (serde_json::json!({"operator": "Exists"}), false),
        ] {
            let mut pod = dispatched_pod("lean", &lean_profile());
            pod.spec.as_mut().unwrap().tolerations =
                Some(serde_json::from_value(serde_json::json!([toleration])).unwrap());
            assert_eq!(
                matches!(decide(&pod, &src).await, Decision::Allow),
                allowed,
                "{toleration}"
            );
        }
    }

    #[tokio::test]
    async fn full_stack_dispatched_pod_is_allowed() {
        let profile: WorkerProfileSpec = serde_json::from_value(serde_json::json!({
            "image": "registry.example.com/worker:latest",
            "command": ["/entrypoint"],
            "args": ["--serve"],
            "workerContainer": "agent",
            "serviceAccountName": "worker-full",
            "gpgSigning": true,
            "runtimeClassName": "gvisor",
            "nodeSelector": { "kubernetes.io/arch": "amd64" },
            "env": [{
                "name": "REGISTRY_TOKEN",
                "valueFrom": { "secretKeyRef": { "name": "reg", "key": "token" } }
            }],
            "envFrom": [{ "configMapRef": { "name": "worker-config" } }],
            "volumeMounts": [
                { "name": "logs", "mountPath": "/var/log/worker" },
                { "name": "shim", "mountPath": "/usr/local/bin/shim.sh", "subPath": "shim.sh" }
            ],
            "podAnnotations": { "example.dev/role": "worker" },
            "volumes": [
                { "name": "db-data", "emptyDir": {} },
                { "name": "logs", "emptyDir": {} },
                { "name": "shim", "configMap": { "name": "worker-shim" } }
            ],
            "initContainers": [{ "name": "migrate", "image": "registry.example.com/m:1" }],
            "containers": [{ "name": "db", "image": "registry.example.com/postgres:16" }],
        }))
        .unwrap();
        let pod = dispatched_pod("full", &profile);
        let src = source("full", profile);
        assert!(matches!(decide(&pod, &src).await, Decision::Allow));
    }

    #[tokio::test]
    async fn worker_env_from_not_in_profile_is_denied() {
        use k8s_openapi::api::core::v1::{ConfigMapEnvSource, EnvFromSource};
        let mut pod = dispatched_pod("lean", &lean_profile());
        worker_mut(&mut pod).env_from.get_or_insert_with(Vec::new).push(EnvFromSource {
            config_map_ref: Some(ConfigMapEnvSource {
                name: "smuggled-config".to_owned(),
                optional: None,
            }),
            ..EnvFromSource::default()
        });
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("envFrom"));
    }

    #[tokio::test]
    async fn extra_worker_mount_is_denied() {
        use k8s_openapi::api::core::v1::VolumeMount;
        let mut pod = dispatched_pod("lean", &lean_profile());
        worker_mut(&mut pod).volume_mounts.get_or_insert_with(Vec::new).push(VolumeMount {
            name: "smuggled".to_owned(),
            mount_path: "/smuggled".to_owned(),
            ..VolumeMount::default()
        });
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("smuggled"));
    }

    #[tokio::test]
    async fn unlabeled_pod_is_allowed() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        pod.metadata.labels = None;
        let src = source("lean", lean_profile());
        assert!(matches!(decide(&pod, &src).await, Decision::Allow));
    }

    #[tokio::test]
    async fn uninjected_profiled_pod_is_denied() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        pod.metadata.annotations.as_mut().unwrap().remove(ANNOTATION_ENVELOPE_INJECTED);
        let src = source("lean", lean_profile());
        let msg = deny_msg(decide(&pod, &src).await);
        assert!(msg.contains("marker"), "{msg}");
    }

    #[tokio::test]
    async fn missing_profile_is_denied() {
        let pod = dispatched_pod("lean", &lean_profile());
        let src = MapSource(HashMap::new());
        let msg = deny_msg(decide(&pod, &src).await);
        assert!(msg.contains("not found"), "{msg}");
    }

    #[tokio::test]
    async fn privileged_worker_is_denied() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        worker_mut(&mut pod).security_context.as_mut().unwrap().privileged = Some(true);
        let src = source("lean", lean_profile());
        let msg = deny_msg(decide(&pod, &src).await);
        assert!(msg.contains("privileged"), "{msg}");
    }

    #[tokio::test]
    async fn host_pid_is_denied() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        pod.spec.as_mut().unwrap().host_pid = Some(true);
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("hostPID"));
    }

    #[tokio::test]
    async fn worker_running_as_proxy_uid_is_denied() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        worker_mut(&mut pod).security_context.as_mut().unwrap().run_as_user = Some(PROXY_UID);
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("1337"));
    }

    #[tokio::test]
    async fn extra_capability_is_denied() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        worker_mut(&mut pod)
            .security_context
            .as_mut()
            .unwrap()
            .capabilities
            .as_mut()
            .unwrap()
            .add
            .as_mut()
            .unwrap()
            .push("NET_RAW".to_owned());
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("NET_RAW"));
    }

    fn exec_profile(value: &str) -> WorkerProfileSpec {
        let mut profile = lean_profile();
        profile.env.get_or_insert_with(Vec::new).push(
            serde_json::from_value(serde_json::json!({ "name": GUARD_EXEC_ENV, "value": value }))
                .unwrap(),
        );
        profile
    }

    fn worker_caps(pod: &mut Pod) -> &mut Vec<String> {
        worker_mut(pod)
            .security_context
            .as_mut()
            .unwrap()
            .capabilities
            .as_mut()
            .unwrap()
            .add
            .as_mut()
            .unwrap()
    }

    #[tokio::test]
    async fn exec_interception_profile_may_add_sys_ptrace() {
        let profile = exec_profile("1");
        assert!(profile.exec_interception());
        let mut pod = dispatched_pod("exec", &profile);
        assert!(worker_caps(&mut pod).contains(&EXEC_INTERCEPTION_CAP.to_owned()));
        assert!(matches!(decide(&pod, &source("exec", profile)).await, Decision::Allow));
    }

    #[tokio::test]
    async fn sys_ptrace_without_the_exec_interception_opt_in_is_denied() {
        let profiles = [lean_profile(), exec_profile("true"), exec_profile("0"), exec_profile("")];
        for profile in profiles {
            assert!(!profile.exec_interception());
            let mut pod = dispatched_pod("lean", &profile);
            assert!(!worker_caps(&mut pod).contains(&EXEC_INTERCEPTION_CAP.to_owned()));
            worker_caps(&mut pod).push(EXEC_INTERCEPTION_CAP.to_owned());
            let msg = deny_msg(decide(&pod, &source("lean", profile)).await);
            assert!(
                msg.contains(EXEC_INTERCEPTION_CAP) && msg.contains("exec interception"),
                "{msg}"
            );
        }
    }

    #[tokio::test]
    async fn sys_ptrace_on_a_nonroot_worker_is_denied() {
        let mut profile = exec_profile("1");
        profile.posture = Some(Posture::Nonroot);
        let mut pod = dispatched_pod("exec", &profile);
        let sc = worker_mut(&mut pod).security_context.as_mut().unwrap();
        sc.capabilities.as_mut().unwrap().add = Some(vec![EXEC_INTERCEPTION_CAP.to_owned()]);
        let msg = deny_msg(decide(&pod, &source("exec", profile)).await);
        assert!(msg.contains(EXEC_INTERCEPTION_CAP), "{msg}");
    }

    #[test]
    fn a_nonroot_profile_cannot_opt_into_exec_interception() {
        let mut profile = exec_profile("1");
        profile.posture = Some(Posture::Nonroot);
        let msg = check_posture(&profile).unwrap_err();
        assert!(msg.contains(GUARD_EXEC_ENV) && msg.contains("posture root"), "{msg}");
        profile.posture = Some(Posture::Root);
        assert_eq!(check_posture(&profile), Ok(()));
    }

    #[tokio::test]
    async fn hostpath_mounted_into_worker_is_denied() {
        use k8s_openapi::api::core::v1::{HostPathVolumeSource, Volume, VolumeMount};
        let mut pod = dispatched_pod("lean", &lean_profile());
        let spec = pod.spec.as_mut().unwrap();
        spec.volumes.get_or_insert_with(Vec::new).push(Volume {
            name: "hostroot".to_owned(),
            host_path: Some(HostPathVolumeSource { path: "/".to_owned(), type_: None }),
            ..Volume::default()
        });
        let worker = worker_mut(&mut pod);
        worker.volume_mounts.get_or_insert_with(Vec::new).push(VolumeMount {
            name: "hostroot".to_owned(),
            mount_path: "/host".to_owned(),
            ..VolumeMount::default()
        });
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("hostPath"));
    }

    #[tokio::test]
    async fn service_account_override_is_denied() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        pod.spec.as_mut().unwrap().service_account_name = Some("privileged-sa".to_owned());
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("serviceAccountName"));
    }

    #[tokio::test]
    async fn extra_container_raw_override_is_denied() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        pod.spec.as_mut().unwrap().containers.push(Container {
            name: "sneaky".to_owned(),
            image: Some("registry.example.com/x:1".to_owned()),
            ..Container::default()
        });
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("sneaky"));
    }

    #[tokio::test]
    async fn extra_volume_raw_override_is_denied() {
        use k8s_openapi::api::core::v1::{EmptyDirVolumeSource, Volume};
        let mut pod = dispatched_pod("lean", &lean_profile());
        pod.spec.as_mut().unwrap().volumes.get_or_insert_with(Vec::new).push(Volume {
            name: "smuggled".to_owned(),
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Volume::default()
        });
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("smuggled"));
    }

    #[tokio::test]
    async fn env_valuefrom_not_in_profile_is_denied() {
        use k8s_openapi::api::core::v1::{EnvVar, EnvVarSource, SecretKeySelector};
        let mut pod = dispatched_pod("lean", &lean_profile());
        worker_mut(&mut pod).env.get_or_insert_with(Vec::new).push(EnvVar {
            name: "STOLEN".to_owned(),
            value: None,
            value_from: Some(EnvVarSource {
                secret_key_ref: Some(SecretKeySelector {
                    name: "cluster-secret".to_owned(),
                    key: "token".to_owned(),
                    optional: None,
                }),
                ..EnvVarSource::default()
            }),
        });
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("valueFrom"));
    }

    fn with_dispatch_secret_ref(pod: &mut Pod, job: &str, secret: &str) {
        use k8s_openapi::api::core::v1::{EnvVar, EnvVarSource, SecretKeySelector};
        pod.metadata
            .labels
            .get_or_insert_with(Default::default)
            .insert("batch.kubernetes.io/job-name".to_owned(), job.to_owned());
        pod.metadata
            .annotations
            .get_or_insert_with(Default::default)
            .insert("cctui.dev/env-secret".to_owned(), secret.to_owned());
        worker_mut(pod).env.get_or_insert_with(Vec::new).push(EnvVar {
            name: "CCTUI_MACHINE_KEY".to_owned(),
            value: None,
            value_from: Some(EnvVarSource {
                secret_key_ref: Some(SecretKeySelector {
                    name: secret.to_owned(),
                    key: "CCTUI_MACHINE_KEY".to_owned(),
                    optional: None,
                }),
                ..EnvVarSource::default()
            }),
        });
    }

    #[tokio::test]
    async fn a_per_dispatch_env_secret_ref_is_denied_even_for_the_jobs_own_name() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        with_dispatch_secret_ref(&mut pod, "cctui-worker-abc", "cctui-worker-abc-env-123");
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("valueFrom"));
    }

    #[tokio::test]
    async fn dispatch_env_secret_of_another_job_is_denied() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        with_dispatch_secret_ref(&mut pod, "cctui-worker-abc", "cluster-secret");
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("valueFrom"));
    }

    #[tokio::test]
    async fn downward_api_fieldref_env_is_allowed() {
        use k8s_openapi::api::core::v1::{EnvVar, EnvVarSource, ObjectFieldSelector};
        let mut pod = dispatched_pod("lean", &lean_profile());
        worker_mut(&mut pod).env.get_or_insert_with(Vec::new).push(EnvVar {
            name: "POD_NAME".to_owned(),
            value: None,
            value_from: Some(EnvVarSource {
                field_ref: Some(ObjectFieldSelector {
                    api_version: Some("v1".to_owned()),
                    field_path: "metadata.name".to_owned(),
                }),
                ..EnvVarSource::default()
            }),
        });
        let src = source("lean", lean_profile());
        assert!(matches!(decide(&pod, &src).await, Decision::Allow));
    }

    #[tokio::test]
    async fn secret_ref_shaped_literal_env_is_denied() {
        use k8s_openapi::api::core::v1::EnvVar;
        let mut pod = dispatched_pod("lean", &lean_profile());
        worker_mut(&mut pod).env.get_or_insert_with(Vec::new).push(EnvVar {
            name: "TOKEN".to_owned(),
            value: Some("vault:secret/data/ci#gh".to_owned()),
            value_from: None,
        });
        let src = source("lean", lean_profile());
        assert!(deny_msg(decide(&pod, &src).await).contains("secret-ref"));
    }

    async fn decide_with_worker_env(value: &str) -> Decision {
        use k8s_openapi::api::core::v1::EnvVar;
        let mut pod = dispatched_pod("lean", &lean_profile());
        worker_mut(&mut pod).env.get_or_insert_with(Vec::new).push(EnvVar {
            name: "TOKEN".to_owned(),
            value: Some(value.to_owned()),
            value_from: None,
        });
        decide(&pod, &source("lean", lean_profile())).await
    }

    #[tokio::test]
    async fn every_guard_proxy_ref_scheme_is_denied_as_worker_env_literal() {
        for value in [
            "vault:secret/data/ci#gh",
            "bao:secret/data/ci#gh",
            "k8s:ns/secret#key",
            "aws-sm:cctui/worker/acme/github",
            "aws-sm:cctui/worker#token",
            "aws-sm:",
            "aws-sm:name#",
        ] {
            let msg = deny_msg(decide_with_worker_env(value).await);
            assert!(msg.contains("secret-ref"), "{value:?}: {msg}");
        }
    }

    const EKS_TOKEN: &str = "eks-pod-identity-token";
    const EKS_MOUNT: &str = "/var/run/secrets/pods.eks.amazonaws.com/serviceaccount";

    fn eks_profile() -> WorkerProfileSpec {
        let mut profile = lean_profile();
        profile.pod_annotations = Some(BTreeMap::from([(
            "eks.amazonaws.com/skip-containers".to_owned(),
            format!("worker,{NET_INIT_CONTAINER}"),
        )]));
        profile.guard = Some(
            serde_json::from_value(serde_json::json!({
                "cloudIdentity": {
                    "volumeMounts": [{ "name": EKS_TOKEN, "mountPath": EKS_MOUNT, "readOnly": true }],
                    "env": [
                        { "name": "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                          "value": "http://169.254.170.23/v1/credentials" },
                        { "name": "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
                          "value": format!("{EKS_MOUNT}/{EKS_TOKEN}") }
                    ]
                }
            }))
            .unwrap(),
        );
        profile
    }

    /// The EKS Pod Identity webhook's mutation (`pkg/handler/handler.go`): the
    /// pod volume and per-container mount are added only when no volume/mount of
    /// that name exists, and `skip-containers` containers are left alone.
    fn eks_pod_identity_mutate(pod: &mut Pod) {
        let skip: Vec<String> = pod
            .metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get("eks.amazonaws.com/skip-containers"))
            .map(|v| v.split(',').map(str::to_owned).collect())
            .unwrap_or_default();
        let spec = pod.spec.as_mut().unwrap();
        let containers =
            spec.containers.iter_mut().chain(spec.init_containers.iter_mut().flatten());
        for c in containers.filter(|c| !skip.contains(&c.name)) {
            let env = c.env.get_or_insert_default();
            if !env.iter().any(|e| e.name.starts_with("AWS_CONTAINER_")) {
                for (name, value) in [
                    ("AWS_CONTAINER_CREDENTIALS_FULL_URI", "http://169.254.170.23/v1/credentials"),
                    ("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE", "/eks/eks-pod-identity-token"),
                ] {
                    env.push(
                        serde_json::from_value(serde_json::json!({"name": name, "value": value}))
                            .unwrap(),
                    );
                }
            }
            let mounts = c.volume_mounts.get_or_insert_default();
            if !mounts.iter().any(|m| m.name == EKS_TOKEN) {
                mounts.push(
                    serde_json::from_value(serde_json::json!({
                        "name": EKS_TOKEN, "mountPath": EKS_MOUNT, "readOnly": true
                    }))
                    .unwrap(),
                );
            }
        }
        let volumes = spec.volumes.get_or_insert_default();
        if !volumes.iter().any(|v| v.name == EKS_TOKEN) {
            volumes.insert(
                0,
                serde_json::from_value(serde_json::json!({
                    "name": EKS_TOKEN,
                    "projected": { "sources": [{ "serviceAccountToken": {
                        "audience": "pods.eks.amazonaws.com",
                        "expirationSeconds": 86400,
                        "path": EKS_TOKEN
                    } }] }
                }))
                .unwrap(),
            );
        }
    }

    fn guard_proxy(pod: &Pod) -> &Container {
        let inits = pod.spec.as_ref().unwrap().init_containers.as_ref().unwrap();
        inits.iter().find(|c| c.name == GUARD_PROXY_CONTAINER).unwrap()
    }

    #[tokio::test]
    async fn eks_pod_identity_after_the_envelope_reaches_only_the_guard_proxy() {
        let mut pod = dispatched_pod("eks", &eks_profile());
        eks_pod_identity_mutate(&mut pod);
        let gp = guard_proxy(&pod);
        let token_mounts = gp.volume_mounts.iter().flatten().filter(|m| m.name == EKS_TOKEN);
        assert_eq!(token_mounts.count(), 1, "EKS must not add a second mount");
        let token_file: Vec<_> = gp
            .env
            .iter()
            .flatten()
            .filter(|e| e.name == "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE")
            .collect();
        assert_eq!(token_file.len(), 1);
        assert_eq!(token_file[0].value.as_deref(), Some(&*format!("{EKS_MOUNT}/{EKS_TOKEN}")));
        assert!(matches!(decide(&pod, &source("eks", eks_profile())).await, Decision::Allow));
    }

    #[tokio::test]
    async fn eks_pod_identity_before_the_envelope_is_allowed() {
        let profile = eks_profile();
        let mut pod = dispatched_pod("eks", &profile);
        let spec = pod.spec.as_mut().unwrap();
        spec.init_containers = None;
        spec.volumes = None;
        eks_pod_identity_mutate(&mut pod);
        let cfg = EnvelopeConfig {
            sidecar_image: default_sidecar_image(),
            worker_container: "worker".to_owned(),
            guard_identity: None,
            gpg: false,
            guard: profile.guard.clone(),
            posture: profile.posture(),
            dispatched: false,
            exec_interception: false,
            human_gate: None,
            dns_resolver: envelope::DEFAULT_DNS_RESOLVER.to_owned(),
            sidecar_resources: None,
        };
        pod.metadata.annotations.as_mut().unwrap().remove(ANNOTATION_ENVELOPE_INJECTED);
        let pod = envelope::inject(&pod, &cfg);
        assert!(guard_proxy(&pod).volume_mounts.iter().flatten().any(|m| m.name == EKS_TOKEN));
        assert!(matches!(decide(&pod, &source("eks", profile)).await, Decision::Allow));
    }

    #[tokio::test]
    async fn identity_reaching_another_container_is_denied() {
        for skip in ["", "worker", NET_INIT_CONTAINER] {
            let mut profile = eks_profile();
            profile
                .pod_annotations
                .as_mut()
                .unwrap()
                .insert("eks.amazonaws.com/skip-containers".to_owned(), skip.to_owned());
            let mut pod = dispatched_pod("eks", &profile);
            eks_pod_identity_mutate(&mut pod);
            let msg = deny_msg(decide(&pod, &source("eks", profile)).await);
            assert!(msg.contains("mounts cloud identity volume"), "{skip}: {msg}");
        }
    }

    #[tokio::test]
    async fn identity_volume_without_a_profile_opt_in_is_denied() {
        let mut profile = eks_profile();
        profile.guard = None;
        let mut pod = dispatched_pod("eks", &profile);
        pod.metadata.annotations.as_mut().unwrap().insert(
            "eks.amazonaws.com/skip-containers".to_owned(),
            format!("worker,{NET_INIT_CONTAINER},{GUARD_PROXY_CONTAINER}"),
        );
        eks_pod_identity_mutate(&mut pod);
        let msg = deny_msg(decide(&pod, &source("eks", profile)).await);
        assert!(msg.contains(&format!("unexpected volume `{EKS_TOKEN}`")), "{msg}");
    }

    #[tokio::test]
    async fn identity_volume_must_be_a_token_source() {
        let mut pod = dispatched_pod("eks", &eks_profile());
        pod.spec.as_mut().unwrap().volumes.get_or_insert_default().push(
            serde_json::from_value(serde_json::json!({
                "name": EKS_TOKEN, "hostPath": { "path": "/var/lib/kubelet" }
            }))
            .unwrap(),
        );
        eks_pod_identity_mutate(&mut pod);
        let msg = deny_msg(decide(&pod, &source("eks", eks_profile())).await);
        assert!(msg.contains("not a projected service-account token"), "{msg}");
    }

    #[test]
    fn identity_token_sources() {
        let vol = |v: serde_json::Value| -> Volume { serde_json::from_value(v).unwrap() };
        let token = serde_json::json!({ "serviceAccountToken": { "path": "t" } });
        let secret = serde_json::json!({ "secret": { "name": "s" } });
        let csi = |ro: bool| serde_json::json!({ "driver": "d", "readOnly": ro });
        assert!(is_identity_token_source(&vol(serde_json::json!({
            "name": "a", "projected": { "sources": [token] } }))));
        assert!(!is_identity_token_source(&vol(serde_json::json!({
            "name": "a", "projected": { "sources": [token, secret] } }))));
        assert!(!is_identity_token_source(&vol(serde_json::json!({
            "name": "a", "projected": { "sources": [] } }))));
        assert!(is_identity_token_source(&vol(
            serde_json::json!({ "name": "a", "csi": csi(true) })
        )));
        assert!(!is_identity_token_source(&vol(
            serde_json::json!({ "name": "a", "csi": csi(false) })
        )));
        assert!(!is_identity_token_source(&vol(serde_json::json!({
            "name": "a", "csi": csi(true), "emptyDir": {} }))));
    }

    #[tokio::test]
    async fn cloud_identity_cannot_name_an_envelope_volume_or_nothing() {
        let msg = deny_msg(
            decide_with_guard(serde_json::json!({ "cloudIdentity": { "volumeMounts": [] } })).await,
        );
        assert!(msg.contains("names no volumeMounts"), "{msg}");
        let msg = deny_msg(
            decide_with_guard(serde_json::json!({ "cloudIdentity": { "volumeMounts": [
                { "name": VOL_GUARD_PROXY_SA_TOKEN, "mountPath": "/x" }
            ] } }))
            .await,
        );
        assert!(msg.contains("is an envelope volume"), "{msg}");
    }

    #[test]
    fn cloud_identity_env_cannot_set_guard_or_dispatch_settings() {
        let guard = |name: &str, value: &str| -> GuardSpec {
            serde_json::from_value(serde_json::json!({ "cloudIdentity": {
                "volumeMounts": [{ "name": "eks-pod-identity-token", "mountPath": "/t" }],
                "env": [{ "name": name, "value": value }]
            } }))
            .unwrap()
        };
        for (name, value, want) in [
            ("GUARD_PROXY_ALLOW_PRIVATE_IPS", "1", "guard-proxy setting"),
            ("GUARD_PROXY_PRIVATE_ALLOW", "db.lan:5432", "guard-proxy setting"),
            ("GUARD_PROXY_SECRET_TTL_SECS", "60", "guard-proxy setting"),
            ("GUARD_PROXY_IDENTITY", "admin", "set per dispatch"),
            ("GUARD_PROXY_HUMAN_GATE", "off", "spec.humanGate"),
            ("CCTUI_DISPATCH_ID", "x", "set per dispatch"),
            ("CCTUI_DISPATCH_SERVER_URL", "http://evil", "set per dispatch"),
        ] {
            let err = check_guard(&guard(name, value)).unwrap_err();
            assert!(err.contains(want) && err.contains("cloudIdentity"), "{name}: {err}");
        }
        assert_eq!(
            check_guard(&guard("AWS_CONTAINER_CREDENTIALS_FULL_URI", "http://169.254.170.23/v1")),
            Ok(())
        );
    }

    #[test]
    fn guard_env_cannot_set_dispatch_settings() {
        for name in ["CCTUI_DISPATCH_ID", "GUARD_PROXY_IDENTITY", "GUARD_PROXY_HUMAN_GATE"] {
            let guard: GuardSpec = serde_json::from_value(
                serde_json::json!({ "env": [{ "name": name, "value": "x" }] }),
            )
            .unwrap();
            assert!(check_guard(&guard).is_err(), "{name}");
        }
    }

    async fn decide_with_guard(guard: serde_json::Value) -> Decision {
        let mut profile = lean_profile();
        profile.guard = Some(serde_json::from_value(guard).unwrap());
        let pod = dispatched_pod("lean", &profile);
        decide(&pod, &source("lean", profile)).await
    }

    #[tokio::test]
    async fn guard_env_and_env_from_overrides_are_allowed() {
        let decision = decide_with_guard(serde_json::json!({
            "envFrom": [{ "configMapRef": { "name": "guard-proxy-env-canary" } }],
            "env": [{ "name": "GUARD_PROXY_SECRET_TTL_SECS", "value": "60" }]
        }))
        .await;
        assert!(matches!(decision, Decision::Allow));
    }

    #[tokio::test]
    async fn guard_env_outside_guard_proxy_namespace_is_denied() {
        for name in ["LOG_LEVEL", "HTTPS_PROXY", "guard_proxy_allow_private_ips", "GUARD_PROXY"] {
            let msg = deny_msg(
                decide_with_guard(serde_json::json!({ "env": [{ "name": name, "value": "x" }] }))
                    .await,
            );
            assert!(msg.contains("spec.guard") && msg.contains(name), "{name}: {msg}");
        }
    }

    #[tokio::test]
    async fn guard_env_cannot_set_the_dispatch_identity() {
        let msg = deny_msg(
            decide_with_guard(serde_json::json!({
                "env": [{ "name": "GUARD_PROXY_IDENTITY", "value": "release-bot" }]
            }))
            .await,
        );
        assert!(msg.contains("per dispatch"), "{msg}");
    }

    #[tokio::test]
    async fn guard_env_cannot_set_the_human_gate() {
        let msg = deny_msg(
            decide_with_guard(serde_json::json!({
                "env": [{ "name": "GUARD_PROXY_HUMAN_GATE", "value": "noPush" }]
            }))
            .await,
        );
        assert!(msg.contains("spec.humanGate"), "{msg}");
    }

    #[tokio::test]
    async fn widening_private_egress_without_allow_private_egress_is_denied() {
        for env in [
            serde_json::json!({ "name": "GUARD_PROXY_ALLOW_PRIVATE_IPS", "value": "1" }),
            serde_json::json!({ "name": "GUARD_PROXY_ALLOW_PRIVATE_IPS", "value": " TRUE " }),
            serde_json::json!({ "name": "GUARD_PROXY_PRIVATE_ALLOW", "value": "git.lan:443" }),
            serde_json::json!({
                "name": "GUARD_PROXY_PRIVATE_ALLOW",
                "valueFrom": { "configMapKeyRef": { "name": "guard-extra", "key": "allow" } }
            }),
        ] {
            let msg = deny_msg(decide_with_guard(serde_json::json!({ "env": [env] })).await);
            assert!(msg.contains("allowPrivateEgress"), "{msg}");
        }
    }

    #[tokio::test]
    async fn widening_private_egress_with_allow_private_egress_is_allowed() {
        let decision = decide_with_guard(serde_json::json!({
            "allowPrivateEgress": true,
            "env": [
                { "name": "GUARD_PROXY_ALLOW_PRIVATE_IPS", "value": "1" },
                { "name": "GUARD_PROXY_PRIVATE_ALLOW", "value": "git.lan:443" }
            ]
        }))
        .await;
        assert!(matches!(decision, Decision::Allow));
    }

    #[tokio::test]
    async fn narrowing_private_egress_needs_no_flag() {
        for env in [
            serde_json::json!({ "name": "GUARD_PROXY_ALLOW_PRIVATE_IPS", "value": "0" }),
            serde_json::json!({ "name": "GUARD_PROXY_ALLOW_PRIVATE_IPS", "value": "" }),
            serde_json::json!({ "name": "GUARD_PROXY_ALLOW_PRIVATE_IPS" }),
            serde_json::json!({ "name": "GUARD_PROXY_PRIVATE_ALLOW", "value": "  " }),
        ] {
            let decision = decide_with_guard(serde_json::json!({ "env": [env.clone()] })).await;
            assert!(matches!(decision, Decision::Allow), "{env} must be allowed");
        }
    }

    fn pod_settings_profile(settings: serde_json::Value) -> WorkerProfileSpec {
        let mut profile = lean_profile();
        profile.pod = Some(serde_json::from_value(settings).unwrap());
        profile
    }

    #[tokio::test]
    async fn pod_labels_annotations_and_priority_class_are_allowed() {
        let profile = pod_settings_profile(serde_json::json!({
            "labels": { "team": "platform", "example.dev/cost-center": "ai" },
            "annotations": { "policy.example.dev/owner": "platform" },
            "priorityClassName": "cctui-workers"
        }));
        let pod = dispatched_pod("lean", &profile);
        assert_eq!(
            pod.spec.as_ref().unwrap().priority_class_name.as_deref(),
            Some("cctui-workers")
        );
        assert!(matches!(decide(&pod, &source("lean", profile)).await, Decision::Allow));
    }

    #[tokio::test]
    async fn pod_labels_colliding_with_managed_labels_are_denied() {
        for key in [
            LABEL_WORKER_PROFILE,
            "cctui.dev/origin",
            "cctui.dev/session-id",
            "batch.kubernetes.io/job-name",
            "batch.kubernetes.io/controller-uid",
            "job-name",
            "controller-uid",
        ] {
            let profile = pod_settings_profile(serde_json::json!({ "labels": { key: "x" } }));
            let pod = dispatched_pod("lean", &lean_profile());
            let msg = deny_msg(decide(&pod, &source("lean", profile)).await);
            assert!(msg.contains("spec.pod") && msg.contains(key), "{key}: {msg}");
        }
    }

    #[tokio::test]
    async fn pod_annotations_colliding_with_managed_annotations_are_denied() {
        for key in [
            ANNOTATION_WORKER_CONTAINER,
            ANNOTATION_ENVELOPE_INJECTED,
            ANNOTATION_POSTURE,
            "cctui.dev/session-id",
            "batch.kubernetes.io/job-tracking",
        ] {
            let profile = pod_settings_profile(serde_json::json!({ "annotations": { key: "x" } }));
            let pod = dispatched_pod("lean", &lean_profile());
            let msg = deny_msg(decide(&pod, &source("lean", profile)).await);
            assert!(msg.contains("spec.pod") && msg.contains(key), "{key}: {msg}");
        }
    }

    #[tokio::test]
    async fn priority_class_must_match_the_profile_but_tolerates_the_cluster_default() {
        let profile = pod_settings_profile(serde_json::json!({ "priorityClassName": "workers" }));
        let mut pod = dispatched_pod("lean", &profile);
        pod.spec.as_mut().unwrap().priority_class_name = Some("system-cluster-critical".into());
        let msg = deny_msg(decide(&pod, &source("lean", profile)).await);
        assert!(msg.contains("priorityClassName"), "{msg}");

        let mut defaulted = dispatched_pod("lean", &lean_profile());
        defaulted.spec.as_mut().unwrap().priority_class_name = Some("cluster-default".into());
        assert!(matches!(
            decide(&defaulted, &source("lean", lean_profile())).await,
            Decision::Allow
        ));
        let template = PodTemplateSpec { metadata: Some(defaulted.metadata), spec: defaulted.spec };
        let drift = template_drift(&template, &lean_profile()).expect("template must match");
        assert!(drift.contains("priorityClassName"), "{drift}");
    }

    #[tokio::test]
    async fn affinity_must_match_the_profile() {
        let mut profile = lean_profile();
        profile.affinity = Some(
            serde_json::from_value(serde_json::json!({
                "nodeAffinity": { "requiredDuringSchedulingIgnoredDuringExecution": {
                    "nodeSelectorTerms": [{ "matchExpressions": [
                        { "key": "pool", "operator": "In", "values": ["workers"] }
                    ] }]
                } }
            }))
            .unwrap(),
        );
        let pod = dispatched_pod("lean", &profile);
        assert!(matches!(decide(&pod, &source("lean", profile.clone())).await, Decision::Allow));

        let mut unpinned = dispatched_pod("lean", &profile);
        unpinned.spec.as_mut().unwrap().affinity = None;
        let msg = deny_msg(decide(&unpinned, &source("lean", profile.clone())).await);
        assert!(msg.contains("affinity"), "{msg}");

        let mut widened = dispatched_pod("lean", &profile);
        widened.spec.as_mut().unwrap().affinity = Some(affinity(serde_json::json!({
            "nodeAffinity": { "requiredDuringSchedulingIgnoredDuringExecution": {
                "nodeSelectorTerms": [
                    { "matchExpressions": [{ "key": "pool", "operator": "In", "values": ["workers"] }] },
                    { "matchExpressions": [{ "key": "pool", "operator": "In", "values": ["infra"] }] }
                ]
            } }
        })));
        let msg = deny_msg(decide(&widened, &source("lean", profile)).await);
        assert!(msg.contains("affinity"), "{msg}");
    }

    fn affinity(v: serde_json::Value) -> Affinity {
        serde_json::from_value(v).unwrap()
    }

    fn off_greens() -> serde_json::Value {
        serde_json::json!({ "key": "kubernetes.io/hostname", "operator": "NotIn",
            "values": ["green-1", "green-2"] })
    }

    #[tokio::test]
    async fn admission_may_narrow_the_node_affinity() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        pod.spec.as_mut().unwrap().affinity = Some(affinity(serde_json::json!({
            "nodeAffinity": { "requiredDuringSchedulingIgnoredDuringExecution": {
                "nodeSelectorTerms": [{ "matchExpressions": [off_greens()] }]
            } }
        })));
        assert!(matches!(decide(&pod, &source("lean", lean_profile())).await, Decision::Allow));
        let template = PodTemplateSpec { metadata: Some(pod.metadata), spec: pod.spec };
        let drift = template_drift(&template, &lean_profile()).expect("template must match");
        assert!(drift.contains("affinity"), "{drift}");

        let mut profile = lean_profile();
        profile.affinity = Some(affinity(serde_json::json!({
            "nodeAffinity": { "requiredDuringSchedulingIgnoredDuringExecution": {
                "nodeSelectorTerms": [{ "matchExpressions": [
                    { "key": "pool", "operator": "In", "values": ["workers"] }
                ] }]
            } },
            "podAntiAffinity": { "preferredDuringSchedulingIgnoredDuringExecution": [{
                "weight": 1, "podAffinityTerm": { "topologyKey": "kubernetes.io/hostname" }
            }] }
        })));
        let mut appended = dispatched_pod("lean", &profile);
        let mut narrowed = profile.affinity.clone().unwrap();
        let terms = &mut narrowed
            .node_affinity
            .as_mut()
            .unwrap()
            .required_during_scheduling_ignored_during_execution
            .as_mut()
            .unwrap()
            .node_selector_terms;
        terms[0]
            .match_expressions
            .as_mut()
            .unwrap()
            .push(serde_json::from_value(off_greens()).unwrap());
        appended.spec.as_mut().unwrap().affinity = Some(narrowed);
        assert!(matches!(
            decide(&appended, &source("lean", profile.clone())).await,
            Decision::Allow
        ));

        for extra in [
            serde_json::json!({ "nodeAffinity": { "preferredDuringSchedulingIgnoredDuringExecution": [
                { "weight": 1, "preference": { "matchExpressions": [off_greens()] } }
            ] } }),
            serde_json::json!({ "podAffinity": { "requiredDuringSchedulingIgnoredDuringExecution": [
                { "topologyKey": "kubernetes.io/hostname" }
            ] } }),
        ] {
            let mut pod = dispatched_pod("lean", &lean_profile());
            pod.spec.as_mut().unwrap().affinity = Some(affinity(extra));
            let msg = deny_msg(decide(&pod, &source("lean", lean_profile())).await);
            assert!(msg.contains("affinity"), "{msg}");
        }
    }

    fn nonroot_profile() -> WorkerProfileSpec {
        let mut profile = lean_profile();
        profile.posture = Some(Posture::Nonroot);
        profile
    }

    async fn decide_nonroot(mutate: impl FnOnce(&mut Pod)) -> Decision {
        let mut pod = dispatched_pod("lean", &nonroot_profile());
        mutate(&mut pod);
        decide(&pod, &source("lean", nonroot_profile())).await
    }

    #[tokio::test]
    async fn faithful_nonroot_pods_are_allowed() {
        assert!(matches!(decide_nonroot(|_| {}).await, Decision::Allow));

        let mut profile: WorkerProfileSpec = serde_json::from_value(serde_json::json!({
            "image": "registry.example.com/worker:latest",
            "posture": "nonroot",
            "gpgSigning": true,
            "volumes": [{ "name": "db-data", "emptyDir": {} }],
            "containers": [{
                "name": "db",
                "image": "registry.example.com/postgres:16",
                "securityContext": { "runAsUser": 999, "capabilities": { "drop": ["ALL"] } }
            }],
        }))
        .unwrap();
        let pod = dispatched_pod("full", &profile);
        assert!(matches!(decide(&pod, &source("full", profile.clone())).await, Decision::Allow));

        profile.posture = Some(Posture::Root);
        assert!(
            matches!(decide(&pod, &source("full", profile)).await, Decision::Deny(_)),
            "the same pod is not a root pod"
        );
    }

    #[tokio::test]
    async fn nonroot_worker_tolerates_api_server_defaults() {
        let decision = decide_nonroot(|pod| {
            worker_mut(pod).security_context.as_mut().unwrap().proc_mount =
                Some("Default".to_owned());
        })
        .await;
        assert!(matches!(decision, Decision::Allow));
    }

    #[tokio::test]
    async fn nonroot_worker_with_the_root_security_context_is_denied() {
        let msg = deny_msg(
            decide_nonroot(|pod| {
                worker_mut(pod).security_context =
                    Some(envelope::worker_security_context(Posture::Root));
            })
            .await,
        );
        assert!(msg.contains("SYS_ADMIN") && msg.contains("posture nonroot"), "{msg}");
    }

    #[tokio::test]
    async fn every_weakened_nonroot_worker_field_is_denied() {
        use k8s_openapi::api::core::v1::{AppArmorProfile, SELinuxOptions};
        type Edit = (&'static str, fn(&mut SecurityContext));
        let edits: [Edit; 10] = [
            ("runAsUser", |sc| sc.run_as_user = Some(0)),
            ("runAsGroup", |sc| sc.run_as_group = None),
            ("runAsNonRoot", |sc| sc.run_as_non_root = Some(false)),
            ("allowPrivilegeEscalation", |sc| sc.allow_privilege_escalation = Some(true)),
            ("drop ALL", |sc| sc.capabilities = None),
            ("RuntimeDefault", |sc| sc.seccomp_profile = None),
            ("Unconfined", |sc| {
                sc.app_armor_profile = Some(AppArmorProfile {
                    type_: "Unconfined".to_owned(),
                    localhost_profile: None,
                });
            }),
            ("seLinuxOptions", |sc| {
                sc.se_linux_options =
                    Some(SELinuxOptions { type_: Some("spc_t".to_owned()), ..Default::default() });
            }),
            ("procMount", |sc| sc.proc_mount = Some("Unmasked".to_owned())),
            ("privileged", |sc| sc.privileged = Some(true)),
        ];
        for (want, edit) in edits {
            let msg = deny_msg(
                decide_nonroot(|pod| edit(worker_mut(pod).security_context.as_mut().unwrap()))
                    .await,
            );
            assert!(msg.contains(want), "{want}: {msg}");
        }
        let msg = deny_msg(decide_nonroot(|pod| worker_mut(pod).security_context = None).await);
        assert!(msg.contains("no securityContext"), "{msg}");
    }

    #[tokio::test]
    async fn nonroot_worker_apparmor_annotation_is_denied() {
        let msg = deny_msg(
            decide_nonroot(|pod| {
                pod.metadata
                    .annotations
                    .as_mut()
                    .unwrap()
                    .insert(format!("{APPARMOR_ANNOTATION_PREFIX}worker"), "unconfined".to_owned());
            })
            .await,
        );
        assert!(msg.contains("AppArmor"), "{msg}");
    }

    #[tokio::test]
    async fn nonroot_pod_with_an_overlay_volume_is_denied() {
        use k8s_openapi::api::core::v1::{EmptyDirVolumeSource, Volume};
        let msg = deny_msg(
            decide_nonroot(|pod| {
                pod.spec.as_mut().unwrap().volumes.get_or_insert_with(Vec::new).push(Volume {
                    name: "overlay".to_owned(),
                    empty_dir: Some(EmptyDirVolumeSource::default()),
                    ..Volume::default()
                });
            })
            .await,
        );
        assert!(msg.contains("overlay"), "{msg}");
    }

    async fn nonroot_profile_denial(extra: serde_json::Value) -> String {
        let mut spec = serde_json::json!({
            "image": "registry.example.com/worker:latest",
            "posture": "nonroot",
        });
        if let serde_json::Value::Object(extra) = extra {
            spec.as_object_mut().unwrap().extend(extra);
        }
        let profile: WorkerProfileSpec = serde_json::from_value(spec).unwrap();
        let pod = dispatched_pod("p", &profile);
        deny_msg(decide(&pod, &source("p", profile)).await)
    }

    #[tokio::test]
    async fn nonroot_profiles_with_overlay_settings_are_denied() {
        let cases = [
            (
                serde_json::json!({ "env": [{ "name": "WARM_REPO_DIR", "value": "/warm" }] }),
                "WARM_REPO_DIR",
            ),
            (
                serde_json::json!({ "volumes": [{ "name": "overlay", "emptyDir": {} }] }),
                "volume `overlay`",
            ),
            (
                serde_json::json!({
                    "volumes": [{ "name": "scratch", "emptyDir": {} }],
                    "volumeMounts": [{ "name": "scratch", "mountPath": "/overlay/" }]
                }),
                "/overlay",
            ),
        ];
        for (extra, want) in cases {
            let msg = nonroot_profile_denial(extra).await;
            assert!(msg.contains("spec.posture: nonroot") && msg.contains(want), "{msg}");
        }
    }

    #[tokio::test]
    async fn nonroot_profiles_with_privileged_passthrough_containers_are_denied() {
        let cases = [
            (
                serde_json::json!({ "containers": [{
                    "name": "db",
                    "image": "registry.example.com/postgres:16",
                    "securityContext": { "privileged": true }
                }] }),
                "`db` is privileged",
            ),
            (
                serde_json::json!({ "initContainers": [{
                    "name": "migrate",
                    "image": "registry.example.com/m:1",
                    "securityContext": { "capabilities": { "add": ["NET_RAW"] } }
                }] }),
                "`migrate` adds capability `NET_RAW`",
            ),
            (
                serde_json::json!({ "containers": [{
                    "name": "db",
                    "image": "registry.example.com/postgres:16",
                    "securityContext": { "runAsUser": 0 }
                }] }),
                "`db` sets runAsUser: 0",
            ),
        ];
        for (extra, want) in cases {
            let msg = nonroot_profile_denial(extra).await;
            assert!(msg.contains("spec.posture: nonroot") && msg.contains(want), "{msg}");
        }
    }

    #[tokio::test]
    async fn root_profiles_keep_overlay_settings_and_privileged_sidecars() {
        let profile: WorkerProfileSpec = serde_json::from_value(serde_json::json!({
            "image": "registry.example.com/worker:latest",
            "posture": "root",
            "env": [{ "name": "WARM_REPO_DIR", "value": "/warm" }],
            "containers": [{
                "name": "dind",
                "image": "registry.example.com/dind:1",
                "securityContext": { "privileged": true, "runAsUser": 0 }
            }],
        }))
        .unwrap();
        assert!(check_posture(&profile).is_ok());
        let pod = dispatched_pod("p", &profile);
        assert!(matches!(decide(&pod, &source("p", profile)).await, Decision::Allow));
    }

    #[tokio::test]
    async fn pod_rendered_for_another_posture_is_denied() {
        let root_pod = dispatched_pod("lean", &lean_profile());
        let msg = deny_msg(decide(&root_pod, &source("lean", nonroot_profile())).await);
        assert!(msg.contains("rendered for posture `root`"), "{msg}");

        let nonroot_pod = dispatched_pod("lean", &nonroot_profile());
        let msg = deny_msg(decide(&nonroot_pod, &source("lean", lean_profile())).await);
        assert!(msg.contains("rendered for posture `nonroot`"), "{msg}");
    }

    #[tokio::test]
    async fn unknown_posture_annotation_is_denied() {
        let msg = deny_msg(
            decide_nonroot(|pod| {
                pod.metadata
                    .annotations
                    .as_mut()
                    .unwrap()
                    .insert(ANNOTATION_POSTURE.to_owned(), "restricted".to_owned());
            })
            .await,
        );
        assert!(msg.contains("names no posture"), "{msg}");
    }

    #[test]
    fn template_drift_reports_a_posture_change() {
        let pod = dispatched_pod("lean", &lean_profile());
        let template = PodTemplateSpec { metadata: Some(pod.metadata), spec: pod.spec };
        assert!(template_drift(&template, &lean_profile()).is_none());
        let drift = template_drift(&template, &nonroot_profile()).expect("posture drift");
        assert!(drift.contains("posture"), "{drift}");
    }

    fn exposed_profile(exposure: serde_json::Value, gate: Option<&str>) -> WorkerProfileSpec {
        let mut profile = serde_json::to_value(lean_profile()).unwrap();
        profile["exposure"] = exposure;
        if let Some(gate) = gate {
            profile["humanGate"] = serde_json::json!(gate);
        }
        serde_json::from_value(profile).unwrap()
    }

    fn all_three() -> serde_json::Value {
        serde_json::json!({ "untrustedInput": true, "sensitiveData": true, "outward": true })
    }

    async fn review_exposed(profile: WorkerProfileSpec) -> Verdict {
        review_exposed_under(profile, &GateAdmission::default()).await
    }

    async fn review_exposed_under(profile: WorkerProfileSpec, gates: &GateAdmission) -> Verdict {
        let pod = dispatched_pod("exposed", &profile);
        review_gated(&pod, "workers", &source("exposed", profile), gates).await
    }

    fn gate_required() -> GateAdmission {
        GateAdmission { require_gate: true, ..GateAdmission::default() }
    }

    #[tokio::test]
    async fn all_three_exposures_without_a_human_gate_are_refused() {
        let profile = exposed_profile(all_three(), None);
        let verdict = review_exposed_under(profile, &gate_required()).await;
        let msg = deny_msg(verdict.decision);
        assert!(msg.contains("WorkerProfile `exposed` spec.exposure"), "{msg}");
        assert!(msg.contains("humanGate"), "{msg}");
        assert!(verdict.warnings.is_empty());
    }

    #[tokio::test]
    async fn all_three_exposures_without_a_human_gate_are_admitted_unless_required() {
        let verdict = review_exposed(exposed_profile(all_three(), None)).await;
        assert!(matches!(verdict.decision, Decision::Allow));
        assert!(verdict.warnings.is_empty() && !verdict.exposure_undeclared);
    }

    #[tokio::test]
    async fn a_gate_with_a_rule_set_is_admitted_and_one_without_is_refused() {
        let rules = include_str!("../../../deploy/examples/guard-gates/gates.json");
        let reviewer = r#"{"gates": {"reviewWithScreenshots": {"extends": "draftPrOnly"}}}"#;
        for gates in [GateAdmission::default(), gate_required()] {
            for gate in ["noPush", "draftPrOnly"] {
                let profile = exposed_profile(all_three(), Some(gate));
                let verdict = review_exposed_under(profile, &gates).await;
                assert!(matches!(verdict.decision, Decision::Allow), "{gate}");
            }
            let custom = || exposed_profile(all_three(), Some("reviewWithScreenshots"));
            let msg = deny_msg(review_exposed_under(custom(), &gates).await.decision);
            assert!(msg.contains("WorkerProfile `exposed` spec.humanGate"), "{msg}");
            assert!(msg.contains("`reviewWithScreenshots` has no rule set"), "{msg}");
            let known = gates.clone().with_rules(reviewer).unwrap();
            let verdict = review_exposed_under(custom(), &known).await;
            assert!(matches!(verdict.decision, Decision::Allow), "{:?}", known.rule_sets);
            let example = gates.clone().with_rules(rules).unwrap();
            let verdict = review_exposed_under(custom(), &example).await;
            assert!(matches!(verdict.decision, Decision::Deny(_)), "the example names none");
        }
        let lean = exposed_profile(serde_json::Value::Null, Some("unknownGate"));
        let msg = deny_msg(review_exposed(lean).await.decision);
        assert!(msg.contains("spec.humanGate"), "an unknown gate is refused at any exposure");
    }

    #[test]
    fn gate_admission_takes_gate_names_from_the_rules_file() {
        let rules = include_str!("../../../deploy/examples/guard-gates/gates.json");
        let gates = GateAdmission::default().with_rules(rules).unwrap();
        assert_eq!(gates.rule_sets, BTreeSet::from(["draftPrOnly".to_owned()]));
        for bad in ["not json", "[]", r#"{"gate": {}}"#, r#"{"gates": []}"#] {
            assert!(GateAdmission::default().with_rules(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn all_three_exposures_behind_an_enforced_human_gate_are_admitted() {
        for gate in ["noPush", "draftPrOnly"] {
            let verdict = review_exposed(exposed_profile(all_three(), Some(gate))).await;
            assert!(matches!(verdict.decision, Decision::Allow), "{gate} must admit");
            assert!(verdict.warnings.is_empty(), "{gate}: {:?}", verdict.warnings);
            assert!(!verdict.exposure_undeclared);
        }
    }

    #[tokio::test]
    async fn all_three_exposures_behind_outward_held_for_approval_are_refused() {
        let profile = exposed_profile(all_three(), Some("outwardHeldForApproval"));
        let msg = deny_msg(review_exposed(profile).await.decision);
        assert!(msg.contains("WorkerProfile `exposed` spec.exposure"), "{msg}");
        assert!(msg.contains("not enforced yet"), "{msg}");
        assert!(msg.contains("noPush or draftPrOnly"), "{msg}");
    }

    #[tokio::test]
    async fn outward_held_for_approval_without_all_three_exposures_is_admitted() {
        for missing in ["untrustedInput", "sensitiveData", "outward"] {
            let mut exposure = all_three();
            exposure[missing] = serde_json::json!(false);
            let profile = exposed_profile(exposure, Some("outwardHeldForApproval"));
            let verdict = review_exposed(profile).await;
            assert!(matches!(verdict.decision, Decision::Allow), "without {missing} must admit");
            assert!(verdict.warnings.is_empty(), "{missing}: {:?}", verdict.warnings);
        }
    }

    #[tokio::test]
    async fn two_of_three_exposures_are_admitted_without_a_gate() {
        for missing in ["untrustedInput", "sensitiveData", "outward"] {
            let mut exposure = all_three();
            exposure[missing] = serde_json::json!(false);
            let verdict = review_exposed(exposed_profile(exposure, None)).await;
            assert!(matches!(verdict.decision, Decision::Allow), "without {missing} must admit");
            assert!(verdict.warnings.is_empty());
        }
    }

    #[tokio::test]
    async fn undeclared_exposure_is_admitted_with_a_warning() {
        let verdict = review_exposed(lean_profile()).await;
        assert!(matches!(verdict.decision, Decision::Allow));
        assert!(verdict.exposure_undeclared);
        assert_eq!(verdict.warnings.len(), 1, "{:?}", verdict.warnings);
        assert!(verdict.warnings[0].contains(EXPOSURE_UNDECLARED), "{:?}", verdict.warnings);
        assert!(verdict.warnings[0].contains("`exposed`"), "{:?}", verdict.warnings);

        let verdict =
            review_exposed(exposed_profile(serde_json::Value::Null, Some("noPush"))).await;
        assert!(matches!(verdict.decision, Decision::Allow));
        assert!(verdict.warnings[0].contains(EXPOSURE_UNDECLARED));
    }

    #[tokio::test]
    async fn unlabeled_pod_carries_no_exposure_warning() {
        let mut pod = dispatched_pod("lean", &lean_profile());
        pod.metadata.labels = None;
        let verdict = review(&pod, "workers", &source("lean", lean_profile())).await;
        assert!(matches!(verdict.decision, Decision::Allow));
        assert!(verdict.warnings.is_empty());
    }

    #[test]
    fn check_exposure_reports_undeclared_and_refuses_only_the_ungated_triple() {
        let (off, on) = (GateAdmission::default(), gate_required());
        assert_eq!(check_exposure(&lean_profile(), &on), Ok(true));
        assert!(check_exposure(&exposed_profile(all_three(), None), &on).is_err());
        assert_eq!(check_exposure(&exposed_profile(all_three(), None), &off), Ok(false));
        let gated = exposed_profile(all_three(), Some("noPush"));
        assert_eq!(check_exposure(&gated, &on), Ok(false));
        let held = exposed_profile(all_three(), Some("outwardHeldForApproval"));
        assert!(check_exposure(&held, &on).is_err());
        assert!(check_exposure(&held, &off).is_err());
    }

    #[tokio::test]
    async fn non_ref_literals_mentioning_aws_sm_are_allowed() {
        for value in ["aws-sm", "AWS-SM:upper", "region=aws-sm:x", "https://aws-sm.example"] {
            assert!(
                matches!(decide_with_worker_env(value).await, Decision::Allow),
                "{value:?} must be allowed"
            );
        }
    }
}
