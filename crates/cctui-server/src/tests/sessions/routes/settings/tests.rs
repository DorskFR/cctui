use std::collections::BTreeSet;

use axum::extract::Path;
use cctui_server_kernel::auth::KeyKind;
use serde_json::json;
use uuid::Uuid;

use super::{
    AppState, AuthContext, Extension, Json, SettingsPayload, State, StatusCode, clamp_auto_resume,
    clamp_harness_mode, clamp_locale, clamp_macros, clamp_plugins, clamp_secret_scrub,
    clamp_session_emoji_prefix, clamp_whip_stop_phrases, get_settings, harness_mode_of,
    harness_mode_to_adapter_token, put_settings, secret_scrub_of, whip_stop_phrases_of,
};

#[test]
fn clamp_plugins_keeps_installed_boolean_flags_and_drops_an_empty_block() {
    let installed = |id: &str| match id {
        "yubisashi" => Some(vec!["host".to_owned(), "cert".to_owned()]),
        "x" => Some(vec![]),
        _ => None,
    };
    let mut data = json!({ "plugins": { "enabled": { "yubisashi": true, "other": "yes", "": true, "gone": true } } });
    clamp_plugins(&mut data, None, installed);
    assert_eq!(data["plugins"], json!({ "enabled": { "yubisashi": true } }));

    let mut empty = json!({ "plugins": { "enabled": { "x": 1 } } });
    clamp_plugins(&mut empty, None, installed);
    assert_eq!(empty, json!({}));

    let mut junk = json!({ "plugins": "on" });
    clamp_plugins(&mut junk, None, installed);
    assert_eq!(junk, json!({}));

    let mut absent = json!({ "macros": { "enabled": true } });
    clamp_plugins(&mut absent, None, installed);
    assert_eq!(absent, json!({ "macros": { "enabled": true } }));

    let mut none = json!({ "plugins": { "enabled": { "yubisashi": true } } });
    clamp_plugins(&mut none, None, |_| None);
    assert_eq!(none, json!({}));
}

#[test]
fn clamp_plugins_keeps_declared_string_config_only() {
    let installed = |id: &str| match id {
        "yubisashi" => Some(vec!["host".to_owned(), "cert".to_owned()]),
        "x" => Some(vec![]),
        _ => None,
    };
    let long = "a".repeat(513);
    let mut data = json!({ "plugins": { "config": {
        "yubisashi": { "host": "10.0.0.5", "cert": "", "nope": "v", "n": 1 },
        "x": { "host": "dropped, undeclared" },
        "ghost": { "host": "dropped, not installed" },
        "y": { "host": long }
    } } });
    clamp_plugins(&mut data, None, installed);
    assert_eq!(data["plugins"], json!({ "config": { "yubisashi": { "host": "10.0.0.5" } } }));

    let mut both = json!({ "plugins": {
        "enabled": { "yubisashi": false },
        "config": { "yubisashi": { "cert": "/c.pem" } }
    } });
    clamp_plugins(&mut both, None, installed);
    assert_eq!(
        both["plugins"],
        json!({ "enabled": { "yubisashi": false }, "config": { "yubisashi": { "cert": "/c.pem" } } })
    );

    let mut over = json!({ "plugins": { "config": { "yubisashi": { "host": "a".repeat(513) } } } });
    clamp_plugins(&mut over, None, installed);
    assert_eq!(over, json!({}));
}

#[test]
fn clamp_plugins_keeps_what_is_stored_of_a_plugin_out_of_use() {
    let in_use = |id: &str| (id == "yubisashi").then(|| vec!["host".to_owned()]);
    let stored = json!({ "plugins": {
        "enabled": { "yubisashi": true, "off": true },
        "config": { "yubisashi": { "host": "old" }, "off": { "token": "t" } },
        "hostTokens": { "off": "sealed" }
    } });
    let mut data = json!({ "plugins": {
        "enabled": { "yubisashi": false, "off": false, "never": true },
        "config": { "off": { "token": "changed" }, "never": { "k": "v" } }
    } });
    clamp_plugins(&mut data, Some(&stored), in_use);
    assert_eq!(
        data["plugins"],
        json!({
            "enabled": { "yubisashi": false, "off": true },
            "config": { "off": { "token": "t" } }
        })
    );

    let mut silent = json!({ "nav": "top" });
    clamp_plugins(&mut silent, Some(&stored), in_use);
    assert_eq!(
        silent["plugins"],
        json!({ "enabled": { "off": true }, "config": { "off": { "token": "t" } } })
    );
}

#[tokio::test]
async fn a_save_while_a_plugin_is_off_keeps_the_users_choice() {
    let Some(url) = cctui_server_kernel::test_support::db_url("settings_plugin_off") else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
    let user_id = a_user(&pool).await;
    let state = AppState::for_test(pool.clone());
    let archive = cctui_server_extras::plugin_archive::test_support::demo_tgz(None, "1.0.0");
    let plugin = cctui_server_extras::plugin_archive::load_archive(&archive, true).unwrap();
    state.plugins.detach();
    state.plugins.upsert_installed(plugin);
    let put = async |data: serde_json::Value| {
        let read =
            get_settings(State(state.clone()), Extension(ctx(user_id)), None).await.unwrap().0;
        let body = SettingsPayload { version: 1, data, revision: read.revision };
        put_settings(State(state.clone()), Extension(ctx(user_id)), Json(body)).await.unwrap().0
    };

    let chosen = json!({ "enabled": { "demo": true } });
    let saved = put(json!({ "nav": "side", "plugins": chosen })).await;
    assert_eq!(saved.data["plugins"], chosen);
    state.plugins.set_installed_enabled("demo", false);
    let saved = put(json!({ "nav": "top", "plugins": chosen })).await;
    assert_eq!((&saved.data["nav"], &saved.data["plugins"]), (&json!("top"), &chosen));

    sqlx::query("DELETE FROM users WHERE id = $1").bind(user_id).execute(&pool).await.unwrap();
}

#[test]
fn clamp_auto_resume_coerces_to_a_boolean() {
    let mut truthy = json!({ "autoResumeOnConnectionLoss": "yes" });
    clamp_auto_resume(&mut truthy);
    assert_eq!(truthy["autoResumeOnConnectionLoss"], json!(false));
    let mut on = json!({ "autoResumeOnConnectionLoss": true });
    clamp_auto_resume(&mut on);
    assert_eq!(on["autoResumeOnConnectionLoss"], json!(true));
    let mut absent = json!({});
    clamp_auto_resume(&mut absent);
    assert_eq!(absent, json!({}));
}

#[test]
fn clamp_session_emoji_prefix_coerces_to_a_boolean() {
    // A truthy string must not survive: the SQL read compares the stored
    // JSON to `true`, so only a real boolean can enable the prefix.
    let mut truthy = json!({ "sessionEmojiPrefix": "yes" });
    clamp_session_emoji_prefix(&mut truthy);
    assert_eq!(truthy["sessionEmojiPrefix"], json!(false));

    let mut on = json!({ "sessionEmojiPrefix": true });
    clamp_session_emoji_prefix(&mut on);
    assert_eq!(on["sessionEmojiPrefix"], json!(true));

    // Absence stays implicit rather than being materialized as `false`.
    let mut absent = json!({});
    clamp_session_emoji_prefix(&mut absent);
    assert_eq!(absent, json!({}));
}

#[test]
fn clamp_secret_scrub_rejects_bad_regex_and_keeps_valid() {
    let mut good = json!({
        "secretScrubEnabled": true,
        "secretScrubPatterns": [{ "name": "acme", "regex": "ACME-[0-9]+", "enabled": true }],
    });
    assert!(clamp_secret_scrub(&mut good).is_ok());
    assert_eq!(good["secretScrubPatterns"][0]["regex"], "ACME-[0-9]+");

    let mut bad = json!({ "secretScrubPatterns": [{ "name": "x", "regex": "([a-z" }] });
    assert!(clamp_secret_scrub(&mut bad).is_err());
}

#[test]
fn secret_scrub_of_returns_only_enabled_patterns() {
    let data = json!({
        "secretScrubEnabled": true,
        "secretScrubPatterns": [
            { "name": "on", "regex": "AAA[0-9]+", "enabled": true },
            { "name": "off", "regex": "BBB[0-9]+", "enabled": false },
        ],
    });
    let cfg = secret_scrub_of(&data);
    assert!(cfg.enabled);
    assert_eq!(cfg.patterns.len(), 1);
    assert_eq!(cfg.patterns[0].name, "on");
}

#[test]
fn secret_scrub_is_on_when_the_user_never_chose() {
    assert!(secret_scrub_of(&json!({})).enabled);
    assert!(secret_scrub_of(&json!(null)).enabled);
    assert!(!secret_scrub_of(&json!({ "secretScrubEnabled": false })).enabled);
}

#[test]
fn clamp_secret_scrub_opt_ins_default_false() {
    let mut data = json!({
        "secretScrubOutbound": "yes",
        "secretScrubLocalTranscripts": null,
    });
    assert!(clamp_secret_scrub(&mut data).is_ok());
    assert_eq!(data["secretScrubOutbound"], json!(false));
    assert_eq!(data["secretScrubLocalTranscripts"], json!(false));

    let mut on = json!({ "secretScrubOutbound": true, "secretScrubLocalTranscripts": true });
    assert!(clamp_secret_scrub(&mut on).is_ok());
    assert_eq!(on["secretScrubOutbound"], json!(true));
    assert_eq!(on["secretScrubLocalTranscripts"], json!(true));

    let mut absent = json!({ "secretScrubEnabled": true });
    assert!(clamp_secret_scrub(&mut absent).is_ok());
    assert!(absent.get("secretScrubOutbound").is_none());
    assert!(absent.get("secretScrubLocalTranscripts").is_none());
}

#[test]
fn secret_scrub_opt_ins_are_off_unless_chosen() {
    use cctui_server_kernel::execution_settings::secret_scrub_outbound_of;
    assert!(!secret_scrub_of(&json!({})).local_transcripts);
    assert!(!secret_scrub_outbound_of(&json!({})));
    assert!(!secret_scrub_outbound_of(&json!(null)));
    let data = json!({ "secretScrubOutbound": true, "secretScrubLocalTranscripts": true });
    assert!(secret_scrub_of(&data).local_transcripts);
    assert!(secret_scrub_outbound_of(&data));
}

#[test]
fn secret_scrub_opt_ins_need_the_base_switch() {
    use cctui_server_kernel::execution_settings::secret_scrub_outbound_of;
    let off = json!({
        "secretScrubEnabled": false,
        "secretScrubOutbound": true,
        "secretScrubLocalTranscripts": true,
    });
    let cfg = secret_scrub_of(&off);
    assert!(!cfg.enabled);
    assert!(!cfg.local_transcripts);
    assert!(!secret_scrub_outbound_of(&off));
    let on = json!({
        "secretScrubEnabled": true,
        "secretScrubOutbound": true,
        "secretScrubLocalTranscripts": true,
    });
    assert!(secret_scrub_of(&on).local_transcripts);
    assert!(secret_scrub_outbound_of(&on));
}

#[test]
fn clamp_secret_scrub_drops_empty_patterns_key() {
    let mut data = json!({ "secretScrubPatterns": [{ "regex": "  " }] });
    assert!(clamp_secret_scrub(&mut data).is_ok());
    assert!(data.get("secretScrubPatterns").is_none());
}

#[test]
fn harness_mode_of_clamps_unknown_and_missing_to_bg() {
    assert_eq!(harness_mode_of(&json!({})), "bg");
    assert_eq!(harness_mode_of(&json!({ "harnessMode": "wat" })), "bg");
    assert_eq!(harness_mode_of(&json!({ "harnessMode": 3 })), "bg");
    assert_eq!(harness_mode_of(&json!({ "harnessMode": "sdk" })), "sdk");
    assert_eq!(harness_mode_of(&json!({ "harnessMode": "oneshot" })), "oneshot");
}

#[test]
fn clamp_rewrites_a_typo_but_leaves_absence_implicit() {
    let mut bad = json!({ "harnessMode": "wat", "theme": "dark" });
    clamp_harness_mode(&mut bad);
    assert_eq!(bad["harnessMode"], "bg");
    assert_eq!(bad["theme"], "dark");

    let mut none = json!({ "theme": "dark" });
    clamp_harness_mode(&mut none);
    assert!(none.get("harnessMode").is_none());
}

#[test]
fn whip_phrases_absent_stays_none() {
    assert_eq!(whip_stop_phrases_of(&json!({})), None);
    let mut data = json!({ "theme": "dark" });
    clamp_whip_stop_phrases(&mut data);
    assert!(data.get("whipStopPhrases").is_none());
}

#[test]
fn whip_phrases_default_block_is_dropped() {
    let mut data = json!({ "whipStopPhrases": { "mode": "extend", "phrases": [] } });
    clamp_whip_stop_phrases(&mut data);
    assert!(data.get("whipStopPhrases").is_none());
}

#[test]
fn whip_phrases_trims_lowercases_dedupes_and_drops_empties() {
    let mut data = json!({
        "whipStopPhrases": {
            "mode": "extend",
            "phrases": ["  Pour Une Autre Session ", "", "pour une autre session", "  "]
        }
    });
    clamp_whip_stop_phrases(&mut data);
    assert_eq!(
        data["whipStopPhrases"],
        json!({ "mode": "extend", "phrases": ["pour une autre session"] })
    );
}

#[test]
fn whip_phrases_replace_mode_and_guidance_survive() {
    let mut data = json!({
        "whipStopPhrases": {
            "mode": "replace",
            "phrases": ["prêt pour ta relecture"],
            "guidance": "  Continue en français.  "
        }
    });
    clamp_whip_stop_phrases(&mut data);
    assert_eq!(
        data["whipStopPhrases"],
        json!({
            "mode": "replace",
            "phrases": ["prêt pour ta relecture"],
            "guidance": "Continue en français."
        })
    );
}

#[test]
fn whip_phrases_unknown_mode_clamps_to_extend() {
    let block = whip_stop_phrases_of(&json!({
        "whipStopPhrases": { "mode": "wat", "phrases": ["x"] }
    }))
    .unwrap();
    assert_eq!(block["mode"], "extend");
}

#[test]
fn whip_phrases_caps_count() {
    let many: Vec<String> = (0..500).map(|i| format!("phrase {i}")).collect();
    let block = whip_stop_phrases_of(&json!({
        "whipStopPhrases": { "mode": "replace", "phrases": many }
    }))
    .unwrap();
    assert_eq!(block["phrases"].as_array().unwrap().len(), super::MAX_WHIP_PHRASES);
}

#[test]
fn clamp_locale_keeps_known_drops_unknown_and_leaves_absence() {
    let mut en = json!({ "locale": "en", "theme": "dark" });
    clamp_locale(&mut en);
    assert_eq!(en["locale"], "en");
    assert_eq!(en["theme"], "dark");

    let mut fr = json!({ "locale": "fr" });
    clamp_locale(&mut fr);
    assert_eq!(fr["locale"], "fr");

    let mut bad = json!({ "locale": "de" });
    clamp_locale(&mut bad);
    assert!(bad.get("locale").is_none());

    let mut typed = json!({ "locale": 3 });
    clamp_locale(&mut typed);
    assert!(typed.get("locale").is_none());

    let mut absent = json!({ "theme": "dark" });
    clamp_locale(&mut absent);
    assert!(absent.get("locale").is_none());
}

#[test]
fn adapter_token_maps_bg_to_claude_daemon_and_passes_others_through() {
    assert_eq!(harness_mode_to_adapter_token(Some("bg")), "claude-daemon");
    assert_eq!(harness_mode_to_adapter_token(None), "claude-daemon");
    assert_eq!(harness_mode_to_adapter_token(Some("typo")), "claude-daemon");
    assert_eq!(harness_mode_to_adapter_token(Some("sdk")), "sdk");
    assert_eq!(harness_mode_to_adapter_token(Some("oneshot")), "oneshot");
}

#[test]
fn clamp_macros_keeps_well_formed_items_and_drops_an_empty_off_block() {
    let mut data = serde_json::json!({
        "macros": {
            "enabled": "yes",
            "items": [
                { "title": "  Nettoyage ", "prompt": "range le dépôt", "model": "opus",
                  "effort": "high", "pool_id": "p1", "confirm": false, "adapter": "" },
                { "title": "sans prompt", "prompt": "   " },
                "garbage"
            ]
        }
    });
    clamp_macros(&mut data);
    let block = &data["macros"];
    assert_eq!(block["enabled"], serde_json::json!(false));
    let items = block["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["title"], "Nettoyage");
    assert_eq!(items[0]["adapter"], "claude-code");
    assert_eq!(items[0]["confirm"], serde_json::json!(false));
    assert_eq!(items[0]["pool_id"], "p1");
    assert!(items[0]["machine_id"].is_null());
    assert!(items[0]["id"].as_str().is_some_and(|id| !id.is_empty()));

    let mut off = serde_json::json!({ "macros": { "enabled": false, "items": [] } });
    clamp_macros(&mut off);
    assert!(off.get("macros").is_none());

    let mut on = serde_json::json!({ "macros": { "enabled": true } });
    clamp_macros(&mut on);
    assert_eq!(on["macros"]["enabled"], serde_json::json!(true));
    assert_eq!(on["macros"]["items"], serde_json::json!([]));
}

fn ctx(user_id: Uuid) -> AuthContext {
    AuthContext {
        user_id,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: BTreeSet::from([cctui_server_kernel::auth::Scope::Read]),
        expires_at: None,
    }
}

#[tokio::test]
async fn put_settings_rejects_a_bad_regex_with_the_parse_error() {
    let pool = sqlx::PgPool::connect_lazy("postgres://unused@localhost/none").unwrap();
    let body = SettingsPayload {
        revision: None,
        version: 1,
        data: json!({
            "secretScrubPatterns": [{ "name": "custom", "regex": "*_token", "enabled": true }]
        }),
    };
    let state = State(AppState::for_test(pool));
    let sent = put_settings(state, Extension(ctx(Uuid::new_v4())), Json(body)).await;
    let Err(err) = sent else {
        panic!("an uncompilable pattern must not reach the database");
    };
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    assert!(err.message().contains("*_token"), "{}", err.message());
    assert!(err.message().starts_with("invalid scrub regex"), "{}", err.message());
}

#[tokio::test]
async fn put_settings_refuses_a_copy_read_before_another_write() {
    let Some(url) = cctui_server_kernel::test_support::db_url(
        "put_settings_refuses_a_copy_read_before_another_write",
    ) else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
    let user_id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'settings revision test', $2)")
        .bind(user_id)
        .bind(user_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let state = || State(AppState::for_test(pool.clone()));
    let put = |data: serde_json::Value, revision: Option<String>| {
        put_settings(
            state(),
            Extension(ctx(user_id)),
            Json(SettingsPayload { version: 1, data, revision }),
        )
    };

    let of_another_user = Some("2026-12-24 10:00:00+00".to_owned());
    let Err(refused) = put(json!({ "nav": "top" }), of_another_user).await else {
        panic!("a revision of a row this user does not have is somebody else's copy");
    };
    assert_eq!(refused.status(), StatusCode::CONFLICT);

    let first = put(json!({ "nav": "top" }), None).await.unwrap().0;
    let read_by_stale_tab = get_settings(state(), Extension(ctx(user_id)), None).await.unwrap().0;
    assert_eq!(read_by_stale_tab.revision, first.revision);

    let second = put(json!({ "nav": "side" }), first.revision.clone()).await.unwrap().0;
    assert_ne!(second.revision, first.revision);

    let Err(refused) = put(json!({ "nav": "top" }), read_by_stale_tab.revision).await else {
        panic!("a copy read before the second write must not overwrite it");
    };
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let kept = get_settings(state(), Extension(ctx(user_id)), None).await.unwrap().0;
    assert_eq!(kept.data["nav"], json!("side"));
    assert_eq!(kept.revision, second.revision);

    let Err(refused) = put(json!({}), None).await else {
        panic!("a client that never read the settings must not replace them");
    };
    assert_eq!(refused.status(), StatusCode::PRECONDITION_REQUIRED);
    assert!(refused.message().contains("nothing was saved"), "{}", refused.message());
    let kept = get_settings(state(), Extension(ctx(user_id)), None).await.unwrap().0;
    assert_eq!((kept.data, kept.revision), (second.data, second.revision));

    sqlx::query("DELETE FROM users WHERE id = $1").bind(user_id).execute(&pool).await.unwrap();
}

#[tokio::test]
async fn a_page_of_0_35_keeps_the_settings_it_does_not_know() {
    let Some(url) = cctui_server_kernel::test_support::db_url("settings_older_page") else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
    let user_id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'older page test', $2)")
        .bind(user_id)
        .bind(user_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let put = async |data: serde_json::Value, revision: Option<String>| {
        let state = State(AppState::for_test(pool.clone()));
        let body = Json(SettingsPayload { version: 1, data, revision });
        put_settings(state, Extension(ctx(user_id)), body).await.unwrap().0
    };
    let voice = json!({
        "mode": "whisper", "sessions": [{ "id": "s-1", "name": "build", "color": 0 }],
        "speeds": { "am_onyx": 2 }, "endOfTurnMs": 900, "sentSound": false, "mediaButton": true,
        "phoneHeadphones": true, "voiceMute": false,
    });
    let top = json!({ "coldHold": true, "coldHoldMinTokens": 50_000, "agentAnswers": true });
    let mut all = top.clone();
    all["voice"] = voice.clone();
    let new = put(all, None).await;

    let old = json!({ "voice": { "inputMode": "push", "speed": 2 } });
    let saved = put(old, new.revision).await;
    for (kept, of) in [(&top, &saved.data), (&voice, &saved.data["voice"])] {
        for (key, value) in kept.as_object().unwrap() {
            assert_eq!(&of[key], value, "{key}");
        }
    }
    assert_eq!(saved.data["voice"]["speed"], 2, "what it does know, it changes");

    let cleared = put(json!({ "voice": { "mode": "mic" } }), saved.revision).await;
    assert_eq!(cleared.data["voice"], json!({ "mode": "mic" }), "today's page clears on purpose");
    for key in top.as_object().unwrap().keys() {
        assert!(cleared.data.get(key).is_none(), "{key}");
    }

    // A page of 0.37 from before talking over a reply had settings of its own.
    let mut chosen = json!({ "mode": "voice", "sentSound": false });
    for (key, value) in [
        ("bargeInMs", json!(900)),
        ("bargeInLevel", json!("any")),
        ("stopWords", json!(["basta"])),
        ("muteCue", json!("sound")),
        ("folders", json!({ "m/home": { "voice": "am_onyx", "speed": null } })),
    ] {
        chosen[key] = value;
    }
    let asks_no_more = json!({ "schedulesWithoutAsking": true, "voice": chosen });
    let new = put(asks_no_more, cleared.revision).await;
    let old = json!({ "voice": { "mode": "mic" } });
    let saved = put(old, new.revision).await;
    let kept = json!({
        "mode": "mic", "bargeInMs": 900, "bargeInLevel": "any", "stopWords": ["basta"],
        "muteCue": "sound", "folders": { "m/home": { "voice": "am_onyx", "speed": null } },
    });
    assert_eq!(saved.data["voice"], kept, "and what it did know, it cleared");
    assert_eq!(saved.data["schedulesWithoutAsking"], true);
    let none = json!({
        "bargeInMs": 400, "bargeInLevel": "normal", "stopWords": [], "muteCue": "none",
        "folders": {},
    });
    let today = json!({ "schedulesWithoutAsking": false, "voice": none });
    let emptied = put(today, saved.revision).await;
    assert_eq!(emptied.data["voice"], none, "today's page empties the list on purpose");
    assert!(emptied.data.get("schedulesWithoutAsking").is_none(), "off is not stored");
    sqlx::query("DELETE FROM users WHERE id = $1").bind(user_id).execute(&pool).await.unwrap();
}

#[tokio::test]
async fn only_a_person_changes_what_keeps_sessions_safe() {
    let Some(url) = cctui_server_kernel::test_support::db_url("settings_person_only") else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
    let user_id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'deny rules test', $2)")
        .bind(user_id)
        .bind(user_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let person = ctx(user_id);
    let machine = AuthContext { machine_id: Some(Uuid::new_v4()), ..ctx(user_id) };
    let put = async |who: &AuthContext, data: serde_json::Value| {
        let state = || State(AppState::for_test(pool.clone()));
        let read = get_settings(state(), Extension(who.clone()), None).await.unwrap().0;
        let body = SettingsPayload { version: 1, data, revision: read.revision };
        put_settings(state(), Extension(who.clone()), Json(body)).await
    };
    let rules = json!([{ "rule": "Read(~/.aws/**)", "on": true }]);

    let set = json!({ "denyRules": rules, "secretScrubOutbound": true });
    let saved = put(&person, set).await.unwrap().0;
    assert_eq!(saved.data["denyRules"], rules);
    for (key, looser) in [
        ("denyRules", json!([])),
        ("denyRules", json!([{ "rule": "Read(~/.aws/**)", "on": false }])),
        ("secretScrubEnabled", json!(false)),
        ("secretScrubOutbound", json!(false)),
        ("agentAnswers", json!({ "permission": true })),
        ("coldHold", json!(true)),
        ("coldHoldMinTokens", json!(1_000_000)),
    ] {
        let mut data = saved.data.clone();
        data[key] = looser;
        let Err(refused) = put(&machine, data).await else {
            panic!("a machine's key must not loosen {key}");
        };
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{key}");
    }
    let old_client = json!({ "nav": "top", "secretScrubOutbound": true });
    let other = put(&machine, old_client).await.unwrap().0;
    assert_eq!(other.data["denyRules"], rules, "kept by a client that does not send it");
    let cleared = put(&person, json!({ "denyRules": [] })).await.unwrap().0;
    assert_eq!(cleared.data["denyRules"], json!([]));

    sqlx::query("DELETE FROM users WHERE id = $1").bind(user_id).execute(&pool).await.unwrap();
}

/// A user with settings of their own in a fresh database.
async fn a_user(pool: &sqlx::PgPool) -> Uuid {
    let user_id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $2)")
        .bind(user_id)
        .bind(user_id.to_string())
        .execute(pool)
        .await
        .unwrap();
    user_id
}

async fn save(pool: &sqlx::PgPool, who: Uuid, data: serde_json::Value) -> SettingsPayload {
    let state = || State(AppState::for_test(pool.clone()));
    let read = get_settings(state(), Extension(ctx(who)), None).await.unwrap().0;
    let body = SettingsPayload { version: 1, data, revision: read.revision };
    put_settings(state(), Extension(ctx(who)), Json(body)).await.unwrap().0
}

#[tokio::test]
async fn a_replaced_copy_is_kept_and_can_be_put_back() {
    use cctui_server_sessions::routes::settings_history::{list, restore};
    let Some(url) = cctui_server_kernel::test_support::db_url("settings_history") else { return };
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
    let state = || State(AppState::for_test(pool.clone()));
    let (user_id, other) = (a_user(&pool).await, a_user(&pool).await);
    let versions = async |who: Uuid| list(state(), Extension(ctx(who))).await.unwrap().0.versions;

    let full = json!({ "nav": "side", "sessionList": { "sort": "name" } });
    let first = save(&pool, user_id, full.clone()).await;
    assert!(versions(user_id).await.is_empty(), "nothing was replaced yet");
    sqlx::query(
        "UPDATE user_settings SET data = data || '{\"plugins\":{\"hostTokens\":{\"x\":\"sealed\"}}}' \
          WHERE user_id = $1",
    )
    .bind(user_id)
    .execute(&pool)
    .await
    .unwrap();
    save(&pool, user_id, json!({})).await;
    save(&pool, user_id, json!({})).await;
    let outdated =
        SettingsPayload { version: 1, data: json!({ "nav": "top" }), revision: first.revision };
    assert!(put_settings(state(), Extension(ctx(user_id)), Json(outdated)).await.is_err());

    let kept = versions(user_id).await;
    assert_eq!(kept.len(), 1, "neither a save of the same nor a refused one adds a version");
    assert!(kept[0].saved_at <= kept[0].replaced_at && kept[0].bytes > 40, "{kept:?}");
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT data FROM user_settings_history WHERE id = $1")
            .bind(kept[0].id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!stored.to_string().contains("sealed"), "{stored}");

    let id = || Path(kept[0].id);
    let machine = AuthContext { machine_id: Some(Uuid::new_v4()), ..ctx(user_id) };
    let refused = list(state(), Extension(machine.clone())).await.unwrap_err();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let Err(refused) = restore(state(), Extension(machine), id()).await else {
        panic!("a machine's key must not put settings back");
    };
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(versions(other).await.is_empty());
    let Err(refused) = restore(state(), Extension(ctx(other)), id()).await else {
        panic!("nobody restores another user's settings");
    };
    assert_eq!(refused.status(), StatusCode::NOT_FOUND);

    let back = restore(state(), Extension(ctx(user_id)), id()).await.unwrap().0;
    assert_eq!(back.data, full);
    let read = get_settings(state(), Extension(ctx(user_id)), None).await.unwrap().0;
    assert_eq!((read.data, read.revision), (full, back.revision));
    assert_eq!(versions(user_id).await.len(), 2, "what a restore replaces is kept too");

    sqlx::query("DELETE FROM users WHERE id = ANY($1)")
        .bind([user_id, other])
        .execute(&pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_macros_redacted_text_is_stored_sealed_and_served_real() {
    use cctui_server_sessions::macro_seal::seal_stored;
    use cctui_server_sessions::routes::settings_history::{list, restore};
    cctui_server_kernel::test_support::with_isolated_database(
        "settings_macro_seal",
        |pool| async move {
            crate::db::migrate(&pool, false).await.unwrap();
            cctui_server_kernel::crypto::install_vault_key(vec![7u8; 32]);
            let state = || State(AppState::for_test(pool.clone()));
            let user_id = a_user(&pool).await;
            let read =
                async || get_settings(state(), Extension(ctx(user_id)), None).await.unwrap().0;
            let sealed_on_disk = async || {
                let stored: String = sqlx::query_scalar(
                    "SELECT string_agg(data::text, '') FROM (SELECT data FROM user_settings \
              WHERE user_id = $1 UNION ALL SELECT data FROM user_settings_history \
              WHERE user_id = $1) d",
                )
                .bind(user_id)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert!(!stored.contains("hunter"), "{stored}");
            };
            let with = |secret: &str| {
                let prompt = format!("log in with <redacted>{secret}</redacted>");
                let mut data = json!({ "macros": { "enabled": true, "items": [
            { "id": "m1", "title": "Log in", "prompt": prompt },
        ] } });
                clamp_macros(&mut data);
                data
            };

            // As an older server stored them, with one earlier version.
            for (table, secret) in
                [("user_settings_history", "hunter1"), ("user_settings", "hunter2")]
            {
                let (more, at) =
                    if table == "user_settings" { ("", "") } else { (", saved_at", ", now()") };
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "INSERT INTO {table} (user_id, version, data{more}) VALUES ($1, 1, $2{at})"
                )))
                .bind(user_id)
                .bind(with(secret))
                .execute(&pool)
                .await
                .unwrap();
            }
            let open_page = read().await;
            assert_eq!(open_page.data, with("hunter2"));
            seal_stored(&pool).await;
            sealed_on_disk().await;
            let after = read().await;
            assert_eq!((after.data, after.revision), (open_page.data.clone(), open_page.revision));

            let count = async || list(state(), Extension(ctx(user_id))).await.unwrap().0.versions;
            let same = save(&pool, user_id, open_page.data.clone()).await;
            assert_eq!(same.data, open_page.data, "the answer of a save is the real text too");
            assert_eq!(count().await.len(), 1, "a save of the same adds no version");
            save(&pool, user_id, with("hunter3")).await;
            assert_eq!(read().await.data, with("hunter3"));
            sealed_on_disk().await;

            let oldest = count().await.last().unwrap().id;
            let back = restore(state(), Extension(ctx(user_id)), Path(oldest)).await.unwrap().0;
            assert_eq!(back.data, with("hunter1"));
            sealed_on_disk().await;

            let mut foreign = with("hunter4");
            foreign["macros"]["items"][0]["prompt"] = json!("log in with [REDACTED:user]");
            foreign["macros"]["items"][0]["sealed_prompt"] =
                json!(cctui_server_kernel::crypto::encrypt("log in", &[8; 32]));
            let unreadable: i64 = sqlx::query_scalar(
                "INSERT INTO user_settings_history (user_id, version, data, saved_at) \
         VALUES ($1, 1, $2, now()) RETURNING id",
            )
            .bind(user_id)
            .bind(foreign)
            .fetch_one(&pool)
            .await
            .unwrap();
            let refused =
                restore(state(), Extension(ctx(user_id)), Path(unreadable)).await.unwrap_err();
            assert_eq!(refused.status(), axum::http::StatusCode::CONFLICT);
            assert_eq!(read().await.data, with("hunter1"), "no bare mask in its place");
        },
    )
    .await;
}

/// Two servers pass over both tables at once. The ids of the earlier versions cross a
/// thousand, where numbers and their text sort differently.
#[tokio::test]
async fn stored_macros_are_all_sealed_and_counted_by_two_servers_at_once() {
    use cctui_server_sessions::macro_seal::{Tally, seal_stored};
    cctui_server_kernel::crypto::install_vault_key(vec![7u8; 32]);
    cctui_server_kernel::test_support::with_isolated_database(
        "macro_seal_all",
        |pool| async move {
            crate::db::migrate(&pool, false).await.unwrap();
            let foreign =
                cctui_server_kernel::crypto::encrypt("<redacted>old</redacted>", &[8; 32]);
            let user_id = a_user(&pool).await;
            sqlx::query(
                "INSERT INTO users (id, name, key_hash) \
             SELECT u, u::text, u::text FROM (SELECT gen_random_uuid() AS u \
               FROM generate_series(1, 119)) ids",
            )
            .execute(&pool)
            .await
            .unwrap();
            let readable = "jsonb_build_object('macros', jsonb_build_object('items', \
             jsonb_build_array(jsonb_build_object( \
                 'id', 'm', 'prompt', '<redacted>hunter</redacted>'))))";
            sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO user_settings (user_id, version, data) SELECT id, 1, {readable} FROM users"
        )))
        .execute(&pool)
        .await
        .unwrap();
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "INSERT INTO user_settings_history (id, user_id, version, data, saved_at) \
             OVERRIDING SYSTEM VALUE \
             SELECT n, $1, 1, {readable}, now() FROM generate_series(941, 1060) n"
            )))
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "UPDATE user_settings_history SET data = jsonb_set(data, '{macros,items,0}', \
                 jsonb_build_object('id', 'x', 'prompt', '[REDACTED:user]', \
                                    'sealed_prompt', $1::text)) WHERE id = 1000",
            )
            .bind(&foreign)
            .execute(&pool)
            .await
            .unwrap();

            let users: i64 =
                sqlx::query_scalar("SELECT count(*) FROM users").fetch_one(&pool).await.unwrap();
            let current =
                Tally { sealed: usize::try_from(users).unwrap(), unopenable: 0, readable: 0 };
            let earlier = Tally { sealed: 119, unopenable: 1, readable: 0 };
            let both = tokio::join!(seal_stored(&pool), seal_stored(&pool));
            assert_eq!(both, (Some([current, earlier]), Some([current, earlier])));
            let left: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM (SELECT data FROM user_settings \
                 UNION ALL SELECT data FROM user_settings_history) d \
              WHERE data::text LIKE '%hunter%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(left, 0);
            let kept: Option<String> = sqlx::query_scalar(
                "SELECT data #>> '{macros,items,0,sealed_prompt}' FROM user_settings_history \
              WHERE id = 1000",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(kept.as_ref(), Some(&foreign), "what another key sealed stays as it is");
        },
    )
    .await;
}

#[tokio::test]
async fn a_mistaken_vault_key_seals_no_stored_macro() {
    use cctui_server_kernel::crypto::encrypt;
    use cctui_server_sessions::macro_seal::seal_stored;
    cctui_server_kernel::crypto::install_vault_key(vec![7u8; 32]);
    cctui_server_kernel::test_support::with_isolated_database("macro_seal_key", |pool| async move {
        crate::db::migrate(&pool, false).await.unwrap();
        let user_id = a_user(&pool).await;
        let data = json!({ "macros": { "items": [
            { "id": "m", "prompt": "<redacted>hunter2</redacted>" },
        ] } });
        sqlx::query("INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2)")
            .bind(user_id)
            .bind(&data)
            .execute(&pool)
            .await
            .unwrap();
        let provider: Uuid = sqlx::query_scalar(
            "WITH a AS (INSERT INTO accounts (user_id, name) VALUES ($1, 'work') RETURNING id) \
             INSERT INTO account_providers (user_id, account_id, provider, encrypted_refresh_token) \
             SELECT $1, id, 'anthropic', $2 FROM a RETURNING id",
        )
        .bind(user_id)
        .bind(encrypt("token", &[8; 32]))
        .fetch_one(&pool)
        .await
        .unwrap();
        let stored = async || -> serde_json::Value {
            sqlx::query_scalar("SELECT data FROM user_settings WHERE user_id = $1")
                .bind(user_id)
                .fetch_one(&pool)
                .await
                .unwrap()
        };

        assert_eq!(seal_stored(&pool).await, None, "the stored credential does not open");
        assert_eq!(stored().await, data, "nothing was touched");

        sqlx::query("UPDATE account_providers SET encrypted_refresh_token = NULL WHERE id = $1")
            .bind(provider)
            .execute(&pool)
            .await
            .unwrap();
        for (store, undo) in [
            (
                "UPDATE accounts SET env_json = $1::jsonb #>> '{encrypted_key}'",
                "UPDATE accounts SET env_json = NULL",
            ),
            (
                "INSERT INTO instance_settings (key, value) VALUES ('web_push_vapid', $1)",
                "DELETE FROM instance_settings WHERE key = 'web_push_vapid'",
            ),
        ] {
            let foreign = json!({ "encrypted_key": encrypt("other", &[8; 32]) });
            sqlx::query(store).bind(foreign).execute(&pool).await.unwrap();
            assert_eq!(seal_stored(&pool).await, None, "{store}");
            assert_eq!(stored().await, data, "{store}");
            sqlx::query(undo).execute(&pool).await.unwrap();
        }

        sqlx::query("UPDATE account_providers SET encrypted_refresh_token = $2 WHERE id = $1")
            .bind(provider)
            .bind(encrypt("token", &[7; 32]))
            .execute(&pool)
            .await
            .unwrap();
        assert!(seal_stored(&pool).await.is_some());
        assert!(!stored().await.to_string().contains("hunter2"));
    })
    .await;
}

#[tokio::test]
async fn earlier_settings_thin_out_to_what_each_hour_began_with() {
    let Some(url) = cctui_server_kernel::test_support::db_url("settings_history_thins") else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
    let user_id = a_user(&pool).await;
    // Per hour, by hours ago: three copies in each, the first being the good one.
    for hours in [24 * 8, 24 * 6, 5, 4] {
        for (minute, name) in [(1, "first"), (20, "second"), (40, "third")] {
            sqlx::query(
                "INSERT INTO user_settings_history (user_id, version, data, saved_at, replaced_at) \
                 SELECT $1, 1, jsonb_build_object('hours', $2::int, 'name', $4::text), t, t FROM \
                 (SELECT date_trunc('hour', now()) - make_interval(hours => $2) \
                         + make_interval(mins => $3) AS t) x",
            )
            .bind(user_id)
            .bind(hours)
            .bind(minute)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
        }
    }
    for n in 0..=20 {
        save(&pool, user_id, json!({ "n": n })).await;
    }

    let kept: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT data FROM user_settings_history WHERE user_id = $1 ORDER BY replaced_at, id",
    )
    .bind(user_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    let old: Vec<_> = kept.iter().filter(|d| d.get("hours").is_some()).cloned().collect();
    assert_eq!(old, [24 * 6, 5, 4].map(|h| json!({ "hours": h, "name": "first" })));
    let new: Vec<_> = kept.iter().filter_map(|d| d["n"].as_i64()).collect();
    assert_eq!(new, (0..20).collect::<Vec<_>>(), "the last twenty all stay");

    sqlx::query("DELETE FROM users WHERE id = $1").bind(user_id).execute(&pool).await.unwrap();
}

#[tokio::test]
async fn a_machine_reads_the_settings_without_what_was_typed_as_secret() {
    let Some(url) = cctui_server_kernel::test_support::db_url("settings_for_a_machine") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let user_id = a_user(&pool).await;
    let state = || State(AppState::for_test(pool.clone()));
    let data = json!({
        "macros": { "items": [{ "id": "m", "prompt": "use <redacted>…", "sealed_prompt": "v1:aa" }] },
        "secretScrubPatterns": ["hunter2-[0-9]+"],
        "plugins": { "enabled": { "demo": true }, "config": { "demo": { "token": "t0p" } } },
        "locale": "fr"
    });
    sqlx::query("INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2)")
        .bind(user_id)
        .bind(&data)
        .execute(&pool)
        .await
        .unwrap();
    let person = ctx(user_id);
    let machine = AuthContext { machine_id: Some(Uuid::new_v4()), ..person.clone() };
    for (who, kind) in [(machine, KeyKind::Machine), (person.clone(), KeyKind::Worker)] {
        let read = get_settings(state(), Extension(who), Some(Extension(kind))).await.unwrap().0;
        let said = read.data.to_string();
        for secret in ["v1:aa", "hunter2", "t0p"] {
            assert!(!said.contains(secret), "{secret} in {said}");
        }
        assert_eq!(
            (&read.data["locale"], &read.data["plugins"]["enabled"]["demo"]),
            (&json!("fr"), &json!(true))
        );
    }
    let read = get_settings(state(), Extension(person), None).await.unwrap().0;
    assert_eq!(read.data["plugins"]["config"]["demo"]["token"], "t0p");
}
