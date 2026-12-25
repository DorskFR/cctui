//! The envelope a worker pod gets, for every setting that shapes it.

use super::*;
use crate::CloudIdentitySpec;
use serde_json::{Value, json};

const IMG: &str = "registry.example.com/sidecar:1";
const CA_DIR: &str = "/var/run/guard-proxy-ca";

fn finish(cases: usize, wrong: &[String]) {
    let shown = &wrong[..wrong.len().min(10)];
    assert!(wrong.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every sequence of `0..blocks` up to `longest` long.
fn sequences(blocks: usize, longest: usize) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..longest {
        let until = all.len();
        for i in from..until {
            for block in 0..blocks {
                let mut next = all[i].clone();
                next.push(block);
                all.push(next);
            }
        }
        from = until;
    }
    all
}

/// The names of the rules that do not hold.
fn failed(rules: &[(&str, bool)]) -> Vec<String> {
    rules.iter().filter(|(_, holds)| !holds).map(|(rule, _)| (*rule).to_owned()).collect()
}

fn list<T>(items: Option<&Vec<T>>) -> &[T] {
    items.map(Vec::as_slice).unwrap_or_default()
}

fn pod(annotations: &[(&str, Option<&str>)]) -> Pod {
    let annotations: BTreeMap<&str, &str> =
        annotations.iter().filter_map(|(key, value)| value.map(|v| (*key, v))).collect();
    serde_json::from_value(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "labels": { LABEL_WORKER_PROFILE: "p" }, "annotations": annotations },
        "spec": {
            "initContainers": [{ "name": "migrate", "image": "m" }],
            "containers": [
                { "name": "db", "image": "d", "env": [{ "name": "WARM_REPO_DIR", "value": "/d" }] },
                {
                    "name": "worker",
                    "image": "w",
                    "env": [{ "name": "OWN", "value": "日本" }],
                    "volumeMounts": [{ "name": "cache", "mountPath": "/cache" }]
                }
            ],
            "volumes": [{ "name": "cache", "emptyDir": {} }]
        }
    }))
    .unwrap()
}

fn config(pod: &Pod, guard: Option<&GuardSpec>) -> EnvelopeConfig {
    EnvelopeConfig::from_pod(pod, IMG, guard, ProfileFlags::default()).unwrap()
}

fn container<'a>(pod: &'a Pod, name: &str) -> Option<&'a Container> {
    let spec = pod.spec.as_ref()?;
    spec.containers.iter().chain(list(spec.init_containers.as_ref())).find(|c| c.name == name)
}

/// What the container sees: Kubernetes takes the last entry of a name.
fn seen(c: &Container, name: &str) -> Option<String> {
    let entry = list(c.env.as_ref()).iter().rfind(|e| e.name == name)?;
    let field = entry.value_from.as_ref().map(|from| {
        from.field_ref.as_ref().map_or_else(|| "a secret".to_owned(), |f| f.field_path.clone())
    });
    field.or_else(|| entry.value.clone())
}

fn mounts_at(c: &Container, name: &str, path: &str) -> usize {
    let mounts = list(c.volume_mounts.as_ref());
    mounts.iter().filter(|m| m.name == name && m.mount_path == path).count()
}

fn mounts_volume(c: &Container, name: &str) -> bool {
    list(c.volume_mounts.as_ref()).iter().any(|m| m.name == name)
}

fn unique<'a>(names: impl Iterator<Item = &'a str>) -> bool {
    let mut names: Vec<&str> = names.collect();
    let all = names.len();
    names.sort_unstable();
    names.dedup();
    names.len() == all
}

#[derive(Debug, Clone, Copy)]
struct Case {
    posture: Option<&'static str>,
    placement: Option<GuardPlacement>,
    gpg: Option<&'static str>,
    identity: Option<&'static str>,
    dispatched: bool,
    gate: Option<HumanGate>,
    exec: bool,
}

impl Case {
    fn in_pod(&self) -> bool {
        self.placement == Some(GuardPlacement::Pod)
    }

    fn root(&self) -> bool {
        self.posture != Some("nonroot") && !self.in_pod()
    }

    fn signs(&self) -> bool {
        self.gpg == Some("true") && !self.in_pod()
    }

    fn pod(&self) -> Pod {
        pod(&[
            (ANNOTATION_POSTURE, self.posture),
            (ANNOTATION_GPG_SIGNING, self.gpg),
            (ANNOTATION_GUARD_IDENTITY, self.identity),
            (ANNOTATION_DISPATCH_ID, self.dispatched.then_some("d-1")),
        ])
    }

    fn mutate(&self, pod: &Pod) -> MutationOutcome {
        let guard =
            self.placement.map(|p| GuardSpec { placement: Some(p), ..GuardSpec::default() });
        let flags = ProfileFlags {
            exec_interception: self.exec,
            human_gate: self.gate,
            ..ProfileFlags::default()
        };
        mutate_pod(pod, IMG, guard.as_ref(), flags).unwrap()
    }
}

fn every_setting() -> Vec<Case> {
    let mut all = Vec::new();
    for posture in [None, Some("root"), Some("nonroot")] {
        for placement in [None, Some(GuardPlacement::Sidecar), Some(GuardPlacement::Pod)] {
            for gpg in [None, Some("false"), Some("true")] {
                for bits in 0..16_u8 {
                    all.push(Case {
                        posture,
                        placement,
                        gpg,
                        identity: (bits & 1 != 0).then_some("bot-é"),
                        dispatched: bits & 2 != 0,
                        gate: (bits & 4 != 0).then_some(HumanGate::DRAFT_PR_ONLY),
                        exec: bits & 8 != 0,
                    });
                }
            }
        }
    }
    all
}

fn worker_faults(case: &Case, pod: &Pod) -> Vec<String> {
    let worker = container(pod, "worker").unwrap();
    let sc = worker.security_context.clone().unwrap_or_default();
    let caps = sc.capabilities.unwrap_or_default();
    let added = caps.add.unwrap_or_default();
    let adds = |cap: &str| added.iter().any(|c| c == cap);
    let mode = if case.in_pod() { "external-pod" } else { "transparent-external" };
    let host = case.in_pod().then(|| "metadata.annotations['cctui.dev/guard-service']".to_owned());
    let auth = list(worker.volume_mounts.as_ref()).iter().find(|m| m.name == VOL_GUARD_AUTH);
    let read_only = case.in_pod().then_some(Some(true));
    let ca = format!("{CA_DIR}/ca.pem");
    failed(&[
        ("worker uid", sc.run_as_user == Some(if case.root() { 0 } else { 1000 })),
        ("worker drops every capability", caps.drop == Some(vec!["ALL".to_owned()])),
        ("only a root worker gains capabilities", added.is_empty() != case.root()),
        ("only exec interception traces", adds("SYS_PTRACE") == (case.root() && case.exec)),
        ("the worker never owns the network", !adds("NET_ADMIN")),
        ("nonroot stays nonroot", case.root() || sc.run_as_non_root == Some(true)),
        ("no escalation", case.root() || sc.allow_privilege_escalation == Some(false)),
        ("net mode", seen(worker, "WORKER_NET_MODE").as_deref() == Some(mode)),
        ("own env", seen(worker, "OWN").as_deref() == Some("日本")),
        ("guard host", seen(worker, "GUARD_PROXY_HOST") == host),
        ("own mount", mounts_at(worker, "cache", "/cache") == 1),
        ("home", mounts_at(worker, VOL_HOME, "/home/worker") == 1),
        ("CA env", seen(worker, "NODE_EXTRA_CA_CERTS") == Some(ca)),
        ("the CA the env names", mounts_at(worker, VOL_GUARD_PROXY_CA, CA_DIR) == 1),
        ("overlay under root only", mounts_volume(worker, VOL_OVERLAY) == case.root()),
        ("gpg agent", mounts_volume(worker, VOL_GPG_AGENT) == case.signs()),
        ("no cluster token", !mounts_volume(worker, VOL_GUARD_PROXY_SA_TOKEN)),
        ("no secret references", !mounts_volume(worker, VOL_GUARD_PROXY_INJECT)),
        ("guard tokens are read only", auth.map(|m| m.read_only) == read_only),
    ])
}

fn guard_faults(case: &Case, pod: &Pod) -> Vec<String> {
    let inits: Vec<&str> = list(pod.spec.as_ref().unwrap().init_containers.as_ref())
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    let (Some(guard), Some(net)) = (container(pod, "guard-proxy"), container(pod, "net-init"))
    else {
        return failed(&[("a sidecar guard", case.in_pod() && inits == ["migrate"])]);
    };
    let gate = case.gate.map(|_| "draftPrOnly");
    let from =
        |key: &str| case.dispatched.then(|| format!("metadata.annotations['cctui.dev/{key}']"));
    let added = net.security_context.clone().unwrap_or_default().capabilities.unwrap_or_default();
    let uid = guard.security_context.as_ref().and_then(|s| s.run_as_user);
    failed(&[
        ("no sidecar beside a guard pod", !case.in_pod()),
        ("guard first, then the profile's", inits == ["net-init", "guard-proxy", "migrate"]),
        ("the guard outlives init", guard.restart_policy.as_deref() == Some("Always")),
        ("guard uid", uid == Some(1337)),
        ("net-init owns only the network", added.add == Some(vec!["NET_ADMIN".to_owned()])),
        ("identity", seen(guard, "GUARD_PROXY_IDENTITY").as_deref() == case.identity),
        ("gate", seen(guard, "GUARD_PROXY_HUMAN_GATE").as_deref() == gate),
        ("dispatch", seen(guard, "CCTUI_DISPATCH_ID") == from("dispatch-id")),
        ("server", seen(guard, "CCTUI_DISPATCH_SERVER_URL") == from("server-url")),
        ("gpg agent", mounts_volume(guard, VOL_GPG_AGENT) == case.signs()),
        ("same CA directory", mounts_at(guard, VOL_GUARD_PROXY_CA, CA_DIR) == 1),
        ("guard token", mounts_volume(guard, VOL_GUARD_PROXY_SA_TOKEN)),
    ])
}

fn pod_faults(before: &Pod, after: &Pod) -> Vec<String> {
    let spec = after.spec.as_ref().unwrap();
    let volumes = list(spec.volumes.as_ref());
    let wired = |name: &str| {
        container(after, name).is_none_or(|c| {
            let mounts = list(c.volume_mounts.as_ref());
            mounts.iter().all(|m| volumes.iter().any(|v| v.name == m.name))
                && unique(mounts.iter().map(|m| m.mount_path.as_str()))
        })
    };
    let same = |name: &str| container(before, name) == container(after, name);
    let group = spec.security_context.as_ref().and_then(|s| s.fs_group);
    failed(&[
        ("other containers untouched", same("db") && same("migrate")),
        ("every mount has its volume", wired("worker") && wired("guard-proxy")),
        ("one volume per name", unique(volumes.iter().map(|v| v.name.as_str()))),
        ("the worker reads the volumes", group == Some(1000)),
        ("marked", is_injected(after)),
    ])
}

/// The patched pod keeps its own parts and gets exactly the rights, env and mounts its settings
/// ask for, and a second pass adds nothing: every posture, placement, signing, identity,
/// dispatch, gate and exec setting together.
#[test]
fn every_setting_gives_its_own_envelope() {
    let cases = every_setting();
    let mut wrong = Vec::new();
    for case in &cases {
        let before = case.pod();
        let MutationOutcome::Patch(patch) = case.mutate(&before) else {
            wrong.push(format!("{case:?}: no patch"));
            continue;
        };
        let mut doc = serde_json::to_value(&before).unwrap();
        json_patch::patch(&mut doc, &patch.0).unwrap();
        let after: Pod = serde_json::from_value(doc).unwrap();
        let mut faults = pod_faults(&before, &after);
        faults.extend(worker_faults(case, &after));
        faults.extend(guard_faults(case, &after));
        if !matches!(case.mutate(&after), MutationOutcome::AlreadyInjected) {
            faults.push("a second pass".to_owned());
        }
        if !faults.is_empty() {
            wrong.push(format!("{case:?}: {faults:?}"));
        }
    }
    finish(cases.len(), &wrong);
}

/// A posture that is not exactly `root` or `nonroot` is refused, never read as root: up to three
/// pieces of names, blanks and case variants.
#[test]
fn an_unclear_posture_is_refused() {
    let blocks = ["root", "nonroot", "non", "Root", "NONROOT", " ", "-", "é", "\n"];
    let mut wrong = Vec::new();
    let all = sequences(blocks.len(), 3);
    for seq in &all {
        let text: String = seq.iter().map(|i| blocks[*i]).collect();
        let worker = pod(&[(ANNOTATION_POSTURE, Some(text.as_str()))]);
        let result = mutate_pod(&worker, IMG, None, ProfileFlags::default());
        let known = ["root", "nonroot"].contains(&text.as_str());
        let right = match &result {
            Ok(_) => known,
            Err(err) => !known && err.to_string().contains(&text),
        };
        if !right {
            wrong.push(format!("{text:?}: {result:?}"));
        }
    }
    finish(all.len(), &wrong);
}

/// A resolver keeps its text without the blanks around it, and a blank one is the default: up to
/// two blanks on each side.
#[test]
fn the_resolver_is_read_without_its_blanks() {
    let blanks = [" ", "\t", "\n", "\u{3000}"];
    let pads: Vec<String> = sequences(blanks.len(), 2)
        .iter()
        .map(|seq| seq.iter().map(|i| blanks[*i]).collect())
        .collect();
    let worker = pod(&[]);
    let (mut cases, mut wrong) = (0, Vec::new());
    for core in ["", "10.43.0.53", "dns", "dns.svc.", "a b", "é"] {
        for before in &pads {
            for after in &pads {
                cases += 1;
                let text = format!("{before}{core}{after}");
                let flags =
                    ProfileFlags { dns_resolver: Some(text.clone()), ..ProfileFlags::default() };
                let cfg = EnvelopeConfig::from_pod(&worker, IMG, None, flags).unwrap();
                let want = if core.is_empty() { "cctui-worker-dns" } else { core };
                let have = seen(&net_init_container(&cfg), "WORKER_DNS_RESOLVER");
                if have.as_deref() != Some(want) {
                    wrong.push(format!("{text:?}: {have:?}"));
                }
            }
        }
    }
    finish(cases, &wrong);
}

/// One env entry: a plain value, or for `secret` one read from a Secret.
fn env_entry(name: &str, value: &str) -> EnvVar {
    let entry = if value == "secret" {
        json!({ "name": name, "valueFrom": { "secretKeyRef": { "name": "s", "key": "k" } } })
    } else {
        json!({ "name": name, "value": value })
    };
    serde_json::from_value(entry).unwrap()
}

const WORKER_ENV: [(&str, &str); 7] = [
    ("WORKER_NET_MODE", "off"),
    ("WORKER_NET_MODE", "secret"),
    ("NODE_EXTRA_CA_CERTS", ""),
    ("GUARD_PROXY_HOST", "elsewhere"),
    ("WARM_REPO_DIR", "/warm"),
    ("OWN", "日本"),
    ("OWN", "secret"),
];

/// The rules one list of own entries breaks once the envelope is in.
fn own_env_faults(own: &[EnvVar], cfg: &EnvelopeConfig, base: &Pod) -> Vec<String> {
    let mut before = base.clone();
    before.spec.as_mut().unwrap().containers[1].env = Some(own.to_vec());
    let after = inject(&before, cfg);
    let worker = container(&after, "worker").unwrap();
    let mode = if cfg.guard_pod() { "external-pod" } else { "transparent-external" };
    let host = seen(worker, "GUARD_PROXY_HOST").unwrap_or_default();
    let kept = |env: &[EnvVar]| -> Vec<EnvVar> {
        env.iter().filter(|e| e.name == "OWN").cloned().collect()
    };
    let ca = format!("{CA_DIR}/ca.pem");
    let warm = own.iter().any(|e| e.name == "WARM_REPO_DIR") && cfg.posture == Posture::Root;
    failed(&[
        ("net mode", seen(worker, "WORKER_NET_MODE").as_deref() == Some(mode)),
        ("CA", seen(worker, "NODE_EXTRA_CA_CERTS") == Some(ca)),
        ("host", !cfg.guard_pod() || host.contains("guard-service")),
        ("warm cache", seen(worker, "WARM_REPO_DIR").is_some() == warm),
        ("own entries", kept(list(worker.env.as_ref())) == kept(own)),
    ])
}

/// The own env lists up to three long, `doubled` or not in a name the envelope sets.
fn check_own_env(doubled: bool) {
    let base = pod(&[]);
    let nonroot = pod(&[(ANNOTATION_POSTURE, Some("nonroot"))]);
    let external = GuardSpec { placement: Some(GuardPlacement::Pod), ..GuardSpec::default() };
    let configs = [config(&base, None), config(&nonroot, None), config(&nonroot, Some(&external))];
    let (mut cases, mut wrong) = (0, Vec::new());
    for seq in sequences(WORKER_ENV.len(), 3) {
        let named: Vec<(&str, &str)> = seq.iter().map(|i| WORKER_ENV[*i]).collect();
        let times = |name: &str| named.iter().filter(|(n, _)| *n == name).count();
        let twice = times("WORKER_NET_MODE") > 1 || times("NODE_EXTRA_CA_CERTS") > 1;
        if twice != doubled {
            continue;
        }
        let own: Vec<EnvVar> = named.iter().map(|(name, value)| env_entry(name, value)).collect();
        for cfg in &configs {
            cases += 1;
            let faults = own_env_faults(&own, cfg, &base);
            if !faults.is_empty() {
                wrong.push(format!("{named:?} {:?}: {faults:?}", cfg.posture));
            }
        }
    }
    finish(cases, &wrong);
}

/// Whatever a profile sets, the worker sees the envelope's own values and keeps its other
/// entries in order: every list of up to three entries that names no envelope variable twice.
#[test]
fn own_env_never_replaces_the_envelope() {
    check_own_env(false);
}

/// The same for the lists that name a variable of the envelope twice.
#[test]
fn doubled_env_never_replaces_the_envelope() {
    check_own_env(true);
}

const GUARD_ENV: [(&str, &str); 7] = [
    ("GUARD_PROXY_IDENTITY", "admin"),
    ("GUARD_PROXY_HUMAN_GATE", "off"),
    ("CCTUI_DISPATCH_ID", "forged"),
    ("CCTUI_DISPATCH_SERVER_URL", "secret"),
    ("GUARD_PROXY_AUTH_TOKEN_FILE", "/x"),
    ("GUARD_PROXY_LOG", "é"),
    ("guard_proxy_identity", ""),
];

/// A profile's guard env reaches the guard in order, without the per-dispatch names: every list
/// of up to three entries from `guard.env` and from the cloud identity, on a pod with and
/// without identity and dispatch.
#[test]
fn profile_env_never_speaks_for_a_dispatch() {
    let base = pod(&[]);
    let known =
        pod(&[(ANNOTATION_GUARD_IDENTITY, Some("bot")), (ANNOTATION_DISPATCH_ID, Some("d-1"))]);
    let (mut cases, mut wrong) = (0, Vec::new());
    for seq in sequences(GUARD_ENV.len(), 3) {
        let env: Vec<EnvVar> =
            seq.iter().map(|i| env_entry(GUARD_ENV[*i].0, GUARD_ENV[*i].1)).collect();
        let free: Vec<&EnvVar> =
            seq.iter().zip(&env).filter(|(i, _)| **i > 3).map(|(_, entry)| entry).collect();
        let cloud = CloudIdentitySpec { env: Some(env.clone()), ..CloudIdentitySpec::default() };
        for guard in [
            GuardSpec { env: Some(env.clone()), ..GuardSpec::default() },
            GuardSpec { cloud_identity: Some(cloud), ..GuardSpec::default() },
        ] {
            for (annotated, own) in [(&base, 0), (&known, 3)] {
                cases += 1;
                let sidecar = guard_proxy_container(&config(annotated, Some(&guard)));
                let have = list(sidecar.env.as_ref());
                let kept: Vec<&EnvVar> =
                    have.iter().filter(|e| free.iter().any(|f| f.name == e.name)).collect();
                let identity = seen(&sidecar, "GUARD_PROXY_IDENTITY");
                let faults = failed(&[
                    ("kept in order", kept == free),
                    ("nothing else", have.len() == free.len() + own),
                    ("identity", identity.as_deref() == (own > 0).then_some("bot")),
                ]);
                if !faults.is_empty() {
                    wrong.push(format!("{seq:?} {own}: {faults:?}"));
                }
            }
        }
    }
    finish(cases, &wrong);
}

/// The guard pod reads its own proxy token file, however often a profile names another one.
#[test]
fn the_guard_pod_reads_its_own_token() {
    let mut wrong = Vec::new();
    for times in 0..=3 {
        let env = vec![env_entry("GUARD_PROXY_AUTH_TOKEN_FILE", "/x"); times];
        let guard = GuardSpec { env: Some(env), ..GuardSpec::default() };
        let container = guard_pod_container(&config(&pod(&[]), Some(&guard)));
        let have = seen(&container, "GUARD_PROXY_AUTH_TOKEN_FILE");
        if have.as_deref() != Some("/var/run/guard-auth/proxy-token") {
            wrong.push(format!("named {times} times: {have:?}"));
        }
    }
    finish(4, &wrong);
}

const OWN_MOUNTS: [(&str, &str); 7] = [
    ("cache", "/cache"),
    ("cache", "/home/worker/.cache"),
    ("home", "/home/worker"),
    ("home", "/home/worker/.cargo"),
    ("guard-proxy-ca", "/etc/ca"),
    ("guard-state", "/state"),
    ("日本", "/é"),
];

/// The own mount lists up to two long, `moved` or not: an envelope volume at another path.
fn check_own_mounts(moved: bool) {
    let base = pod(&[]);
    let cfg = config(&base, None);
    let (mut cases, mut wrong) = (0, Vec::new());
    for seq in sequences(OWN_MOUNTS.len(), 2) {
        if seq.iter().any(|i| (3..=5).contains(i)) != moved {
            continue;
        }
        cases += 1;
        let own: Vec<(&str, &str)> = seq.iter().map(|i| OWN_MOUNTS[*i]).collect();
        let mut before = base.clone();
        before.spec.as_mut().unwrap().containers[1].volume_mounts =
            Some(own.iter().map(|(name, path)| mount(name, path, false)).collect());
        let after = inject(&before, &cfg);
        let worker = container(&after, "worker").unwrap();
        let there = |name: &str, path: &str| mounts_at(worker, name, path) > 0;
        let faults = failed(&[
            ("own mounts", own.iter().all(|(name, path)| there(name, path))),
            ("home", there("home", "/home/worker")),
            ("CA", there("guard-proxy-ca", CA_DIR)),
            ("state", there("guard-state", "/var/run/workflow-guard")),
        ]);
        if !faults.is_empty() {
            wrong.push(format!("{own:?}: {faults:?}"));
        }
    }
    finish(cases, &wrong);
}

/// The worker gets every directory the envelope promises beside its own mounts: every list of up
/// to two mounts that leaves the envelope's volumes where they are.
#[test]
fn own_mounts_stay_beside_the_envelope() {
    check_own_mounts(false);
}

/// The same when the profile also mounts a volume of the envelope at another path.
#[test]
fn a_moved_mount_does_not_replace_the_envelope() {
    check_own_mounts(true);
}

/// A pod that is admitted today keeps its mounts: no path twice, which the API server refuses,
/// and a volume of the profile's own appears only where the profile mounts it. Every place of the
/// guard and both spellings of the path.
#[test]
fn a_moved_mount_never_costs_the_pod() {
    let outside: GuardSpec = serde_json::from_value(json!({ "placement": "pod" })).unwrap();
    let share: Volume =
        serde_json::from_value(json!({ "name": "home", "nfs": { "server": "n", "path": "/" } }))
            .unwrap();
    let (mut cases, mut wrong) = (0, Vec::new());
    for guard in [None, Some(&outside)] {
        for path in ["/home/worker", "/home/worker/"] {
            cases += 2;
            let mut taken = pod(&[]);
            let spec = taken.spec.as_mut().unwrap();
            spec.containers[1].volume_mounts =
                Some(vec![mount("home", "/scratch", false), mount("cache", path, false)]);
            let mut shared = pod(&[]);
            let spec = shared.spec.as_mut().unwrap();
            spec.volumes.get_or_insert_default().push(share.clone());
            spec.containers[1].volume_mounts =
                Some(vec![mount("home", "/home/worker/.cache", false)]);
            for before in [taken, shared] {
                let after = inject(&before, &config(&before, guard));
                let worker = container(&after, "worker").unwrap();
                let mounts = list(worker.volume_mounts.as_ref());
                let homes = mounts.iter().filter(|m| m.name == "home").count();
                let paths = mounts.iter().map(|m| m.mount_path.trim_end_matches('/'));
                if homes != 1 || !unique(paths) {
                    wrong.push(format!("{mounts:?}"));
                }
            }
        }
    }
    finish(cases, &wrong);
}

/// A profile's sidecar resources replace exactly the amounts they name: every choice of the
/// default amounts plus a foreign one, for both sidecars.
#[test]
fn sidecar_resources_replace_only_what_they_name() {
    let amounts = ["cpu", "memory", "ephemeral-storage", "example.com/gpu"];
    let read = |cfg: &EnvelopeConfig| {
        [net_init_container(cfg), guard_proxy_container(cfg)].map(|c| c.resources.unwrap())
    };
    let base = pod(&[]);
    let plain = read(&config(&base, None));
    let (mut cases, mut wrong) = (0, Vec::new());
    for bits in 0..256_usize {
        let chosen = |shift: usize| -> BTreeMap<String, Quantity> {
            let named = amounts.iter().enumerate().filter(|(i, _)| (bits >> (shift + i)) & 1 == 1);
            named.map(|(_, name)| ((*name).to_owned(), Quantity("7".to_owned()))).collect()
        };
        for sidecar in 0..2 {
            cases += 1;
            let own = Some(ResourceRequirements {
                requests: Some(chosen(0)),
                limits: Some(chosen(4)),
                claims: None,
            });
            let mut cfg = config(&base, None);
            cfg.sidecar_resources = Some(if sidecar == 0 {
                SidecarResources { net_init: own, guard_proxy: None }
            } else {
                SidecarResources { net_init: None, guard_proxy: own }
            });
            let mut want = plain.clone();
            want[sidecar].requests.get_or_insert_default().extend(chosen(0));
            want[sidecar].limits.get_or_insert_default().extend(chosen(4));
            if read(&cfg) != want {
                wrong.push(format!("{bits:08b}, sidecar {sidecar}"));
            }
        }
    }
    finish(cases, &wrong);
}

/// The guard pod stands alone: its Service finds it, no worker rule selects it, and every volume
/// but the cloud identity's is there once. Every gate, identity, dispatch and cloud setting.
#[test]
fn the_guard_pod_is_whole() {
    let mut wrong = Vec::new();
    for bits in 0..16_u8 {
        let on = |bit: u8| bits & bit != 0;
        let cloud = json!({ "volumeMounts": [{ "name": "cloud", "mountPath": "/cloud" }] });
        let profile: WorkerProfileSpec = serde_json::from_value(json!({
            "image": "w",
            "posture": "nonroot",
            "guard": { "placement": "pod", "cloudIdentity": on(1).then_some(cloud) },
            "humanGate": on(2).then_some("noPush"),
        }))
        .unwrap();
        let mut annotations = BTreeMap::new();
        if on(4) {
            annotations.insert(ANNOTATION_GUARD_IDENTITY.to_owned(), "bot".to_owned());
        }
        if on(8) {
            annotations.insert(ANNOTATION_DISPATCH_ID.to_owned(), "d-1".to_owned());
        }
        let built = guard_pod(&GuardPod {
            name: "g",
            job: "j",
            sidecar_image: IMG,
            profile: &profile,
            annotations: annotations.clone(),
            owner: None,
            active_deadline_seconds: Some(60),
        });
        let service = serde_json::to_value(guard_service("g", "j", None)).unwrap();
        let doc = serde_json::to_value(&built).unwrap();
        let spec = built.spec.as_ref().unwrap();
        let guard = &spec.containers[0];
        let volumes = list(spec.volumes.as_ref());
        let ports = |of: &Value, key: &str| -> Vec<Value> {
            of.as_array().unwrap().iter().map(|p| p[key].clone()).collect()
        };
        let dialed = ports(&service["spec"]["ports"], "port");
        let opened = ports(&doc["spec"]["containers"][0]["ports"], "containerPort");
        let wired = list(guard.volume_mounts.as_ref())
            .iter()
            .all(|m| volumes.iter().any(|v| v.name == m.name) != (m.name == "cloud"));
        let faults = failed(&[
            ("the service selects it", service["spec"]["selector"] == doc["metadata"]["labels"]),
            ("the service's ports", dialed == opened),
            ("not a worker", !is_eligible(&built)),
            ("volumes", wired && unique(volumes.iter().map(|v| v.name.as_str()))),
            ("annotations", built.metadata.annotations.as_ref() == Some(&annotations)),
            ("gate", seen(guard, "GUARD_PROXY_HUMAN_GATE").is_some() == on(2)),
            ("identity", seen(guard, "GUARD_PROXY_IDENTITY").is_some() == on(4)),
            ("dispatch", seen(guard, "CCTUI_DISPATCH_ID").is_some() == on(8)),
            ("deadline", doc["spec"]["activeDeadlineSeconds"] == 60),
        ]);
        if !faults.is_empty() {
            wrong.push(format!("{bits:04b}: {faults:?}"));
        }
    }
    finish(16, &wrong);
}
