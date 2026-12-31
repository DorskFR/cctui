//! A machine kept to itself, against the whole server: two machines of one
//! person, each step across the border once with the switch off, once with it on.

use cctui_server_kernel::auth::machine_token;
use cctui_server_kernel::isolation::{APART, MachineRoute, machine_route};

use super::*;

struct Step {
    name: &'static str,
    key: String,
    method: Method,
    path: String,
    body: Option<Value>,
}

struct Pair {
    w: World,
    other: Uuid,
    other_daemon: UnboundedReceiver<AdapterCommand>,
    home_key: String,
    other_key: String,
    /// On the isolated machine: a root, its child, and a child of `d`.
    m: String,
    mc: String,
    my: String,
    /// On the other: a root, its child, and a child of `m`.
    d: String,
    dc: String,
    dx: String,
    mixed: Uuid,
    alone: Uuid,
    preset: Uuid,
}

async fn machine_key(w: &World, machine: Uuid) -> String {
    let token = machine_token(&mint_secret());
    let key = NewKey {
        user_id: w.user,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("daemon"),
        kind: "machine",
        machine_id: Some(machine),
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let scopes = [Scope::Read, Scope::Spawn, Scope::Dispatch];
    register_key(&w.pool, key, Grant::fixture(scopes, None)).await.unwrap();
    token
}

impl Pair {
    async fn new(name: &str) -> Option<Self> {
        let w = world(name).await?;
        let other = machine_of(&w.pool, w.user).await;
        let other_daemon = daemon(&w.state, other);
        let (home_key, other_key) =
            (machine_key(&w, w.machine).await, machine_key(&w, other).await);
        let id = || Uuid::new_v4().to_string();
        let (m, mc, my, d, dc, dx) = (id(), id(), id(), id(), id(), id());
        for (id, parent, machine) in [
            (&m, None, w.machine),
            (&d, None, other),
            (&mc, Some(&m), w.machine),
            (&my, Some(&d), w.machine),
            (&dc, Some(&d), other),
            (&dx, Some(&m), other),
        ] {
            sqlx::query(
                "INSERT INTO sessions (id, parent_id, machine_id, machine_uuid, user_id, \
                        working_dir, status, adapter_id, model, permission_mode) \
                 VALUES ($1, $2, $3::text, $3, $4, '/w', 'active', 'claude-code', 'opus', 'yolo')",
            )
            .bind(id)
            .bind(parent)
            .bind(machine)
            .bind(w.user)
            .execute(&w.pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO stream_events (session_id, event_type, payload) \
                 VALUES ($1, 'message', $2)",
            )
            .bind(id)
            .bind(json!({ "role": "assistant", "text": format!("said by {id}") }))
            .execute(&w.pool)
            .await
            .unwrap();
        }
        let room = async |name: &str, members: &[&String]| -> Uuid {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO rooms (user_id, name) VALUES ($1, $2) RETURNING id",
            )
            .bind(w.user)
            .bind(name)
            .fetch_one(&w.pool)
            .await
            .unwrap();
            for member in members {
                sqlx::query("INSERT INTO session_rooms (session_id, room_id) VALUES ($1, $2)")
                    .bind(member)
                    .bind(id)
                    .execute(&w.pool)
                    .await
                    .unwrap();
            }
            id
        };
        let mixed = room("mixed", &[&m, &d, &dc]).await;
        let alone = room("alone", &[&m, &mc]).await;
        sqlx::query("INSERT INTO user_settings (user_id, data) VALUES ($1, $2)")
            .bind(w.user)
            .bind(json!({ "schedulesWithoutAsking": true }))
            .execute(&w.pool)
            .await
            .unwrap();
        let preset = preset_on(&w, other).await;
        Some(Self {
            w,
            other,
            other_daemon,
            home_key,
            other_key,
            m,
            mc,
            my,
            d,
            dc,
            dx,
            mixed,
            alone,
            preset,
        })
    }

    async fn switch(&self, on: bool) {
        let path = format!("/api/v1/admin/machines/{}", self.w.machine);
        let (_, admin) = user_with_key(&self.w.pool, &Scope::all()).await;
        let body = json!({ "display_name": "Mac", "hue": null, "isolated": on });
        let (code, res) = self.w.call(&admin, Method::PATCH, &path, Some(body)).await;
        assert_eq!(code, StatusCode::NO_CONTENT, "{res}");
    }

    async fn run(&self, step: &Step) -> (StatusCode, Value) {
        self.w.call(&step.key, step.method.clone(), &step.path, step.body.clone()).await
    }

    fn tool(&self, name: &'static str, session: &str, call: &str, body: Value) -> Step {
        let home = [&self.m, &self.mc, &self.my].into_iter().any(|id| id == session);
        Step {
            name,
            key: if home { self.home_key.clone() } else { self.other_key.clone() },
            method: Method::POST,
            path: format!("/api/v1/daemon/sessions/{session}/{call}"),
            body: Some(body),
        }
    }

    fn reads(&self, name: &'static str, session: &str, target: &str, more: &str) -> Step {
        Step {
            method: Method::GET,
            body: None,
            ..self.tool(
                name,
                session,
                &format!("peer-conversation?session_id={target}{more}"),
                Value::Null,
            )
        }
    }

    /// Every way across, in both directions. All of them work with the switch off.
    fn crossings(&self) -> Vec<Step> {
        let say = |to: &str| json!({ "session_id": to, "message": "hello over there" });
        let ask = |to: &str| json!({ "session_id": to, "prompt": "go on" });
        let once = |machine: Uuid| {
            json!({ "action": "once", "machine": machine, "prompt": "do it", "at": "in 2 hours",
                    "timezone": "Asia/Tokyo" })
        };
        let append = |name: &str| {
            json!({ "action": "save", "kind": "memory", "name": name, "mode": "append",
                    "body": "more" })
        };
        let create = |name: &str, machine: Uuid| {
            json!({ "action": "create", "name": name, "machine": machine, "prompt": "do it",
                    "times": "every day at 07:17", "timezone": "Asia/Tokyo" })
        };
        vec![
            self.tool("write", &self.m, "message-peer", say(&self.d)),
            self.tool("write, other side", &self.d, "message-peer", say(&self.m)),
            self.reads("read", &self.m, &self.d, ""),
            self.reads("read, other side", &self.d, &self.m, ""),
            self.reads("read the line", &self.m, &self.d, "&thread=1"),
            self.reads("read the line, other side", &self.d, &self.m, "&thread=1"),
            self.tool("prompt a child there", &self.m, "message-child", ask(&self.dx)),
            self.tool("prompt a child here", &self.d, "message-child", ask(&self.my)),
            self.tool("answer a parent there", &self.my, "child-completion", json!({"text": "ok"})),
            self.tool("answer a parent here", &self.dx, "child-completion", json!({"text": "ok"})),
            self.tool("start there once", &self.m, "schedule", once(self.other)),
            self.tool("start here once", &self.d, "schedule", once(self.w.machine)),
            self.tool("schedule there", &self.m, "schedule", create("from home", self.other)),
            self.tool("schedule here", &self.d, "schedule", create("to home", self.w.machine)),
            self.tool(
                "read a schedule there",
                &self.m,
                "schedule",
                json!({ "action": "show", "schedule": self.preset }),
            ),
            self.tool(
                "post to a mixed room",
                &self.m,
                "room",
                json!({ "action": "post", "room_id": self.mixed, "message": "from home" }),
            ),
            self.tool(
                "read a mixed room",
                &self.m,
                "room",
                json!({ "action": "peek", "room_id": self.mixed }),
            ),
            self.tool("write into a memory there", &self.m, "context", append("from-there")),
            self.tool("write into a memory here", &self.d, "context", append("from-home")),
            self.tool(
                "detach a child there",
                &self.m,
                "detach-child",
                json!({"session_id": self.dx}),
            ),
            self.tool(
                "detach a child here",
                &self.d,
                "detach-child",
                json!({"session_id": self.my}),
            ),
        ]
    }
}

async fn preset_on(w: &World, machine: Uuid) -> Uuid {
    let req = serde_json::from_value(json!({
        "name": format!("p-{}", Uuid::new_v4()), "prompt": "look at the queue",
        "machine_id": machine, "working_dir": "/w", "adapter_id": "claude-code",
        "permission_mode": "ask", "cron": "0 9 * * *", "timezone": "Asia/Tokyo",
    }))
    .unwrap();
    let valid = cctui_server_sessions::presets::validate(&req).unwrap();
    cctui_server_sessions::presets::store::create(&w.pool, w.user, &valid).await.unwrap().id
}

fn memory(name: &str, machines: &[Uuid]) -> Value {
    json!({ "action": "save", "kind": "memory", "name": name, "body": format!("text of {name}"),
            "match": { "machines": machines } })
}

fn drain(rx: &mut UnboundedReceiver<AdapterCommand>) -> usize {
    std::iter::from_fn(|| rx.try_recv().ok()).count()
}

#[tokio::test]
async fn nothing_crosses_the_border_of_an_isolated_machine_and_everything_does_without() {
    let Some(mut p) = Pair::new("isolated_crossings").await else { return };
    for (session, name) in [(&p.m, "from-home"), (&p.d, "from-there")] {
        let (code, res) = p.run(&p.tool("", session, "context", memory(name, &[]))).await;
        assert!(code.is_success(), "{res}");
    }
    p.switch(true).await;
    for step in p.crossings() {
        let (code, res) = p.run(&step).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{}: {res}", step.name);
        let why = res["error"].as_str().unwrap_or_default();
        assert!(why.contains("kept to itself"), "{}: {why}", step.name);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(drain(&mut p.w.commands) + drain(&mut p.other_daemon), 0, "nothing was delivered");

    p.switch(false).await;
    for step in p.crossings() {
        let (code, res) = p.run(&step).await;
        assert!(code.is_success(), "{} works with the switch off: {code} {res}", step.name);
    }
    assert!(drain(&mut p.w.commands) > 0 && drain(&mut p.other_daemon) > 0);
    p.w.gone().await;
}

/// An answer to a prompt and an archive need a state of their own: with the
/// switch off they get as far as that.
#[tokio::test]
async fn a_parent_neither_answers_nor_archives_across_the_border() {
    let Some(p) = Pair::new("isolated_children").await else { return };
    let steps = [
        p.tool("archive there", &p.m, "archive-child", json!({ "session_id": p.dx })),
        p.tool("archive here", &p.d, "archive-child", json!({ "session_id": p.my })),
        p.tool(
            "answer there",
            &p.m,
            "answer-child",
            json!({ "session_id": p.dx, "request_id": "r", "allow": true }),
        ),
        p.tool(
            "answer here",
            &p.d,
            "answer-child",
            json!({ "session_id": p.my, "request_id": "r", "allow": true }),
        ),
    ];
    p.switch(true).await;
    for step in &steps {
        let (code, res) = p.run(step).await;
        assert_eq!(
            (code, res["error"].as_str()),
            (StatusCode::FORBIDDEN, Some(APART)),
            "{}",
            step.name
        );
    }
    p.switch(false).await;
    for step in steps.iter().rev() {
        let (code, res) = p.run(step).await;
        assert_ne!(code, StatusCode::FORBIDDEN, "{}: {res}", step.name);
    }
    p.w.gone().await;
}

/// The whole table and the routes outside it.
fn all_routes() -> Vec<(Method, String)> {
    let tabled = crate::build_api_routes().into_parts().2;
    let mut routes: Vec<(Method, String)> =
        tabled.into_iter().map(|d| (d.method, format!("/api/v1{}", d.path))).collect();
    let verbs = [Method::GET, Method::POST, Method::PUT, Method::PATCH, Method::DELETE];
    for (_, path) in crate::outer_routes(cctui_proto::features::FeatureSet::all()).classified {
        if path.starts_with('/') && !path.starts_with("/gateway") {
            routes.extend(verbs.iter().map(|v| (v.clone(), path.to_owned())));
        }
    }
    assert!(routes.len() > 300, "{} routes", routes.len());
    routes
}

fn filled(path: &str, id: &str) -> String {
    path.split('/').map(|s| if s.starts_with('{') { id } else { s }).collect::<Vec<_>>().join("/")
}

/// One added later is closed until [`machine_route`] names it.
#[tokio::test]
async fn every_other_route_refuses_the_key_of_an_isolated_machine() {
    let Some(p) = Pair::new("isolated_every_route").await else { return };
    p.switch(true).await;
    let (mut closed, mut sessions) = (0, std::collections::BTreeSet::new());
    for (method, path) in all_routes() {
        let target = filled(&path, &p.d);
        let named = machine_route(&method, &target);
        if named == MachineRoute::Open {
            continue;
        }
        let (code, res) = p.w.call(&p.home_key, method.clone(), &target, None).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{method} {path}: {res}");
        assert!(
            res["error"].as_str().unwrap_or_default().contains("kept to itself"),
            "{path} {res}"
        );
        let name = format!("{method} {path}");
        closed += 1;
        if let MachineRoute::Session(_) = named {
            let (_, res) = p.w.call(&p.home_key, method, &filled(&path, &p.m), None).await;
            let said = res["error"].as_str().unwrap_or_default();
            assert!(!said.contains("kept to itself"), "its own session: {path} {res}");
            sessions.insert(name);
        }
    }
    assert!(closed > 300 && sessions.len() == 23, "{closed} {sessions:?}");
    for path in ["/gateway/anthropic/v1/messages", "/gateway/openai/v1/responses"] {
        let (code, _) = p.w.call(&p.home_key, Method::POST, path, Some(json!({}))).await;
        assert!(code == StatusCode::UNAUTHORIZED || code == StatusCode::NOT_FOUND, "{path} {code}");
    }
    assert!(matches!(p.w.socket(&p.home_key).await, Err(StatusCode::FORBIDDEN)));

    p.switch(false).await;
    let list = p.w.call(&p.home_key, Method::GET, "/api/v1/sessions", None).await;
    assert_eq!(list.0, StatusCode::OK, "as before with the switch off");
    let text = format!("/api/v1/sessions/{}/conversation", p.d);
    let (code, read) = p.w.call(&p.home_key, Method::GET, &text, None).await;
    assert!(code.is_success() && read.to_string().contains("said by"), "today's hole: {read}");
    p.w.gone().await;
}

fn kept_out(what: &str, (code, res): &(StatusCode, Value)) {
    let why = res["error"].as_str().unwrap_or_default();
    assert!(
        *code == StatusCode::FORBIDDEN && why.contains("kept to itself"),
        "{what}: {code} {res}"
    );
}

/// The other side of the border. Its key is left what a daemon needs, and the
/// skills; a route added later is closed to it as well.
#[tokio::test]
async fn every_other_route_refuses_the_key_of_a_machine_beside_an_isolated_one() {
    let Some(p) = Pair::new("isolated_beside_every_route").await else { return };
    p.switch(true).await;
    let mut closed = 0;
    for (method, path) in all_routes() {
        let target = filled(&path, &p.m);
        let skills = path.starts_with("/api/v1/skills/");
        if skills || machine_route(&method, &target) == MachineRoute::Open {
            continue;
        }
        let answer = p.w.call(&p.other_key, method.clone(), &target, None).await;
        kept_out(&format!("{method} {path}"), &answer);
        closed += 1;
    }
    assert!(closed > 300, "{closed}");
    assert!(matches!(p.w.socket(&p.other_key).await, Err(StatusCode::FORBIDDEN)));
    p.w.gone().await;
}

/// Each works with the switch off, and nothing behind the gate asks for it.
#[tokio::test]
async fn the_key_of_another_machine_neither_reads_nor_lists_what_is_isolated() {
    let Some(p) = Pair::new("isolated_read_from_beside").await else { return };
    let reads = [
        (format!("/api/v1/sessions/{}/conversation", p.m), "said by"),
        ("/api/v1/sessions".to_owned(), p.m.as_str()),
        (format!("/api/v1/sessions/search?q={}", p.m), ""),
        ("/api/v1/events".to_owned(), ""),
        (format!("/api/v1/machines/{}/fs/dirs?path=/w", p.w.machine), ""),
    ];
    p.switch(true).await;
    for (path, _) in &reads {
        kept_out(path, &p.w.call(&p.other_key, Method::GET, path, None).await);
        let (code, res) = p.w.call(&p.w.person, Method::GET, path, None).await;
        assert!(code.is_success(), "the person still does: {path} {code} {res}");
    }
    p.switch(false).await;
    for (path, holds) in &reads {
        let (code, res) = p.w.call(&p.other_key, Method::GET, path, None).await;
        assert!(code.is_success() && res.to_string().contains(holds), "{path}: {code} {res}");
    }
    p.w.gone().await;
}

#[tokio::test]
async fn the_key_of_another_machine_starts_and_says_nothing_on_an_isolated_one() {
    let Some(mut p) = Pair::new("isolated_start_from_beside").await else { return };
    sqlx::query("UPDATE sessions SET permission_mode = 'ask' WHERE id = $1")
        .bind(&p.m)
        .execute(&p.w.pool)
        .await
        .unwrap();
    let start = json!({ "machine_id": p.w.machine, "working_dir": "/w", "prompt": "hi",
        "adapter_id": "claude-code", "model": "opus", "no_account": true,
        "permission_mode": "ask" });
    let calls = [
        (format!("/api/v1/sessions/{}/fork", p.m), json!({ "prompt": "go on" })),
        (
            format!("/api/v1/sessions/{}/followup", p.m),
            json!({ "instruction": "go on", "reason": "manual", "archive_source": false,
                "idempotency_key": Uuid::new_v4() }),
        ),
        (
            "/api/v1/inbox/events".to_owned(),
            json!({ "session_id": p.m, "source": "webhook", "source_id": "w-1", "body": "hello" }),
        ),
    ];
    p.switch(true).await;
    kept_out("spawn", &p.w.spawn(&p.other_key, start.clone()).await);
    for (path, body) in &calls {
        let answer = p.w.call(&p.other_key, Method::POST, path, Some(body.clone())).await;
        kept_out(path, &answer);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(drain(&mut p.w.commands), 0, "nothing reached the machine");

    p.switch(false).await;
    let (code, res) = p.w.spawn(&p.other_key, start).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{res}");
    for (path, body) in &calls {
        let (code, res) = p.w.call(&p.other_key, Method::POST, path, Some(body.clone())).await;
        assert_ne!(code, StatusCode::FORBIDDEN, "{path}: {res}");
    }
    assert!(drain(&mut p.w.commands) > 0);
    p.w.gone().await;
}

/// Whether the switch is on or off: a session elsewhere can run in yolo, and what
/// it starts gets that too.
#[tokio::test]
async fn a_machines_key_acts_as_no_session_of_another_machine() {
    let Some(mut p) = Pair::new("machine_key_elsewhere").await else { return };
    let child = json!({ "adapter": "claude-code", "prompt": "do it", "model": "opus" });
    let once = json!({ "action": "once", "prompt": "do it", "at": "in 2 hours",
        "timezone": "Asia/Tokyo" });
    let posing = |key: &str, session: &str, call: &str, body: &Value| Step {
        key: key.to_owned(),
        ..p.tool("", session, call, body.clone())
    };
    let steps = [
        posing(&p.home_key, &p.d, "spawn-child", &child),
        posing(&p.other_key, &p.m, "spawn-child", &child),
        posing(&p.home_key, &p.d, "schedule", &once),
        posing(&p.other_key, &p.m, "schedule", &once),
        posing(&p.other_key, &p.m, "message-child", &json!({ "session_id": p.mc, "prompt": "go" })),
    ];
    for (on, said) in [(false, "doesn't run on this machine"), (true, "kept to itself")] {
        p.switch(on).await;
        for step in &steps {
            let (code, res) = p.run(step).await;
            let why = res["error"].as_str().unwrap_or_default();
            assert!(code == StatusCode::FORBIDDEN && why.contains(said), "{}: {res}", step.path);
        }
    }
    p.switch(false).await;
    assert_eq!(drain(&mut p.w.commands) + drain(&mut p.other_daemon), 0, "nothing was started");
    let own = p.run(&p.tool("", &p.d, "spawn-child", child)).await;
    assert!(own.0.is_success(), "as a session of its own: {own:?}");
    p.w.gone().await;
}

/// The router decodes the id after the gate read the path.
#[tokio::test]
async fn an_encoded_id_does_not_pass_the_border() {
    let Some(p) = Pair::new("isolated_encoded_id").await else { return };
    let encoded = format!("%{:02X}{}", p.m.as_bytes()[0], &p.m[1..]);
    let calls = [format!("peer-conversation?session_id={}", p.mc), "peers".to_owned()];
    let path = |call: &str| format!("/api/v1/daemon/sessions/{encoded}/{call}");
    p.switch(true).await;
    for call in &calls {
        kept_out(call, &p.w.call(&p.other_key, Method::GET, &path(call), None).await);
    }
    p.switch(false).await;
    for call in &calls {
        let (code, res) = p.w.call(&p.other_key, Method::GET, &path(call), None).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{call}: {res}");
        let (code, res) = p.w.call(&p.home_key, Method::GET, &path(call), None).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "no daemon encodes an id: {call} {res}");
    }
    p.w.gone().await;
}

#[tokio::test]
async fn beside_an_isolated_machine_a_daemon_and_the_skills_go_on() {
    let Some(p) = Pair::new("isolated_beside_goes_on").await else { return };
    p.switch(true).await;
    for path in [
        "/api/v1/version".to_owned(),
        format!("/api/v1/machines/{}/status", p.other),
        format!("/api/v1/daemon/sessions/{}/gateway-env", p.d),
        format!("/api/v1/daemon/sessions/{}/peers", p.d),
    ] {
        let (code, res) = p.w.call(&p.other_key, Method::GET, &path, None).await;
        assert!(code.is_success(), "{path}: {code} {res}");
    }
    let (code, res) = p.w.call(&p.other_key, Method::GET, "/api/v1/skills/index", None).await;
    assert_ne!(code, StatusCode::FORBIDDEN, "{res}");
    let child = json!({ "adapter": "claude-code", "prompt": "do it", "model": "opus" });
    let (code, res) = p.run(&p.tool("", &p.d, "spawn-child", child)).await;
    assert!(code.is_success(), "a child on its own machine: {code} {res}");
    p.w.gone().await;
}

/// Whoever was given the machine has sessions of their own on it; a stranger's
/// keys have nothing to do with it.
#[tokio::test]
async fn the_border_holds_for_a_grantee_and_leaves_a_stranger_alone() {
    let Some(p) = Pair::new("isolated_grantee").await else { return };
    let mut keys = Vec::new();
    for _ in 0..2 {
        let (user, _) = user_with_key(&p.w.pool, &[Scope::Read, Scope::Spawn]).await;
        let machine = machine_of(&p.w.pool, user).await;
        let token = machine_token(&mint_secret());
        let key = NewKey {
            user_id: user,
            key_hash: &sha256_hex(&token),
            key_preview: None,
            label: Some("daemon"),
            kind: "machine",
            machine_id: Some(machine),
            dispatcher_id: None,
            session_id: None,
            passkey_id: None,
        };
        let grant = Grant::fixture([Scope::Read, Scope::Spawn], None);
        register_key(&p.w.pool, key, grant).await.unwrap();
        keys.push((user, token));
    }
    let [(grantee, given), (_, stranger)] = keys.as_slice() else { panic!("two keys") };
    sqlx::query(
        "INSERT INTO resource_shares (resource_type, resource_id, grantee_id, action) \
         VALUES ('machine', $1, $2, 'spawn')",
    )
    .bind(p.w.machine)
    .bind(grantee)
    .execute(&p.w.pool)
    .await
    .unwrap();
    let list = async |key: &str| p.w.call(key, Method::GET, "/api/v1/sessions", None).await;
    assert_eq!(list(given).await.0, StatusCode::OK);
    p.switch(true).await;
    kept_out("the grantee's machine", &list(given).await);
    assert_eq!(list(stranger).await.0, StatusCode::OK);
    p.w.gone().await;
}

#[tokio::test]
async fn an_isolated_machine_works_with_itself_and_its_owner() {
    let Some(mut p) = Pair::new("isolated_at_home").await else { return };
    p.switch(true).await;
    let ok = |name: &str, (code, res): (StatusCode, Value)| {
        assert!(code.is_success(), "{name}: {code} {res}");
        res
    };
    let own_child =
        p.tool("", &p.m, "message-child", json!({ "session_id": p.mc, "prompt": "go" }));
    ok("prompts its child", p.run(&own_child).await);
    let peer = p.tool("", &p.m, "message-peer", json!({ "session_id": p.mc, "message": "hi" }));
    ok("writes to it", p.run(&peer).await);
    ok("reads it", p.run(&p.reads("", &p.m, &p.mc, "&thread=1")).await);
    let child = json!({ "adapter": "claude-code", "prompt": "do it", "model": "opus" });
    ok("starts a child", p.run(&p.tool("", &p.m, "spawn-child", child)).await);
    let own = json!({ "action": "once", "prompt": "do it", "at": "in 2 hours", "timezone": "Asia/Tokyo" });
    ok("starts a session later", p.run(&p.tool("", &p.m, "schedule", own)).await);
    let env = format!("/api/v1/daemon/sessions/{}/gateway-env", p.m);
    ok("gets its accounts", p.w.call(&p.home_key, Method::GET, &env, None).await);
    let status = format!("/api/v1/machines/{}/status", p.w.machine);
    ok("sees itself", p.w.call(&p.home_key, Method::GET, &status, None).await);

    let peers = Step { method: Method::GET, body: None, ..p.tool("", &p.m, "peers", Value::Null) };
    let seen = ok("lists its peers", p.run(&peers).await).to_string();
    assert!(seen.contains(&p.mc) && !seen.contains(&p.dx) && !seen.contains(&p.d), "{seen}");
    let theirs = Step { method: Method::GET, body: None, ..p.tool("", &p.d, "peers", Value::Null) };
    let seen = ok("lists theirs", p.run(&theirs).await).to_string();
    assert!(seen.contains(&p.dc) && !seen.contains(&p.my) && !seen.contains(&p.m), "{seen}");

    let room = |id: Uuid, session: &str, action: &str, text: &str| {
        p.tool("", session, "room", json!({ "action": action, "room_id": id, "message": text }))
    };
    let own_room = ok("posts among itself", p.run(&room(p.alone, &p.m, "post", "a")).await);
    assert_eq!(own_room["delivered"], 1, "{own_room}");
    let first = ok("the others post", p.run(&room(p.mixed, &p.d, "post", "b")).await);
    assert_eq!((&first["delivered"], first["receipts"].as_array().unwrap().len()), (&json!(1), 2));
    assert!(first.to_string().contains("machine_kept_to_itself"), "{first}");
    let second = ok("again", p.run(&room(p.mixed, &p.d, "post", "c")).await);
    assert!(!second.to_string().contains("machine_kept_to_itself"), "said once: {second}");
    let read = ok("they read it", p.run(&room(p.mixed, &p.d, "peek", "")).await).to_string();
    assert_eq!(read.matches("is kept to itself").count(), 1, "{read}");
    let members = ok("who is there", p.run(&room(p.mixed, &p.d, "members", "")).await);
    assert!(!members.to_string().contains(&p.m), "{members}");

    drain(&mut p.w.commands);
    let say = json!({ "content": "from the page" });
    let path = format!("/api/v1/sessions/{}/message", p.m);
    ok("the owner writes", p.w.call(&p.w.person, Method::POST, &path, Some(say)).await);
    assert!(matches!(p.w.command().await, AdapterCommand::Reply { .. }));
    let path = format!("/api/v1/sessions/{}/conversation", p.m);
    ok("and reads", p.w.call(&p.w.person, Method::GET, &path, None).await);
    let start = json!({ "machine_id": p.w.machine, "working_dir": "/w", "prompt": "hi",
        "adapter_id": "claude-code", "model": "opus", "no_account": true });
    let (code, res) = p.w.spawn(&p.w.person, start).await;
    assert_eq!(code, StatusCode::ACCEPTED, "the owner, or a hub with their key, starts: {res}");
    let launched = res["session_id"].as_str().unwrap().to_owned();
    assert!(matches!(p.w.command().await, AdapterCommand::Spawn { .. }));
    let env = format!("/api/v1/daemon/sessions/{launched}/gateway-env");
    ok("a launch before it registers", p.w.call(&p.home_key, Method::GET, &env, None).await);
    let (code, _) = p.w.call(&p.other_key, Method::GET, &env, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "not for another machine");
    p.w.gone().await;
}

async fn belongs_to_the_person(p: &Pair, names: &[&str], approved: bool) {
    sqlx::query(
        "WITH saved AS (UPDATE context_items \
             SET updated_by_session = CASE WHEN $3 THEN updated_by_session END \
             WHERE user_id = $1 AND name = ANY($2) RETURNING id) \
         UPDATE context_item_revisions r \
            SET by_user = $1, by_session = CASE WHEN $3 THEN by_session END \
           FROM saved WHERE r.item_id = saved.id",
    )
    .bind(p.w.user)
    .bind(names)
    .bind(approved)
    .execute(&p.w.pool)
    .await
    .unwrap();
}

/// Nobody can say any more which side it was on.
async fn its_session_is_gone(p: &Pair, name: &str) {
    sqlx::query(
        "WITH gone AS (UPDATE context_items SET updated_by_session = 'no-such-session' \
             WHERE user_id = $1 AND name = $2 RETURNING id) \
         UPDATE context_item_revisions r SET by_session = 'no-such-session' \
           FROM gone WHERE r.item_id = gone.id",
    )
    .bind(p.w.user)
    .bind(name)
    .execute(&p.w.pool)
    .await
    .unwrap();
}

/// What an agent wrote stays on its side of the border. What the person wrote, or approved, reaches
/// whatever machine they meant it for.
#[tokio::test]
async fn memories_of_agents_stay_on_their_side_and_those_of_the_person_do_not() {
    let Some(p) = Pair::new("isolated_memories").await else { return };
    let at = |session: &str, body: Value| p.tool("", session, "context", body);
    let named = async |session: &str| {
        let (code, list) = p.run(&at(session, json!({ "action": "list" }))).await;
        assert!(code.is_success(), "{list}");
        let items = list["items"].as_array().unwrap().iter();
        let mut names: Vec<String> =
            items.map(|i| i["name"].as_str().unwrap().to_owned()).collect();
        names.sort();
        names
    };
    let (home, other) = (p.w.machine, p.other);
    for (session, name, machines) in [
        (&p.d, "everywhere", vec![]),
        (&p.d, "theirs", vec![other]),
        (&p.d, "home", vec![home]),
        (&p.d, "agent-there", vec![]),
        (&p.d, "agent-gone", vec![]),
        (&p.d, "agent-for-home", vec![home]),
        (&p.m, "agent-home", vec![]),
        (&p.m, "approved", vec![]),
    ] {
        let (code, res) = p.run(&at(session, memory(name, &machines))).await;
        assert!(code.is_success(), "{res}");
    }
    // The person saved these, or approved what the agent had saved.
    belongs_to_the_person(&p, &["everywhere", "theirs", "home"], false).await;
    belongs_to_the_person(&p, &["approved"], true).await;
    let all = [
        "agent-for-home",
        "agent-gone",
        "agent-home",
        "agent-there",
        "approved",
        "everywhere",
        "home",
        "theirs",
    ];
    assert_eq!(named(&p.m).await, all, "no border with the switch off");
    assert_eq!(named(&p.d).await, all);

    its_session_is_gone(&p, "agent-gone").await;
    p.switch(true).await;
    assert_eq!(named(&p.m).await, ["agent-home", "approved", "everywhere", "home"]);
    assert_eq!(
        named(&p.d).await,
        ["agent-gone", "agent-there", "approved", "everywhere", "theirs"]
    );
    let show = |name: &str| json!({ "action": "show", "kind": "memory", "name": name });
    let attach = |name: &str| json!({ "action": "attach", "names": [name] });
    let mut edit = memory("", &[]);
    edit["mode"] = "append".into();
    for (session, hidden) in [
        (&p.m, ["agent-there", "agent-for-home", "Theirs"]),
        (&p.d, ["agent-home", "agent-for-home", "Home"]),
    ] {
        for name in hidden {
            assert_eq!(p.run(&at(session, show(name))).await.0, StatusCode::NOT_FOUND, "{name}");
            let (code, res) = p.run(&at(session, attach(name))).await;
            assert_eq!(
                (code, res["error"].as_str()),
                (StatusCode::FORBIDDEN, Some(APART)),
                "{name}"
            );
            for mode in ["append", "replace", "create"] {
                (edit["name"], edit["mode"]) = (name.into(), mode.into());
                let (code, res) = p.run(&at(session, edit.clone())).await;
                assert_eq!(code, StatusCode::FORBIDDEN, "{mode} {name}: {res}");
            }
        }
    }
    let (code, res) = p.run(&at(&p.m, show("everywhere"))).await;
    assert!(code.is_success(), "{res}");
    assert_eq!(res["body"], "text of everywhere");

    edit["mode"] = "append".into();
    edit["name"] = "everywhere".into();
    assert_eq!(p.run(&at(&p.m, edit.clone())).await.0, StatusCode::FORBIDDEN);
    edit["name"] = "home".into();
    let (code, res) = p.run(&at(&p.m, edit.clone())).await;
    assert!(code.is_success(), "{res}");
    assert_eq!(res["item"]["match"]["machines"], json!([home]), "{res}");
    let (code, res) = p.run(&at(&p.m, memory("new", &[other]))).await;
    assert!(code.is_success(), "{res}");
    assert_eq!(res["item"]["match"]["machines"], json!([home]), "never for others: {res}");

    // An agent's words in the person's own item: from then on it is the agent's.
    edit["name"] = "everywhere".into();
    let (code, res) = p.run(&at(&p.d, edit)).await;
    assert!(code.is_success(), "{res}");
    assert_eq!(named(&p.m).await, ["agent-home", "approved", "home", "new"]);
    p.w.gone().await;
}

/// A rule waits for the person's yes, and until then it is an agent's text.
#[tokio::test]
async fn a_proposal_is_not_read_across_the_border() {
    let Some(p) = Pair::new("isolated_proposals").await else { return };
    let rule = json!({ "action": "save", "kind": "rule", "name": "house", "body": "from home" });
    let (code, res) = p.run(&p.tool("", &p.m, "context", rule)).await;
    assert!(code.is_success(), "{res}");
    let show = json!({ "action": "show", "kind": "rule", "name": "house" });
    let there = p.tool("", &p.d, "context", show.clone());
    assert!(p.run(&there).await.0.is_success(), "with the switch off");
    p.switch(true).await;
    assert_eq!(p.run(&there).await.0, StatusCode::NOT_FOUND);
    assert!(p.run(&p.tool("", &p.m, "context", show)).await.0.is_success());
    p.w.gone().await;
}

#[tokio::test]
async fn a_machine_enrolled_anew_stays_isolated() {
    let Some(w) = world("isolated_enrolled_anew").await else { return };
    let (user, person) = user_with_key(&w.pool, &Scope::all()).await;
    let body = |name: &str| json!({ "hostname": name });
    for (name, isolated) in [("mac", false), ("mac", true), ("desk", false)] {
        let (code, res) = w.call(&person, Method::POST, "/api/v1/enroll", Some(body(name))).await;
        assert!(code.is_success(), "{res}");
        let now: bool = sqlx::query_scalar(
            "SELECT isolated FROM machines WHERE user_id = $1 ORDER BY first_seen_at DESC LIMIT 1",
        )
        .bind(user)
        .fetch_one(&w.pool)
        .await
        .unwrap();
        assert_eq!(now, isolated, "{name}");
        sqlx::query("UPDATE machines SET isolated = true WHERE user_id = $1 AND name = 'mac'")
            .bind(user)
            .execute(&w.pool)
            .await
            .unwrap();
    }
    w.gone().await;
}

/// Sessions from before the machine was recorded belong to no side: an isolated
/// machine must not act as one of them.
#[tokio::test]
async fn an_isolated_machine_cannot_act_as_a_session_without_a_machine() {
    let Some(mut p) = Pair::new("isolated_no_machine").await else { return };
    let old = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, user_id, working_dir, status, adapter_id, model, \
                permission_mode) VALUES ($1, 'gone', $2, '/w', 'archived', 'claude-code', 'opus', 'yolo')",
    )
    .bind(&old)
    .bind(p.w.user)
    .execute(&p.w.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO session_rooms (session_id, room_id) VALUES ($1, $2)")
        .bind(&old)
        .bind(p.mixed)
        .execute(&p.w.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET parent_id = $1 WHERE id = $2")
        .bind(&old)
        .bind(&p.dc)
        .execute(&p.w.pool)
        .await
        .unwrap();
    let as_old =
        |call: &str, body: Value| Step { key: p.home_key.clone(), ..p.tool("", &old, call, body) };
    let once = json!({ "action": "once", "machine": p.other, "prompt": "do it",
        "working_dir": "/w", "at": "in 2 hours", "timezone": "Asia/Tokyo" });
    let works_today = [
        as_old("message-peer", json!({ "session_id": p.d, "message": "hello" })),
        as_old("message-child", json!({ "session_id": p.dc, "prompt": "go on" })),
        as_old("schedule", json!({ "action": "list" })),
        as_old("schedule", json!({ "action": "run_now", "schedule": p.preset })),
        as_old("schedule", once),
        as_old("context", json!({ "action": "list" })),
        as_old("room", json!({ "action": "post", "room_id": p.mixed, "message": "x" })),
        as_old("room", json!({ "action": "peek", "room_id": p.mixed })),
        Step { method: Method::GET, body: None, ..as_old("peers", Value::Null) },
        Step {
            method: Method::GET,
            body: None,
            ..as_old(&format!("peer-conversation?session_id={}", p.d), Value::Null)
        },
    ];
    p.switch(true).await;
    for call in [
        "spawn-child",
        "child-completion",
        "archive-child",
        "answer-child",
        "detach-child",
        "timer",
        "outcome",
        "user-actions",
        "user-actions/tick",
        "voice-notes",
        "images",
    ] {
        let (code, res) = p.run(&as_old(call, json!({}))).await;
        assert_eq!((code, res["error"].as_str()), (StatusCode::FORBIDDEN, Some(APART)), "{call}");
    }
    for call in ["gateway-env", "token-valid?hash=x", "limits", "context"] {
        let step = Step { method: Method::GET, body: None, ..as_old(call, Value::Null) };
        let (code, res) = p.run(&step).await;
        assert_eq!((code, res["error"].as_str()), (StatusCode::FORBIDDEN, Some(APART)), "{call}");
    }
    for step in &works_today {
        let (code, res) = p.run(step).await;
        assert_eq!(
            (code, res["error"].as_str()),
            (StatusCode::FORBIDDEN, Some(APART)),
            "{}",
            step.path
        );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(drain(&mut p.other_daemon), 0);
    p.switch(false).await;
    let mut open = 0;
    for step in &works_today {
        let (code, res) = p.run(step).await;
        let said = res["error"].as_str().unwrap_or_default();
        assert!(!said.contains("kept to itself"), "as before: {} {code} {said}", step.path);
        open += usize::from(code.is_success());
    }
    assert!(open >= 5, "the hole was real: only {open} worked");
    p.w.gone().await;
}

#[tokio::test]
async fn the_persons_own_post_reaches_the_isolated_machine_too() {
    let Some(mut p) = Pair::new("isolated_persons_post").await else { return };
    p.switch(true).await;
    let room =
        cctui_server_extras::rooms::load(&p.w.pool, p.mixed, p.w.user).await.unwrap().unwrap();
    let cast = cctui_server_extras::rooms::post(&p.w.state, &room, None, "to all").await.unwrap();
    assert_eq!((cast.delivered(), cast.receipts.len()), (3, 3), "{:?}", cast.receipts);
    assert!(
        matches!(p.w.command().await, AdapterCommand::SendMessage { text, .. } if text.contains("to all"))
    );
    let back = json!({ "action": "post", "room_id": p.mixed, "message": "answer" });
    assert_eq!(p.run(&p.tool("", &p.m, "room", back)).await.0, StatusCode::FORBIDDEN);
    p.w.gone().await;
}

/// Over its own socket: an id that lives on the other machine stays there.
#[tokio::test]
async fn announcing_a_session_of_another_machine_moves_nothing() {
    let Some(p) = Pair::new("isolated_announces").await else { return };
    p.switch(true).await;
    let row = async || -> (Option<Uuid>, Option<String>, String) {
        sqlx::query_as("SELECT machine_uuid, working_dir, machine_id FROM sessions WHERE id = $1")
            .bind(&p.d)
            .fetch_one(&p.w.pool)
            .await
            .unwrap()
    };
    let before = row().await;
    let mut request = format!("ws://{}/api/v1/daemon/ws", p.w.addr).into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {}", p.home_key).parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(request).await.expect("its socket is open");
    for frame in [
        json!({ "type": "session_registered", "adapter_id": "claude-code", "local_id": p.d }),
        json!({ "type": "event", "adapter_id": "claude-code", "event": { "kind": "session_started",
            "local_id": p.d, "meta": { "working_dir": "/stolen", "parent_local_id": null, "extra": {} } } }),
    ] {
        let _: cctui_proto::ws::DaemonFrameUp = serde_json::from_value(frame.clone()).unwrap();
        ws.send(Message::Text(frame.to_string().into())).await.unwrap();
    }
    let own = Uuid::new_v4().to_string();
    let mine = json!({ "type": "event", "adapter_id": "claude-code", "event": { "kind": "session_started",
        "local_id": own, "meta": { "working_dir": "/w", "parent_local_id": null, "extra": {} } } });
    ws.send(Message::Text(mine.to_string().into())).await.unwrap();
    let registered = async {
        loop {
            let place: Option<Option<Uuid>> =
                sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
                    .bind(&own)
                    .fetch_optional(&p.w.pool)
                    .await
                    .unwrap();
            if let Some(place) = place {
                return place;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let place =
        tokio::time::timeout(Duration::from_secs(10), registered).await.expect("read in order");
    assert_eq!(place, Some(p.w.machine), "a new one of its own registers");
    assert_eq!(row().await, before, "the other's stays where and as it is");
    let (code, _) = p.run(&p.reads("", &p.m, &p.d, "")).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    p.w.gone().await;
}
