use std::path::{Path, PathBuf};

const KERNEL: &str = "cctui-server-kernel";
const KEY_AUTHORITY: &str = "cctui-server-kernel/src/key_authority.rs";

/// Grants no caller's credential bounds: each is minted only where its policy lives.
const SERVER_ISSUED: [(&str, &[&str]); 7] = [
    ("bootstrap_admin", &["cctui-server-kernel/src/auth.rs"]),
    ("primary", &["cctui-server-accounts/src/identity/admin.rs"]),
    ("browser_login", &["cctui-server-accounts/src/routes/auth.rs"]),
    ("device_login", &["cctui-server-accounts/src/routes/device_auth.rs"]),
    ("machine_rotation", &["cctui-server-accounts/src/identity/admin.rs"]),
    ("plugin_host", &["cctui-server-extras/src/plugin_host_token.rs"]),
    ("ephemeral_dispatch", &["cctui-server-dispatch/src/dispatch.rs"]),
];
/// Bounded by the issuing credential; any route may call these.
const DELEGATED: [&str; 3] = ["delegated", "machine_enrollment", "dispatcher_enrollment"];
const TEST_ONLY: [&str; 1] = ["fixture"];

/// Credential writes the kernel does not make itself, each with why it stays
/// where it is: `(file, rule, normalised statement, reason)`.
const ALLOWED: &[(&str, &str, &str, &str)] = &[
    (
        "cctui-server-accounts/src/identity/admin.rs",
        "users credential",
        "update users set revoked_at = now() where id = $1 and revoked_at is null",
        "revoke_user ends a whole account; it only ever stops authentication",
    ),
    (
        "cctui-server-accounts/src/identity/admin.rs",
        "machines credential",
        "update machines set deleted_at = now() where id = $1 and revoked_at is not null and deleted_at is null",
        "delete_machine hides a machine that is already revoked",
    ),
    (
        "cctui-server-accounts/src/identity/admin.rs",
        "machines credential",
        "update machines set revoked_at = now() where id = $1",
        "revoke_machine marks the row revoked inside the lock_machine transaction, beside revoke_machine_keys and retire_hash",
    ),
    (
        "cctui-server-accounts/src/identity/admin.rs",
        "users credential",
        "update users set name = coalesce($1, name), can_dispatch = coalesce($2, can_dispatch), disabled_at = case when $3::bool is null then disabled_at when $3 then coalesce(disabled_at, now()) else null end where id = $4",
        "update_user sets disabled_at; re-enabling needs a provisioning sign-in checked in the same transaction",
    ),
    (
        "cctui-server-accounts/src/relying_party.rs",
        "auth_keys write",
        "update auth_keys set revoked_at = now() where user_id = $1 and kind = $2 and revoked_at is null and (passkey_id = $3 or passkey_id is null) returning key_hash",
        "removing a passkey revokes the sessions it opened",
    ),
    (
        "cctui-server-accounts/src/routes/passkeys.rs",
        "auth_keys write",
        "update auth_keys set signed_in_at = $2 where id = $1",
        "an interactive browser sign-in stamps signed_in_at without changing credential columns",
    ),
    (
        "cctui-server-accounts/src/routes/auth.rs",
        "auth_keys write",
        "delete from auth_keys where kind = $1 and expires_at < now() - interval '7 days'",
        "browser session keys are deleted a week past expiry and have no legacy rows",
    ),
    (
        "cctui-server-accounts/src/routes/auth.rs",
        "auth_keys write",
        "update auth_keys set revoked_at = coalesce(revoked_at, now()) where key_hash = $1 and kind in ($2, $3) returning kind",
        "logout revokes the passkey or Cloudflare Access session it presents",
    ),
    (
        "cctui-server-dispatch/src/targets/enrollment.rs",
        "machines credential",
        "insert into machines (id, user_id, name, key_hash, kind, key_preview) values ($1, $2, $3, $4, $5, $6)",
        "the machine row carries the hash its auth_keys row authenticates, inserted in the enroll transaction after enrollment_grant",
    ),
    (
        "cctui-server-dispatch/src/targets/enrollment.rs",
        "machines credential",
        "update machines set revoked_at = coalesce(revoked_at, now()), deleted_at = now() where id = $1 and deleted_at is null",
        "deenroll retires the machine's own row inside the lock_machine transaction, beside revoke_machine_keys",
    ),
    (
        "cctui-server-dispatch/src/targets/dispatcher.rs",
        "dispatchers credential",
        "insert into dispatchers (id, user_id, name, kind, key_hash, key_preview, default_account_id, default_account_provider, default_pool_id) values ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        "the dispatcher row carries the hash live_dispatcher authenticates, inserted in the enroll transaction after enrollment_grant",
    ),
    (
        "cctui-server-dispatch/src/targets/dispatcher_management.rs",
        "dispatchers credential",
        "update dispatchers set revoked_at = coalesce(revoked_at, now()), deleted_at = now() where id = $1 and deleted_at is null",
        "delete_dispatcher retires the row after the locked may_manage check, beside revoke_dispatcher_keys",
    ),
    (
        "cctui-server-dispatch/src/targets/dispatcher_management.rs",
        "dispatchers credential",
        "insert into dispatchers (user_id, name, kind, revoked_at, deleted_at) select user_id, name, kind, now(), now() from dispatchers where id = $1",
        "a rename leaves the old name on record as a deleted dispatcher without a key, so it cannot authenticate",
    ),
    (
        "cctui-server-dispatch/src/worker_retirement.rs",
        "auth_keys write",
        "with retired as ( update machines set revoked_at = coalesce(revoked_at, now()), deleted_at = now() where kind = 'ephemeral' and deleted_at is null and last_seen_at < $1 returning id ), revoked as ( update auth_keys set revoked_at = coalesce(revoked_at, now()) where machine_id in (select id from retired) returning id ) select id from retired",
        "the idle-worker sweep retires ephemeral machines and their keys together",
    ),
    (
        "cctui-server-dispatch/src/worker_retirement.rs",
        "machines credential",
        "with retired as ( update machines set revoked_at = coalesce(revoked_at, now()), deleted_at = now() where kind = 'ephemeral' and deleted_at is null and last_seen_at < $1 returning id ), revoked as ( update auth_keys set revoked_at = coalesce(revoked_at, now()) where machine_id in (select id from retired) returning id ) select id from retired",
        "the idle-worker sweep retires ephemeral machines and their keys together",
    ),
    (
        "cctui-server-dispatch/src/worker_retirement.rs",
        "auth_keys write",
        "update auth_keys set revoked_at = now() where kind = 'ephemeral' and revoked_at is null and session_id in (select id from sessions where status = 'archived')",
        "archiving a session revokes its worker keys",
    ),
    (
        "cctui-server-dispatch/src/worker_retirement.rs",
        "auth_keys write",
        "delete from auth_keys where kind = 'ephemeral' and expires_at is not null and expires_at < now()",
        "the sweep deletes worker keys already expired; worker keys have no legacy rows",
    ),
    (
        "cctui-server-dispatch/src/dispatch.rs",
        "machines credential",
        "insert into machines (id, user_id, name, key_hash, kind) values ($1, $2, 'dispatch', 'retired:' || $1::text, 'dispatch') on conflict (user_id) where kind = 'dispatch' and deleted_at is null do update set dispatch_key = null, key_hash = 'retired:' || machines.id::text returning id",
        "the per-user dispatch machine row only ever holds an unusable 'retired:' hash",
    ),
    (
        "cctui-server-extras/src/plugin_host_token.rs",
        "user_tokens write",
        "delete from user_tokens where user_id = $1 and label = $2 returning token_hash",
        "revoking one user's host token for a plugin drops its listing rows; their keys are deleted next",
    ),
    (
        "cctui-server-extras/src/plugin_host_token.rs",
        "auth_keys write",
        "delete from auth_keys where key_hash = any($1)",
        "the keys of host tokens whose listing rows were just dropped",
    ),
    (
        "cctui-server-extras/src/plugin_host_token.rs",
        "user_tokens write",
        "delete from user_tokens where label = $1 returning token_hash",
        "disabling a plugin drops every user's host token",
    ),
    (
        "cctui-server-extras/src/plugin_host_token.rs",
        "user_tokens write",
        "delete from user_tokens where token_hash = $1",
        "a host token minted for a user whose plugin turned out disabled is dropped again",
    ),
    (
        "cctui-server-accounts/src/gateway/failover.rs",
        "session_tokens write",
        "update session_tokens set account_id = $3 where session_id = $1 and revoked_at is null and account_id = $2",
        "failover moves a session's provider token to the account it fails over to",
    ),
    (
        "cctui-server-accounts/src/gateway/mint.rs",
        "session_tokens write",
        "update session_tokens set revoked_at = now() where session_id = $1 and account_id = $2 and revoked_at is null",
        "a session's provider tokens for an account are revoked when that account is dropped from it",
    ),
    (
        "cctui-server-accounts/src/gateway/mint.rs",
        "session_tokens write",
        "insert into session_tokens (token_hash, session_id, account_id, encrypted_token, expires_at, user_id, pool_id) values ($1, $2, $3, $4, $5, $6, (select st.pool_id from session_tokens st join account_providers oa on oa.id = st.account_id where st.session_id = $2 and oa.family = $7 order by st.created_at desc limit 1))",
        "minting a session's provider token: the gateway credential, not a cctui login",
    ),
    (
        "cctui-server-accounts/src/gateway/mint.rs",
        "session_tokens write",
        "update session_tokens as st set account_id = $2, revoked_at = null, expires_at = $4, user_id = coalesce($5::uuid, st.user_id) from account_providers as oa where st.session_id = $1 and st.revoked_at is null and st.account_id = oa.id and oa.family = $3",
        "a stable family token is repointed to the account it now serves",
    ),
    (
        "cctui-server-accounts/src/gateway/mint.rs",
        "session_tokens write",
        "update session_tokens st set revoked_at = now() where st.revoked_at is null and st.user_id = $2 and st.account_id in (select id from account_providers where account_id = $1)",
        "revoking a share revokes the grantee's provider tokens for that account",
    ),
    (
        "cctui-server-accounts/src/relying_party.rs",
        "webauthn_credentials write",
        "insert into webauthn_credentials (user_id, credential_id, passkey, label) values ($1, $2, $3, $4) returning id",
        "registering a passkey stores its credential",
    ),
    (
        "cctui-server-accounts/src/relying_party.rs",
        "webauthn_credentials write",
        "update webauthn_credentials set passkey = $1 where id = $2",
        "a passkey's signature counter and state are updated after a sign-in",
    ),
    (
        "cctui-server-accounts/src/relying_party.rs",
        "webauthn_credentials write",
        "delete from webauthn_credentials where id = $1",
        "removing a passkey deletes its credential",
    ),
    (
        "cctui-server-accounts/src/account_resolve.rs",
        "session_tokens write",
        "update session_tokens set pool_id = $2 where session_id = $1 and revoked_at is null",
        "the pool a session resolved through is stamped on its provider token",
    ),
    (
        "cctui-server-accounts/src/routes/gateway/fork.rs",
        "session_tokens write",
        "update session_tokens set pool_id = $3 where session_id = $1 and account_id = $2 and revoked_at is null",
        "a forked session's provider token records its pool",
    ),
    (
        "cctui-server-accounts/src/routes/device_auth.rs",
        "device_auth_requests write",
        "insert into device_auth_requests (device_code_hash, user_code, client_name, expires_at, client_ip, user_agent) values ($1, $2, $3, $4, $5, $6) on conflict (user_code) do nothing",
        "a device login request is opened",
    ),
    (
        "cctui-server-accounts/src/routes/device_auth.rs",
        "device_auth_requests write",
        "update device_auth_requests set last_polled_at = now() where id = $1",
        "a device poll is stamped for the rate limit",
    ),
    (
        "cctui-server-accounts/src/routes/device_auth.rs",
        "device_auth_requests write",
        "update device_auth_requests set expires_at = now() where id = $1",
        "a device request whose approver lapsed is expired",
    ),
    (
        "cctui-server-accounts/src/routes/device_auth.rs",
        "device_auth_requests write",
        "update device_auth_requests set claimed_at = now() where id = $1 and claimed_at is null and approved_at is not null and expires_at > now() returning id",
        "the one-time claim of an approved device request",
    ),
    (
        "cctui-server-accounts/src/routes/device_auth.rs",
        "device_auth_requests write",
        "update device_auth_requests set approved_at = now(), approved_by = $2, approver_key_id = $3, approved_scopes = $4 where user_code = $1 and approved_at is null and denied_at is null and claimed_at is null and expires_at > now()",
        "the approver's decision records its key and scopes for the claim-time re-check",
    ),
    (
        "cctui-server-accounts/src/routes/device_auth.rs",
        "device_auth_requests write",
        "update device_auth_requests set denied_at = now() where user_code = $1 and approved_at is null and denied_at is null and expires_at > now()",
        "a denied device request",
    ),
    (
        "cctui-server-accounts/src/routes/device_auth.rs",
        "device_auth_requests write",
        "delete from device_auth_requests where expires_at < now() - interval '5 minutes'",
        "the sweep drops device requests five minutes past expiry",
    ),
    (
        "cctui-server-accounts/src/routes/passkeys.rs",
        "webauthn_credentials write",
        "update webauthn_credentials set discoverable = $2 where id = $1 returning created_at",
        "a registered passkey records whether it is discoverable",
    ),
    (
        "cctui-server-accounts/src/routes/passkeys.rs",
        "webauthn_credentials write",
        "update webauthn_credentials set label = $1 where id = $2 and user_id = $3",
        "a passkey is renamed",
    ),
    (
        "cctui-server-accounts/src/routes/passkeys.rs",
        "webauthn_credentials write",
        "update webauthn_credentials c set last_used_at = now() from users u where c.id = $1 and u.id = c.user_id and u.revoked_at is null and u.disabled_at is null returning c.label",
        "a passkey sign-in stamps last_used_at",
    ),
    (
        "cctui-server-sessions/src/routes/sessions.rs",
        "session_tokens write",
        "update session_tokens set account_id = $3, user_id = $4 where session_id = $1 and revoked_at is null and account_id = $2",
        "switching a session's account moves its provider token",
    ),
];

fn crates_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn is_test_path(path: &Path) -> bool {
    let path = path.strip_prefix(crates_dir()).unwrap_or(path);
    path.components().any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "benches")))
        || path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            n.ends_with("tests.rs") || n.ends_with("_test.rs") || n == "test_support.rs"
        })
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "target") {
                continue;
            }
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Blanks every `#[cfg(test)]` item, keeping line numbers.
fn production_lines(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut skipping = false;
    let mut opened = false;
    let mut depth = 0usize;
    for line in source.lines() {
        if !skipping && line.trim() == "#[cfg(test)]" {
            skipping = true;
            opened = false;
            depth = 0;
            out.push(String::new());
            continue;
        }
        if !skipping {
            out.push(line.to_owned());
            continue;
        }
        out.push(String::new());
        if !opened && line.trim_start().starts_with("#[") {
            continue;
        }
        for c in line.chars() {
            match c {
                '{' => {
                    opened = true;
                    depth += 1;
                }
                '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        if (opened && depth == 0) || (!opened && line.trim_end().ends_with(';')) {
            skipping = false;
        }
    }
    out
}

/// A string literal: the line it starts on, the char range it spans (quotes
/// included) and its unescaped, whitespace-collapsed, lowercased text.
struct Literal {
    line: usize,
    start: usize,
    end: usize,
    text: String,
}

fn literal_spans(source: &str) -> Vec<Literal> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line) = (0, 1);
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c == '/' && at(i + 1) == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == '*' {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && at(i + 1) == '/') {
                line += usize::from(chars[i] == '\n');
                i += 1;
            }
            i += 2;
        } else if c == '\'' {
            i += if at(i + 1) == '\\' {
                chars[i + 2..].iter().position(|&c| c == '\'').map_or(1, |p| p + 3)
            } else if at(i + 2) == '\'' {
                3
            } else {
                1
            };
        } else if c == 'r'
            && (at(i + 1) == '"' || at(i + 1) == '#')
            && !ident(at(i.wrapping_sub(1)))
        {
            let hashes = chars[i + 1..].iter().take_while(|&&c| c == '#').count();
            if at(i + 1 + hashes) != '"' {
                i += 1;
                continue;
            }
            let (start, from) = (line, i);
            let mut text = String::new();
            i += hashes + 2;
            while i < chars.len()
                && !(chars[i] == '"'
                    && chars[i + 1..].iter().take(hashes).all(|&c| c == '#')
                    && chars.len() > i + hashes)
            {
                line += usize::from(chars[i] == '\n');
                text.push(chars[i]);
                i += 1;
            }
            i += hashes + 1;
            out.push(Literal { line: start, start: from, end: i, text: collapse(&text) });
        } else if c == '"' {
            let (start, from) = (line, i);
            let mut text = String::new();
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    if at(i + 1) == '\n' {
                        line += 1;
                        text.push(' ');
                    } else {
                        text.push(at(i + 1));
                    }
                    i += 2;
                    continue;
                }
                line += usize::from(chars[i] == '\n');
                text.push(chars[i]);
                i += 1;
            }
            i += 1;
            out.push(Literal { line: start, start: from, end: i, text: collapse(&text) });
        } else {
            i += 1;
        }
    }
    out
}

const fn ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Each SQL statement in `source` with the line it starts on: literals are
/// joined when only whitespace, commas or `name!()` calls separate them, as
/// `concat!` pieces are; quotes and the `public.` prefix are dropped.
fn statements(source: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = source.chars().collect();
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut last_end: Option<usize> = None;
    for literal in literal_spans(source) {
        let joined = last_end.is_some_and(|end| only_glue(&chars[end..literal.start]));
        let text = literal.text.replace('"', "").replace("public.", "");
        match out.last_mut() {
            Some((_, sql)) if joined => {
                sql.push(' ');
                sql.push_str(&text);
            }
            _ => out.push((literal.line, text)),
        }
        last_end = Some(literal.end);
    }
    out.into_iter().map(|(line, sql)| (line, collapse(&sql))).collect()
}

/// Whether `gap` holds nothing but whitespace, commas and `path::name!()` calls.
fn only_glue(gap: &[char]) -> bool {
    let mut rest: String = gap.iter().filter(|c| !c.is_whitespace() && **c != ',').collect();
    while let Some(at) = rest.find("!()") {
        let head = rest[..at].trim_end_matches(|c: char| ident(c) || c == ':');
        rest = format!("{head}{}", &rest[at + 3..]);
    }
    rest.is_empty()
}

/// What follows each `<verb> <table>` in `sql`, where the table name ends there.
fn after<'a>(sql: &'a str, verb: &str, table: &str) -> Vec<&'a str> {
    let head = format!("{verb} {table}");
    sql.match_indices(&head)
        .filter(|(at, _)| *at == 0 || !ident(sql[..*at].chars().next_back().unwrap_or(' ')))
        .map(|(at, _)| &sql[at + head.len()..])
        .filter(|rest| rest.is_empty() || rest.starts_with([' ', '(']))
        .collect()
}

const VERBS: [&str; 4] = ["insert into", "update", "delete from", "merge into"];

/// Whether `sql` inserts, updates, deletes or merges rows of `table`.
fn any_write(sql: &str, table: &str) -> bool {
    VERBS.iter().any(|verb| !after(sql, verb, table).is_empty())
}

/// Whether `sql` sets any of `columns` on `table` by INSERT or UPDATE, or merges into it.
fn writes(sql: &str, table: &str, columns: &[&str]) -> bool {
    let inserted = after(sql, "insert into", table)
        .into_iter()
        .any(|rest| columns.iter().any(|c| rest.split(')').next().unwrap_or("").contains(c)));
    let updated = after(sql, "update", table)
        .into_iter()
        .any(|rest| columns.iter().any(|c| rest.split(" where ").next().unwrap_or("").contains(c)));
    inserted || updated || !after(sql, "merge into", table).is_empty()
}

/// The columns that make a `users`, `machines` or `dispatchers` row authenticate.
const LIVENESS: [&str; 4] = ["key_hash", "revoked_at", "disabled_at", "deleted_at"];

type Rule = (&'static str, fn(&str) -> bool);

const RULES: [Rule; 10] = [
    ("auth_keys write", |sql| any_write(sql, "auth_keys")),
    ("key_acls write", |sql| any_write(sql, "key_acls")),
    ("user_acls write", |sql| any_write(sql, "user_acls")),
    ("user_tokens write", |sql| any_write(sql, "user_tokens")),
    ("users credential", |sql| writes(sql, "users", &LIVENESS)),
    ("machines credential", |sql| writes(sql, "machines", &LIVENESS)),
    ("dispatchers credential", |sql| writes(sql, "dispatchers", &LIVENESS)),
    ("session_tokens write", |sql| any_write(sql, "session_tokens")),
    ("webauthn_credentials write", |sql| any_write(sql, "webauthn_credentials")),
    ("device_auth_requests write", |sql| any_write(sql, "device_auth_requests")),
];

/// `(line, rule, statement)` for each credential write in `source`'s production code.
fn offenders_in(source: &str) -> Vec<(usize, &'static str, String)> {
    let production = production_lines(source);
    let mut found: Vec<(usize, &'static str, String)> = statements(&production.join("\n"))
        .into_iter()
        .flat_map(|(line, sql)| {
            RULES
                .iter()
                .filter(|(_, hit)| hit(&sql))
                .map(|(rule, _)| (line, *rule, sql.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    for (i, line) in production.iter().enumerate() {
        let flat = collapse(line);
        if flat.contains("grant::fixture(") || flat.contains("lockedcaller::fixture(") {
            found.push((i + 1, "test-only constructor", line.trim().to_owned()));
        }
    }
    found.sort_by_key(|(line, _, _)| *line);
    found
}

/// Whether `ALLOWED` lets `rel` make this write: same file, rule and statement.
fn allowed(rel: &str, rule: &str, sql: &str) -> Option<usize> {
    ALLOWED.iter().position(|(f, r, statement, _)| *f == rel && *r == rule && *statement == sql)
}

#[test]
fn only_the_kernel_writes_credentials() {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && path.file_name().is_some_and(|n| n != KERNEL) {
            rust_sources(&path.join("src"), &mut files);
        }
    }
    assert!(files.len() > 100, "the scan found only {} files", files.len());
    let mut offenders = Vec::new();
    let mut used = vec![false; ALLOWED.len()];
    for file in files.iter().filter(|f| !is_test_path(f)) {
        let source = std::fs::read_to_string(file).unwrap();
        let rel = relative(file);
        for (line, rule, text) in offenders_in(&source) {
            match allowed(&rel, rule, &text) {
                Some(i) => used[i] = true,
                None => offenders.push(format!("{rel}:{line}: [{rule}] {text}")),
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "credentials are written only by the kernel, or by an ALLOWED entry saying why:\n{}",
        offenders.join("\n")
    );
    let stale: Vec<String> = ALLOWED
        .iter()
        .zip(used)
        .filter(|(_, used)| !used)
        .map(|((file, rule, statement, _), _)| format!("{file} [{rule}] {statement}"))
        .collect();
    assert!(stale.is_empty(), "ALLOWED entries that no longer match:\n{}", stale.join("\n"));
}

#[test]
fn the_scan_reads_whole_literals_and_skips_test_items() {
    let kernel = crates_dir().join(KERNEL).join("src").join("auth.rs");
    let source = std::fs::read_to_string(kernel).unwrap();
    assert!(!offenders_in(&source).is_empty(), "the pattern matches register_key's insert");

    let sample = "fn a() {\n    q(\"INSERT INTO  auth_keys (x)\");\n}\n\
                  #[cfg(test)]\nmod tests {\n    fn b() { q(\"INSERT INTO key_acls\"); }\n}\n\
                  #[cfg(test)]\nuse x::y;\n\
                  fn c() { q(\"insert into key_acls\"); }\n\
                  fn d() { q(\"UPDATE auth_keys k SET expires_at = now()\"); }\n\
                  fn e() { q(\"UPDATE auth_keys SET revoked_at = now() WHERE expires_at < now()\"); }\n\
                  fn f() { Grant::fixture([], None); }\n\
                  fn g() { q(\"INSERT INTO \\\n               auth_keys (x)\"); }\n\
                  fn h() { q(\"UPDATE auth_keys \\\n         SET key_hash = $1\"); }\n\
                  fn i() { q(\"INSERT INTO user_tokens (a) VALUES ($1)\"); }\n\
                  fn j() { q(\"UPDATE users SET key_hash = $1 WHERE id = $2\"); }\n\
                  fn k() { q(\"INSERT INTO machines (id, key_hash) VALUES ($1, $2)\"); }\n\
                  fn l() { q(r#\"UPDATE dispatchers SET\n  key_hash = $1\"#); }\n\
                  fn m() { q(\"UPDATE users SET name = $1 WHERE key_hash = $2\"); }\n\
                  // q(\"INSERT INTO auth_keys\")\n\
                  fn n() { q(\"SELECT 1 FROM user_tokens_archive\"); let c = '\"'; }\n";
    let found: Vec<(usize, &str)> =
        offenders_in(sample).into_iter().map(|(line, rule, _)| (line, rule)).collect();
    assert_eq!(
        found,
        [
            (2, "auth_keys write"),
            (10, "key_acls write"),
            (11, "auth_keys write"),
            (12, "auth_keys write"),
            (13, "test-only constructor"),
            (14, "auth_keys write"),
            (16, "auth_keys write"),
            (18, "user_tokens write"),
            (19, "users credential"),
            (20, "machines credential"),
            (21, "dispatchers credential"),
        ]
    );
}

fn relative(path: &Path) -> String {
    let path = path.strip_prefix(crates_dir()).unwrap_or(path);
    path.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// Each `Grant` constructor: its name and its whole text, signature and body.
fn grant_constructors(source: &str) -> Vec<(String, String)> {
    let start = source.find("impl Grant {").expect("impl Grant");
    let block = &source[start..];
    let block = &block[..block.find("\n}\n").expect("end of impl Grant")];
    let mut fns: Vec<(String, String)> = Vec::new();
    for line in block.lines().skip(1) {
        let head = line.strip_prefix("    ").filter(|l| !l.starts_with(' '));
        let name = head.and_then(|l| {
            let rest = l.trim_start_matches("pub(crate) ").trim_start_matches("pub ");
            let rest = rest.trim_start_matches("const ");
            rest.strip_prefix("fn ").map(|r| r[..r.find(['(', '<']).unwrap_or(r.len())].to_owned())
        });
        if let Some(name) = name {
            fns.push((name, String::new()));
        }
        if let Some((_, text)) = fns.last_mut() {
            text.push_str(line);
            text.push('\n');
        }
    }
    fns.retain(|(_, text)| {
        let signature = &text[..text.find('{').unwrap_or(text.len())];
        signature.contains("-> Self") || signature.contains("-> Option<Self>")
    });
    fns
}

fn call_sites(source: &str, name: &str) -> usize {
    let call = format!("Grant::{name}(");
    production_lines(source).iter().filter(|l| l.contains(&call)).count()
}

#[test]
fn every_grant_constructor_is_classified_and_enrollment_is_delegated() {
    let source = std::fs::read_to_string(crates_dir().join(KEY_AUTHORITY)).unwrap();
    let constructors = grant_constructors(&source);
    assert!(constructors.len() >= SERVER_ISSUED.len(), "found {constructors:?}");
    let server: Vec<&str> = SERVER_ISSUED.iter().map(|(name, _)| *name).collect();
    for (name, text) in &constructors {
        let classes = [&server[..], &DELEGATED[..], &TEST_ONLY[..]];
        assert_eq!(
            classes.iter().filter(|c| c.contains(&name.as_str())).count(),
            1,
            "Grant::{name} must be listed once: SERVER_ISSUED (with the files allowed to call \
             it), DELEGATED or TEST_ONLY"
        );
        if DELEGATED.contains(&name.as_str()) && name != "delegated" {
            assert!(text.contains("Self::delegated("), "Grant::{name} must build on delegated");
        }
    }
    for name in server.iter().chain(&DELEGATED).chain(&TEST_ONLY) {
        assert!(constructors.iter().any(|(n, _)| n == name), "Grant::{name} no longer exists");
    }
}

#[test]
fn server_issued_grants_are_minted_only_where_allowed() {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_sources(&path.join("src"), &mut files);
        }
    }
    let mut stray = Vec::new();
    let mut seen: Vec<(&str, String)> = Vec::new();
    for file in files.iter().filter(|f| !is_test_path(f)) {
        let source = std::fs::read_to_string(file).unwrap();
        let rel = relative(file);
        for (name, allowed) in SERVER_ISSUED {
            if call_sites(&source, name) == 0 {
                continue;
            }
            if allowed.contains(&rel.as_str()) {
                seen.push((name, rel.clone()));
            } else {
                stray.push(format!("Grant::{name} in {rel}"));
            }
        }
    }
    assert!(
        stray.is_empty(),
        "server-issued grants outside their allowlist:\n{}",
        stray.join("\n")
    );
    for (name, allowed) in SERVER_ISSUED {
        for file in allowed {
            assert!(
                seen.iter().any(|(n, f)| *n == name && f == file),
                "{file} no longer calls Grant::{name}: drop it from the allowlist"
            );
        }
    }
}

#[test]
fn the_constructor_scan_reads_signatures_and_skips_test_items() {
    let sample = "impl Grant {\n    pub fn a(x: u8) -> Self {\n        Self::delegated(x)\n    }\n\n    \
                  pub const fn b(\n        y: u8,\n    ) -> Option<Self> {\n        None\n    }\n\n    \
                  pub fn scopes(&self) -> &Set {\n        &self.s\n    }\n}\n";
    let found = grant_constructors(sample);
    let names: Vec<&str> = found.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
    assert!(found[0].1.contains("Self::delegated("));

    let calls = "fn f() { Grant::primary(c); }\n#[cfg(test)]\nmod t {\n    fn g() { Grant::primary(c); }\n}\n";
    assert_eq!(call_sites(calls, "primary"), 1);
}

fn rules_hit(sql: &str) -> Vec<&'static str> {
    statements(sql)
        .iter()
        .flat_map(|(_, sql)| RULES.iter().filter(|(_, hit)| hit(sql)).map(|(rule, _)| *rule))
        .collect()
}

#[test]
fn the_scan_sees_every_credential_write() {
    let caught = [
        (r#"q("UPDATE public.auth_keys SET kind = 'passkey' WHERE id = $1")"#, "auth_keys write"),
        (r#"q("UPDATE \"auth_keys\" SET passkey_id = $1")"#, "auth_keys write"),
        (r#"q("update auth_keys set revoked_at = NULL where id = $1")"#, "auth_keys write"),
        (
            r#"q("UPDATE auth_keys SET issuer_key_id = $2, worker_dispatcher_id = $3")"#,
            "auth_keys write",
        ),
        (r#"q("DELETE FROM auth_keys WHERE id = $1")"#, "auth_keys write"),
        (
            r#"q("MERGE INTO auth_keys k USING x ON true WHEN MATCHED THEN DELETE")"#,
            "auth_keys write",
        ),
        (r#"q(concat!("UPDATE auth_keys ", "SET user_id = $1"))"#, "auth_keys write"),
        (
            r#"q(concat!("UPDATE ", crate::live_key_sql!(), "auth_keys SET machine_id = $1"))"#,
            "auth_keys write",
        ),
        (r#"q("UPDATE key_acls SET scope = 'admin'")"#, "key_acls write"),
        (
            r#"q("INSERT INTO public.user_acls (user_id, scope) VALUES ($1, 'admin')")"#,
            "user_acls write",
        ),
        (r#"q("DELETE FROM user_acls WHERE user_id = $1")"#, "user_acls write"),
        (r#"q("UPDATE user_tokens SET label = 'plugin:x'")"#, "user_tokens write"),
        (
            r#"q("UPDATE user_tokens SET expires_at = NULL, revoked_at = NULL")"#,
            "user_tokens write",
        ),
        (r#"q("UPDATE users SET disabled_at = NULL WHERE id = $1")"#, "users credential"),
        (r#"q("UPDATE machines SET revoked_at = NULL")"#, "machines credential"),
        (r#"q("UPDATE dispatchers SET deleted_at = NULL")"#, "dispatchers credential"),
        (
            r#"q("MERGE INTO users u USING x ON true WHEN MATCHED THEN UPDATE SET name = x")"#,
            "users credential",
        ),
    ];
    let caught = caught.into_iter().chain([
        (r#"q("UPDATE session_tokens SET revoked_at = NULL")"#, "session_tokens write"),
        (
            r#"q("INSERT INTO public.webauthn_credentials (user_id) VALUES ($1)")"#,
            "webauthn_credentials write",
        ),
        (
            r#"q("UPDATE device_auth_requests SET approved_at = now()")"#,
            "device_auth_requests write",
        ),
    ]);
    for (source, rule) in caught {
        assert_eq!(rules_hit(source), [rule], "{source}");
    }
    let clean = [
        r#"q("UPDATE users SET name = $1 WHERE key_hash = $2")"#,
        r#"q("UPDATE machines SET display_name = $1, hue = $2 WHERE id = $3")"#,
        r#"q("SELECT revoked_at FROM auth_keys WHERE id = $1 FOR UPDATE")"#,
        r#"q("UPDATE user_tokens_archive SET label = $1")"#,
        r#"q("DELETE FROM users WHERE id = $1")"#,
        r#"q("UPDATE users SET name = $1"); r("key_hash = $2")"#,
    ];
    for source in clean {
        assert!(rules_hit(source).is_empty(), "{source}: {:?}", rules_hit(source));
    }
}

#[test]
fn an_allowed_entry_covers_only_its_own_statement() {
    let (file, rule, statement, _) = ALLOWED[0];
    assert_eq!(allowed(file, rule, statement), Some(0));
    assert_eq!(allowed(file, rule, &format!("{statement} and true")), None, "another statement");
    assert_eq!(allowed("cctui-server/src/elsewhere.rs", rule, statement), None, "another file");
    assert_eq!(allowed(file, "key_acls write", statement), None, "another rule");
}

const ISSUER_CONSTRUCTORS: [&str; 5] = [
    "delegated",
    "machine_enrollment",
    "dispatcher_enrollment",
    "device_login",
    "ephemeral_dispatch",
];

#[test]
fn grants_take_only_a_locked_caller_as_issuer() {
    let source = std::fs::read_to_string(crates_dir().join(KEY_AUTHORITY)).unwrap();
    for (name, text) in grant_constructors(&source) {
        let signature = &text[..text.find('{').unwrap_or(text.len())];
        assert!(!signature.contains("AuthContext"), "Grant::{name} takes a forgeable AuthContext");
        if name == "ephemeral_dispatch" {
            assert!(
                signature.contains("&DispatchIssuer"),
                "Grant::{name} must take a DispatchIssuer"
            );
        } else if ISSUER_CONSTRUCTORS.contains(&name.as_str()) {
            assert!(signature.contains("&LockedCaller"), "Grant::{name} must take a LockedCaller");
        }
    }
    for kind in ["LockedCaller", "ServerIssuer"] {
        let at = source.find(&format!("pub struct {kind}")).unwrap_or_else(|| panic!("{kind}"));
        let declaration = &source[at..at + source[at..].find(['}', ';']).unwrap()];
        assert!(
            !declaration.contains("pub ctx")
                && !declaration.contains("pub hash")
                && !declaration.contains("(pub "),
            "{kind}'s fields must stay private to the kernel: {declaration}"
        );
    }
    assert_eq!(
        pub_fns(&source, "impl LockedCaller {"),
        ["fixture", "is_person"],
        "only lock_rows and lock_approver build one"
    );
    assert_eq!(pub_fns(&source, "impl ServerIssuer {"), ["lock"]);
    let verify = &source[source.find("pub async fn verify(").expect("Provisioner::verify")..];
    let verify = &verify[..verify.find('{').unwrap()];
    assert!(
        verify.contains("caller: &LockedCaller"),
        "Provisioner::verify must check a locked caller"
    );
    assert!(
        !verify.contains("hash"),
        "Provisioner::verify judges the locked caller, never a presented hash"
    );
}

#[test]
fn the_server_issuer_is_built_only_for_server_dispatch() {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && path.file_name().is_some_and(|n| n != KERNEL) {
            rust_sources(&path.join("src"), &mut files);
        }
    }
    let callers: Vec<String> = files
        .iter()
        .filter(|f| !is_test_path(f))
        .filter(|f| {
            let source = std::fs::read_to_string(f).unwrap();
            production_lines(&source).iter().any(|l| l.contains("ServerIssuer::lock("))
        })
        .map(|f| relative(f))
        .collect();
    assert_eq!(callers, ["cctui-server-dispatch/src/dispatch.rs"]);
}

/// The `pub fn` names in the `impl` block that starts with `head`.
fn pub_fns<'a>(source: &'a str, head: &str) -> Vec<&'a str> {
    let block = &source[source.find(head).unwrap_or_else(|| panic!("{head}"))..];
    let block = &block[..block.find("\n}\n").expect("end of impl")];
    block
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub "))
        .filter_map(|l| {
            l.trim_start_matches("const ").trim_start_matches("async ").strip_prefix("fn ")
        })
        .map(|l| &l[..l.find('(').unwrap_or(l.len())])
        .collect()
}

/// Kernel functions that write credentials with no proof argument, and the only
/// files outside the kernel that may call them: `(qualified call, files)`.
const KERNEL_WRITERS: &[(&str, &[&str])] = &[
    ("acls::set_user_ceiling", &["cctui-server-accounts/src/identity/admin.rs"]),
    (
        "auth::register_key",
        &[
            "cctui-server-accounts/src/identity/admin.rs",
            "cctui-server-accounts/src/routes/auth.rs",
            "cctui-server-accounts/src/routes/device_auth.rs",
            "cctui-server-dispatch/src/dispatch.rs",
            "cctui-server-dispatch/src/targets/dispatcher.rs",
            "cctui-server-dispatch/src/targets/enrollment.rs",
            "cctui-server-sessions/src/routes/daemon/tokens.rs",
        ],
    ),
    ("key_authority::insert_user", &["cctui-server-accounts/src/identity/admin.rs"]),
    ("key_authority::set_primary_hash", &["cctui-server-accounts/src/identity/admin.rs"]),
    ("key_authority::set_machine_hash", &["cctui-server-accounts/src/identity/admin.rs"]),
    ("key_authority::relabel_token", &["cctui-server-accounts/src/identity/admin.rs"]),
    (
        "key_authority::revoke_machine_keys",
        &[
            "cctui-server-accounts/src/identity/admin.rs",
            "cctui-server-dispatch/src/targets/enrollment.rs",
        ],
    ),
    ("key_authority::delete_token", &["cctui-server-accounts/src/identity/admin.rs"]),
    ("key_authority::retire_hash", &["cctui-server-accounts/src/identity/admin.rs"]),
    ("key_authority::replace_key_scopes", &["cctui-server-accounts/src/identity/admin.rs"]),
    (
        "key_authority::mirror_user_token",
        &[
            "cctui-server-accounts/src/identity/admin.rs",
            "cctui-server-accounts/src/routes/device_auth.rs",
            "cctui-server-extras/src/plugin_host_token.rs",
            "cctui-server-sessions/src/routes/daemon/tokens.rs",
        ],
    ),
    (
        "key_authority::revoke_dispatcher_keys",
        &["cctui-server-dispatch/src/targets/dispatcher_management.rs"],
    ),
    (
        "key_authority::extend_ephemeral_key",
        &["cctui-server-dispatch/src/dispatch_identity/mod.rs"],
    ),
    ("key_authority::rearm_ephemeral_key", &["cctui-server-dispatch/src/dispatch_identity/mod.rs"]),
    ("key_authority::bind_worker_key", &["cctui-server-dispatch/src/dispatch.rs"]),
    ("key_authority::bind_worker_issuer", &["cctui-server-dispatch/src/dispatch.rs"]),
];

#[test]
fn kernel_writers_are_called_only_where_allowed() {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && path.file_name().is_some_and(|n| n != KERNEL) {
            rust_sources(&path.join("src"), &mut files);
        }
    }
    let mut stray = Vec::new();
    let mut seen: Vec<(&str, String)> = Vec::new();
    for file in files.iter().filter(|f| !is_test_path(f)) {
        let source = std::fs::read_to_string(file).unwrap();
        let production = production_lines(&source);
        let rel = relative(file);
        for writer in WRITERS {
            if !production.iter().any(|l| l.contains(&format!("{writer}("))) {
                continue;
            }
            let allowed =
                KERNEL_WRITERS.iter().find(|(w, _)| *w == writer).map_or(&[][..], |(_, f)| *f);
            if allowed.contains(&rel.as_str()) {
                seen.push((writer, rel.clone()));
            } else {
                stray.push(format!("{writer} in {rel}"));
            }
        }
    }
    assert!(
        stray.is_empty(),
        "kernel credential writers outside their allowlist:\n{}",
        stray.join("\n")
    );
    for (writer, allowed) in KERNEL_WRITERS {
        for file in *allowed {
            assert!(
                seen.iter().any(|(w, f)| w == writer && f == file),
                "{file} no longer calls {writer}: drop it from KERNEL_WRITERS"
            );
        }
    }
}

const WRITERS: [&str; 16] = [
    "acls::set_user_ceiling",
    "auth::register_key",
    "key_authority::insert_user",
    "key_authority::set_primary_hash",
    "key_authority::set_machine_hash",
    "key_authority::extend_ephemeral_key",
    "key_authority::rearm_ephemeral_key",
    "key_authority::bind_worker_key",
    "key_authority::bind_worker_issuer",
    "key_authority::relabel_token",
    "key_authority::revoke_machine_keys",
    "key_authority::revoke_dispatcher_keys",
    "key_authority::delete_token",
    "key_authority::retire_hash",
    "key_authority::replace_key_scopes",
    "key_authority::mirror_user_token",
];
