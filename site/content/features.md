---

title: Features
description: Switch off parts of the server, run a small core deployment, and connect metrics and tracing.
---

Every part of cctui is on by default. If you do not want some of them, for example passkeys or uploads, you can switch them off for the whole server with a file. This is for the person who runs the server. Users cannot change it.

## Switch features off

### Write the file

```toml
default = true

[features]
voice = false
federation = false
```

`default` is the state of every feature that is not in the list. Save the file as `deploy/local/features.toml`.

### Give it to the server

In the local stack, add these lines to the `cctui-server` service in `deploy/local/docker-compose.yaml`, below the lines that are already there under `environment` and `volumes`:

```yaml
environment:
  CCTUI_FEATURES_FILE: /etc/cctui/features.toml
volumes:
  - ./features.toml:/etc/cctui/features.toml:ro
```

Then run `make local/up`. If you change only the file later, restart the server:

```sh
docker compose -f deploy/local/docker-compose.yaml --env-file deploy/local/.env \
  restart cctui-server
```

### Check it

```sh
curl http://localhost:8700/readyz
```

The second line shows what is on and what is off.

## What happens when a feature is off

Its pages and buttons disappear, its API answers 404 and its background jobs do not run. Data that is already stored stays. The daemons are told too, and refuse such requests.

The server does not start if the file cannot be read, if it contains an unknown name, or if you turn on a feature whose requirement is off. The log names the problem.

## List of features

| Name                | What it covers                                                         | Needs           |
| ------------------- | ---------------------------------------------------------------------- | --------------- |
| `machine_spawn`     | Enrolled machines, and starting, forking and resuming sessions on them |                 |
| `files`             | Showing files and folders of a machine                                 | `machine_spawn` |
| `uploads`           | Attaching files to a session                                           | `machine_spawn` |
| `drafts`            | Drafts of messages and sessions                                        | `machine_spawn` |
| `profiles`          | Launch profiles                                                        | `machine_spawn` |
| `terminal`          | Live terminal view                                                     | `machine_spawn` |
| `transcript_search` | Text search in sessions                                                |                 |
| `child_sessions`    | Agents that start subagents                                            |                 |
| `context`           | Rules and memory notes                                                 |                 |
| `plugins`           | Plugins                                                                |                 |
| `auto_approve`      | Automatic approval per session                                         |                 |
| `scheduling`        | Scheduled messages and launches                                        |                 |
| `automation`        | Keep-alive, automatic resume, follow-ups, presets, webhooks            |                 |
| `rooms`             | Rooms and messages between agents                                      |                 |
| `voice`             | Dictation, reading aloud, live voice                                   |                 |
| `previews`          | Previews of a dev server                                               |                 |
| `federation`        | Linked servers                                                         |                 |
| `device_login`      | Sign-in by approving a code                                            |                 |
| `passkeys`          | Passkeys                                                               |                 |
| `self_update`       | Update check, updates of server, daemons and agents                    |                 |
| `account_sharing`   | Account pools and sharing with other users                             |                 |
| `observability`     | Langfuse cost views and browser traces                                 |                 |
| `library`           | Saved prompts and skills                                               |                 |
| `organising`        | Labels, bookmarks, pins, emoji for session names                       |                 |
| `service_tokens`    | Tokens that let other programs use the gateway                         |                 |

Some effects are easy to miss:

- With `self_update` off, daemons no longer update themselves when you update the server.
- With `service_tokens` off, existing service tokens stop working.
- With `transcript_search` off from the start, PostgreSQL needs only the extension `pgcrypto`. With search it also needs `pg_trgm` and `btree_gin`.

## Core deployment

With every feature off, the server runs only workers that a dispatcher starts, for example in Kubernetes. There are no enrolled machines. Users, keys, accounts, the gateway, usage, the session list, conversations and manual approval stay.

The repository has the feature file [deploy/features/core.toml](https://github.com/DorskFR/cctui/blob/main/deploy/features/core.toml) and a kustomize example in `deploy/core`. You add the database, a Secret with the keys, and an ingress. Follow the [core guide](https://github.com/DorskFR/cctui/blob/main/docs/core.md) and see [Kubernetes](/kubernetes/).

## Metrics

The server offers numbers in the Prometheus format at `/metrics`: usage of accounts, sessions, machines and background jobs. It needs the key of a user, the same as the API. With the key of an admin you get the whole instance, with another key only what belongs to that user.

```yaml
scrape_configs:
  - job_name: cctui
    static_configs:
      - targets: ["localhost:8700"]
    authorization:
      credentials_file: /etc/prometheus/cctui-token
```

In the local stack only this computer reaches port 8700, so run Prometheus there, not in a container.

`CCTUI_METRICS_PUBLIC=1` removes the check. Use it only if nobody outside can reach the address, because the output contains the names of your accounts. The [metrics guide](https://github.com/DorskFR/cctui/blob/main/docs/metrics.md) lists all names.

For health checks, `/health` answers when the process runs and `/readyz` when the database is available too. Both need no key.

## Tracing

The server and the daemon can send traces to an OpenTelemetry collector over OTLP/HTTP. Tracing is off until you set `OTEL_EXPORTER_OTLP_ENDPOINT`, for example to `http://collector.example.com:4318`. In the local stack, set `CCTUI_SERVER_OTLP_ENDPOINT` in `deploy/local/.env`.

The web UI can send traces too. Set `otel` in its [config.js](/configuration/#web-ui) to `/api/v1/otlp`. The server forwards them to the same collector. The [tracing guide](https://github.com/DorskFR/cctui/blob/main/docs/tracing.md) has the details.
