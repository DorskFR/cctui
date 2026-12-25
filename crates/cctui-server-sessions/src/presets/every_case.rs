use cctui_proto::api::SpawnContext;
use cctui_proto::api::presets::EnvValues;

use super::*;

const DISPATCHER: Uuid = Uuid::from_u128(1);
const MACHINE: Uuid = Uuid::from_u128(2);
const ACCOUNT: Uuid = Uuid::from_u128(3);
const POOL: Uuid = Uuid::from_u128(4);

fn on(container: bool) -> LaunchPresetRequest {
    LaunchPresetRequest {
        name: "n".into(),
        prompt: "p".into(),
        machine_id: (!container).then_some(MACHINE),
        working_dir: (!container).then(|| "/w".into()),
        dispatcher_id: container.then_some(DISPATCHER),
        profile: container.then(|| "small".into()),
        ..LaunchPresetRequest::default()
    }
}

fn text(raw: Option<&str>) -> Option<String> {
    raw.map(Into::into)
}

/// Accepted exactly when nothing is wrong with the request; a refusal names one of the things
/// that are wrong.
fn judged(req: &LaunchPresetRequest, faults: &[(bool, &str)]) -> Option<ValidPreset> {
    let wrong: Vec<&str> = faults.iter().filter(|(bad, _)| *bad).map(|(_, says)| *says).collect();
    match validate(req) {
        Ok(valid) => {
            assert!(wrong.is_empty(), "accepted {req:?} in spite of {wrong:?}");
            Some(valid)
        }
        Err(e) => {
            assert!(wrong.iter().any(|w| e.contains(w)), "{e:?} is none of {wrong:?}: {req:?}");
            None
        }
    }
}

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A preset names a machine with an absolute folder and at most one account pick, or a dispatcher
/// with a profile and nothing that only a machine takes. A machine that takes text from outside
/// asks or is sandboxed. Blank text is no text. Bound: every combination of the target fields.
#[test]
fn a_target_is_a_machine_or_a_dispatcher_and_carries_only_its_own_fields() {
    let dirs = [None, Some(" "), Some(" /w "), Some("~/w"), Some("w/")];
    let blankable = [None, Some(" "), Some(" x ")];
    let modes = [
        None,
        Some(PermissionMode::Ask),
        Some(PermissionMode::Auto),
        Some(PermissionMode::Yolo),
        Some(PermissionMode::Whip),
    ];
    let mut texts = vec![];
    for dir in dirs {
        for profile in blankable {
            texts.extend(blankable.map(|model| (dir, profile, model)));
        }
    }
    let mut cases = 0;
    for (dir, profile, model) in texts {
        for (mode, bits) in modes.iter().flat_map(|m| (0..64_u8).map(move |b| (*m, b))) {
            cases += 1;
            let has = |b: u8| bits & (1 << b) != 0;
            let picks = [has(0), has(1), has(2)].iter().filter(|p| **p).count();
            let (machine, dispatcher, outside) = (has(3), has(4), has(5));
            // The adapter is blank where the model is set and the other way round.
            let adapter = if model == Some(" x ") { Some(" ") } else { model.and(Some(" codex ")) };
            let req = LaunchPresetRequest {
                name: "n".into(),
                prompt: "p".into(),
                machine_id: machine.then_some(MACHINE),
                working_dir: text(dir),
                adapter_id: text(adapter),
                model: text(model),
                permission_mode: mode,
                account_id: has(0).then_some(ACCOUNT),
                pool_id: has(1).then_some(POOL),
                no_account: has(2),
                dispatcher_id: dispatcher.then_some(DISPATCHER),
                profile: text(profile),
                external_sources: outside,
                ..LaunchPresetRequest::default()
            };
            let set = |t: Option<&str>| t.is_some_and(|t| !t.trim().is_empty());
            let container = !machine && dispatcher;
            let guarded = matches!(mode, Some(PermissionMode::Ask | PermissionMode::Auto));
            let machine_only =
                set(dir) || set(adapter) || set(model) || mode.is_some() || picks > 0;
            let valid = judged(
                &req,
                &[
                    (!machine && !dispatcher, "needs a target"),
                    (machine && (dispatcher || set(profile)), "not both"),
                    (machine && !set(dir), "working_dir is required"),
                    (machine && dir == Some("w/"), "absolute"),
                    (machine && picks > 1, "at most one"),
                    (machine && outside && !guarded, "guarded"),
                    (container && !set(profile), "profile is required"),
                    (container && machine_only, "machine targets only"),
                ],
            );
            let account = match (has(0), has(1), has(2)) {
                (true, ..) => AccountPick::Account(ACCOUNT),
                (_, true, _) => AccountPick::Pool(POOL),
                (.., true) => AccountPick::Unbound,
                _ => AccountPick::Auto,
            };
            let want = if machine {
                Target::Machine {
                    machine_id: MACHINE,
                    working_dir: dir.unwrap_or_default().trim().into(),
                    adapter_id: if set(adapter) { "codex" } else { "claude-code" }.into(),
                    model: set(model).then(|| "x".into()),
                    permission_mode: mode,
                    account,
                }
            } else {
                Target::Container { dispatcher_id: DISPATCHER, profile: "x".into() }
            };
            if let Some(valid) = valid {
                assert_eq!((valid.target, valid.external_sources), (want, outside), "{req:?}");
            }
        }
    }
    // Each field a machine alone takes is enough for a refusal on a dispatcher.
    for set in 0..3 {
        cases += 1;
        let only = |at, value| text(Some(if set == at { value } else { "" }));
        let req = LaunchPresetRequest {
            working_dir: only(0, "/w"),
            adapter_id: only(1, "codex"),
            model: only(2, "opus"),
            ..on(true)
        };
        judged(&req, &[(true, "machine targets only")]);
    }
    searched(cases);
}

/// Name and prompt are not blank and stay inside their length, in characters and in bytes; so
/// does the time zone. The cron is checked, numbers are pulled into their range, what is absent
/// takes its default. Bound: each field alone, on both sides of its limits.
#[test]
fn single_fields_keep_their_limits_and_take_their_defaults() {
    let mut cases = 0;
    let mut check = |edit: &dyn Fn(&mut LaunchPresetRequest), fault: Option<&str>| {
        cases += 1;
        let mut req = on(false);
        edit(&mut req);
        judged(&req, &[(fault.is_some(), fault.unwrap_or_default())])
    };
    for (name, fault) in [
        (String::new(), Some("name must not")),
        (" \n".into(), Some("name must not")),
        (format!(" {} ", "é".repeat(120)), None),
        ("é".repeat(121), Some("120 characters")),
    ] {
        let valid = check(&|r| r.name.clone_from(&name), fault);
        assert!(valid.is_none_or(|v| v.name == name.trim()));
    }
    for (prompt, fault) in [
        (" \n".to_owned(), Some("prompt must not")),
        (" p ".into(), None),
        ("é".repeat(32 * 1024), None),
        ("é".repeat(32 * 1024) + "e", Some("65536 bytes")),
    ] {
        let valid = check(&|r| r.prompt.clone_from(&prompt), fault);
        assert!(valid.is_none_or(|v| v.prompt == prompt), "the prompt is kept as written");
    }
    for (zone, want, fault) in [
        (None, "UTC".to_owned(), None),
        (Some(" ".to_owned()), "UTC".into(), None),
        (Some(" Asia/Tokyo ".into()), "Asia/Tokyo".into(), None),
        (Some("é".repeat(64)), "é".repeat(64), None),
        (Some("é".repeat(65)), String::new(), Some("64 characters")),
    ] {
        let valid = check(&|r| r.timezone.clone_from(&zone), fault);
        assert!(valid.is_none_or(|v| v.timezone == want));
    }
    for (cron, want, fault) in [
        (None, None, None),
        (Some(""), None, None),
        (Some(" 0 9 * * 1-5 "), Some("0 9 * * 1-5"), None),
        (Some("every day"), None, Some("cron")),
    ] {
        let valid = check(&|r| r.cron = text(cron), fault);
        assert!(valid.is_none_or(|v| v.cron.as_deref() == want));
    }
    let edges = [i32::MIN, 0, 1, 2, 59, 60, 61, 99, 100, 101, 2699, 2700, 2701, i32::MAX];
    for raw in edges.into_iter().map(Some).chain([None]) {
        let valid = check(&|r| (r.fresh_secs, r.max_batch) = (raw, raw), None).unwrap();
        let near = |low, high, default| {
            (low..=high).min_by_key(|n: &i32| n.abs_diff(raw.unwrap_or(default)))
        };
        assert_eq!(Some(valid.fresh_secs), near(60, 2700, 900), "{raw:?}");
        assert_eq!(Some(valid.max_batch), near(1, 100, 20), "{raw:?}");
    }
    let plain = check(&|_| (), None).unwrap();
    assert_eq!(
        (plain.on_stale, plain.enabled, plain.overlap),
        (OnStale::Followup, true, Overlap::Allow)
    );
    assert_eq!((plain.then_preset_id, plain.env, plain.template), (None, EnvEdit::Unchanged, None));
    let set = check(
        &|r| {
            (r.enabled, r.overlap, r.then_preset_id) =
                (Some(false), Some(Overlap::Skip), Some(POOL));
        },
        None,
    );
    assert_eq!(
        set.map(|v| (v.enabled, v.overlap, v.then_preset_id)),
        Some((false, Overlap::Skip, Some(POOL)))
    );
    searched(cases);
}

/// A callback address is https, at most 2048 characters, and only for a dispatcher; a blank one
/// is none. Bound: every address below on both targets.
#[test]
fn a_callback_address_is_https_on_a_dispatcher() {
    let long = |n: usize| format!("https://{}", "é".repeat(n - 8));
    let addresses = [
        String::new(),
        " ".into(),
        " https://x/h ".into(),
        "http://x/h".into(),
        "x https://".into(),
        long(2048),
        long(2049),
    ];
    for (i, raw) in addresses.iter().enumerate() {
        for container in [false, true] {
            let req = LaunchPresetRequest { notify_url: Some(raw.clone()), ..on(container) };
            let valid = judged(
                &req,
                &[
                    (i > 1 && !container, "dispatcher targets only"),
                    (matches!(i, 3 | 4) && container, "https"),
                    (i == 6 && container, "2048 characters"),
                ],
            );
            let want = (i > 1).then(|| raw.trim().to_owned());
            assert!(valid.is_none_or(|v| v.notify_url == want), "{raw}");
        }
    }
    searched(addresses.len() * 2);
}

/// Env is left alone unless the request names it. Names are capital letters, digits and `_`, not
/// starting with a digit; on a dispatcher none redirects egress or is reserved there. At most 64 names
/// together, 16 KiB per value. Bound: every pair of a kept and a set name out of the list, on both targets.
#[test]
fn env_is_edited_only_with_valid_names_and_never_shown() {
    let names = [
        None,
        Some("A_1"),
        Some("_A"),
        Some("lower"),
        Some("1A"),
        Some(""),
        Some("A-B"),
        Some("X_BASE_URL"),
        Some("X_BASE_URL_2"),
        Some("WORKER_NET_X"),
        Some("PATH"),
        Some("CCTUI_X"),
        Some("HTTP_PROXY"),
        Some("MY_WORKER_NET_X"),
    ];
    let mut cases = 0;
    for (keep, set) in names.iter().flat_map(|k| names.iter().map(move |s| (*k, *s))) {
        for container in [false, true] {
            for (keys_sent, env_sent) in [(true, true), (true, false), (false, true)] {
                cases += 1;
                let (keep, set) = (keep.filter(|_| keys_sent), set.filter(|_| env_sent));
                let values = set.map(|n| (n.to_owned(), "s3cr3t".to_owned())).into_iter();
                let values: crate::sealed_env::EnvMap = values.collect();
                let req = LaunchPresetRequest {
                    env_keys: keys_sent.then(|| keep.map(Into::into).into_iter().collect()),
                    env: env_sent.then(|| EnvValues(values.clone())),
                    ..on(container)
                };
                let any = |bad: &[&str]| [keep, set].iter().flatten().any(|n| bad.contains(n));
                let valid = judged(
                    &req,
                    &[
                        (any(&["lower", "1A", "", "A-B"]), "invalid env key"),
                        (
                            container
                                && any(&[
                                    "X_BASE_URL",
                                    "WORKER_NET_X",
                                    "PATH",
                                    "CCTUI_X",
                                    "HTTP_PROXY",
                                ]),
                            "reserved",
                        ),
                    ],
                );
                let Some(valid) = valid else { continue };
                assert!(!format!("{valid:?}").contains("s3cr3t"));
                assert!(set.is_none_or(|n| format!("{valid:?}").contains(n)));
                let keep = keep.map(Into::into).into_iter().collect();
                assert_eq!(valid.env, EnvEdit::Edit { keep, set: values });
            }
        }
    }
    for (count, bytes) in [(64, 16 * 1024), (65, 1), (1, 16 * 1024 + 1)] {
        cases += 1;
        let name = |i: usize| format!("A{i}");
        let req = LaunchPresetRequest {
            env_keys: Some((0..count).map(name).collect()),
            env: Some(EnvValues([(name(0), "x".repeat(bytes))].into())),
            ..on(false)
        };
        judged(&req, &[(count > 64, "at most 64"), (bytes > 16 * 1024, "at most 16384 bytes")]);
    }
    searched(cases);
}

/// A template sent is tidied: text trimmed, blank text gone, each label once in its first place,
/// a context without items or automation gone, file names never taken from the caller. On a
/// dispatcher only one that sets nothing passes. Bound: up to three labels, both sides of 64.
#[test]
fn a_template_is_tidied_and_stays_blank_on_a_dispatcher() {
    let texts = [None, Some(" "), Some(" t ")];
    let context = |items, auto| SpawnContext { items: vec!["rule".into(); items], auto };
    let contexts = [None, Some(context(0, false)), Some(context(0, true)), Some(context(1, false))];
    let mut lists: Vec<Vec<&str>> = vec![vec![]];
    for length in 1..=3 {
        let longer: Vec<_> = lists.iter().filter(|l| l.len() == length - 1).cloned().collect();
        lists.extend(longer.iter().flat_map(|l| {
            ["a", " a ", " ", "b"].map(|next| l.iter().copied().chain([next]).collect())
        }));
    }
    let mut cases = 0;
    for (labels, (effort, tier)) in
        lists.iter().flat_map(|l| texts.iter().flat_map(move |e| texts.map(|t| (l, (*e, t)))))
    {
        for (c, bits) in contexts.iter().flat_map(|c| (0..8_u8).map(move |b| (c, b))) {
            cases += 1;
            let (container, profile, archive) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
            let sent = SpawnTemplate {
                effort: text(effort),
                service_tier: text(tier),
                label_ids: labels.iter().map(|l| (*l).into()).collect(),
                context: c.clone(),
                profile_id: profile.then_some(POOL),
                auto_archive: archive,
                attachment_names: vec!["forged.md".into()],
            };
            let first =
                |id: &'static str| labels.iter().position(|l| l.trim() == id).map(|at| (at, id));
            let mut kept: Vec<_> = [first("a"), first("b")].into_iter().flatten().collect();
            kept.sort_unstable();
            let want = SpawnTemplate {
                effort: (effort == Some(" t ")).then(|| "t".into()),
                service_tier: (tier == Some(" t ")).then(|| "t".into()),
                label_ids: kept.iter().map(|(_, id)| (*id).into()).collect(),
                context: c.clone().filter(|c| *c != contexts[1].clone().unwrap()),
                attachment_names: vec![],
                profile_id: sent.profile_id,
                auto_archive: archive,
            };
            let blank = want == SpawnTemplate::default();
            let req = LaunchPresetRequest { template: Some(sent), ..on(container) };
            let valid = judged(&req, &[(container && !blank, "machine targets only")]);
            assert!(valid.is_none_or(|v| v.template == Some(want)), "{req:?}");
        }
    }
    for (labels, items) in [(64, 64), (65, 0), (0, 65)] {
        cases += 1;
        let template = SpawnTemplate {
            label_ids: (0..labels).map(|i| i.to_string()).collect(),
            context: Some(context(items, true)),
            ..SpawnTemplate::default()
        };
        let req = LaunchPresetRequest { template: Some(template), ..on(false) };
        judged(&req, &[(labels.max(items) > 64, "at most 64")]);
    }
    searched(cases);
}
