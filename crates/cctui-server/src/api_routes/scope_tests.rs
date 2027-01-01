use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use cctui_server_kernel::auth::{AuthContext, KeyKind, Scope};
use cctui_server_kernel::authz::Authz;
use cctui_server_kernel::authz::test_support::{call, route_app};
use tower::ServiceExt;
use uuid::Uuid;

use crate::state::AppState;

fn policy(method: &Method, path: &str) -> Authz {
    crate::build_api_routes()
        .into_parts()
        .2
        .into_iter()
        .find(|d| d.method == *method && d.path == path)
        .unwrap_or_else(|| panic!("{method} {path} is registered"))
        .authz
}

fn principal(user_id: Uuid, scopes: &[Scope]) -> AuthContext {
    AuthContext {
        user_id,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: scopes.iter().copied().collect(),
        expires_at: None,
    }
}

/// The real route table on a pool that fails every query: a `403` here was
/// decided before the database was asked.
fn real_router(ctx: AuthContext, kind: KeyKind) -> Router {
    let state = AppState::for_test(cctui_server_kernel::test_support::unreachable_pool());
    let cfg = state.auth_config.clone();
    crate::build_api_routes()
        .into_parts()
        .0
        .layer(middleware::from_fn(move |mut req: Request, next: Next| {
            let (ctx, kind, cfg) = (ctx.clone(), kind.clone(), cfg.clone());
            async move {
                req.extensions_mut().insert(ctx);
                req.extensions_mut().insert(kind);
                req.extensions_mut().insert(cfg);
                next.run(req).await
            }
        }))
        .with_state(state)
}

async fn status(app: &Router, method: &str, uri: &str) -> StatusCode {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn read_only_key_cannot_message_or_kill_a_session() {
    let app = real_router(principal(Uuid::new_v4(), &[Scope::Read]), KeyKind::Human);
    for (method, uri) in [
        ("POST", "/sessions/s-1/message"),
        ("POST", "/sessions/s-1/kill"),
        ("POST", "/sessions/s-1/auto-approve"),
        ("POST", "/sessions/s-1/interrupt"),
        ("POST", "/sessions/s-1/fork"),
        ("PUT", "/settings"),
        ("POST", "/settings/rescrub"),
        ("POST", "/sessions/archive"),
    ] {
        assert_eq!(status(&app, method, uri).await, StatusCode::FORBIDDEN, "{method} {uri}");
    }
}

/// Writing routes a key with only `read` may call, each with its reason. A new
/// writing route asks for a write scope or is named here.
const OPEN_TO_READERS: &[(&str, &str)] = &[
    ("PATCH /admin/users/{id}/tokens/{token_id}", "handler: a key holding the token's scopes"),
    ("POST /auth/device/{user_code}/decision", "the device gets at most the approver's scopes"),
    ("POST /deenroll", "handler: a machine key, for its own machine"),
    ("POST /hooks/{id}", "public: checked by its signature"),
    ("POST /machines/{machine_id}/codex-models/refresh", "reads the model lists afresh"),
    ("DELETE /me/key", "a key may always retire itself"),
    ("POST /notifications/read-all", "the reader's own bell"),
    ("POST /notifications/{id}/read", "the reader's own bell"),
    ("POST /otlp/v1/traces", "the browser's own traces"),
    ("POST /page-errors", "the browser's own errors, for the log"),
    ("POST /passkeys/register/finish", "handler: a key holding the whole ceiling"),
    ("POST /passkeys/register/start", "handler: a key holding the whole ceiling"),
    ("POST /passkeys/test/finish", "confirms the caller's own sign-in, with their passkey"),
    ("POST /passkeys/test/start", "changes nothing"),
    ("DELETE /passkeys/{id}", "handler: a key holding the whole ceiling"),
    ("PATCH /passkeys/{id}", "handler: a key holding the whole ceiling"),
    ("POST /sessions/register", "handler: a machine key, for its own machine"),
    ("POST /sessions/{id}/previews/{pid}/ticket", "opens a preview the reader may see"),
    ("POST /users/{id}/keys", "handler: at most the caller's scopes"),
    ("DELETE /users/{id}/keys/{kid}", "handler: itself, or a key holding its scopes"),
    ("POST /users/{id}/keys/revoke", "handler: itself, or a key holding its scopes"),
    ("POST /users/{id}/tokens", "handler: at most the caller's scopes"),
    ("POST /version/refresh", "asks for the newest release"),
    ("POST /voice/calls/end", "handler: the caller's own call, or write access to its session"),
    ("POST /voice/speak", "stores nothing"),
    ("POST /voice/transcribe", "stores nothing"),
];

#[tokio::test]
async fn a_read_only_key_is_refused_by_every_writing_route() {
    let app = real_router(principal(Uuid::new_v4(), &[Scope::Read]), KeyKind::Human);
    let mut open = Vec::new();
    for route in crate::build_api_routes().into_parts().2 {
        let named = format!("{} {}", route.method, route.path);
        if route.method == Method::GET || OPEN_TO_READERS.iter().any(|(name, _)| *name == named) {
            continue;
        }
        let uri: Vec<String> = route
            .path
            .split('/')
            .map(|part| if part.starts_with('{') { Uuid::nil().to_string() } else { part.into() })
            .collect();
        if status(&app, route.method.as_str(), &uri.join("/")).await != StatusCode::FORBIDDEN {
            open.push(named);
        }
    }
    assert!(open.is_empty(), "ask for a write scope, or name the reason: {open:?}");
}

/// A plugin's host token holds only `read` by design and writes to its backend.
#[tokio::test]
async fn a_plugin_token_still_writes_to_its_backend() {
    let kind = KeyKind::Plugin("demo".to_owned());
    let app = real_router(principal(Uuid::new_v4(), &[Scope::Read]), kind);
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        let answer = status(&app, method, "/plugins/demo/backend/v1/items").await;
        assert_eq!(answer, StatusCode::NOT_FOUND, "{method}: past the scope check, no such plugin");
    }
}

#[test]
fn routes_open_to_readers_exist() {
    let routes = crate::build_api_routes().into_parts().2;
    for (name, _) in OPEN_TO_READERS {
        assert!(routes.iter().any(|r| format!("{} {}", r.method, r.path) == *name), "{name}");
    }
}

#[tokio::test]
async fn a_key_that_may_spawn_passes_the_write_policies() {
    let app = real_router(principal(Uuid::new_v4(), &[Scope::Read, Scope::Spawn]), KeyKind::Human);
    let id = Uuid::nil();
    for (method, uri) in [("POST", "/labels".to_owned()), ("DELETE", format!("/profiles/{id}"))] {
        assert_ne!(status(&app, method, &uri).await, StatusCode::FORBIDDEN, "{method} {uri}");
    }
}

#[tokio::test]
async fn enroll_only_key_cannot_read_transcripts() {
    for scopes in [&[][..], &[Scope::Enroll]] {
        let app = real_router(principal(Uuid::new_v4(), scopes), KeyKind::Human);
        for uri in [
            "/sessions/s-1/conversation",
            "/sessions/s-1/search",
            "/sessions/s-1/events",
            "/sessions/s-1",
            "/sessions",
            "/sessions/search",
            "/settings",
        ] {
            assert_eq!(status(&app, "GET", uri).await, StatusCode::FORBIDDEN, "{scopes:?} {uri}");
        }
    }
}

#[tokio::test]
async fn spawn_key_can_drive_its_sessions() {
    let name = "spawn_key_can_drive_its_sessions";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let (owner, sid) = cctui_server_kernel::test_support::seed_session(&pool, name).await;
    let cfg = cctui_server_kernel::auth::AuthConfig::new(Vec::new(), pool.clone());
    let app = |path: &str, method: &Method, ctx: AuthContext| {
        route_app(path, policy(method, path), ctx, KeyKind::Human, cfg.clone())
    };
    for path in [
        "/sessions/{id}/message",
        "/sessions/{id}/kill",
        "/sessions/{id}/auto-approve",
        "/sessions/{id}/schedule-repeat",
    ] {
        let uri = path.replace("{id}", &sid);
        for scopes in [&[Scope::Read, Scope::Spawn][..], &[Scope::Read, Scope::Dispatch]] {
            let mine = app(path, &Method::POST, principal(owner, scopes));
            assert_eq!(call(mine, "POST", &uri).await, StatusCode::OK, "{scopes:?} {path}");
        }
        let theirs =
            app(path, &Method::POST, principal(Uuid::new_v4(), &[Scope::Read, Scope::Spawn]));
        assert_eq!(call(theirs, "POST", &uri).await, StatusCode::FORBIDDEN, "{path}");
        let read_only = app(path, &Method::POST, principal(owner, &[Scope::Read]));
        assert_eq!(call(read_only, "POST", &uri).await, StatusCode::FORBIDDEN, "{path}");
    }
    let path = "/sessions/{id}/conversation";
    let reader = app(path, &Method::GET, principal(owner, &[Scope::Read]));
    assert_eq!(call(reader, "GET", &path.replace("{id}", &sid)).await, StatusCode::OK);
}

/// A refused or failed dispatch, or a queued one, has no session row: whoever
/// dispatched it reads its result and nothing else, and nobody else learns of it.
#[tokio::test]
async fn a_dispatch_without_a_session_answers_only_whoever_dispatched_it() {
    let name = "a_dispatch_without_a_session_answers_only_whoever_dispatched_it";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let (other, taken) = cctui_server_kernel::test_support::seed_session(&pool, name).await;
    let (owner, _) = cctui_server_kernel::test_support::seed_session(&pool, name).await;
    let ownerless = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO sessions (id, machine_id, working_dir) VALUES ($1, 'm', '/w')")
        .bind(&ownerless)
        .execute(&pool)
        .await
        .unwrap();
    let failed = Uuid::new_v4().to_string();
    for sid in [&failed, &taken, &ownerless] {
        sqlx::query(
            "INSERT INTO dispatch_records (session_id, user_id, dispatcher_name, outcome) \
             VALUES ($1, $2, 'k8s', 'failed')",
        )
        .bind(sid)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    }
    let cfg = cctui_server_kernel::auth::AuthConfig::new(Vec::new(), pool.clone());
    let ask = async |path: &str, user: Uuid, sid: &str| {
        let ctx = principal(user, &[Scope::Read]);
        let app = route_app(path, policy(&Method::GET, path), ctx, KeyKind::Human, cfg.clone());
        call(app, "GET", &path.replace("{id}", sid)).await
    };
    let result = "/sessions/{id}/result";
    assert_eq!(ask(result, owner, &failed).await, StatusCode::OK);
    assert_eq!(ask(result, other, &failed).await, StatusCode::NOT_FOUND, "somebody else's");
    let unknown = Uuid::new_v4().to_string();
    assert_eq!(ask(result, owner, &unknown).await, StatusCode::NOT_FOUND);
    for path in ["/sessions/{id}", "/sessions/{id}/conversation", "/sessions/{id}/events"] {
        assert_eq!(ask(path, owner, &failed).await, StatusCode::NOT_FOUND, "{path}");
    }

    assert_eq!(ask(result, other, &taken).await, StatusCode::OK, "the session's owner");
    let stranger = ask(result, owner, &taken).await;
    assert_eq!(stranger, StatusCode::FORBIDDEN, "a session row decides over the dispatch record");
    assert_eq!(ask(result, owner, &ownerless).await, StatusCode::NOT_FOUND);
}

fn reaches(kind: &KeyKind, ctx: &AuthContext, routes: &[(Method, &str)]) {
    for (method, path) in routes {
        assert!(
            policy(method, path).permits_scopes(ctx, kind),
            "{kind:?} with {:?} must reach {method} {path}",
            ctx.scopes
        );
    }
}

fn refused(kind: &KeyKind, ctx: &AuthContext, routes: &[(Method, &str)]) {
    for (method, path) in routes {
        assert!(
            !policy(method, path).permits_scopes(ctx, kind),
            "{kind:?} with {:?} must not reach {method} {path}",
            ctx.scopes
        );
    }
}

const DAEMON_ROUTES: &[(Method, &str)] = &[
    (Method::GET, "/manifest/daemon"),
    (Method::GET, "/daemon/binary/{target}"),
    (Method::GET, "/machines/{machine_id}/status"),
    (Method::POST, "/sessions/register"),
    (Method::POST, "/deenroll"),
];

/// An owner from before `spawn` existed may hold only `{read, enroll}`.
#[test]
fn daemon_machine_key_reaches_its_routes() {
    let kind = KeyKind::Machine;
    for ceiling in [
        &[Scope::Read, Scope::Enroll][..],
        &[Scope::Read, Scope::Enroll, Scope::Spawn, Scope::Dispatch],
    ] {
        let mut ctx = principal(Uuid::new_v4(), ceiling);
        ctx.machine_id = Some(Uuid::new_v4());
        reaches(&kind, &ctx, DAEMON_ROUTES);
        refused(&kind, &ctx, &[(Method::GET, "/accounts"), (Method::GET, "/notifications")]);
    }
}

#[test]
fn dispatcher_key_reaches_its_routes() {
    let kind = KeyKind::Dispatcher;
    let ctx = principal(Uuid::new_v4(), &[Scope::Read, Scope::Spawn, Scope::Dispatch]);
    reaches(
        &kind,
        &ctx,
        &[
            (Method::POST, "/sessions/dispatch"),
            (Method::GET, "/sessions/dispatchers"),
            (Method::POST, "/inbox/events"),
        ],
    );
}

#[test]
fn worker_key_reaches_its_routes() {
    let kind = KeyKind::Worker;
    let mut ctx = principal(Uuid::new_v4(), &[Scope::Read]);
    ctx.machine_id = Some(Uuid::new_v4());
    reaches(
        &kind,
        &ctx,
        &[
            (Method::GET, "/sessions"),
            (Method::GET, "/manifest/daemon"),
            (Method::GET, "/daemon/binary/{target}"),
        ],
    );
    refused(
        &kind,
        &ctx,
        &[(Method::POST, "/sessions/{id}/message"), (Method::POST, "/sessions/{id}/kill")],
    );
}

#[test]
fn browser_session_reaches_the_web_ui_routes() {
    let kind = KeyKind::Human;
    let ctx =
        principal(Uuid::new_v4(), &[Scope::Read, Scope::Enroll, Scope::Spawn, Scope::Dispatch]);
    reaches(
        &kind,
        &ctx,
        &[
            (Method::GET, "/me"),
            (Method::GET, "/sessions"),
            (Method::GET, "/sessions/{id}/conversation"),
            (Method::POST, "/sessions/{id}/message"),
            (Method::POST, "/sessions/{id}/kill"),
            (Method::POST, "/sessions/{id}/auto-approve"),
            (Method::POST, "/sessions/{id}/seen"),
            (Method::POST, "/sessions/archive"),
            (Method::GET, "/settings"),
            (Method::PUT, "/settings"),
            (Method::GET, "/settings/history"),
            (Method::POST, "/settings/history/{id}/restore"),
            (Method::GET, "/accounts"),
            (Method::GET, "/notifications"),
            (Method::POST, "/sessions/spawn"),
            (Method::POST, "/enroll"),
        ],
    );
    assert!(cctui_server_kernel::auth::human_reader(&ctx, &kind), "the browser socket");
}

#[test]
fn plugin_token_reaches_its_backend() {
    let kind = KeyKind::Plugin("ghreview".to_owned());
    let ctx = principal(Uuid::new_v4(), &[Scope::Read]);
    for method in [Method::GET, Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
        reaches(&kind, &ctx, &[(method, "/plugins/{id}/backend/{*path}")]);
    }
}

#[test]
fn self_scoped_writes_declare_the_write_policy() {
    for (method, path) in [
        (Method::PUT, "/settings"),
        (Method::POST, "/settings/history/{id}/restore"),
        (Method::POST, "/settings/rescrub"),
        (Method::POST, "/settings/rescrub/cancel"),
        (Method::POST, "/sessions/archive"),
        (Method::POST, "/sessions/unarchive"),
        (Method::POST, "/sessions/pin"),
        (Method::POST, "/sessions/unpin"),
    ] {
        let authz = policy(&method, path);
        assert!(matches!(authz.object_policy(), Authz::Write), "{method} {path}: {authz:?}");
    }
}

#[tokio::test]
async fn only_a_person_speaks_to_a_session_or_changes_settings() {
    let id = Uuid::new_v4();
    let routes = [
        ("POST", format!("/sessions/{id}/message")),
        ("PUT", format!("/sessions/{id}/auto-followup")),
        ("PUT", format!("/sessions/{id}/lending/demo")),
        ("DELETE", format!("/sessions/{id}/lending/demo")),
        ("PATCH", format!("/sessions/{id}/messages/scheduled/{id}")),
        ("DELETE", format!("/sessions/{id}/messages/scheduled/{id}")),
        ("POST", format!("/sessions/{id}/messages/scheduled/{id}/send-now")),
        ("PUT", format!("/sessions/{id}/draft")),
        ("PUT", format!("/sessions/{id}/draft-attachments")),
        ("PUT", "/settings".to_owned()),
    ];
    let person = principal(id, &[Scope::Read, Scope::Spawn]);
    let machine = AuthContext { machine_id: Some(id), ..person.clone() };
    let refused = [
        (machine.clone(), KeyKind::Machine),
        // A person's key that is bound to a machine is that machine's.
        (machine, KeyKind::Human),
        (person.clone(), KeyKind::Dispatcher),
        (person.clone(), KeyKind::Worker),
        (person.clone(), KeyKind::Plugin("notes".into())),
    ];
    for (ctx, kind) in refused {
        let app = real_router(ctx, kind.clone());
        for (method, uri) in &routes {
            assert_eq!(status(&app, method, uri).await, StatusCode::FORBIDDEN, "{kind:?} {uri}");
        }
    }
    let app = real_router(person.clone(), KeyKind::Human);
    for (method, uri) in &routes {
        assert_ne!(status(&app, method, uri).await, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    let program = KeyKind::Client(cctui_server_kernel::auth::ClientGrant {
        key_id: id,
        label: None,
        profile_id: id,
        machine_id: id,
        working_dir: "/w".into(),
    });
    let app = real_router(person, program);
    for (n, (method, uri)) in routes.iter().enumerate() {
        let refused = status(&app, method, uri).await == StatusCode::FORBIDDEN;
        assert_eq!(refused, n > 0, "a program writes to its session and changes nothing: {uri}");
    }
}

/// A yes to a command or a folder is the person's. The handlers that refuse by themselves need a
/// database: `tests/notify/user_actions` and `child_answers_tests` cover them.
#[tokio::test]
async fn only_a_person_answers_what_a_session_asks() {
    let id = Uuid::new_v4();
    let person = principal(id, &[Scope::Read, Scope::Spawn, Scope::Dispatch]);
    let machine = AuthContext { machine_id: Some(id), ..person.clone() };
    for (ctx, kind) in [
        (machine, KeyKind::Machine),
        (person.clone(), KeyKind::Worker),
        (person.clone(), KeyKind::Dispatcher),
        (person, KeyKind::Plugin("notes".into())),
    ] {
        assert!(!cctui_server_kernel::auth::human_reader(&ctx, &kind), "{kind:?}: page socket");
        let app = real_router(ctx, kind.clone());
        let act = status(&app, "POST", &format!("/notifications/{id}/act")).await;
        assert_eq!(act, StatusCode::FORBIDDEN, "{kind:?}");
    }
}
