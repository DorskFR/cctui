---

title: Configuration
description: Server environment variables, the daemon config file, per-machine adapters and release channels.
---

## Server

`cctui-server` is configured by environment. The local stack sets these in `deploy/local/.env` and `deploy/local/docker-compose.yaml`.

| Variable                                                                                                          | Meaning                                                                                                                                                                                                                                                                                             |
| ----------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `DATABASE_URL`                                                                                                    | PostgreSQL connection string. The server migrates on start.                                                                                                                                                                                                                                         |
| `CCTUI_ADMIN_TOKENS`                                                                                              | Comma-separated admin bearer tokens. The server refuses to start without one.                                                                                                                                                                                                                       |
| `CCTUI_VAULT_KEY`                                                                                                 | Key for the encrypted credential vault (ChaCha20-Poly1305). A fresh install refuses to start without a valid key.                                                                                                                                                                                   |
| `CCTUI_HOST`, `CCTUI_PORT`                                                                                        | Bind address and port (default `8700`).                                                                                                                                                                                                                                                             |
| `CCTUI_EXTERNAL_URL`                                                                                              | Public URL of the server, used in enrolment commands and invite links.                                                                                                                                                                                                                              |
| `CCTUI_ALLOWED_ORIGINS`                                                                                           | Origins allowed to open the WebSocket. Foreign origins are refused.                                                                                                                                                                                                                                 |
| `CCTUI_RP_ID`                                                                                                     | WebAuthn relying-party id for passkeys.                                                                                                                                                                                                                                                             |
| `CCTUI_ANDROID_APPS`                                                                                              | Android apps that may use this server's passkeys. Unset, none. See [Passkeys in an Android app](#passkeys-in-an-android-app).                                                                                                                                                                       |
| `CCTUI_TRUSTED_PROXY_HOPS`                                                                                        | How many reverse proxies sit in front, for client IPs.                                                                                                                                                                                                                                              |
| `CCTUI_PLUGINS_DIR`                                                                                               | Optional read-only plugin directory (dev and the local stack).                                                                                                                                                                                                                                      |
| `CCTUI_NTFY_URL`, `CCTUI_NTFY_TOKEN`                                                                              | ntfy endpoint for phone push. ntfy is the only push transport today.                                                                                                                                                                                                                                |
| `CCTUI_SMTP_URL`, `CCTUI_SMTP_FROM`                                                                               | SMTP relay (`smtps://user:pass@host:465` or `smtp://host:587?tls=required`) and sender for the email channel. Both unset, email is off.                                                                                                                                                             |
| `CCTUI_UPSTREAM_ALLOWED_HOSTS`                                                                                    | Internal or plain-`http` hosts a compatible-endpoint account may use (also editable in Settings › Instance).                                                                                                                                                                                        |
| `CCTUI_SPAWN_MAX_CHILDREN`, `CCTUI_SPAWN_MAX_DEPTH`, `CCTUI_SPAWN_MAX_TREE_BUDGET_USD`                            | Instance-wide subagent limits. Unset means no limit.                                                                                                                                                                                                                                                |
| `CCTUI_DISPATCHERS`                                                                                               | JSON array of HTTP dispatcher registrations. Kube dispatchers enroll instead.                                                                                                                                                                                                                       |
| `CCTUI_CCTUIVERSE`                                                                                                | Cross-instance session links, on by default; `0` turns them off.                                                                                                                                                                                                                                    |
| `CCTUI_GITHUB_TOKEN`                                                                                              | Raises the GitHub API rate limit for release lookups.                                                                                                                                                                                                                                               |
| `CCTUI_SESSION_ARCHIVE_TTL_HOURS`, `CCTUI_EPHEMERAL_MACHINE_TTL_HOURS`                                            | Retention for archived sessions and stale ephemeral machines.                                                                                                                                                                                                                                       |
| `CCTUI_DB_MAX_CONNECTIONS`, `CCTUI_DB_MIN_CONNECTIONS`, `CCTUI_DB_ACQUIRE_TIMEOUT_SECS`, `CCTUI_DB_SLOW_QUERY_MS` | Pool and slow-query logging.                                                                                                                                                                                                                                                                        |
| `CCTUI_UPLOAD_BODY_LIMIT`                                                                                         | Maximum attachment upload size.                                                                                                                                                                                                                                                                     |
| `CCTUI_FOLLOWUP_BRIEF_MAX_BYTES`                                                                                  | Ceiling of the follow-up chain brief attached as `previous-conversation.md` (default 2 MiB, at least 49152). Past it, turns from the middle of the oldest sessions are replaced by a marker; the original ask always stays, and the newest session stays whole unless it alone is over the ceiling. |

Most instance settings (upstream hosts, spawn limits, upload caps, harness health, plugins) are also editable at runtime under **Settings › Instance** and apply to every replica within 30 seconds.

### Passkeys in an Android app

Passkeys on the website need no setting beyond `CCTUI_EXTERNAL_URL`. An Android app that shows your server needs one more: Android signs for the app, not for the website, so the server has to know the app.

```sh
CCTUI_ANDROID_APPS=org.example.cctui=AB:CD:…:EF
```

- The value is the package name and the SHA-256 fingerprint of the certificate the APK is signed with. `apksigner verify --print-certs app.apk` prints it. Separate several apps with commas.
- Only these exact certificates are accepted. Whoever holds the signing key can ask for your users' passkeys, so list only apps you built or trust. A listed app may also open links to your server, invite links included.
- The server then also answers `/.well-known/assetlinks.json`, which Android reads before it offers a passkey. Route that path to the server if a proxy in front splits paths, without a login page before it. With `CCTUI_RP_ID` set, the file has to be on that domain.
- Token sign-in works in the app without this setting.

## Daemon

`~/.config/cctui/daemon.toml` is written by `cctui-daemon enroll`:

| Key               | Meaning                                                                                                                          |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `server_url`      | The server this machine connects to.                                                                                             |
| `machine_key`     | Enrolment secret. Worker pods get `CCTUI_SERVER_URL` and `CCTUI_MACHINE_KEY` from the dispatcher instead and never run `enroll`. |
| `read_file_roots` | Extra roots the linked-file viewer may read.                                                                                     |
| `channel`         | `stable` (default) or `beta`. `CCTUI_DAEMON_CHANNEL` overrides it.                                                               |

`CCTUI_DAEMON_AUTOUPDATE=0` disables the update poller (same as `cctui-daemon run --no-auto-update`).

### Per-machine adapters

Which harnesses run on a machine is server-side state, edited under **Settings › Execution › Machine adapters** or through `PUT /api/v1/machines/{id}/adapters/{adapter}`. Each row has `enabled` and a JSON `config` the adapter interprets (for example the Claude Code execution mode). Every write pushes a fresh `Reconcile` frame to the daemon; running sessions are left alone.

## Release channels

The tag decides the channel: `vX.Y.Z` is stable, `vX.Y.Z-beta.N` is beta. Images get `:X.Y.Z` plus `:latest`, or `:X.Y.Z-beta.N` plus `:beta`. Daemons and the TUI follow the version their server runs and never install a beta unless they opted in. Both channels go through the same CI gate and every asset is minisign-signed.

## Local stack overrides

`deploy/local/.env` accepts `CCTUI_UI_PORT`, `CCTUI_SERVER_PORT`, `CCTUI_BIND_ADDR` (default `127.0.0.1`), `CCTUI_SERVER_IMAGE` and `CCTUI_UI_IMAGE` (default `ghcr.io/dorskfr/cctui:latest` and `ghcr.io/dorskfr/cctui-ui:latest`).
