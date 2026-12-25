use super::*;
use serde_json::{Value, json};

/// A template is blank when a run would notice none of it: stored files do not count, nor does a
/// context that asks for nothing. It is written as the fields that hold something, and read back
/// the same. Every mix of the seven fields, each absent, empty and filled.
#[test]
fn a_template_is_blank_only_when_a_run_would_not_notice_it() {
    let texts = [None, Some(String::new()), Some("high".to_owned())];
    let lists = [vec![], vec!["l1".to_owned()]];
    let contexts = [None, Some((0, false)), Some((1, false)), Some((0, true)), Some((1, true))];
    let bound = [3, 3, 2, 5, 2, 2, 2];
    let cases: usize = bound.iter().product();
    for case in 0..cases {
        let mut rest = case;
        let at = bound.map(|n| {
            let i = rest % n;
            rest /= n;
            i
        });
        let context = contexts[at[3]]
            .map(|(n, auto)| SpawnContext { items: vec!["notes".to_owned(); n], auto });
        let template = SpawnTemplate {
            effort: texts[at[0]].clone(),
            service_tier: texts[at[1]].clone(),
            label_ids: lists[at[2]].clone(),
            context,
            profile_id: (at[4] == 1).then(Uuid::nil),
            auto_archive: at[5] == 1,
            attachment_names: lists[at[6]].clone(),
        };
        let noticed = [at[0] > 0, at[1] > 0, at[2] > 0, at[3] > 1, at[4] > 0, at[5] > 0];
        assert_eq!(template.is_blank(), !noticed.contains(&true), "{template:?}");

        let names = [
            "effort",
            "service_tier",
            "label_ids",
            "context",
            "profile_id",
            "auto_archive",
            "attachment_names",
        ];
        let mut held: Vec<_> =
            names.into_iter().zip(at).filter(|(_, i)| *i > 0).map(|(n, _)| n).collect();
        held.sort_unstable();
        let wire = serde_json::to_value(&template).unwrap();
        let mut written: Vec<_> = wire.as_object().unwrap().keys().map(String::as_str).collect();
        written.sort_unstable();
        assert_eq!(written, held);
        assert_eq!(serde_json::from_value::<SpawnTemplate>(wire).unwrap(), template);
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Each choice has one lower-case word, the same in the database and on the wire, and no other text
/// is one. The first word of each is what a preset gets that does not say.
#[test]
fn a_choice_is_read_by_its_own_word_only() {
    let words = ["followup", "new", "allow", "skip", "", "New", "SKIP", " new", "allow ", "queue"];
    for word in words {
        let stale = [("followup", OnStale::Followup), ("new", OnStale::New)]
            .into_iter()
            .find_map(|(w, v)| (w == word).then_some(v));
        let overlap = [("allow", Overlap::Allow), ("skip", Overlap::Skip)]
            .into_iter()
            .find_map(|(w, v)| (w == word).then_some(v));
        assert_eq!((OnStale::parse(word), Overlap::parse(word)), (stale, overlap), "{word:?}");
        assert_eq!(serde_json::from_value::<OnStale>(json!(word)).ok(), stale, "{word:?}");
        assert_eq!(serde_json::from_value::<Overlap>(json!(word)).ok(), overlap, "{word:?}");
        for (written, wire) in
            [stale.map(|v| (v.as_str(), json!(v))), overlap.map(|v| (v.as_str(), json!(v)))]
                .into_iter()
                .flatten()
        {
            assert_eq!((written, wire), (word, json!(word)));
        }
    }
    assert_eq!((OnStale::default(), Overlap::default()), (OnStale::Followup, Overlap::Allow));
    println!("akashi: {{\"cases\": {}, \"complete\": true}}", words.len());
}

/// Printing a request for a log says how many secrets it has and never one of them; the request
/// itself keeps them. An absent `env` stays apart from an empty one. Zero to three secrets.
#[test]
fn a_secret_is_never_printed() {
    let base = json!({"name": "n", "prompt": "p"});
    let absent: LaunchPresetRequest = serde_json::from_value(base.clone()).unwrap();
    assert!(absent.env.is_none() && absent.env_keys.is_none());
    for n in 0..4 {
        let env: Value = (0..n).map(|i| (format!("KEY{i}"), json!(format!("s3cr3t{i}")))).collect();
        let mut body = base.clone();
        body["env"] = env.clone();
        let request: LaunchPresetRequest = serde_json::from_value(body).unwrap();
        for shown in [format!("{request:?}"), format!("{request:#?}")] {
            assert!(shown.contains(&format!("<{n} secret(s) redacted>")), "{shown}");
            assert!(!shown.contains("s3cr3t") && !shown.contains("KEY"), "{shown}");
        }
        assert_eq!(serde_json::to_value(request.env).unwrap(), env);
    }
    println!("akashi: {{\"cases\": 5, \"complete\": true}}");
}
