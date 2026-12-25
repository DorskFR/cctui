use super::*;
use crate::routes::context::test_items::{names, rule};
use crate::routes::context::{
    MAX_RULE_BODY, StoredScope, clean_spec, for_launch, insert, received_context, remember_intent,
    spec_of,
};

fn big(owner: Uuid, name: &str) -> ContextItem {
    ContextItem { body: "x".repeat(MAX_RULE_BODY), ..rule(owner, name, ContextMatch::default()) }
}

fn launch(owner: Uuid) -> SpawnScope {
    SpawnScope { machine_owner: Some(owner), ..SpawnScope::default() }
}

#[test]
fn a_marked_rule_is_delivered_although_its_title_sorts_last() {
    let me = Uuid::new_v4();
    let mut items: Vec<ContextItem> = ["a", "b", "c", "d", "e"].map(|n| big(me, n)).into();
    items.push(ContextItem { must_deliver: true, ..big(me, "when-to-act") });
    let fit = fit(&items, &launch(me));
    assert_eq!(names(&fit.kept), ["when-to-act", "a", "b", "c"]);
    assert_eq!(names(&fit.dropped), ["d", "e"]);
    assert_eq!(fit.total_bytes(), 6 * 4096);
}

#[test]
fn a_session_that_skips_the_rules_still_gets_the_marked_ones() {
    let me = Uuid::new_v4();
    let items =
        [ContextItem { must_deliver: true, ..big(me, "when-to-act") }, big(me, "house-style")];
    assert_eq!(names(&fit(&items, &launch(me)).marked().kept), ["when-to-act"]);
}

#[test]
fn the_notice_names_every_dropped_rule_and_how_to_read_it() {
    let me = Uuid::new_v4();
    let items: Vec<ContextItem> = ["a", "b", "c", "d", "worktrees"].map(|n| big(me, n)).into();
    let notice = fit(&items, &launch(me)).notice().expect("something was dropped");
    assert_eq!(notice.kind, "rule", "a daemon of any version renders it");
    assert!(notice.body.contains("worktrees"), "{}", notice.body);
    assert!(notice.body.contains("mcp__cctui__CctuiContext"), "{}", notice.body);
    assert!(notice.body.contains("20480 of at most 16384 bytes"), "{}", notice.body);
    assert!(fit(&items[..4], &launch(me)).notice().is_none(), "all four fit");
}

async fn owner_with_machine(pool: &PgPool) -> (Uuid, String) {
    let (uid, mid) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("ctx-cap-{uid}"))
        .bind(format!("h-{uid}"))
        .execute(pool)
        .await
        .expect("seed user");
    sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'box', $3)")
        .bind(mid)
        .bind(uid)
        .bind(format!("mk-{mid}"))
        .execute(pool)
        .await
        .expect("seed machine");
    (uid, mid.to_string())
}

#[tokio::test]
async fn a_save_says_where_the_cap_is_passed_and_refuses_too_many_marks() {
    let Some(url) = cctui_server_kernel::test_support::db_url("context_cap_save") else { return };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect test db");
    let (me, _) = owner_with_machine(&pool).await;
    let in_repo = ContextMatch { paths: vec!["/w/repo".into()], ..ContextMatch::default() };
    let spec = |name: &str, m: &ContextMatch, must: bool| {
        clean_spec(ContextItemSpec {
            match_: m.clone(),
            must_deliver: Some(must),
            ..spec_of(&big(me, name))
        })
        .expect("a rule")
    };
    for name in ["zz-1", "zz-2", "zz-3"] {
        insert(&pool, me, &spec(name, &ContextMatch::default(), true), None, None).await.unwrap();
    }
    let fourth = spec("zz-4", &in_repo, true);
    let mine = |o: Option<RuleOverflow>| {
        o.map(|o| o.dropped.into_iter().filter(|n| n.starts_with("zz-")).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    // Rules other tests share with every user may take the last place.
    if admit(&pool, me, None, &fourth).await.is_ok() {
        insert(&pool, me, &fourth, None, None).await.unwrap();
    }
    let over = admit(&pool, me, None, &spec("zz-5", &in_repo, false)).await.expect("a warning");
    let o = over.clone().expect("over the cap in the folder");
    assert_eq!((o.machine.as_deref(), o.path.as_deref()), (Some("box"), Some("/w/repo")));
    assert!(o.total_bytes > o.max_bytes, "{o:?}");
    assert_eq!(mine(over), ["zz-5"], "the marked ones stay");
    assert!(warning(&o).contains("on box in /w/repo"), "{}", warning(&o));

    insert(&pool, me, &spec("zz-5", &in_repo, false), None, None).await.unwrap();
    let key = format!("cap-{}", Uuid::new_v4());
    let coords = SpawnScope {
        working_dir: Some("/w/repo".into()),
        machine_owner: Some(me),
        ..SpawnScope::default()
    };
    let scope = StoredScope { user_id: me, coords, dispatched: false };
    remember_intent(&pool, &key, &[], &scope).await;
    let sent = for_launch(&pool, &key, true).await;
    let told = sent.iter().find(|i| i.name == "rules-left-out").expect("the session is told");
    assert!(told.body.contains("zz-5"), "{}", told.body);
    let received = received_context(&pool, &key).await.unwrap();
    assert!(received.dropped.iter().any(|r| r.name == "zz-5"), "{:?}", received.dropped);
    assert!(received.rules.iter().all(|r| r.name != "rules-left-out"), "a notice is no rule");
    sqlx::query("DELETE FROM session_context WHERE spawn_key = $1")
        .bind(&key)
        .execute(&pool)
        .await
        .ok();

    let err = admit(&pool, me, None, &spec("zz-5", &in_repo, true)).await.expect_err("five marks");
    assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);

    for table in ["context_items", "machines"] {
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE user_id = $1")))
            .bind(me)
            .execute(&pool)
            .await
            .ok();
    }
    sqlx::query("DELETE FROM users WHERE id = $1").bind(me).execute(&pool).await.ok();
}
