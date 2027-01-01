---

title: API
description: Start sessions, send messages, read events and dispatch tasks from your own program.
---

Everything the web UI does goes through an HTTP API and a WebSocket. Your programs can use the same API. All paths start with `/api/v1` on your server.

The server describes itself. Both documents need no key:

- `/api/v1/openapi.json` lists every path, its method and the scope it needs. It does not describe the fields of requests and answers.
- `/llms.txt` is the same list as readable text.

## Sign in

For a program that only starts its own sessions, an administrator selects **New program key** in **Settings › Users & keys**, the user, **Keys**. It is bound to one profile, machine and folder. A start holds only `prompt` and `name`. `GET /sessions/<session id>/text` gives the text as it is written, one JSON object per line (`curl -N`). Details, also on deleting its sessions: [authz.md](https://github.com/DorskFR/cctui/blob/main/docs/authz.md#client-keys).

Make a key for your program. Open **Settings › Accounts**, section **Profile**, tab **Keys**, and select **New key**. An administrator finds the keys of every user, also their own, only under **Settings › Users & keys**. Give the key only the scopes it needs:

| Scope      | Allows                                                                |
| ---------- | --------------------------------------------------------------------- |
| `read`     | List and read sessions, machines and events                           |
| `spawn`    | Start, resume and fork sessions, and write to them                    |
| `dispatch` | Dispatch tasks, use the inbox, change webhooks, and write to sessions |
| `enroll`   | Add machines and dispatchers                                          |
| `admin`    | Everything, for all users                                             |

Most requests about a session need `read` too. The examples use two variables:

```sh
export CCTUI=https://cctui.example.com/api/v1
export CCTUI_KEY=<key>
curl -sS "$CCTUI/me" -H "Authorization: Bearer $CCTUI_KEY"
```

The answer shows your user and the scopes of the key.

## Start a session on a machine

Find the id of the machine:

```sh
curl -sS "$CCTUI/machines/resources" -H "Authorization: Bearer $CCTUI_KEY" |
  jq -r '.[] | "\(.machine_id) \(.name) \(.liveness)"'
```

Start the session. The body is a form, not JSON: a part named `request` holds the JSON. Each part with a file name is a file for the agent.

```sh
curl -sS "$CCTUI/sessions/spawn" \
  -H "Authorization: Bearer $CCTUI_KEY" \
  --form-string 'request={
    "machine_id": "<machine id>",
    "working_dir": "/home/alice/widgets",
    "prompt": "Run the tests and fix what fails.",
    "adapter_id": "claude-code",
    "permission_mode": "ask",
    "auto_account": true
  }' \
  -F 'files=@notes.txt'
```

| Field                                           | Meaning                                                           |
| ----------------------------------------------- | ----------------------------------------------------------------- |
| `machine_id`, `working_dir`                     | Where to start. Required                                          |
| `prompt`, `name`                                | First message and name of the session                             |
| `adapter_id`                                    | The harness. Default `claude-code`                                |
| `permission_mode`                               | `ask`, `auto`, `yolo` or `whip`. See [Permissions](/permissions/) |
| `model`, `effort`                               | Default: the choice of the harness                                |
| `account`, `pool`, `auto_account`, `no_account` | Who pays. See [Accounts](/accounts/)                              |

The answer is `202` with a `command_id` and a `status`. `dispatched` means that the machine has the order. `queued` means that the machine is offline. The session starts when it is back, for up to 24 hours.

`session_id` is only in a `dispatched` answer for Claude Code. For other harnesses, wait for the `command_result` event with your `command_id`, or find the session with `GET /sessions`. After `queued`, use `GET /sessions`: the start gets a new `command_id` and the session a new id. `POST /sessions/<command id>/discard` cancels a queued start.

## Send a message

```sh
curl -sS "$CCTUI/sessions/<session id>/message" \
  -H "Authorization: Bearer $CCTUI_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"content": "Now open a pull request."}'
```

The answer is `202`. `503` means that the machine is not connected. To send it later, add `"deliver_at": "<time>"`, a time such as `2030-01-31T09:00:00Z` that is at most 30 days ahead. The `status` is then `scheduled`.

`POST /sessions/<session id>/interrupt` stops the current turn. `POST /sessions/<session id>/kill` ends the agent.

## Read events

### Ask from time to time

```sh
curl -sS "$CCTUI/sessions/<session id>/conversation?after=0&order=asc&limit=200" \
  -H "Authorization: Bearer $CCTUI_KEY"
```

The answer is a list, oldest first. Each entry has a `type` such as `text`, `tool_call` or `tool_result`, and a `seq`. Use the last `seq` as the next `after`.

### Listen on the WebSocket

`/api/v1/ws` sends events as they happen. It accepts the key of a person, not of a machine. A program key sees only its own sessions there. Send the same `Authorization` header when you connect. This example uses the tool [websocat](https://github.com/vi/websocat):

```sh
websocat -H="Authorization: Bearer $CCTUI_KEY" wss://cctui.example.com/api/v1/ws
```

The `=` after `-H` is needed. Then send one JSON object per message:

```json
{ "type": "subscribe", "session_id": "<session id>" }
```

| Event `type`                   | Meaning                                                          |
| ------------------------------ | ---------------------------------------------------------------- |
| `stream`                       | A new transcript entry of a session you subscribed to, in `data` |
| `status`                       | The state of a session changed                                   |
| `permission_request`           | The agent waits for permission                                   |
| `ask_question`, `plan_request` | The agent waits for an answer or for a decision on a plan        |
| `command_result`               | An order such as a start succeeded or failed                     |
| `session_ended`                | The session ended, with a `reason`                               |
| `resync`                       | You missed events. Read the conversation again                   |
| `heartbeat`                    | Sent every 20 seconds. Ignore it                                 |

Other types exist. Ignore those you do not know. Only `stream` needs a subscription.

You can also send. A `message_ack` event with your `client_msg_id` says whether a message was accepted. The `behavior` is `allow` or `deny`:

```json
{
  "type": "message",
  "session_id": "<session id>",
  "content": "Go on.",
  "client_msg_id": "1"
}
```

```json
{
  "type": "permission_response",
  "session_id": "<session id>",
  "request_id": "<request id>",
  "behavior": "allow"
}
```

If the connection breaks, connect again, subscribe again, and read the entries after your last `seq`.

## Dispatch a task

A dispatch starts a throwaway worker through a dispatcher. See [Kubernetes](/kubernetes/). Use the key of a normal user: a worker started with the bootstrap admin token cannot connect.

```sh
curl -sS "$CCTUI/sessions/dispatch" \
  -H "Authorization: Bearer $CCTUI_KEY" \
  -H 'Content-Type: application/json' \
  -d '{
    "dispatcher": "kube",
    "session_id": "3f0c2c1e-6a51-4c7e-9b1a-5d2f8e7a9c10",
    "account": "claude",
    "timeout": 60,
    "notify_url": "https://ci.example.com/cctui",
    "notify_secret": "<long random text>",
    "payload": {
      "profile": "default",
      "task_id": "ticket-42",
      "prompt": "Fix ticket 42 and open a pull request."
    }
  }'
```

| Field                         | Meaning                                                                                                                  |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------ |
| `dispatcher`                  | Name of the dispatcher                                                                                                   |
| `session_id`                  | Your id for this task. Send the same id again after a network error: a worker that is still running is not started twice |
| `account`                     | Account or pool for the model. Without it, the default of the dispatcher                                                 |
| `timeout`                     | Minutes until the worker is stopped. Without it, the default of the dispatcher, one hour                                 |
| `notify_url`, `notify_secret` | Where the server reports the result, and the secret that signs the report                                                |
| `label_ids`                   | Ids of labels the session gets once its worker has started                                                               |
| `payload`                     | The task: `prompt`, `profile`, `model`, `effort`, `adapter`, `repo`, `task_id`, `env`                                    |

> [!NOTE]
> Use a UUID as `session_id`. With other text the server makes a new UUID for the session, and you must use the `session_id` of the first answer in later requests.

The answer is `202` with a `status`: `dispatched`, `queued` (with a `queue_position`), `deduplicated` (the worker already runs) or `redispatched` (an earlier run had ended, a new one starts).

### Get the result

```sh
curl -sS "$CCTUI/sessions/<session id>/result" -H "Authorization: Bearer $CCTUI_KEY"
```

`done` says whether the agent has finished, and `final_assistant_text` is its last message. While the task waits in a queue, the answer has `queued` and `queue_position`. Otherwise it is `404` until the worker has started. A worker that never starts stays at `404`, so set a time limit. A dispatch that got no answer is settled after about three minutes: a lost one is recorded as failed and reported to `notify_url`. `GET /dispatch-records/failed` shows why it failed.

### Get a report

With `notify_url`, the server sends a `POST` when the agent declares a result, or when the worker is lost:

```json
{
  "kind": "outcome",
  "task_id": "ticket-42",
  "session_id": "3f0c2c1e-6a51-4c7e-9b1a-5d2f8e7a9c10",
  "status": "success",
  "error": null,
  "message": "Opened PR 12\n\nAll checks pass.",
  "outcome": {
    "status": "result",
    "headline": "Opened PR 12",
    "body": "All checks pass.",
    "evidence": ["https://github.com/acme/widgets/pull/12"]
  }
}
```

`status` is `success`, `needs_input` or `failed`. For a lost worker the body has only `task_id`, `status` and `error`.

The agent declares a result with the `CctuiOutcome` tool, or with a last line that starts with `result:`, `needs input:` or `failed:`. Only the first declared result is reported. If it does neither and ends normally, no report is sent. Ask for this in your prompt, and check `/result` as well.

The header `X-CCTUI-Signature` is `sha256=` and the HMAC-SHA256 of the raw body, made with your secret. Check it before you trust the body:

```ts
import { createHmac, timingSafeEqual } from "node:crypto";

export function isValid(
  rawBody: Buffer,
  header: string,
  secret: string,
): boolean {
  const expected =
    "sha256=" + createHmac("sha256", secret).update(rawBody).digest("hex");
  const a = Buffer.from(expected);
  const b = Buffer.from(header);
  return a.length === b.length && timingSafeEqual(a, b);
}
```

Answer with a `2xx` status within 10 seconds. Otherwise the server tries again for more than two hours. The address must be public, resolve in DNS and use `https`, or the dispatch is refused with `400`. The operator can allow internal addresses with `CCTUI_WEBHOOK_ALLOWED_HOSTS`, as `host:port`.

## Send events to the inbox

The inbox delivers events to a session, or to a preset: a saved launch that you create under [Schedules](/launching/#schedules). The inbox puts events in order, joins several into one message, and waits while the agent works. The key needs `dispatch`.

```sh
curl -sS "$CCTUI/inbox/events" \
  -H "Authorization: Bearer $CCTUI_KEY" \
  -H 'Content-Type: application/json' \
  -d '{
    "preset": "triage",
    "topic": "ticket-42",
    "source": "webhook",
    "source_id": "delivery-8f1c",
    "body": "Ticket 42 moved to In Review."
  }'
```

| Field                      | Meaning                                                                                              |
| -------------------------- | ---------------------------------------------------------------------------------------------------- |
| `preset` or `session_id`   | The target, one of the two                                                                           |
| `topic`                    | Presets only: events with the same topic go to the same session                                      |
| `source`                   | `n8n`, `webhook`, `schedule`, `timer`, `outcome`, `approval` or `human`                              |
| `source_id`                | Your id of the event. Required for `n8n` and `webhook`. The same id is accepted once in 30 days      |
| `body`                     | What the agent reads, up to 64 KiB                                                                   |
| `payload`                  | Extra JSON up to 8 KiB, stored but not shown to the agent. Fields that look like secrets are refused |
| `not_before`, `expires_at` | Earliest and latest time of delivery                                                                 |

The answer is `202` with `accepted` or `deduplicated`. For `n8n` and `webhook`, a preset must accept external sources, or the answer is `403`. On a machine, such a preset must use the mode `ask` or `auto`. More than 60 events in an hour for one target pause it until you resume it.

## Receive signed webhooks

A service that has no cctui key can start a preset through a webhook. Create it on the **Webhooks** page. You get an address and a secret, which is shown once. The body must be a JSON object of up to 256 KiB, signed the way GitHub signs its webhooks:

```sh
body='{"action":"labeled","issue":{"number":42,"title":"Crash on start"}}'
sig=$(printf '%s' "$body" | openssl dgst -sha256 -hmac "<webhook secret>" | sed 's/^.* //')
curl -sS "$CCTUI/hooks/<webhook id>" \
  -H 'Content-Type: application/json' \
  -H "X-Hub-Signature-256: sha256=$sig" \
  -H 'X-Event: issues' \
  -H 'X-Delivery-Id: 8f1c2d' \
  -d "$body"
```

`202` means accepted. `200` with `duplicate` means that the delivery id or the same body was already accepted. The text of the webhook can use `{{event}}`, `{{delivery}}` and fields such as `{{payload.issue.title}}`.

A GitHub webhook works without extra code if its content type is `application/json`.

## Errors and limits

Most errors have a JSON body such as `{"error": "session not found"}`. A missing or wrong key (`401`) and a missing scope (`403`) have an empty body.

| Status       | Meaning                                                                                                                                                                                                 |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `400`, `422` | A field is wrong or missing. The message names it. For `422` it is plain text                                                                                                                           |
| `401`        | No key, or the key is not valid                                                                                                                                                                         |
| `403`        | The key lacks a scope, a dispatch policy forbids it, or only a person may do this: the key of a machine cannot write to a session, for example                                                          |
| `404`        | Not found, or the feature is turned off on this server                                                                                                                                                  |
| `409`        | The request does not fit the current state                                                                                                                                                              |
| `413`        | Too large                                                                                                                                                                                               |
| `429`        | Too many attempts. Wait a minute                                                                                                                                                                        |
| `502`, `504` | The dispatcher failed or did not answer. If it is offline, `502` comes after 45 seconds, so let your client wait for a minute. After `504` the worker may still start: send the same `session_id` again |
| `503`        | The machine is not connected                                                                                                                                                                            |

There is no general limit on requests. These actions have one: 30 wrong keys per minute from one address, and 30 calls per minute for each webhook (you can set 1 to 600). A webhook can also have a limit in dollars.
