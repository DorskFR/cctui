//! A program's key against the whole server: the real router with its gate, the
//! real browser socket, and a daemon that takes what it is sent.

use std::net::SocketAddr;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use cctui_proto::adapter::{AdapterCommand, AdapterEvent, SessionMeta, SessionSpec};
use cctui_proto::ws::{AgentEvent, DaemonFrameDown, ServerEvent};
use cctui_server_kernel::auth::{
    AuthConfig, ClientRoute, KeyKind, NewKey, Scope, client_route, mint_secret, register_key,
    sha256_hex, user_token,
};
use cctui_server_kernel::bus::BusError;
use cctui_server_kernel::key_authority::Grant;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use uuid::Uuid;

use crate::state::AppState;

mod isolated;
mod lending;
mod lending_sign_in;
mod live_text;
mod models;
mod purge;
mod starts;
mod voice_calls;

const FOLDER: &str = "/home/alice/kestrel";
/// Longer than the socket's own check of a program's key.
const SOCKET_ENDS: Duration = Duration::from_secs(12);

struct World {
    state: AppState,
    pool: PgPool,
    addr: SocketAddr,
    http: reqwest::Client,
    user: Uuid,
    machine: Uuid,
    /// The owner's own key.
    person: String,
    commands: UnboundedReceiver<AdapterCommand>,
}

async fn world(name: &str) -> Option<World> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect(&url)
        .await
        .expect("connect test db");
    Some(world_on(pool).await)
}

async fn world_on(pool: PgPool) -> World {
    world_of(AppState::for_test(pool.clone()), pool).await
}

async fn world_of(state: AppState, pool: PgPool) -> World {
    let (user, person) = user_with_key(&pool, &[Scope::Read, Scope::Spawn, Scope::Dispatch]).await;
    let machine = machine_of(&pool, user).await;
    let app = crate::build_app(&state, &state.config, &state.auth_config);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
    let commands = daemon(&state, machine);
    World { http: reqwest::Client::new(), state, pool, addr, user, machine, person, commands }
}

async fn user_with_key(pool: &PgPool, scopes: &[Scope]) -> (Uuid, String) {
    let user = Uuid::new_v4();
    let token = user_token(&mint_secret());
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(user)
        .bind(format!("client-key-{user}"))
        .bind(format!("none-{user}"))
        .execute(pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, user, scopes).await.unwrap();
    drop(conn);
    key_of_kind(pool, user, &token, "user", scopes).await;
    (user, token)
}

async fn key_of_kind(pool: &PgPool, user: Uuid, token: &str, kind: &str, scopes: &[Scope]) -> Uuid {
    let key = NewKey {
        user_id: user,
        key_hash: &sha256_hex(token),
        key_preview: None,
        label: Some(kind),
        kind,
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let ends = chrono::Utc::now() + chrono::Duration::hours(1);
    register_key(pool, key, Grant::fixture(scopes.iter().copied(), Some(ends))).await.unwrap()
}

async fn machine_of(pool: &PgPool, user: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO machines (id, user_id, name, key_hash, kind) \
         VALUES ($1, $2, $3, $4, 'persistent')",
    )
    .bind(id)
    .bind(user)
    .bind(format!("host-{id}"))
    .bind(format!("mk-{id}"))
    .execute(pool)
    .await
    .unwrap();
    id
}

/// Lists every folder it is asked for and hands over the commands it gets.
fn daemon(state: &AppState, machine: Uuid) -> UnboundedReceiver<AdapterCommand> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let (out, commands) = unbounded_channel();
    state.bus.register_daemon(machine, Uuid::new_v4(), tx);
    let bus = state.bus.clone();
    tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            match frame {
                DaemonFrameDown::ListDirs { request_id, .. } => {
                    bus.resolve_list_dirs(request_id, Ok(Vec::new()));
                }
                DaemonFrameDown::Command { command, .. } => {
                    let _ = out.send(*command);
                }
                _ => {}
            }
        }
    });
    commands
}

#[derive(Clone)]
struct Minted {
    id: Uuid,
    token: String,
    profile: Uuid,
}

impl World {
    async fn call(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = self
            .http
            .request(method, format!("http://{}{path}", self.addr))
            .bearer_auth(token)
            .timeout(Duration::from_secs(20));
        if let Some(body) = body {
            req = req.json(&body);
        }
        let res = req.send().await.expect("the server answers");
        let status = res.status();
        (status, res.json().await.unwrap_or(Value::Null))
    }

    async fn profile(&self, spec: Value) -> Uuid {
        let mut body = json!({ "name": format!("p-{}", Uuid::new_v4()), "harness": "claude-code",
            "no_account": true, "model_alias": "opus", "effort": "high", "permission_mode": "ask" });
        body.as_object_mut().unwrap().extend(spec.as_object().unwrap().clone());
        let (code, made) =
            self.call(&self.person, Method::POST, "/api/v1/profiles", Some(body)).await;
        assert_eq!(code, StatusCode::CREATED, "{made}");
        made["id"].as_str().unwrap().parse().unwrap()
    }

    fn keys(&self) -> String {
        format!("/api/v1/users/{}/keys", self.user)
    }

    async fn mint_as(&self, token: &str, spec: Value) -> (StatusCode, Value) {
        let mut body = json!({ "label": "Kestrel", "scopes": [],
            "expires_at": chrono::Utc::now() + chrono::Duration::days(30) });
        body.as_object_mut().unwrap().extend(spec.as_object().unwrap().clone());
        self.call(token, Method::POST, &self.keys(), Some(body)).await
    }

    async fn client(&self) -> Minted {
        let profile = self.profile(json!({})).await;
        self.client_on(profile).await
    }

    async fn client_on(&self, profile: Uuid) -> Minted {
        let binding = json!({ "profile_id": profile, "machine_id": self.machine,
            "working_dir": format!("{FOLDER}/") });
        let (code, made) = self.mint_as(&self.person, json!({ "client": binding })).await;
        assert_eq!(code, StatusCode::OK, "{made}");
        Minted {
            id: made["id"].as_str().unwrap().parse().unwrap(),
            token: made["key"].as_str().unwrap().to_owned(),
            profile,
        }
    }

    async fn spawn(&self, token: &str, request: Value) -> (StatusCode, Value) {
        let form = reqwest::multipart::Form::new().text("request", request.to_string());
        let res = self
            .http
            .post(format!("http://{}/api/v1/sessions/spawn", self.addr))
            .bearer_auth(token)
            .multipart(form)
            .send()
            .await
            .unwrap();
        (res.status(), res.json().await.unwrap_or(Value::Null))
    }

    async fn command(&mut self) -> AdapterCommand {
        tokio::time::timeout(Duration::from_secs(10), self.commands.recv())
            .await
            .expect("a command reaches the daemon")
            .expect("the daemon is there")
    }

    /// Starts a session with the key, up to its registration by the daemon.
    async fn started(&mut self, key: &Minted) -> (String, SessionSpec) {
        let (code, res) = self.spawn(&key.token, json!({ "prompt": "hello", "name": "k" })).await;
        assert_eq!(code, StatusCode::ACCEPTED, "{res}");
        let id = res["session_id"].as_str().expect("claude pre-mints the id").to_owned();
        let AdapterCommand::Spawn { spec, .. } = self.command().await else { panic!("a spawn") };
        self.registers(&id, None).await;
        (id, spec)
    }

    async fn registers(&self, id: &str, spawn_key: Option<&str>) {
        let mut extra = json!({ "short": &id[..8] });
        if let Some(key) = spawn_key {
            extra["spawn_key"] = key.into();
        }
        let adapter = if spawn_key.is_some() { "codex" } else { "claude-code" };
        let meta = SessionMeta { working_dir: Some(FOLDER.into()), parent_local_id: None, extra };
        let started = AdapterEvent::SessionStarted { local_id: id.to_owned(), meta };
        cctui_server_sessions::routes::daemon::events::session::on_session_event(
            &self.state,
            self.machine,
            self.user,
            adapter,
            started,
        )
        .await
        .expect("session started");
    }

    /// A session of the same owner on the same machine, started by the person.
    async fn others(&self) -> String {
        let id = Uuid::new_v4().to_string();
        self.registers(&id, None).await;
        id
    }

    async fn socket(&self, token: &str) -> Result<Socket, StatusCode> {
        let mut request = format!("ws://{}/api/v1/ws", self.addr).into_client_request().unwrap();
        request.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        match tokio_tungstenite::connect_async(request).await {
            Ok((ws, _)) => {
                let mut socket = Socket(ws);
                socket.until(|e| matches!(e, ServerEvent::PromptsSynced {})).await;
                Ok(socket)
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(res)) => {
                Err(StatusCode::from_u16(res.status().as_u16()).unwrap())
            }
            Err(e) => panic!("connect: {e}"),
        }
    }

    fn publish_status(&self, id: &str) {
        self.state.bus.publish_server(ServerEvent::Status {
            session_id: id.to_owned(),
            status: cctui_proto::models::SessionStatus::Active,
        });
    }

    async fn gone(self) {
        for sql in [
            "DELETE FROM sessions WHERE user_id = $1",
            "DELETE FROM machines WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            sqlx::query(sql).bind(self.user).execute(&self.pool).await.ok();
        }
    }
}

struct Socket(
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
);

impl Socket {
    async fn send(&mut self, frame: Value) {
        self.0.send(Message::Text(frame.to_string().into())).await.unwrap();
    }

    /// The events up to the wanted one, that included.
    async fn until(
        &mut self,
        wanted: impl Fn(&ServerEvent) -> bool + Send + Sync,
    ) -> Vec<ServerEvent> {
        let mut seen = Vec::new();
        let look = async {
            loop {
                match self.0.next().await.expect("the socket is open").expect("a frame") {
                    Message::Text(text) => {
                        let event: ServerEvent = serde_json::from_str(&text).unwrap();
                        seen.push(event);
                        if wanted(seen.last().unwrap()) {
                            return;
                        }
                    }
                    Message::Close(why) => panic!("closed: {why:?}"),
                    _ => {}
                }
            }
        };
        let found = tokio::time::timeout(Duration::from_secs(10), look).await.is_ok();
        assert!(found, "not seen, only {seen:?}");
        seen
    }

    /// Why `frame` was refused.
    async fn refusal(&mut self, frame: Value) -> String {
        self.send(frame).await;
        let seen = self
            .until(|e| {
                matches!(
                    e,
                    ServerEvent::CommandResult { ok: false, .. }
                        | ServerEvent::MessageAck { ok: false, .. }
                )
            })
            .await;
        match seen.into_iter().last().unwrap() {
            ServerEvent::CommandResult { error, .. } | ServerEvent::MessageAck { error, .. } => {
                error.expect("a refusal says why")
            }
            _ => unreachable!(),
        }
    }

    async fn closes(mut self) {
        let end = async {
            while let Some(Ok(frame)) = self.0.next().await {
                if let Message::Close(why) = frame {
                    return why.map(|why| u16::from(why.code));
                }
            }
            None
        };
        let code = tokio::time::timeout(SOCKET_ENDS, end).await.expect("the socket ends");
        assert_eq!(code, Some(cctui_server_kernel::auth::CREDENTIAL_LAPSED_CODE));
    }
}

fn about(event: &ServerEvent, id: &str) -> bool {
    serde_json::to_string(event).unwrap().contains(id)
}

#[tokio::test]
async fn a_client_key_starts_what_its_profile_says_and_drives_only_that() {
    let Some(mut w) = world("client_key_drives_its_own").await else { return };
    let key = w.client().await;
    let other_key = w.client().await;
    let theirs = w.others().await;
    let (own, spec) = w.started(&key).await;

    assert_eq!(spec.working_dir.as_deref(), Some(FOLDER));
    assert_eq!(spec.model.as_deref(), Some("opus"));
    assert_eq!(spec.effort.as_deref(), Some("high"));
    assert_eq!(spec.permission_mode, Some(cctui_proto::adapter::PermissionMode::Ask));
    assert_eq!((spec.name.as_deref(), spec.prompt.as_deref()), (Some("k"), Some("hello")));

    let path = |id: &str, tail: &str| format!("/api/v1/sessions/{id}{tail}");
    let (code, item) = w.call(&key.token, Method::GET, &path(&own, ""), None).await;
    assert_eq!((code, item["id"].as_str()), (StatusCode::OK, Some(own.as_str())), "{item}");

    let say = json!({ "content": "go on" });
    let (code, res) =
        w.call(&key.token, Method::POST, &path(&own, "/message"), Some(say.clone())).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{res}");
    assert!(matches!(w.command().await, AdapterCommand::Reply { text, .. } if text == "go on"));
    let (code, res) = w.call(&key.token, Method::POST, &path(&own, "/interrupt"), None).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{res}");
    assert!(matches!(w.command().await, AdapterCommand::Interrupt { .. }));

    for (token, id) in
        [(&key.token, &theirs), (&other_key.token, &own), (&key.token, &"nope".to_owned())]
    {
        for (method, tail, body) in [
            (Method::GET, "", None),
            (Method::POST, "/message", Some(say.clone())),
            (Method::POST, "/interrupt", None),
            (Method::POST, "/archive", None),
        ] {
            let (code, res) = w.call(token, method.clone(), &path(id, tail), body).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{method} {id}{tail}: {res}");
        }
    }
    assert!(w.commands.try_recv().is_err(), "nothing of it reached the daemon");

    let force = path(&own, "/archive?force=true");
    assert_eq!(w.call(&key.token, Method::POST, &force, None).await.0, StatusCode::BAD_REQUEST);
    let (code, _) = w.call(&key.token, Method::POST, &path(&own, "/archive"), None).await;
    assert_eq!(code, StatusCode::NO_CONTENT);

    let named: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT kind, actor, detail -> 'client_key' FROM events WHERE session_id = $1 \
           AND kind IN ('session.created', 'session.interrupted', 'session.archived') ORDER BY id",
    )
    .bind(&own)
    .fetch_all(&w.pool)
    .await
    .unwrap();
    let kinds: std::collections::BTreeSet<&str> = named.iter().map(|(k, ..)| k.as_str()).collect();
    assert_eq!(kinds.len(), 3, "{named:?}");
    for (kind, actor, detail) in &named {
        assert_eq!(*detail, json!({ "id": key.id, "label": "Kestrel" }), "{kind}");
        if kind != "session.created" {
            assert_eq!(*actor, format!("user:{}", w.user), "readers see the user as before");
        }
    }
    w.gone().await;
}

/// Every route of the server, the ones outside the table included, except those
/// a client key is made for. A route added later is refused without a word here.
#[tokio::test]
async fn every_other_route_refuses_a_client_key() {
    let Some(w) = world("client_key_every_route").await else { return };
    let key = w.client().await;
    let own = Uuid::new_v4().to_string();
    cctui_server_kernel::store::client_keys::record(&w.pool, key.id, &own).await.unwrap();
    let allowed = [
        "GET /version",
        "GET /lending/orders",
        "GET /client/models",
        "POST /auth/logout",
        "GET /sessions/{id}",
        "GET /sessions/{id}/text",
        "POST /sessions/spawn",
        "POST /sessions/{id}/archive",
        "POST /sessions/{id}/interrupt",
        "POST /sessions/{id}/message",
        "POST /voice/speak",
        "POST /voice/transcribe",
        "GET /ws",
    ];
    let filled = |path: &str| {
        path.split('/')
            .map(|s| if s.starts_with('{') { own.as_str() } else { s })
            .collect::<Vec<_>>()
            .join("/")
    };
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
    let mut open = std::collections::BTreeSet::new();
    for (method, path) in routes {
        let name = format!("{method} {}", path.trim_start_matches("/api/v1"));
        if allowed.contains(&name.as_str()) {
            open.insert(name);
            continue;
        }
        let (code, _) = w.call(&key.token, method, &filled(&path), None).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{name}");
    }
    assert_eq!(open.len(), allowed.len(), "{open:?}");

    for path in ["/gateway/anthropic/v1/messages", "/gateway/openai/v1/responses"] {
        let (code, _) = w.call(&key.token, Method::POST, path, Some(json!({}))).await;
        assert!(code == StatusCode::UNAUTHORIZED || code == StatusCode::NOT_FOUND, "{path} {code}");
    }
    let login = json!({ "token": key.token });
    for path in ["/api/v1/auth/login", "/api/v1/daemon/auth"] {
        let body = if path.ends_with("login") {
            login.clone()
        } else {
            json!({ "machine_key": key.token, "host": "h", "version": "1" })
        };
        let res = w.http.post(format!("http://{}{path}", w.addr)).json(&body).send().await.unwrap();
        assert!(res.status().is_client_error(), "{path}: {}", res.status());
        assert!(res.headers().get("set-cookie").is_none(), "{path}");
    }
    w.gone().await;
}

#[test]
fn only_plain_paths_are_client_routes() {
    let (get, post) = (Method::GET, Method::POST);
    assert_eq!(client_route(&get, "/api/v1/sessions/s-1"), ClientRoute::Session("s-1"));
    assert_eq!(client_route(&get, "/api/v1/sessions/s-1/text"), ClientRoute::Session("s-1"));
    assert_eq!(client_route(&post, "/api/v1/sessions/s-1/message"), ClientRoute::Session("s-1"));
    assert_eq!(client_route(&post, "/api/v1/sessions/spawn"), ClientRoute::Open);
    assert_eq!(client_route(&get, "/api/v1/client/models"), ClientRoute::Open);
    for (method, path) in [
        (&get, "/api/v1/client"),
        (&post, "/api/v1/client/models"),
        (&get, "/api/v1/client/models/x"),
        (&get, "/api/v1/models/claude-code"),
        (&get, "/api/v1/sessions"),
        (&get, "/api/v1/sessions/"),
        (&get, "/api/v1/sessions//"),
        (&get, "/api/v1/sessions/."),
        (&get, "/api/v1/sessions/.."),
        (&get, "/api/v1/sessions/s%2D1"),
        (&get, "/api/v1//ws"),
        (&get, "/api/v1/ws/"),
        (&get, "/api/v1/ws/voice"),
        (&get, "/api/v1/x/../ws"),
        (&get, "/API/v1/ws"),
        (&get, "/api/v2/ws"),
        (&get, "/x/api/v1/ws"),
        (&post, "/api/v1/ws"),
        (&post, "/api/v1/sessions/s-1/text"),
        (&get, "/api/v1/sessions/s-1/text/x"),
        (&get, "/api/v1/sessions//text"),
        (&post, "/api/v1/sessions/s-1"),
        (&post, "/api/v1/sessions/s-1/kill"),
        (&post, "/api/v1/sessions/s-1/message/x"),
        (&post, "/api/v1/sessions/../message"),
        (&post, "/api/v1/sessions//message"),
        (&post, "/api/v1/sessions/archive"),
        (&Method::HEAD, "/api/v1/sessions/s-1"),
        (&Method::DELETE, "/api/v1/sessions/s-1"),
        (&get, "/"),
        (&get, ""),
    ] {
        assert_eq!(client_route(method, path), ClientRoute::Denied, "{method} {path}");
    }
}

#[tokio::test]
async fn a_client_key_sets_nothing_its_profile_decides() {
    let Some(mut w) = world("client_key_sets_nothing").await else { return };
    let key = w.client().await;
    for (field, value) in [
        ("account", json!("work")),
        ("pool", json!("p")),
        ("permission_mode", json!("yolo")),
        ("env", json!({})),
        ("effort", Value::Null),
        ("spawn_capability", json!({ "adapters": ["claude-code"] })),
        ("machine_id", json!(Uuid::new_v4())),
        ("working_dir", json!("/home/alice")),
        ("profile_id", json!(Uuid::new_v4())),
        ("save_draft", json!(true)),
        ("whatever", json!(1)),
    ] {
        let (code, res) = w.spawn(&key.token, json!({ "prompt": "p", (field): value })).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{field}: {res}");
        let error = res["error"].as_str().unwrap();
        assert!(error.contains(&format!("\"{field}\"")), "{field}: {error}");
    }
    for prompt in ["/model haiku", "  /permissions", "!rm -rf ~"] {
        let (code, res) = w.spawn(&key.token, json!({ "prompt": prompt })).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{prompt}: {res}");
    }
    assert!(w.commands.try_recv().is_err(), "nothing was started");

    let same = json!({ "prompt": "p", "machine_id": w.machine, "working_dir": FOLDER,
        "profile_id": key.profile });
    let (code, res) = w.spawn(&key.token, same).await;
    assert_eq!(code, StatusCode::ACCEPTED, "its own binding may be repeated: {res}");

    let (own, _) = w.started(&key).await;
    let path = format!("/api/v1/sessions/{own}/message");
    let later = chrono::Utc::now() + chrono::Duration::hours(1);
    for body in
        [json!({ "content": "/model haiku" }), json!({ "content": "hi", "deliver_at": later })]
    {
        let (code, res) = w.call(&key.token, Method::POST, &path, Some(body)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{res}");
    }
    w.gone().await;
}

#[tokio::test]
async fn keys_are_minted_by_people_for_what_is_theirs() {
    let Some(w) = world("client_key_minting").await else { return };
    let key = w.client().await;
    let (stranger, strangers_key) = user_with_key(&w.pool, &[Scope::Read, Scope::Spawn]).await;
    let their_machine = machine_of(&w.pool, stranger).await;
    let profile = w.profile(json!({})).await;
    let binding = |profile: Uuid, machine: Uuid, dir: &str| json!({ "client": { "profile_id": profile, "machine_id": machine, "working_dir": dir } });
    let good = || binding(profile, w.machine, FOLDER);

    let (reader, plugin) = (user_token(&mint_secret()), user_token(&mint_secret()));
    key_of_kind(&w.pool, w.user, &reader, "user", &[Scope::Read]).await;
    key_of_kind(&w.pool, w.user, &plugin, "plugin", &[Scope::Read, Scope::Spawn]).await;
    for (who, token) in [
        ("client", &key.token),
        ("stranger", &strangers_key),
        ("reader", &reader),
        ("plugin", &plugin),
    ] {
        let (code, res) = w.mint_as(token, good()).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{who}: {res}");
    }
    let refused = |mut body: Value, field: &str, value: Value| {
        body[field] = value;
        body
    };
    for (why, body) in [
        ("their machine", binding(profile, their_machine, FOLDER)),
        ("no such machine", binding(profile, Uuid::new_v4(), FOLDER)),
        ("no such profile", binding(Uuid::new_v4(), w.machine, FOLDER)),
        ("relative", binding(profile, w.machine, "kestrel")),
        ("dots", binding(profile, w.machine, "/home/alice/../bob")),
        ("no expiry", refused(good(), "expires_at", Value::Null)),
        ("past", refused(good(), "expires_at", json!("2020-01-01T00:00:00Z"))),
        ("too long", refused(good(), "expires_at", json!("2099-01-01T00:00:00Z"))),
        ("scopes", refused(good(), "scopes", json!(["read"]))),
    ] {
        let (code, res) = w.mint_as(&w.person, body).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{why}: {res}");
    }
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM auth_keys WHERE user_id = $1 AND kind = 'client'")
            .bind(w.user)
            .fetch_one(&w.pool)
            .await
            .unwrap();
    assert_eq!(left, 1, "a refused binding leaves no key behind");

    let (code, listed) = w.call(&w.person, Method::GET, &w.keys(), None).await;
    assert_eq!(code, StatusCode::OK);
    let row = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(key.id))
        .expect("the key is listed");
    assert_eq!((&row["kind"], &row["label"]), (&json!("client"), &json!("Kestrel")));
    assert_eq!(row["client"]["working_dir"], FOLDER, "{row}");
    assert_eq!(row["client"]["profile_id"], json!(key.profile));
    assert_eq!(row["client"]["machine_id"], json!(w.machine));
    assert_eq!(row["client"]["usable"], true);
    assert_eq!(row["scopes"], json!([]), "an older server gives such a key nothing");
    assert!(row["expires_at"].is_string());

    let acls = format!("{}/{}/acls", w.keys(), key.id);
    for (method, path) in [
        (Method::GET, w.keys()),
        (Method::DELETE, format!("{}/{}", w.keys(), key.id)),
        (Method::PATCH, acls),
        (Method::DELETE, "/api/v1/me/key".to_owned()),
    ] {
        let body = Some(json!({ "scopes": ["admin"] }));
        let (code, _) = w.call(&key.token, method.clone(), &path, body).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{method} {path}");
    }
    sqlx::query("DELETE FROM users WHERE id = $1").bind(stranger).execute(&w.pool).await.ok();
    w.gone().await;
}

/// Whatever the row carries besides its kind, a client key is what its binding
/// says, and without one it is nothing.
#[tokio::test]
async fn a_client_row_without_its_binding_authenticates_nothing() {
    let Some(w) = world("client_key_unbound").await else { return };
    let token = user_token(&mint_secret());
    let id = key_of_kind(&w.pool, w.user, &token, "client", &Scope::all()).await;
    let fresh = || AuthConfig::new(Vec::new(), w.pool.clone());
    assert!(fresh().validate_principal(&token).await.is_none());

    let profile = w.profile(json!({})).await;
    let bound = cctui_server_kernel::store::client_keys::bind(
        &w.pool,
        id,
        w.user,
        profile,
        w.machine,
        FOLDER,
        cctui_server_kernel::store::client_keys::Extras::default(),
    )
    .await
    .unwrap();
    assert!(bound);
    let principal = fresh().validate_principal(&token).await.expect("bound");
    assert!(matches!(&principal.kind, KeyKind::Client(g) if g.working_dir == FOLDER));
    assert_eq!(principal.ctx.scopes, [Scope::Read, Scope::Spawn].into(), "never its key_acls");
    let person =
        cctui_server_kernel::auth::is_human_credential(&w.pool, &principal.ctx).await.unwrap();
    assert!(!person);

    for (undo, sql) in [
        (
            "UPDATE auth_keys SET machine_id = NULL WHERE id = $1",
            "UPDATE auth_keys SET machine_id = (SELECT machine_id FROM client_keys WHERE key_id = $1) \
          WHERE id = $1",
        ),
        (
            "UPDATE auth_keys SET expires_at = now() + interval '1 hour' WHERE id = $1",
            "UPDATE auth_keys SET expires_at = NULL WHERE id = $1",
        ),
    ] {
        sqlx::query(sql).bind(id).execute(&w.pool).await.unwrap();
        assert!(fresh().validate_principal(&token).await.is_none(), "{sql}");
        sqlx::query(undo).bind(id).execute(&w.pool).await.unwrap();
        assert!(fresh().validate_principal(&token).await.is_some(), "{undo}");
    }
    w.gone().await;
}

#[tokio::test]
async fn deleting_the_profile_or_the_machine_ends_the_key() {
    let Some(mut w) = world("client_key_deleted_binding").await else { return };
    let (first, second) = (w.client().await, w.client().await);
    let (own, _) = w.started(&first).await;
    let session = format!("/api/v1/sessions/{own}");
    let socket = w.socket(&first.token).await.expect("admitted");

    let path = format!("/api/v1/profiles/{}", first.profile);
    let (code, _) = w.call(&w.person, Method::DELETE, &path, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    let (code, _) = w.call(&first.token, Method::GET, &session, None).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED, "at once, not when the cache runs out");
    assert_eq!(w.spawn(&first.token, json!({ "prompt": "p" })).await.0, StatusCode::UNAUTHORIZED);
    socket.closes().await;

    assert_eq!(w.spawn(&second.token, json!({ "prompt": "p" })).await.0, StatusCode::ACCEPTED);
    let path = format!("/api/v1/machines/{}", w.machine);
    let (code, res) = w.call(&w.person, Method::DELETE, &path, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{res}");
    assert_eq!(w.spawn(&second.token, json!({ "prompt": "p" })).await.0, StatusCode::UNAUTHORIZED);
    w.gone().await;
}

/// The principal is cached: a start reads the binding again.
#[tokio::test]
async fn a_start_does_not_trust_a_cached_binding() {
    let Some(mut w) = world("client_key_cached_binding").await else { return };
    let key = w.client().await;
    w.started(&key).await;
    sqlx::query("DELETE FROM session_profiles WHERE id = $1")
        .bind(key.profile)
        .execute(&w.pool)
        .await
        .unwrap();
    let (code, res) = w.spawn(&key.token, json!({ "prompt": "p" })).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{res}");
    assert!(w.commands.try_recv().is_err());
    w.gone().await;
}

#[tokio::test]
async fn an_expired_or_revoked_key_ends_its_open_socket() {
    let Some(mut w) = world("client_key_ends_socket").await else { return };
    let (expiring, revoked) = (w.client().await, w.client().await);
    let (own, _) = w.started(&revoked).await;
    let mut held = w.socket(&revoked.token).await.expect("admitted");
    held.send(json!({ "type": "subscribe", "session_id": own })).await;
    held.until(|e| matches!(e, ServerEvent::PromptsReplayed { .. })).await;

    sqlx::query("UPDATE auth_keys SET expires_at = now() + interval '3 seconds' WHERE id = $1")
        .bind(expiring.id)
        .execute(&w.pool)
        .await
        .unwrap();
    w.state.auth_config.purge_local(&cctui_server_kernel::auth::CachePurge::All);
    let expires = w.socket(&expiring.token).await.expect("still good");
    expires.closes().await;
    let (code, _) = w.call(&expiring.token, Method::GET, "/api/v1/sessions/x", None).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);

    let path = format!("{}/{}", w.keys(), revoked.id);
    let (code, res) = w.call(&w.person, Method::DELETE, &path, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{res}");
    held.send(json!({ "type": "message", "session_id": own, "content": "still here?" })).await;
    held.closes().await;
    assert!(w.commands.try_recv().is_err(), "a command after the revocation is not carried out");
    assert_eq!(w.socket(&revoked.token).await.err(), Some(StatusCode::UNAUTHORIZED));
    w.gone().await;
}

#[tokio::test]
async fn a_socket_refuses_an_answer_to_a_settled_permission() {
    use cctui_server_sessions::open_prompts::{raise, settle};

    let Some(mut w) = world("settled_permission").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    let mut ws = w.socket(&w.person).await.expect("admitted");
    let prompt = |id: &str| ServerEvent::PermissionRequest {
        session_id: own.clone(),
        request_id: id.into(),
        tool_name: "Bash".into(),
        description: String::new(),
        input_preview: String::new(),
        options: Vec::new(),
    };
    raise(&w.state, prompt("first")).await;
    settle(
        &w.state,
        ServerEvent::PermissionResolved { session_id: own.clone(), request_id: "first".into() },
    )
    .await;
    raise(&w.state, prompt("second")).await;
    for (request, behavior) in [("first", "allow"), ("first", "deny"), ("unknown", "allow")] {
        let refusal = ws
            .refusal(json!({
                "type": "permission_response", "session_id": own,
                "request_id": request, "behavior": behavior
            }))
            .await;
        assert_eq!(refusal, "permission_not_pending");
        assert!(w.commands.try_recv().is_err());
        assert!(w.state.permission_store.read().await.find(&own, "second").is_some());
    }
    w.gone().await;
}

/// The server was started anew, or the relay from the other one got lost.
#[tokio::test]
async fn a_question_only_the_table_knows_still_takes_its_answer() {
    let Some(mut w) = world("table_only_permission").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    let mut ws = w.socket(&w.person).await.expect("admitted");
    let prompt = ServerEvent::PermissionRequest {
        session_id: own.clone(),
        request_id: "card".into(),
        tool_name: "Bash".into(),
        description: String::new(),
        input_preview: String::new(),
        options: Vec::new(),
    };
    sqlx::query(
        "INSERT INTO open_prompts (session_id, kind, request_id, event) \
         VALUES ($1, 'permission', 'card', $2)",
    )
    .bind(&own)
    .bind(sqlx::types::Json(&prompt))
    .execute(&w.pool)
    .await
    .unwrap();
    let answer = json!({
        "type": "permission_response", "session_id": own,
        "request_id": "card", "behavior": "allow"
    });
    ws.send(answer.clone()).await;
    let command = w.command().await;
    assert!(
        matches!(&command, AdapterCommand::PermissionResponse { request_id, allow: true, .. }
            if request_id == "card"),
        "{command:?}"
    );
    assert_eq!(ws.refusal(answer).await, "permission_not_pending", "one answer is enough");
    assert!(w.commands.try_recv().is_err());
    w.gone().await;
}

#[tokio::test]
async fn an_answer_is_only_called_undelivered_while_its_question_is_open() {
    use cctui_server_sessions::open_prompts::deliver;
    use cctui_server_sessions::routes::permissions::PendingPermission;

    let Some(mut w) = world("undelivered_permission").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    for (session, said) in
        [("nobody", "permission_session_gone"), (own.as_str(), "permission_not_pending")]
    {
        // Nobody put the question back: it closed while the answer was on its way.
        let closed = PendingPermission {
            session_id: session.into(),
            request_id: "card".into(),
            tool_name: "Bash".into(),
            description: String::new(),
            input_preview: String::new(),
            options: Vec::new(),
            received_at: chrono::Utc::now(),
        };
        let refused =
            deliver(&w.state, session.into(), "card".into(), true, None, closed, true).await;
        assert_eq!(refused.unwrap_err(), said);
    }
    w.gone().await;
}

#[tokio::test]
async fn a_permission_can_require_capability_on_the_receiving_daemon() {
    let Some(mut w) = world("permission_capability").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    let mut ws = w.socket(&w.person).await.expect("admitted");
    let bus = &w.state.bus;
    let first = bus.machine_conn(w.machine).expect("original daemon");
    bus.note_bound_permission_requests(first);

    let replacement = Uuid::new_v4();
    let (tx, mut received) = tokio::sync::mpsc::channel(4);
    bus.register_exclusive_daemon(w.machine, replacement, tx);
    bus.bind_session_conn(&own, replacement);
    cctui_server_sessions::open_prompts::raise(
        &w.state,
        ServerEvent::PermissionRequest {
            session_id: own.clone(),
            request_id: "card".into(),
            tool_name: "Bash".into(),
            description: String::new(),
            input_preview: String::new(),
            options: Vec::new(),
        },
    )
    .await;
    let decision = json!({
        "type": "permission_response", "session_id": own,
        "request_id": "card", "behavior": "allow", "require_bound": true
    });
    let error = ws.refusal(decision.clone()).await;
    assert_eq!(error, "permission_unbound");
    assert!(received.try_recv().is_err());
    assert!(w.commands.try_recv().is_err());
    assert!(w.state.permission_store.read().await.find(&own, "card").is_some());

    bus.note_bound_permission_requests(replacement);
    ws.send(decision).await;
    let frame =
        tokio::time::timeout(Duration::from_secs(10), received.recv()).await.unwrap().unwrap();
    assert!(matches!(frame, DaemonFrameDown::Command { command, .. }
        if matches!(command.as_ref(), AdapterCommand::PermissionResponse { request_id, allow: true, .. }
            if request_id == "card")));
    assert!(w.commands.try_recv().is_err());
    w.gone().await;
}

#[tokio::test]
async fn a_clients_socket_hears_and_drives_only_its_own_sessions() {
    let Some(mut w) = world("client_key_socket").await else { return };
    let key = w.client().await;
    let theirs = w.others().await;
    let mut ws = w.socket(&key.token).await.expect("admitted");
    let (own, _) = w.started(&key).await;

    let seen = ws
        .until(|e| matches!(e, ServerEvent::SessionRegistered { session } if session.id == own))
        .await;
    assert!(!seen.iter().any(|e| about(e, &theirs)), "{seen:?}");

    let hidden = [
        ServerEvent::NotificationsUnread { user_id: w.user, count: 1 },
        ServerEvent::MachineLiveness {
            machine_id: w.machine,
            liveness: cctui_proto::models::MachineLiveness::Online,
        },
        ServerEvent::PtyChunk { session_id: own.clone(), data: "c2VjcmV0".into() },
        ServerEvent::PermissionRequest {
            session_id: theirs.clone(),
            request_id: "r".into(),
            tool_name: "Bash".into(),
            description: String::new(),
            input_preview: String::new(),
            options: Vec::new(),
        },
    ];
    for event in hidden {
        w.state.bus.publish_server(event);
    }
    w.publish_status(&theirs);
    w.publish_status(&own);
    let seen = ws.until(|e| matches!(e, ServerEvent::Status { .. })).await;
    let unwanted: Vec<_> = seen
        .iter()
        .filter(|e| {
            about(e, &theirs)
                || matches!(
                    e,
                    ServerEvent::NotificationsUnread { .. }
                        | ServerEvent::MachineLiveness { .. }
                        | ServerEvent::PtyChunk { .. }
                )
        })
        .collect();
    assert!(unwanted.is_empty(), "{unwanted:?}");

    for frame in [
        json!({ "type": "subscribe", "session_id": theirs }),
        json!({ "type": "watch_text", "session_id": theirs, "watch": true }),
        json!({ "type": "message", "session_id": theirs, "content": "x", "client_msg_id": "m" }),
        json!({ "type": "message", "session_id": theirs, "content": "x" }),
    ] {
        let error = ws.refusal(frame.clone()).await;
        assert!(error.contains("only the sessions it started"), "{frame}: {error}");
    }
    for frame in [
        json!({ "type": "watch_terminal", "session_id": own, "watch": true }),
        json!({ "type": "permission_response", "session_id": own, "request_id": "r",
            "behavior": "allow" }),
        json!({ "type": "message", "session_id": own, "content": "x", "ask_picks": [[0]] }),
        json!({ "type": "approve_plan", "session_id": own }),
        json!({ "type": "message", "session_id": own, "content": "/model haiku" }),
    ] {
        let error = ws.refusal(frame.clone()).await;
        assert!(!error.is_empty(), "{frame}");
    }

    let stream = w.state.bus.register_session_stream(&own);
    ws.send(json!({ "type": "subscribe", "session_id": own })).await;
    ws.until(|e| matches!(e, ServerEvent::PromptsReplayed { .. })).await;
    let line = json!({ "type": "text", "content": "words of the agent", "ts": 0 });
    let line: AgentEvent = serde_json::from_value(line).unwrap();
    stream.send(line).expect("the socket listens");
    ws.until(|e| matches!(e, ServerEvent::Stream { session_id, .. } if *session_id == own)).await;
    while w.commands.try_recv().is_ok() {}
    ws.send(json!({ "type": "message", "session_id": own, "content": "go", "client_msg_id": "m" }))
        .await;
    ws.until(|e| matches!(e, ServerEvent::MessageAck { ok: true, .. })).await;
    assert!(matches!(w.command().await, AdapterCommand::Reply { text, .. } if text == "go"));
    w.gone().await;
}

/// Counted as open, so nothing sweeps it away, but not as the owner at the
/// screen, which would hold back their notices. Leaving counts back down.
#[tokio::test]
async fn a_client_that_watches_a_session_is_nobody_at_the_screen() {
    let Some(mut w) = world("client_key_not_present").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    let _stream = w.state.bus.register_session_stream(&own);
    let becomes = async |wanted: Option<bool>, when: &str| {
        let seen = async || -> Option<bool> {
            sqlx::query_scalar("SELECT attended FROM session_viewers WHERE session_id = $1")
                .bind(&own)
                .fetch_optional(&w.pool)
                .await
                .unwrap()
        };
        for _ in 0..100 {
            if seen().await == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{when}: {:?}, not {wanted:?}", seen().await);
    };
    let subscribe = json!({ "type": "subscribe", "session_id": own });
    let leave = json!({ "type": "unsubscribe", "session_id": own });
    let mut program = w.socket(&key.token).await.expect("admitted");
    let mut person = w.socket(&w.person).await.expect("admitted");

    program.send(subscribe.clone()).await;
    becomes(Some(false), "the program alone").await;
    person.send(subscribe.clone()).await;
    becomes(Some(true), "the person beside it").await;
    program.send(leave.clone()).await;
    program.send(subscribe.clone()).await;
    program.until(|e| matches!(e, ServerEvent::PromptsReplayed { .. })).await;
    assert!(w.state.bus.attended(&own), "the program's coming and going takes nobody away");
    drop(person);
    program.send(leave.clone()).await;
    becomes(None, "both gone").await;
    program.send(subscribe).await;
    becomes(Some(false), "the program again").await;
    drop(program);
    becomes(None, "its socket closed").await;
    assert!(!w.state.bus.attended(&own));
    w.gone().await;
}

/// A message would close the form and count as the answer.
#[tokio::test]
async fn a_client_cannot_answer_its_own_sessions_prompts() {
    let Some(mut w) = world("client_key_prompts").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    let mut ws = w.socket(&key.token).await.expect("admitted");
    let path = format!("/api/v1/sessions/{own}/message");
    let raised = [
        ServerEvent::PermissionRequest {
            session_id: own.clone(),
            request_id: "r1".into(),
            tool_name: "Bash".into(),
            description: String::new(),
            input_preview: String::new(),
            options: Vec::new(),
        },
        ServerEvent::AskQuestion {
            session_id: own.clone(),
            question: "Which?".into(),
            questions: None,
            preamble: None,
            prompt_id: None,
        },
        ServerEvent::PlanRequest {
            session_id: own.clone(),
            plan: "p".into(),
            preamble: None,
            prompt_id: None,
        },
    ];
    let settled = [
        ServerEvent::PermissionResolved { session_id: own.clone(), request_id: "r1".into() },
        ServerEvent::AskResolved { session_id: own.clone() },
        ServerEvent::PlanResolved { session_id: own.clone() },
    ];
    for (raise, settle) in raised.into_iter().zip(settled) {
        let what = format!("{raise:?}");
        cctui_server_sessions::open_prompts::raise(&w.state, raise).await;
        ws.until(|e| about(e, &own) && !matches!(e, ServerEvent::Event { .. })).await;
        let say = Some(json!({ "content": "yes" }));
        let (code, res) = w.call(&key.token, Method::POST, &path, say.clone()).await;
        assert_eq!(code, StatusCode::CONFLICT, "{what}: {res}");
        let error =
            ws.refusal(json!({ "type": "message", "session_id": own, "content": "yes" })).await;
        assert!(error.contains("waits for a person"), "{what}: {error}");
        assert!(w.commands.try_recv().is_err(), "{what}");
        cctui_server_sessions::open_prompts::settle(&w.state, settle).await;
        let (code, res) = w.call(&key.token, Method::POST, &path, say).await;
        assert_eq!(code, StatusCode::ACCEPTED, "{what}: {res}");
        w.command().await;
    }
    w.gone().await;
}

#[tokio::test]
async fn a_session_of_a_client_key_starts_no_children() {
    let Some(mut w) = world("client_key_no_children").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    let theirs = w.others().await;
    let child = |id: String| {
        let state = w.state.clone();
        let user = w.user;
        async move {
            let req = cctui_proto::api::SpawnChildRequest {
                adapter: "claude-code".into(),
                prompt: "help".into(),
                ..Default::default()
            };
            cctui_server_dispatch::child_exec::spawn_child(&state, user, &id, &req)
                .await
                .map_err(|e| e.into_parts().0)
                .map(|_| ())
        }
    };
    assert_eq!(child(own.clone()).await, Err(StatusCode::FORBIDDEN));
    let cap = cctui_server_dispatch::launch_credentials::spawn_capability_for;
    assert!(cap(&w.state, &own).await.unwrap().is_none(), "the tool is not even shown");
    sqlx::query("DELETE FROM session_spawn_capabilities WHERE session_id = $1")
        .bind(&own)
        .execute(&w.pool)
        .await
        .unwrap();
    assert!(cap(&w.state, &own).await.unwrap().is_none(), "nor after its row was swept");
    assert!(!cap(&w.state, &theirs).await.unwrap().is_empty(), "a person's session gets its own");
    w.gone().await;
}

/// The cold rule and the context threshold carry a session on under a new id.
#[tokio::test]
async fn the_key_keeps_what_the_server_carries_on() {
    let Some(mut w) = world("client_key_followup").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    let mut ws = w.socket(&key.token).await.expect("admitted");
    let ctx =
        cctui_server_sessions::inbox::queued::acting_as(&w.pool, w.user).await.unwrap().unwrap();
    let req = cctui_proto::api::followup::FollowupRequest {
        instruction: "go on".into(),
        reason: cctui_proto::api::followup::FollowupReason::Cold,
        archive_source: true,
        idempotency_key: "k".into(),
    };
    let (_, res) =
        cctui_server_sessions::followup_op::start(&w.state, &ctx, &own, &req).await.unwrap();
    let next = res.to.expect("the new id");
    let AdapterCommand::Spawn { .. } = w.command().await else { panic!("a spawn") };
    w.registers(&next, None).await;
    ws.until(|e| matches!(e, ServerEvent::SessionRegistered { session } if session.id == next))
        .await;
    let (code, item) =
        w.call(&key.token, Method::GET, &format!("/api/v1/sessions/{next}"), None).await;
    assert_eq!(code, StatusCode::OK, "{item}");
    let cap = cctui_server_dispatch::launch_credentials::spawn_capability_for(&w.state, &next)
        .await
        .unwrap();
    assert!(cap.is_none(), "a follow-up is no way to children: {cap:?}");

    let by_hand = json!({ "machine_id": w.machine, "working_dir": FOLDER, "prompt": "p",
        "permission_mode": "yolo", "no_account": true, "relation": "followup",
        "parent_session_id": next });
    let (code, res) = w.spawn(&w.person, by_hand).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{res}");
    let person_s = res["session_id"].as_str().unwrap();
    let (code, _) =
        w.call(&key.token, Method::GET, &format!("/api/v1/sessions/{person_s}"), None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "what a person starts from it is theirs");
    w.gone().await;
}

/// Codex names its own thread; the key follows the launch to it.
#[tokio::test]
async fn a_harness_that_picks_its_own_id_stays_the_keys() {
    let Some(mut w) = world("client_key_codex").await else { return };
    let profile =
        w.profile(json!({ "harness": "codex", "model_alias": null, "effort": null })).await;
    let key = w.client_on(profile).await;
    let theirs = w.others().await;
    let (code, res) = w.spawn(&key.token, json!({ "prompt": "p" })).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{res}");
    assert!(res["session_id"].is_null());
    let AdapterCommand::Spawn { .. } = w.command().await else { panic!("a spawn") };
    let thread = Uuid::new_v4().to_string();
    let launch = res["command_id"].as_str().unwrap();
    w.registers(&thread, Some(launch)).await;
    let get = |id: String| format!("/api/v1/sessions/{id}");
    let (code, item) = w.call(&key.token, Method::GET, &get(thread), None).await;
    assert_eq!(code, StatusCode::OK, "{item}");

    w.registers(&theirs, Some(launch)).await;
    let (code, _) = w.call(&key.token, Method::GET, &get(theirs), None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "a session that was there is not handed over");
    w.gone().await;
}

/// Another server that holds the connection: it passes the frame on and answers too late.
struct Late(tokio::sync::mpsc::UnboundedSender<DaemonFrameDown>);

#[async_trait::async_trait]
impl cctui_server_kernel::bus::Transport for Late {
    async fn forward_daemon(&self, _: Uuid, frame: DaemonFrameDown) -> Result<(), BusError> {
        self.0.send(frame).unwrap();
        Err(BusError::Unanswered)
    }
    async fn forward_dispatcher(
        &self,
        d: Uuid,
        _: cctui_proto::ws::DispatcherFrameDown,
    ) -> Result<(), BusError> {
        Err(BusError::NoDispatcher(d))
    }
    async fn request_daemon(
        &self,
        m: Uuid,
        _: cctui_server_kernel::bus::DaemonRequest,
    ) -> Result<cctui_server_kernel::bus::DaemonResponse, BusError> {
        Err(BusError::NoDaemon(m))
    }
    async fn request_dispatcher(
        &self,
        d: Uuid,
        _: Uuid,
        _: cctui_proto::ws::DispatcherFrameDown,
    ) -> Result<cctui_proto::ws::DispatcherFrameUp, BusError> {
        Err(BusError::NoDispatcher(d))
    }
    fn relay(&self, _: &cctui_server_kernel::bus::BusEvent) {}
    async fn session_elsewhere(&self, _: &str) -> bool {
        false
    }
}

/// The daemon knows a repeat by its command: under another one the agent reads it twice.
#[tokio::test]
async fn a_page_message_another_server_was_slow_with_is_sent_again_as_the_same_one() {
    let Some(url) = cctui_server_kernel::test_support::db_url("page_message_unanswered") else {
        return;
    };
    let pool = PgPool::connect(&url).await.expect("connect test db");
    let mut state = AppState::for_test(pool.clone());
    let (tx, mut elsewhere) = unbounded_channel();
    state.bus = cctui_server_kernel::bus::Bus::new(Box::new(Late(tx)));
    let w = world_of(state, pool).await;
    // Its daemon is connected to the other server.
    let machine = machine_of(&w.pool, w.user).await;
    let session = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id, tempo) VALUES ($1, $2, $3, $4, '/w', 'active', 'claude-code', 'idle')",
    )
    .bind(&session)
    .bind(machine.to_string())
    .bind(machine)
    .bind(w.user)
    .execute(&w.pool)
    .await
    .unwrap();
    let mut socket = w.socket(&w.person).await.unwrap();
    let turn = Uuid::new_v4();
    let mut sent = Vec::new();
    for attempt in ["first", "second"] {
        let frame = json!({
            "type": "message", "session_id": session, "content": "water the plants",
            "client_msg_id": attempt, "turn_id": turn, "followup": "never",
        });
        socket.refusal(frame).await;
        while let Ok(frame) = elsewhere.try_recv() {
            if let DaemonFrameDown::Command { command, .. } = frame
                && let AdapterCommand::Reply { command_id, turn_id, .. } = *command
            {
                assert_eq!(turn_id, Some(turn));
                sent.push(command_id.expect("a command id"));
            }
        }
    }
    assert_eq!(sent.len(), 2, "the page tries again");
    assert_eq!(sent[0], sent[1]);
    w.gone().await;
}

#[tokio::test]
async fn only_who_may_archive_writes_to_an_archived_session() {
    let Some(mut w) = world("client_key_archived").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    while w.commands.try_recv().is_ok() {}
    sqlx::query(
        "UPDATE sessions SET status = 'archived', archived_at = now() - interval '1 day' \
          WHERE id = $1",
    )
    .bind(&own)
    .execute(&w.pool)
    .await
    .unwrap();
    let status = async |pool: sqlx::PgPool| -> String {
        sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
            .bind(&own)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let frame = json!({
        "type": "message", "session_id": own, "content": "go on", "client_msg_id": "m",
        "turn_id": Uuid::new_v4(),
    });
    let refused = |e: &ServerEvent| matches!(e, ServerEvent::MessageAck { ok: false, .. });

    let path = format!("/api/v1/sessions/{own}/message");
    let (code, res) =
        w.call(&key.token, Method::POST, &path, Some(json!({ "content": "go on" }))).await;
    assert_eq!(code, StatusCode::CONFLICT, "{res}");
    let mut program = w.socket(&key.token).await.unwrap();
    program.send(frame.clone()).await;
    program.until(refused).await;
    assert!(w.commands.try_recv().is_err(), "nothing reached the daemon");
    assert_eq!(status(w.pool.clone()).await, "archived");

    let mut page = w.socket(&w.person).await.unwrap();
    page.send(frame).await;
    page.until(|e| matches!(e, ServerEvent::MessageAck { ok: true, .. })).await;
    assert!(w.commands.try_recv().is_ok());
    assert_eq!(status(w.pool.clone()).await, "inactive");
    w.gone().await;
}

/// A person's key delivers to a cold session, a machine's is held: a program
/// speaks for the person who made its key.
#[tokio::test]
async fn a_message_of_a_client_key_is_not_held_back() {
    let Some(mut w) = world("client_key_cold").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    sqlx::query("INSERT INTO user_settings (user_id, data) VALUES ($1, $2)")
        .bind(w.user)
        .bind(json!({ "coldHold": true, "display": { "coldFollowup": "off" } }))
        .execute(&w.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_token_usage (session_id, message_id, cache_read_tokens, created_at) \
         VALUES ($1, 'm', 400000, now() - interval '3 days')",
    )
    .bind(&own)
    .execute(&w.pool)
    .await
    .unwrap();
    let cold = cctui_server_sessions::cold_gate::check(&w.pool, &own).await.unwrap();
    assert!(cold.is_some(), "the session is cold");
    let path = format!("/api/v1/sessions/{own}/message");
    let (code, res) =
        w.call(&key.token, Method::POST, &path, Some(json!({ "content": "hi" }))).await;
    assert_eq!((code, res["status"].as_str()), (StatusCode::ACCEPTED, Some("dispatched")), "{res}");
    assert!(matches!(w.command().await, AdapterCommand::Reply { .. }));
    w.gone().await;
}

#[tokio::test]
async fn the_keys_folder_is_trusted_and_no_other() {
    let Some(mut w) = world("client_key_trust").await else { return };
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    let theirs = w.others().await;
    let bumps = cctui_server_sessions::routes::daemon::bumps::Bumps::default();
    let mut n = 0;
    let mut asks = |id: &str, cwd: &str, tool: &str| {
        n += 1;
        AdapterEvent::PermissionRequest {
            local_id: id.to_owned(),
            request_id: format!("r{n}"),
            tool: tool.to_owned(),
            input: json!({ "cwd": cwd }),
            options: Vec::new(),
        }
    };
    let trust = cctui_proto::adapter::WORKSPACE_TRUST_TOOL;
    let on = cctui_server_sessions::routes::daemon::events::prompts::on_permission_request;
    on(&w.state, &bumps, asks(&own, FOLDER, trust)).await;
    assert!(matches!(
        w.command().await,
        AdapterCommand::PermissionResponse { allow: true, ref local_id, .. } if *local_id == own
    ));
    let shown = |w: &World| {
        let store = w.state.permission_store.clone();
        async move { store.read().await.list_pending().len() }
    };
    assert_eq!(shown(&w).await, 0, "nobody is asked");

    let kids = format!("{FOLDER}/sub");
    let cases = [
        (&own, kids.as_str(), trust),
        (&own, "/home/alice", trust),
        (&own, "", trust),
        (&own, FOLDER, "Bash"),
        (&theirs, FOLDER, trust),
    ];
    for (i, (id, cwd, tool)) in cases.into_iter().enumerate() {
        on(&w.state, &bumps, asks(id, cwd, tool)).await;
        assert!(w.commands.try_recv().is_err(), "{cwd} {tool} is for a person");
        assert_eq!(shown(&w).await, i + 1, "{cwd} {tool}");
    }
    let mut covering = |covers: Value, root: Value| {
        let mut event = asks(&own, FOLDER, trust);
        if let AdapterEvent::PermissionRequest { input, .. } = &mut event {
            input["covers"] = covers;
            input["root"] = root;
        }
        event
    };
    for (covers, root) in [("folder", false), ("repository", true)] {
        on(&w.state, &bumps, covering(json!(covers), json!(root))).await;
        let answer = w.command().await;
        assert!(matches!(answer, AdapterCommand::PermissionResponse { allow: true, .. }));
    }
    for (covers, root) in [
        (json!("repository"), json!(false)),
        (json!("repository"), Value::Null),
        (json!("repository"), json!("true")),
        (json!("repository_and_home"), json!(true)),
        (json!("worktrees"), json!(true)),
        (json!("new"), json!(true)),
        (Value::Null, json!(true)),
    ] {
        on(&w.state, &bumps, covering(covers.clone(), root)).await;
        assert!(w.commands.try_recv().is_err(), "{covers} is more than the folder");
    }
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(key.id)
        .execute(&w.pool)
        .await
        .unwrap();
    on(&w.state, &bumps, asks(&own, FOLDER, trust)).await;
    assert!(w.commands.try_recv().is_err(), "a revoked key trusts nothing");
    w.gone().await;
}

#[tokio::test]
async fn the_tools_a_key_names_are_allowed_in_its_sessions_and_nowhere_else() {
    let Some(mut w) = world("client_key_tools").await else { return };
    let named = json!(["mcp__kestrel__turn", "mcp__notes__*"]);
    let binding = |profile: Uuid, machine: Uuid, tools: &Value| {
        json!({ "client": { "profile_id": profile, "machine_id": machine, "working_dir": FOLDER,
            "allowed_tools": tools } })
    };
    let profile = w.profile(json!({})).await;
    for no in [json!(["*"]), json!(["Bash"]), json!(["mcp__cctui__*"])] {
        let (code, res) = w.mint_as(&w.person, binding(profile, w.machine, &no)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{no}: {res}");
    }
    let (code, made) = w.mint_as(&w.person, binding(profile, w.machine, &named)).await;
    assert_eq!(code, StatusCode::OK, "{made}");
    let id: Uuid = made["id"].as_str().unwrap().parse().unwrap();
    let key = Minted { id, token: made["key"].as_str().unwrap().to_owned(), profile };

    let (_, listed) = w.call(&w.person, Method::GET, &w.keys(), None).await;
    let row = listed.as_array().unwrap().iter().find(|k| k["id"] == json!(id)).expect("listed");
    assert_eq!(row["client"]["allowed_tools"], named);

    let settings = |id: String, state: AppState| async move {
        cctui_server_accounts::routes::gateway::resolve_session_settings(&state, &id).await
    };
    let (session, _) = w.started(&key).await;
    let got = settings(session.clone(), w.state.clone()).await.expect("the tools");
    assert_eq!(got, json!({ "permissions": { "allow": named } }), "and nothing else");

    let plain = w.client().await;
    let (other, _) = w.started(&plain).await;
    assert_eq!(settings(other, w.state.clone()).await, None, "a key that names none");
    let mine = w.others().await;
    assert_eq!(settings(mine, w.state.clone()).await, None, "a person's session");

    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(key.id)
        .execute(&w.pool)
        .await
        .unwrap();
    assert_eq!(settings(session, w.state.clone()).await, None, "a revoked key allows nothing");
}

#[tokio::test]
async fn the_speech_routes_take_a_client_key() {
    let Some(w) = world("client_key_voice").await else { return };
    let key = w.client().await;
    let speak = json!({ "text": "hi", "format": "ogg" });
    let (code, res) = w.call(&key.token, Method::POST, "/api/v1/voice/speak", Some(speak)).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{res}");
    assert!(res["error"].as_str().unwrap().contains("\"format\""), "{res}");
    let form = reqwest::multipart::Form::new().text("language", "en");
    let res = w
        .http
        .post(format!("http://{}/api/v1/voice/transcribe", w.addr))
        .bearer_auth(&key.token)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let body: Value = res.json().await.unwrap();
    assert!(body["error"].as_str().unwrap().contains("`file`"), "the handler answered: {body}");
    w.gone().await;
}
