# Route authn/authz

Design notes for `crates/cctui-server-kernel/src/authz.rs`.

## Enforcement model

`add` attaches each route's [`Authz`] as a per-route request extension via
`route_layer`. A single [`authz_layer`] middleware, layered on the
authenticated `/api/v1` group AFTER `auth_middleware`, looks up that
extension and evaluates it against the request's [`AuthContext`]:

- a request that reaches the layer with **no** `Authz` extension is
  rejected `403` — **default deny**, the fail-closed backstop;
- otherwise the policy is evaluated (see [`Authz::enforce`]).

## Scope

The [`Authn`] axis only records how identity is proven for the coverage
test; it does not re-implement authentication (`auth_middleware` for
`/api/v1`, inline self-auth on the daemon/dispatcher/trigger/gateway
endpoints are untouched). Per-OBJECT ownership is centralized in the
[`Resource`] guard: single-object session routes and the machine-scoped fs
route declare [`Authz::Resource`], with in-handler owner checks gone (the
guard is authoritative). Routes whose authorization can't be a yes/no gate
— self-scoped list/search/stats endpoints (the `owner_filter()` SQL filter)
and batch endpoints (`filter_owned_ids`) — declare [`Authz::Authenticated`]
and keep their filter in the handler; they are enumerated in the coverage
test. A handful of single-object routes (accounts/dispatchers/prompts/keys)
also stay `Authenticated`/`Scope` because they fold ownership into the
mutating SQL's `WHERE` clause and return `404` (not `403`) for a cross-user
id — moving them onto the guard would change that client-visible
semantics, so they are intentionally left inline.

## Speaking for a person

An agent can read the key of the machine it runs on, so that key may not do what
counts as the person's word: write to a session (`/message`, a scheduled message,
`/auto-followup`, a draft's text) or change `/settings`. These routes declare
[`Authz::ByPerson`]; `/message` declares [`Authz::ByPersonOrClient`], since a
program writes to the sessions it started. An agent reaches another session with
the `CctuiSend` tool, which names it as the sender. What a machine key may still
start is a session in ask mode.

## cctuiverse

The owner API under `/cctuiverse/*`, `/rooms/{id}/cctuiverse/*` and
`/sessions/{id}/cctuiverse/*` refuses machine keys: `Human` on the first two
families, and an explicit check in the handler on the session routes, which
keep the session guard. Every handler also scopes the link, room or session to
the caller, so an admin gets the same `404` as anyone else. The server-to-server
routes under `/cctuiverse/v1` sit outside `/api/v1`: each request proves itself
with the link's Ed25519 signature (see `docs/cctuiverse.md`).

## The full authn × authz model

Two orthogonal, declarative axes are demanded per route:

- **Authn** — how identity is proven: [`Authn`] `{None, Bearer, BodyToken}`.
  `None` is `/health` only; everything else proves a principal. `Bearer`
  resolves from the `Authorization` header or the `HttpOnly` auth cookie.
- **Authz** — what the principal may do: [`Authz`] `{Public, Authenticated,
    Write, Human, HumanOrClient, HumanWrite, ByPerson, Scope, Resource, Custom}`.
  `ByPerson` puts a person's key in front of another policy: writes to presets
  and webhooks, which start sessions by themselves.

Scopes are checked before any object lookup, in one place
([`Authz::permits_scopes`]): `Authenticated` and `Resource` need `read`;
`Write` and `Resource(.., Write | Admin, ..)` also need a write-class scope
(`spawn` or `dispatch`, [`WRITE_SCOPES`]); `Scope(s)` needs exactly `s`;
`admin` implies all of them. A refusal at this step is a `403` whose JSON body
`{"error": "…"}` names the missing scope, or says that a person's key is needed.
The `/api/v1/ws` socket applies the same write
rule to messages and permission answers.

For an [`Authz::Resource(kind, action, id)`] route the guard
([`authorize_resource`]) evaluates THREE composable steps, all in one place so
no endpoint ever re-implements authorization:

1. **RBAC capability** ([`role_permits`]): may the principal's role exercise
   `(ResourceKind, Action)` at all? A write needs a write-class scope; this
   also covers the in-handler write gates (voice socket, body-named
   sessions). A future role→`(kind, action)` table slots in HERE with no
   per-endpoint change — the descriptor already names `kind` and `action`.
2. **Resource authorization** ([`Resource::authorize`]): may the principal
   act on THIS object? The default rule is `admin || owner(id) == principal`.
   Share grants compose here (see below).
   `SessionResult` is the `Session` rule plus one case: while no session row
   exists, the user of the id's dispatch record may read its result.
3. (Self-scoped list/search/stats endpoints can't be a yes/no gate; they
   declare [`Authz::Authenticated`] and apply `owner_filter()` in SQL.)

### Resource sharing

An admin may do everything, then ownership counts, then, for reading only, a
share. All three are in [`Resource::authorize`], so every [`Authz::Resource`]
route follows them without a check of its own. `resource_shares` holds the
grants (`use`, or `spawn` on a machine), each until it is revoked
(`crates/cctui-server-kernel/src/store/shares.rs`). Only the owner writes to a
shared machine or administers it. Sessions are not shareable.

Accounts and dispatchers have no `Resource` guard. Their handlers check the
owner and the shares in SQL, and so does a start on a shared machine, which
needs the `spawn` action. A shared dispatcher is only listed for the grantee.

## Client keys

A key of kind `client` is for a program, not a person. A person binds it to one
profile, one machine and one folder of theirs when they make it (`client` in
`POST /users/{id}/keys`), with an expiry of a year at most. Its rights come with
the kind (`client_key_scopes`: `read` and `spawn` within the owner's ceiling), not
from `key_acls`, where it has no rows. A key whose `client_keys` row is gone,
because its profile or machine was deleted, authenticates nothing.

- **Routes.** `confine`, ahead of every router, lets it reach only what
  [`client_route`] names and answers `403` to the rest, so a new route is closed
  to it until it is named there. A session route opens only for a session that
  `client_sessions` records for this very key: one it started, or a follow-up the
  server made of it. What a person starts from such a session is the person's.
- **Starting.** The body holds `prompt` and `name`; any other field is a `400`
  that names it. Account, model, effort and permission mode are the profile's, the
  session gets no `CctuiAgent`, and a machine that is away is an error, not a queue.
- **Socket.** `client_scope` checks each command and each event of `/api/v1/ws`:
  subscribing, watching text and messaging its own sessions, and nothing of any
  other session or of the user. The key is checked again on every command and
  every five seconds.
- **Text as it is written.** `watch_text` gives `text_delta` events of a session the
  key started. A background session of Claude Code sends them only while it runs
  over an account of cctui, since they are read off the model's answer in the
  gateway. They hold the words of the reply alone, no thinking, tool input or
  subagent, with secrets masked as in the finished message. A delta can be missing:
  the finished message is the truth and replaces them.
- **The same without a WebSocket.** `GET /sessions/{id}/text` answers a client key,
  and nobody else, with one JSON object per line for as long as the session runs
  (`curl -N`). The key goes in the `Authorization` header; a cookie or an address
  with the key in it is a `401`. The lines come through the socket's own reader and
  filters, and keep its JSON:
  - `{"type":"open","from":"now"}` first. A reader that comes in the middle of an
    answer gets no text of the model call under way, only its finished message, or,
    if the harness itself streams, the text from then on.
  - `text_delta`, a `stream` line whose `data` is a finished message (`text` without
    `kind`, or `reply`), and a `stream` line whose `data` is `turn_end`. No thinking,
    tool call, prompt or marker.
  - `{"type":"ended","session_id":"…","reason":"completed"}` when the session is
    over, then the answer closes. `reason` is the session's end reason or `archived`.
    A session that had ended before can be woken by a message, so there the reader
    waits; one that was archived is told so at once.
  - An empty line every 15 seconds.

  It also closes, without `ended`, when the key ends (within five seconds), when the
  server stops, and when lines were lost or the reader took none for ten seconds:
  connect again, and a `401` then says that the key is over. A key has four such
  streams open per server pod at most, one more is a `429`.
- **Answers.** It answers no question, plan or permission request. A message to a
  session that waits for one is a `409`, since the text would count as the answer,
  and one that opens on `/` or `!` is a `400`, since the harness would run it.
- **Folder trust.** Claude Code's trust dialog for exactly that folder, in a
  session such a key started, is accepted by the server. One about a repository is
  accepted only when the daemon says that the folder is its root, one that covers
  more goes to a person. Accepted once, the folder is trusted for every session
  there, also those of a person, and its own `permissions.allow` counts. Below a
  folder that is trusted already, or in a session that shows no dialog, an untrusted
  folder's `allow` does not count, its `deny` does.
- **Tools without asking.** `allowed_tools` names up to the tools of MCP servers that
  the key's sessions run without a question: `mcp__server__tool`, or
  `mcp__server__*` for all of one named server. Nothing wider, no tool of Claude
  Code itself, and none of cctui's own. The server puts them into the session's
  settings at each start and resume, so they hold in an untrusted folder too, and a
  revoked or expired key gives none any more. A `deny` of the profile or the folder
  is stronger. A key made without the list has none: make it anew to add one.

### Deleting its sessions for good

`delete_after_hours` of a key (1 to 8760, absent for never) deletes its sessions whole
that long after their last activity. A person sets it when the key is made or with
`PUT /users/{id}/keys/{kid}/purge`, looks at `GET` of the same path, which lists every
session of the key with what would become of it, and confirms with
`POST …/purge/confirm`. Nothing is deleted before that, and any change of the hours, the
profile, the machine or the folder takes the confirmation back.

The machine goes first: its daemon ends the worker, removes the job and deletes the
transcript, those of the subagents and the uploads. Only when it says done does the
server delete the rows, in the database function `purge_session`, which refuses by itself
for any other session. A machine that is away is asked again after 5 minutes, then twice
as long each time up to 12 hours; after 7 days the session is listed as `silent`. What
the session had used stays in the totals and limits of its accounts, without its id, and
one `session.deleted` event stays in the log.

A session stays when anything is unclear, with one of these as its `reason`:

| `reason`                                                                              |                                                                                                                                      |
| ------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| `not_quiet`, `running`, `open_prompt`                                                 | it is not over yet                                                                                                                   |
| `person_wrote`, `not_recorded`                                                        | a turn that the key did not send, or from before that was recorded                                                                   |
| `pinned`, `in_use`                                                                    | a person or another part of cctui holds on to it: a bookmark, a room, a timer, a schedule, an open to-do, a dispatch                 |
| `offspring`                                                                           | a child, fork or follow-up of it stays                                                                                               |
| `key_ended`, `key_changed`, `not_wanted`                                              | the key is revoked or over, or was changed after the session's last activity                                                         |
| `other_harness`, `other_machine`, `old_daemon`, `not_supported`                       | the deletion is not possible there                                                                                                   |
| `busy`, `unread`                                                                      | it was written to too lately (its last line counts, not the hourly touch of an open session), or holds more than the server has read |
| `not_found`, `other_id`, `link`, `foreign_job`, `bad_id`, `failed`, `late`, `unknown` | the machine did not find it as expected                                                                                              |

A note that a background task of the session ended counts as nobody's message if Claude Code
marks the turn so (`origin.kind`), the text is that note alone, and it names the task's
output in the session's own folder. Any other turn the key did not send, such as a monitor's
event, keeps the session (`person_wrote`).

It does not reach database backups and disk snapshots, exported traces, what the model's
provider keeps, what the session wrote into files and saved as context, or what other
sessions and programs, such as a journal, copied from it.

## Recent sign-in before a lasting credential or a passkey removal

A POST that hands out a credential outliving a browser session (a key, a token,
an enrolment, a rotated primary key, a new user), a PATCH that sets the scopes of
an account or a key (`can_dispatch` on `/admin/users/{id}` is one), and a DELETE
that removes a passkey, is registered with `Routes::add_step_up`. A passkey or
Cloudflare Access session that signed in more than 10 minutes ago gets a `403` with
`"code": "step_up_required"`, whether its key came as cookie or as bearer. The
web client answers with the passkey test (`/passkeys/test/*`), which marks the
session as signed in afresh, and repeats the request. Other kinds of key are
lasting credentials already and pass, as does everybody on a server without
`CCTUI_EXTERNAL_URL` and every user without a passkey.

### `Principal::Share` deeplink tokens (design only, not built)

Deeplink share tokens slot into the **Authn** axis without changing the real
[`AuthContext`] or auth flow. The plan:

- A new principal variant resolved by the authenticator:
  `Principal::Share { resource: ResourceKind, id: Uuid, action: Action,
    expires: DateTime }`. The token is minted for exactly one
  resource+action+object — least privilege.
- The guard checks the share principal against the route's declared
  [`Authz::Resource(kind, action, IdFrom)`]: the token is honored ONLY when
  `share.resource == kind && share.action permits action && share.id == the
    resolved id && now < share.expires`. It can do nothing else — a Share
  principal fails every other policy (other resources, other actions, scope
  gates, admin collections).
- For sensitive session data, DB-backed tokens (a `shares` row) are
  preferred over self-contained JWTs so a share is revocable.

This documents the extension point; `Principal::Share` is not added to
