//! Every combination of what the owner allowed, what the parent may do, and what is asked.

use super::*;
use serde_json::json;

/// The mode a parent runs in, and whether it works without asking for itself.
const MODES: [(Option<&str>, bool); 10] = [
    (None, false),
    (Some("new-word"), false),
    (Some("ask"), false),
    (Some("default"), false),
    (Some("plan"), false),
    (Some("auto"), false),
    (Some("acceptEdits"), false),
    (Some("yolo"), true),
    (Some("bypassPermissions"), true),
    (Some("whip"), true),
];

/// A parent answers for its child only when the owner lets agents answer this kind of prompt and
/// granted it to this session. To say yes it must also run without asking for itself; to say no it
/// need not.
#[test]
fn a_parent_answers_only_what_it_was_given_twice() {
    let values =
        [None, Some(json!(null)), Some(json!(false)), Some(json!("true")), Some(json!(true))];
    let mut cases = 0;
    for (own, other) in [("permission", "trust"), ("trust", "permission")] {
        let tool = if own == "trust" { WORKSPACE_TRUST_TOOL } else { "Bash" };
        let prompt = Prompt { tool: tool.to_owned(), about: String::new() };
        for value in &values {
            for flags in 0..8_u8 {
                let [elsewhere, granted, allow] = [1, 2, 4].map(|bit| flags & bit != 0);
                for (mode, free) in MODES {
                    cases += 1;
                    let mut kinds = json!({ other: elsewhere });
                    if let Some(value) = value {
                        kinds[own] = value.clone();
                    }
                    let grants = Grants {
                        settings: Some(json!({ SETTING_KEY: kinds })),
                        granted,
                        permission_mode: mode.map(str::to_owned),
                        chosen_mode: None,
                    };
                    let kind_on = *value == Some(json!(true));
                    let got = refusal(&grants, &prompt, allow);
                    let want = kind_on && granted && (free || !allow);
                    assert_eq!(got.is_none(), want, "{grants:?} {own} allow {allow}");
                    let blames_kind =
                        got.is_some_and(|why| why.contains(&format!("answer {own} ")));
                    assert_eq!(blames_kind, !kind_on, "{grants:?}");
                }
            }
        }
    }
    let prompt = Prompt { tool: "Bash".to_owned(), about: String::new() };
    for settings in [None, Some(json!(null)), Some(json!({})), Some(json!({ SETTING_KEY: true }))] {
        let grants = Grants {
            settings,
            granted: true,
            permission_mode: Some("yolo".to_owned()),
            chosen_mode: None,
        };
        assert!(refusal(&grants, &prompt, true).is_some());
    }
    let settings = Some(json!({ SETTING_KEY: { "permission": true } }));
    let turned = Grants {
        settings,
        granted: true,
        permission_mode: Some("yolo".to_owned()),
        chosen_mode: Some("ask".to_owned()),
    };
    assert!(refusal(&turned, &prompt, true).is_some(), "chosen as ask, it opens nothing");
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
