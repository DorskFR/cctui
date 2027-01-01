---

title: Configuration
description: Environment variables of the server and the daemon, the daemon's config file, and the settings you change in the web UI.
---

The server reads its configuration from environment variables when it starts. The daemon, the program that runs agents on each machine, has a small config file. Settings that change more often are in the web UI.

## Set a variable

Variables take effect when the server starts, so recreate or restart it after a change. If a required value is missing or a value cannot be read, the server names the variable in its log and stops. A few optional number and on/off variables fall back to their default instead.

In the local stack, `make local/up` writes `deploy/local/.env`. That file can hold only the names that `deploy/local/docker-compose.yaml` passes on:

| Variable                       | Default                                       | Meaning                                                               |
| ------------------------------ | --------------------------------------------- | --------------------------------------------------------------------- |
| `CCTUI_ADMIN_TOKENS`           | generated                                     | See [Required](#required)                                             |
| `CCTUI_VAULT_KEY`              | generated                                     | See [Required](#required)                                             |
| `CCTUI_BIND_ADDR`              | `127.0.0.1`                                   | Address on your host where the ports are published                    |
| `CCTUI_UI_PORT`                | `8088`                                        | Port of the web UI. If you change it, change `CCTUI_EXTERNAL_URL` too |
| `CCTUI_SERVER_PORT`            | `8700`                                        | Port of the server without the web UI                                 |
| `CCTUI_SERVER_IMAGE`           | `ghcr.io/dorskfr/cctui:latest`                | Server image                                                          |
| `CCTUI_UI_IMAGE`               | `ghcr.io/dorskfr/cctui-ui:latest`             | Web UI image                                                          |
| `CCTUI_EXTERNAL_URL`           | `http://localhost:8088`                       | See [Network](#network)                                               |
| `CCTUI_TRUSTED_PROXY_HOPS`     | `0`                                           | See [Network](#network)                                               |
| `CCTUI_ALLOWED_ORIGINS`        | `http://localhost:8088,http://127.0.0.1:8088` | See [Network](#network)                                               |
| `CCTUI_UPSTREAM_ALLOWED_HOSTS` | empty                                         | See [Accounts and gateway](#accounts-and-gateway)                     |
| `CCTUI_PREVIEW_HOST`           | `cctui-pv-{id}.localhost`                     | See [Integrations](#integrations)                                     |
| `CCTUI_SERVER_OTLP_ENDPOINT`   | empty                                         | Becomes `OTEL_EXPORTER_OTLP_ENDPOINT` of the server                   |

For any other variable, add a line under `environment` of the `cctui-server` service in `docker-compose.yaml`. Then run `make local/up` again.

## Server variables

A dash in the default column means that the variable is not set.

### Required

| Variable             | Default | Meaning                                                                                                                                                          |
| -------------------- | ------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `DATABASE_URL`       | -       | PostgreSQL connection string, for example `postgres://user:password@host:5432/cctui`. The server creates and updates the tables itself                           |
| `CCTUI_VAULT_KEY`    | -       | Key that encrypts stored credentials: at least 32 bytes in hex. Create one with `openssl rand -hex 32` and keep a copy. See [Security](/security/#the-vault-key) |
| `CCTUI_ADMIN_TOKENS` | -       | One or more admin tokens, separated by commas. The server starts without it, but on a new database nobody can then sign in                                       |

### Network

| Variable                    | Default                 | Meaning                                                                                                                                                                                                               |
| --------------------------- | ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CCTUI_HOST`                | `0.0.0.0`               | Address the server listens on                                                                                                                                                                                         |
| `CCTUI_PORT`                | `8700`                  | Port the server listens on                                                                                                                                                                                            |
| `CCTUI_EXTERNAL_URL`        | `http://localhost:8700` | Public address. Sessions, sign-in links, invites and passkeys use it, so browsers and machines must both reach it                                                                                                     |
| `CCTUI_ALLOWED_ORIGINS`     | -                       | More web origins that may use the server from a browser, separated by commas. The origin of `CCTUI_EXTERNAL_URL` is always allowed, and so are ports 5173 on `localhost` and `127.0.0.1`                              |
| `CCTUI_TRUSTED_PROXY_HOPS`  | `0`                     | Number of reverse proxies in front that add to `X-Forwarded-For`. The web container of the local stack does not count. Rate limits use it to find the address of the caller. Too high lets callers fake their address |
| `CCTUI_MAX_DAEMON_WS_CONNS` | `4`                     | Connections one machine may hold at the same time, per server process                                                                                                                                                 |
| `CCTUI_POD_IP`              | -                       | Address of this server process for other replicas. Needed only with more than one replica                                                                                                                             |

The web container of the local stack does this routing itself. Elsewhere, put the web UI and the server on one host name: send `/api/`, `/gateway/`, `/plugins/`, `/n/`, `/cctuiverse/v1/` and `/.well-known/` to the server and everything else to the web UI. The proxy must allow WebSocket connections and set `X-Forwarded-Proto`.

### Sign-in

| Variable                      | Default                      | Meaning                                                                                                      |
| ----------------------------- | ---------------------------- | ------------------------------------------------------------------------------------------------------------ |
| `CCTUI_RP_ID`                 | host of `CCTUI_EXTERNAL_URL` | Domain that passkeys belong to. Set it only to use a parent domain                                           |
| `CCTUI_ANDROID_APPS`          | -                            | Android apps that may use the passkeys of this server, as `package=SHA-256 fingerprint`, separated by commas |
| `CCTUI_CF_ACCESS_TEAM_DOMAIN` | -                            | Cloudflare Access team, for example `example.cloudflareaccess.com`                                           |
| `CCTUI_CF_ACCESS_AUD`         | -                            | Audience values of the Access application, separated by commas                                               |
| `CCTUI_CF_ACCESS_USERS`       | -                            | `email=user-id` pairs, separated by commas                                                                   |
| `CCTUI_CF_ACCESS_ONLY`        | `false`                      | `true` hides the token field on the sign-in page                                                             |

The four Cloudflare variables belong together. See the [Cloudflare Access guide](https://github.com/DorskFR/cctui/blob/main/docs/cloudflare-access.md).

List only Android apps that you built or trust: whoever holds the signing key of an app can ask your users for their passkeys. The server then publishes `/.well-known/assetlinks.json`, which must be reachable without a login page in front.

### Database and storage

| Variable                            | Default    | Meaning                                                                          |
| ----------------------------------- | ---------- | -------------------------------------------------------------------------------- |
| `CCTUI_DB_MAX_CONNECTIONS`          | `20`       | Most connections in the pool                                                     |
| `CCTUI_DB_MIN_CONNECTIONS`          | `5`        | Connections kept open                                                            |
| `CCTUI_DB_ACQUIRE_TIMEOUT_SECS`     | `5`        | Longest wait for a free connection                                               |
| `CCTUI_DB_IDLE_TIMEOUT_SECS`        | `300`      | An unused connection is closed after this time                                   |
| `CCTUI_DB_MAX_LIFETIME_SECS`        | `1800`     | Every connection is replaced after this time                                     |
| `CCTUI_DB_SLOW_QUERY_MS`            | `500`      | Slower queries are written to the log                                            |
| `CCTUI_SESSION_ARCHIVE_TTL_HOURS`   | `24`       | Sessions without a sign of life are archived after this time. `0` turns this off |
| `CCTUI_INACTIVE_AFTER`              | `90`       | Seconds without activity until a session counts as inactive                      |
| `CCTUI_EPHEMERAL_MACHINE_TTL_HOURS` | `2`        | Worker machines that are not seen for this time are removed. `0` turns this off  |
| `CCTUI_UPLOAD_BODY_LIMIT`           | `25165824` | Largest upload in bytes (24 MiB). The limits in the web UI must be lower         |
| `CCTUI_FOLLOWUP_BRIEF_MAX_BYTES`    | `2097152`  | Largest file with the earlier conversation that a follow-up session gets         |
| `CCTUI_SKILLS_PATH`                 | `/skills`  | Directory for uploaded skills. Put it on a volume to keep them                   |
| `CCTUI_SEARCH_BACKFILL`             | on         | `0` stops the background job that makes old history searchable                   |
| `CCTUI_SEARCH_BACKFILL_BATCH`       | `50`       | Events per step of that job                                                      |
| `CCTUI_SEARCH_BACKFILL_PAUSE_MS`    | `250`      | Pause between two steps                                                          |
| `CCTUI_SEARCH_BACKFILL_BUDGET_MB`   | no limit   | The job stops after writing this much, until the next start                      |

Images from transcripts are stored in PostgreSQL. To store them elsewhere, choose one of these:

| Variable                          | Default     | Meaning                                                                |
| --------------------------------- | ----------- | ---------------------------------------------------------------------- |
| `CCTUI_BLOB_PATH`                 | -           | Directory for the images. Every replica must share it                  |
| `CCTUI_BLOB_S3_BUCKET`            | -           | S3 bucket for the images. You cannot combine it with `CCTUI_BLOB_PATH` |
| `CCTUI_BLOB_S3_ENDPOINT`          | -           | Address of the S3 service. Required with a bucket                      |
| `CCTUI_BLOB_S3_ACCESS_KEY_ID`     | -           | Required with a bucket                                                 |
| `CCTUI_BLOB_S3_SECRET_ACCESS_KEY` | -           | Required with a bucket                                                 |
| `CCTUI_BLOB_S3_REGION`            | `us-east-1` | Region                                                                 |
| `CCTUI_BLOB_S3_PREFIX`            | empty       | Text in front of every object name                                     |

The jobs that move existing images have their own variables: `CCTUI_BLOB_MOVE*` and `CCTUI_IMAGE_BACKFILL*`. Both are off. Read [Images in stream events](https://github.com/DorskFR/cctui/blob/main/docs/image-blobs.md) before you use them.

### Accounts and gateway

The gateway is the part of the server that forwards model requests to the provider. See [Security](/security/#the-gateway).

| Variable                          | Default                                     | Meaning                                                                                                                                        |
| --------------------------------- | ------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `CCTUI_UPSTREAM_ALLOWED_HOSTS`    | -                                           | Private or plain `http` hosts that an account may use, as `host` or `host:port`, separated by commas. They are added to the list in the web UI |
| `CCTUI_WEBHOOK_ALLOWED_HOSTS`     | -                                           | Private hosts that completion webhooks may call, as `host:port`                                                                                |
| `CCTUI_SESSION_TOKEN_TTL_HOURS`   | `12`                                        | Lifetime of the gateway credential of a session                                                                                                |
| `CCTUI_CODEX_CLIENT_VERSION`      | -                                           | Fixed Codex version for the model list, for example `0.170.0`. The server then no longer asks npm for the newest one                           |
| `CCTUI_GATEWAY_FAILOVER`          | off                                         | `1` lets account redirect rules move a session to another account when its account has reached a limit                                         |
| `CCTUI_GATEWAY_OUTAGE_FAILOVER`   | off                                         | `1` makes pools prefer accounts whose provider reports no major incident                                                                       |
| `CCTUI_PROVIDER_STATUS`           | on                                          | `0` stops reading the public status pages of Anthropic and OpenAI                                                                              |
| `CCTUI_OPENAI_5H_TOKEN_BUDGET`    | `8000000`                                   | Tokens that count as 100 % in 5 hours, for accounts without usage figures from the provider                                                    |
| `CCTUI_OPENAI_7D_TOKEN_BUDGET`    | `80000000`                                  | The same for 7 days                                                                                                                            |
| `CCTUI_SPAWN_MAX_CHILDREN`        | no limit                                    | Subagents that one session may have at the same time                                                                                           |
| `CCTUI_SPAWN_MAX_DEPTH`           | `3`                                         | How deep subagents may start subagents                                                                                                         |
| `CCTUI_SPAWN_MAX_TREE_BUDGET_USD` | no limit                                    | Budget of a session with all its subagents                                                                                                     |
| `CCTUI_ANTHROPIC_UPSTREAM`        | `https://api.anthropic.com`                 | Where the gateway sends Anthropic traffic                                                                                                      |
| `CCTUI_OPENAI_UPSTREAM`           | `https://chatgpt.com/backend-api/codex`     | The same for ChatGPT accounts                                                                                                                  |
| `CCTUI_FIREWORKS_UPSTREAM`        | `https://api.fireworks.ai/inference/v1`     | The same for Fireworks                                                                                                                         |
| `CCTUI_GOOGLE_UPSTREAM`           | `https://generativelanguage.googleapis.com` | The same for Google                                                                                                                            |

The three `CCTUI_CLAUDE_LITELLM_*` variables (`ENDPOINT`, `TOKEN`, `MODELS`) still work, but are an old way to add a model proxy. Add an account with a compatible endpoint instead, see [Accounts](/accounts/).

### Voice

There is no variable for the speech service. An admin sets it in **Settings › Instance › Integrations › Speech service**. See [Voice](/voice/).

### Notifications

| Variable                  | Default   | Meaning                                                                                                                         |
| ------------------------- | --------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `CCTUI_NTFY_URL`          | -         | Full address of an ntfy topic for the notifications of one user, the oldest. See [Notifications](/notifications/#for-the-admin) |
| `CCTUI_NTFY_TOKEN`        | -         | Access token for that topic. Both are needed                                                                                    |
| `CCTUI_SMTP_URL`          | -         | Mail server, for example `smtps://user:password@mail.example.com:465`                                                           |
| `CCTUI_SMTP_FROM`         | -         | Sender address. Both are needed for email                                                                                       |
| `CCTUI_VAPID_PRIVATE_KEY` | generated | Key for browser push. The server creates one and stores it encrypted                                                            |

### Updates

| Variable                              | Default         | Meaning                                                                                                                  |
| ------------------------------------- | --------------- | ------------------------------------------------------------------------------------------------------------------------ |
| `CCTUI_UPDATE_CHECK`                  | on              | `0` stops asking GitHub for new releases                                                                                 |
| `CCTUI_GITHUB_TOKEN`                  | -               | GitHub token for downloading daemon releases. Needed when the releases are in a private repository. `GH_TOKEN` works too |
| `CCTUI_REPO`                          | `DorskFR/cctui` | Repository with the daemon releases, for a fork                                                                          |
| `CCTUI_SELF_UPDATE_MACHINE`           | -               | Name or id of the machine that updates the server                                                                        |
| `CCTUI_SELF_UPDATE_DIR`               | -               | Working directory on that machine. Both are needed                                                                       |
| `CCTUI_SELF_UPDATE_ADAPTER`           | `claude-code`   | Agent for an update without a hook                                                                                       |
| `CCTUI_MIGRATE_WITH_OLD_SERVERS`      | off             | `1` changes the database even while an older server is connected                                                         |
| `CCTUI_MIGRATE_UNLABELLED_GRACE_SECS` | `180`           | How long such a change waits for unknown connections                                                                     |

[Updates](/updates/) explains how they work together.

### Integrations

| Variable                         | Default        | Meaning                                                                                                                                                                     |
| -------------------------------- | -------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CCTUI_FEATURES_FILE`            | -              | File that switches off parts of the server. See [Features](/features/)                                                                                                      |
| `CCTUI_PLUGINS_DIR`              | -              | Directory with plugins. The local stack uses `deploy/local/plugins`                                                                                                         |
| `CCTUI_PLUGIN_CATALOG_URL`       | file on GitHub | List of published plugins. `off` uses the copy in the server                                                                                                                |
| `CCTUI_PREVIEW_HOST`             | -              | Host pattern for previews of a dev server, for example `cctui-pv-{id}.example.com`. Needs DNS and a certificate for all these names                                         |
| `CCTUI_CCTUIVERSE`               | on             | `0` turns off [linked servers](/linked-servers/)                                                                                                                            |
| `CCTUI_CCTUIVERSE_ALLOW_PRIVATE` | off            | `1` allows linked servers on private addresses and plain `http`                                                                                                             |
| `CCTUI_EMOJI_ENDPOINT`           | -              | OpenAI-compatible service that picks an emoji for session names                                                                                                             |
| `CCTUI_EMOJI_MODEL`              | -              | Model for that service. Both are needed                                                                                                                                     |
| `CCTUI_EMOJI_TOKEN`              | -              | Token for that service                                                                                                                                                      |
| `CCTUI_DISPATCHERS`              | -              | JSON list of dispatchers that are called over HTTP. `CCTUI_HTTP_DISPATCHERS` is the older name. For Kubernetes, enroll a dispatcher instead, see [Kubernetes](/kubernetes/) |
| `CCTUI_DISPATCH_TRUSTED_ISSUERS` | -              | JSON list of token issuers that are trusted for workers                                                                                                                     |

### Logs, metrics and tracing

| Variable                             | Default                              | Meaning                                                          |
| ------------------------------------ | ------------------------------------ | ---------------------------------------------------------------- |
| `RUST_LOG`                           | `cctui_server=info,sqlx::query=warn` | Log filter                                                       |
| `CCTUI_METRICS_PUBLIC`               | off                                  | `1` serves `/metrics` without a token                            |
| `OTEL_EXPORTER_OTLP_ENDPOINT`        | -                                    | Address of an OpenTelemetry collector. Tracing is off without it |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | -                                    | Full address for traces, if it differs                           |
| `OTEL_SERVICE_NAME`                  | `cctui-server`                       | Name in the traces                                               |
| `OTEL_SDK_DISABLED`                  | `false`                              | `true` turns tracing off                                         |
| `DEPLOYMENT_ENVIRONMENT`             | -                                    | Label for the environment in the traces                          |
| `CCTUI_LANGFUSE_HOST`                | -                                    | Address of a Langfuse server                                     |
| `CCTUI_LANGFUSE_PUBLIC_KEY`          | -                                    | Langfuse public key                                              |
| `CCTUI_LANGFUSE_SECRET_KEY`          | -                                    | Langfuse secret key. All three are needed                        |
| `CCTUI_LANGFUSE_PUBLIC_HOST`         | same as the host                     | Address that browsers use for links                              |
| `CCTUI_LANGFUSE_SAMPLE_RATE`         | `1.0`                                | Part of the calls to send, from 0 to 1                           |
| `CCTUI_LANGFUSE_CAPTURE_CONTENT`     | off                                  | `1` also sends prompts and answers of all users                  |

### Keep secrets out of the environment

These variables can name a place instead of holding the value: `DATABASE_URL`, `CCTUI_VAULT_KEY`, `CCTUI_ADMIN_TOKENS`, `CCTUI_GITHUB_TOKEN`, `GH_TOKEN`, `CCTUI_NTFY_TOKEN`, `CCTUI_SMTP_URL`, `CCTUI_CLAUDE_LITELLM_TOKEN`, `CCTUI_EMOJI_TOKEN` and `CCTUI_LANGFUSE_SECRET_KEY`.

```yaml
CCTUI_VAULT_KEY: file:/run/secrets/vault-key
```

`file:<path>` reads a file and `env:<NAME>` reads another variable. Kubernetes Secrets and OpenBao or Vault work too. If the place cannot be read, the server does not start. `CCTUI_SECRETS_TTL` is the number of seconds after which values are read again. Without it they are read at the start and on the signal `SIGHUP`. The vault key is read only at the start. The [secret refs guide](https://github.com/DorskFR/cctui/blob/main/docs/secret-refs.md) lists all forms.

## Web UI

The web UI is a set of static files behind nginx. Its container reads one variable: `CCTUI_FRAME_ANCESTORS`, a list of origins, separated by spaces, that may show cctui in a frame. By default none may.

You can replace `/usr/share/nginx/html/config.js` in the container:

```text
window.CCTUI_CONFIG = {
  otel: { endpoint: '/api/v1/otlp' }
};
```

| Key        | Meaning                                                                                                                                                                 |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `apiBase`  | Origin of the server. Leave it empty when both are on one host name. Another origin must use `https`, and `CCTUI_ALLOWED_ORIGINS` must contain the origin of the web UI |
| `otel`     | Sends browser traces: `endpoint`, `serviceName`, `sampleRatio`. See [Features](/features/#tracing)                                                                      |
| `feedback` | Sends feedback reports to a server that you name: `endpoint`, `projectKey`                                                                                              |

## Daemon

Enrolling a machine writes the config file. On Linux it is `~/.config/cctui/daemon.toml`, on a Mac `~/Library/Application Support/cctui/daemon.toml`.

```toml
server_url = "https://cctui.example.com"
machine_key = "<machine key>"
channel = "stable"
read_file_roots = ["/srv/shared"]
```

| Key               | Meaning                                                      |
| ----------------- | ------------------------------------------------------------ |
| `server_url`      | The server this machine connects to                          |
| `machine_key`     | The key of this machine. Keep it secret                      |
| `machine_id`      | Id of the machine, written when you enroll                   |
| `channel`         | `stable` or `beta`. See [Updates](/updates/#stable-and-beta) |
| `read_file_roots` | More folders from which the file viewer may show files       |

On Linux, set variables for the daemon with `systemctl --user edit cctui-daemon.service`:

```text
[Service]
Environment=CCTUI_HARNESS_AUTOUPDATE=0
```

Then run `cctui-daemon service restart`. This ends running Codex and OpenCode sessions on the machine.

| Variable                                | Default                                          | Meaning                                                                                            |
| --------------------------------------- | ------------------------------------------------ | -------------------------------------------------------------------------------------------------- |
| `CCTUI_DAEMON_CONFIG`                   | see above                                        | Path of the config file                                                                            |
| `CCTUI_DAEMON_CHANNEL`                  | -                                                | Replaces `channel`                                                                                 |
| `CCTUI_DAEMON_AUTOUPDATE`               | on                                               | `0` stops updates of the daemon                                                                    |
| `CCTUI_DAEMON_AUTOUPDATE_INTERVAL_SECS` | `300`                                            | Time between two checks, at least 30                                                               |
| `CCTUI_HARNESS_AUTOUPDATE`              | -                                                | `0` forbids updates of the coding agents on this machine                                           |
| `CCTUI_CLAUDE_SUPERVISE_DAEMON`         | on                                               | `0` stops cctui from starting the background service of Claude Code. You must then run it yourself |
| `CCTUI_READ_FILE_ROOTS`                 | -                                                | Like `read_file_roots`, separated by colons                                                        |
| `RUST_LOG`                              | `cctui_daemon=info,codex_app_server_stderr=info` | Log filter                                                                                         |

The variables for updating the server are in [Updates](/updates/#update-from-the-web-ui). The `OTEL_*` variables above also work for the daemon.

## Settings in the web UI

An admin finds the settings of the whole instance in **Settings › Instance**. They are saved in the database. Other replicas can need up to 30 seconds to follow.

| Section                      | What is there                                                                    |
| ---------------------------- | -------------------------------------------------------------------------------- |
| **General**                  | **Instance name**, **Self-update machine**, passkey prompt on the sign-in page   |
| **Show sessions in my list** | Users and machines whose sessions you want in your own list                      |
| **Machines & harnesses**     | **Agents on each machine** (which agents each machine offers), **Automatic agent updates** |
| **Limits**                   | **Sessions that start others** for subagents, **Uploads**, **Rooms**, **Event log**       |
| **Gateway & network**        | **Allowed private servers**                                                       |
| **Integrations**             | **Speech service**                                                               |
| **Plugins**                  | Install plugins and enable them                                                  |
| **Operations**               | **Storage**: database size and cleanup of old tool output                        |

A subagent limit saved here replaces the one from the environment. Allowed hosts from the environment are added to the saved list and cannot be removed here.

**Users & keys** and **Dispatchers** are separate pages. All other pages in **Settings** are your own.
