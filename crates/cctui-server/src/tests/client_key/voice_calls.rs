//! Who sees a running call, and who may end it.

use super::*;

const CALLS: &str = "/api/v1/voice/calls";
const END: &str = "/api/v1/voice/calls/end";

/// The conversations somebody sees, each with whether it is their own.
async fn seen(w: &World, token: &str, session: Option<&str>) -> Vec<(String, bool)> {
    let query = session.map(|id| format!("?session={id}")).unwrap_or_default();
    let (code, res) = w.call(token, Method::GET, &format!("{CALLS}{query}"), None).await;
    assert_eq!(code, StatusCode::OK, "{res}");
    let mut seen: Vec<(String, bool)> = res["calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["conversation"].as_str().unwrap().to_owned(), c["own"].as_bool().unwrap()))
        .collect();
    seen.sort();
    seen
}

#[tokio::test]
async fn a_call_is_seen_and_ended_by_its_user_and_by_who_may_write_to_its_session() {
    let Some(w) = world("voice_calls").await else { return };
    let session = w.others().await;
    let elsewhere = w.others().await;
    let (admin_id, admin) = user_with_key(&w.pool, &[Scope::Admin, Scope::Read]).await;
    let (stranger_id, stranger) = user_with_key(&w.pool, &[Scope::Read, Scope::Spawn]).await;
    let name = |s: &str| format!("{s}-{}", w.user);
    let (mac, phone) = (name("mac"), name("phone"));
    let held = |user, call: &str| {
        cctui_server_voice::held_call(&w.state.bus, user, call, "Firefox · macOS", &session)
    };
    let on_mac = tokio::spawn(held(w.user, &mac));
    let on_phone = tokio::spawn(held(admin_id, &phone));

    let both = |own: &str| vec![(mac.clone(), own == mac), (phone.clone(), own == phone)];
    assert_eq!(seen(&w, &w.person, None).await, [(mac.clone(), true)]);
    assert_eq!(seen(&w, &w.person, Some(&session)).await, both(&mac));
    assert_eq!(seen(&w, &admin, Some(&session)).await, both(&phone));
    assert_eq!(seen(&w, &admin, Some(&elsewhere)).await, [(phone.clone(), true)]);
    for of in [None, Some(session.as_str()), Some("remote:1"), Some("none")] {
        assert!(seen(&w, &stranger, of).await.is_empty(), "{of:?}");
    }

    let end = |call: &str| Some(json!({ "conversation": call, "device": "Chrome · Android" }));
    let (refused, _) = w.call(&stranger, Method::POST, END, end(&mac)).await;
    let (unknown, _) = w.call(&stranger, Method::POST, END, end("none")).await;
    assert_eq!((refused, unknown), (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND));
    assert!(!on_mac.is_finished());

    let (ended, res) = w.call(&admin, Method::POST, END, end(&mac)).await;
    assert_eq!(ended, StatusCode::NO_CONTENT, "{res}");
    let by = tokio::time::timeout(Duration::from_secs(5), on_mac).await.expect("it is told");
    assert_eq!(by.unwrap().as_deref(), Some("Chrome · Android"));
    assert_eq!(seen(&w, &w.person, Some(&session)).await, [(phone.clone(), false)]);
    assert!(!on_phone.is_finished(), "only that one");

    let client = w.client().await;
    let (code, _) = w.call(&client.token, Method::GET, CALLS, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "no program");
    for id in [admin_id, stranger_id] {
        sqlx::query("DELETE FROM users WHERE id = $1").bind(id).execute(&w.pool).await.ok();
    }
    w.gone().await;
}
