# Tracing (OpenTelemetry)

cctui-server, cctui-daemon (machine daemons and worker pods) and the webui
export traces over OTLP/HTTP. Every
exporter is off unless configured; removing the configuration below restores
the untraced behaviour.

## Turning it on

| Component | Setting | Notes |
| --- | --- | --- |
| cctui-server, cctui-daemon | `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`) | protobuf only; `OTEL_SDK_DISABLED=true` wins. Standard `OTEL_SERVICE_NAME`, `OTEL_TRACES_SAMPLER(_ARG)`, `OTEL_RESOURCE_ATTRIBUTES` apply. Default service names: `cctui-server`; `cctui-worker` for a daemon with a `TASK_PAYLOAD_JSON` (a dispatched worker pod), else `cctui-daemon`. |
| webui | `window.CCTUI_CONFIG.otel = { endpoint, serviceName?, sampleRatio? }` in `config.js` | Spans POST to `${endpoint}/v1/traces` as OTLP/JSON. Use `'/api/v1/otlp'`. |

The browser never talks to the collector. It posts to the server's
`POST /api/v1/otlp/v1/traces`, which takes a user login (the auth cookie rides a
same-origin request; machine keys get 403), throttles each user to 120 exports a
minute, caps the body at 1 MiB, accepts only uncompressed OTLP/JSON (415
otherwise) whose every resource `service.name` is `cctui-webui` or starts with
`cctui-webui-` (400 otherwise, so a custom `serviceName` needs that prefix), and
forwards it verbatim (`Content-Type`, `Content-Encoding`) to the server's own
traces endpoint: `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, else
`OTEL_EXPORTER_OTLP_ENDPOINT` + `/v1/traces`. With the server exporter off it
answers 404; an unreachable or rejecting collector gives 502.

The daemon strips every `OTEL_*` var it inherited from the environment of the
agents it launches, so their processes do not export into the daemon's
collector. A session env that sets an `OTEL_*` var explicitly keeps it.

## Spans of a spawn

One Launch click in the spawn dialog produces a single trace:

```
ui.spawn_session.launch                  webui
└─ HTTP POST (fetch)                     webui, sends traceparent
   └─ POST /api/v1/sessions/spawn        server (http.route=/api/v1/sessions/spawn)
      ├─ db.query …                      server (db.system, db.operation, db.sql.table)
      └─ daemon.command                  daemon, parented through the WS frame
         └─ session.spawn                daemon
```

A dispatch to an enrolled dispatcher sends no WS command to the worker: the
server puts its span's `traceparent` on the dispatch frame, the kube
dispatcher writes it into the worker's `TASK_PAYLOAD_JSON`, and the worker
daemon parents the boot-dispatched session's `session.spawn` span to it.

```
POST /api/v1/sessions/dispatch           server
└─ session.spawn                         worker daemon, parented through the payload
```

## Spans of a message or permission answer

The browser has no fetch to instrument here, so the WebSocket frame carries
the context itself: `message` and `permission_response` frames get an optional
`traceparent` field, set from the active span when telemetry is on and left
off otherwise. The server continues it in a consumer span named after the
frame; other frames are not spanned, and with the server exporter off no span
is opened.

```
ui.message.send / ui.permission.respond  webui, frame carries traceparent
└─ ws.message / ws.permission_response   server
   └─ ws.send                            server, command frame to the daemon
      └─ daemon.command                  daemon
```

A delivery retry runs outside the original span and is sent untraced.

## Spans of server functions

An async function of a server crate carries
`#[tracing::instrument(target = "otel", skip_all)]`, with the ids it works on
named one by one in `fields(…)`. Arguments are never recorded by default: a
span holds ids, counts and states, never text, prompts, keys, files or audio.

No span goes on a function that runs per row of a loop, per frame, per streamed
chunk or per part of speech, nor on one that lives as long as a connection. The
pass around it has the span.

`crates/cctui-server/tests/functions_carry_spans.rs` checks both rules in CI.
Functions without a span are named in `functions_without_span.txt` beside it,
with the reason; a function that gets a span has to leave the list. Functions
of one line, which only pass a call on, are not counted.

Speech heard while a call is muted goes through `peek` and
`transcribe_unseen`, which leave no span and no log line.

## Worker pods

A worker pod runs `cctui-daemon`; it exports when its container env carries
the `OTEL_*` vars, set through the worker profile's `env`:

| Variable | Value |
| --- | --- |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | the collector, e.g. `http://hoshizora.monitoring.svc.cluster.local:4318` |
| `OTEL_EXPORTER_OTLP_PROTOCOL` | `http/protobuf` |
| `OTEL_TRACES_SAMPLER` | `parentbased_traceidratio` |
| `OTEL_TRACES_SAMPLER_ARG` | `1.0` (or the ratio wanted) |
| `OTEL_RESOURCE_ATTRIBUTES` | `deployment.environment=<env>` |

Leave `OTEL_SERVICE_NAME` unset so the pod reports as `cctui-worker`. Worker
egress is locked down: the pod must reach the collector's OTLP port, either
directly (NetworkPolicy allowance, collector host in `NO_PROXY`) or through the
egress proxy's allowlist. Otherwise exports fail and spans are dropped; the
session is unaffected. The daemon strips these vars from the agents it
launches, as on a machine.

## End-to-end check

`webui/e2e/otel-spawn-trace.spec.ts` (Playwright project `otel-trace`) clicks
Launch against a live local stack, collects every span in an in-process OTLP
sink, and asserts exactly one trace holds the chain above across three
services. It spawns a real session in `$OTEL_E2E_CWD` (default: the OS temp
dir) and kills it afterwards.

```sh
make local/demo
# a daemon enrolled against the local stack, exporting to the sink:
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318 ./cctui-daemon run
make local/otel-trace
```

`make local/otel-trace` recreates `cctui-server` with
`CCTUI_SERVER_OTLP_ENDPOINT=http://host.docker.internal:4318`, builds the
webui, and runs the spec against `vite preview` (which proxies `/api` to
`:8700`). Browser spans take the real path: page → `/api/v1/otlp` → server →
sink. The server image must contain the tracing code (`CCTUI_SERVER_IMAGE`).
A later `make local/up` recreates the server with export off.

The spec skips, never fails, when the server is not reachable, no admin token
is found, port 4318 is taken, or no daemon is online.

| Variable | Default | Purpose |
| --- | --- | --- |
| `OTEL_E2E_API` | `http://localhost:8700` | reachability probe |
| `OTEL_E2E_URL` | the `vite preview` URL | UI under test |
| `OTEL_E2E_SINK_PORT` / `LOCAL_OTLP_PORT` | `4318` | sink port |
| `OTEL_E2E_MACHINE` | first online machine | machine id or name to launch on |
| `OTEL_E2E_CWD` | OS temp dir | working directory of the spawned session |
