---

title: MCP tools
description: Reference of the tools that cctui gives to an agent, with their parameters, results and limits.
---

cctui gives each agent it starts a set of tools. They let the agent start other sessions, write to them, ask you for something, or wake up later. The tools use the Model Context Protocol (MCP), which all supported harnesses understand. You install nothing. The MCP server is called `cctui`, so some harnesses show a tool as `mcp__cctui__CctuiAgent`.

You do not call the tools yourself. Ask for them in a message, for example "use CctuiTimer to check the build again in 20 minutes".

A tool always acts for the session it runs in. An agent cannot act as another session.

## Which tools an agent has

| Tool                                        | Purpose                            | Server feature   |
| ------------------------------------------- | ---------------------------------- | ---------------- |
| [CctuiAgent](#cctuiagent)                   | Start a session and use its answer | `child_sessions` |
| [CctuiAgentArchive](#cctuiagentarchive)     | Archive a child                    | `child_sessions` |
| [CctuiAgentDetach](#cctuiagentdetach)       | Hand a child over to the user      | `child_sessions` |
| [CctuiAgentAnswer](#cctuiagentanswer)       | Answer a prompt of a child         | `child_sessions` |
| [CctuiUsage](#cctuiusage)                   | Read limits and spending           | always on        |
| [CctuiPeers](#cctuipeers)                   | List reachable sessions            | `rooms`          |
| [CctuiSend](#cctuisend)                     | Write to a session                 | `rooms`          |
| [CctuiHistory](#cctuihistory)               | Read the conversation of a session | `rooms`          |
| [CctuiRoom](#cctuiroom)                     | Write to a room or read it         | `rooms`          |
| [CctuiUserActionAdd](#cctuiuseractionadd)   | Put a request on the user's list   | always on        |
| [CctuiUserActionTick](#cctuiuseractiontick) | Close such a request               | always on        |
| [CctuiOutcome](#cctuioutcome)               | Say how the work ended             | always on        |
| [CctuiTimer](#cctuitimer)                   | Wake up later                      | `automation`     |
| [CctuiSchedule](#cctuischedule)             | Start work again and again         | `automation`     |
| [CctuiSpeak](#cctuispeak)                   | Post a voice note                  | `voice`          |
| [CctuiContext](#cctuicontext)               | Keep and read notes                | `context`        |

All features are on unless the server's operator switches them off, see [Features](/features/). A tool whose feature is off is not offered. A session that you started outside cctui does not have the tools. A dispatched job that runs under a policy has them, but it cannot start children.

In the tables, "required" means that the call fails without the parameter.

## CctuiAgent

Starts a child session, waits for its turn to end, and returns its last message. Several calls at the same time run several children. See [Subagents](/subagents/) for limits, accounts and permissions.

There are three ways to call it:

- with `adapter`, `model` and `prompt`: start a new child
- with `session_id` and `prompt`: send a message to a child and wait again
- with `session_id` only: wait for a child that still runs, or get its last answer

| Parameter         | Type    | Default                       | Meaning                                                                                                                                                             |
| ----------------- | ------- | ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `adapter`         | string  | required for a new child      | Harness: `claude-code`, `codex`, `opencode`, `gemini`, `qwen`, `goose` or `antigravity`. It must be switched on for the machine.                                    |
| `model`           | string  | required                      | Model id for a new child. A child keeps its model, so with `session_id` the value is ignored. The tool still lists it as required, so agents send it in every call. |
| `prompt`          | string  | required for a new child      | The task or the message.                                                                                                                                            |
| `session_id`      | string  | none                          | A child that this session started before.                                                                                                                           |
| `effort`          | string  | harness default               | Reasoning effort. Claude Code: `low`, `medium`, `high`, `xhigh`, `max`. Codex: the same and `ultra`. OpenCode takes none. ACP agents: what their model list offers. |
| `agent_profile`   | string  | none                          | Name of a profile whose context the child gets, or of an OpenCode agent.                                                                                            |
| `permission_mode` | string  | mode of this session          | `ask`, `auto` or `yolo`. Not more permissive than this session.                                                                                                     |
| `name`            | string  | none                          | Name shown in the app.                                                                                                                                              |
| `budget_usd`      | number  | limit of this session, if any | Dollars this child may spend.                                                                                                                                       |
| `cwd`             | string  | folder of this session        | Working folder, on the same machine.                                                                                                                                |
| `room`            | string  | none                          | Id or name of a room this session is in. The child joins it. New children only.                                                                                     |
| `detached`        | boolean | `false`                       | Start a session of the user's own. The call returns at once and the answer is not delivered. New children only.                                                     |
| `hook_rules`      | list    | none                          | Extra hook rules for the child, see below. The rules of this session always stay.                                                                                   |
| `timeout_secs`    | integer | 1800                          | How long to wait, at most 7200.                                                                                                                                     |

A hook rule is a command that runs at an event. Exit code 2 blocks the action.

| Field          | Type    | Default  | Meaning                                                                   |
| -------------- | ------- | -------- | ------------------------------------------------------------------------- |
| `event`        | string  | required | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse` or `Stop` |
| `command`      | string  | required | Shell command                                                             |
| `tool`         | string  | `any`    | For tool events: `shell`, `file_edit`, `file_write`, `subagent` or `any`  |
| `timeout_secs` | integer | none     | 1 to 600                                                                  |

```json
{
  "adapter": "codex",
  "model": "<model id>",
  "prompt": "Review the changes in src/api. List problems with file and line.",
  "permission_mode": "ask",
  "budget_usd": 2
}
```

**Result:** the last message of the child and its session id. Text above 64 KiB is cut.

If the time runs out, the call returns an error, but the child goes on. Its answer then arrives as a message, for up to 6 hours, cut at 32 KiB. A call with `session_id` only returns more of it. If the child waits at a permission prompt, the call returns early and names the prompt.

## CctuiAgentArchive

Archives a child, or a child of a child. A running one is stopped, and its own children are archived with it. This frees its place in the child limit. A pinned session is refused.

| Parameter    | Type   | Default  | Meaning   |
| ------------ | ------ | -------- | --------- |
| `session_id` | string | required | The child |

**Result:** the archived session ids and the number of places in use.

## CctuiAgentDetach

Makes a direct child a session of the user's own. It keeps running, its answer is no longer delivered, and it cannot be undone. The place in the child limit stays taken until the user archives it. Not possible on a machine that exists only for one dispatched job.

| Parameter    | Type   | Default  | Meaning   |
| ------------ | ------ | -------- | --------- |
| `session_id` | string | required | The child |

## CctuiAgentAnswer

Allows or denies an open permission or folder-trust prompt of a direct child. It is refused unless the user has allowed it, see [Subagents](/subagents/#let-a-parent-answer-prompts). To allow something, the session itself must run in Yolo or Whip. Questions and plans cannot be answered.

| Parameter    | Type    | Default  | Meaning                                                |
| ------------ | ------- | -------- | ------------------------------------------------------ |
| `session_id` | string  | required | The child                                              |
| `request_id` | string  | required | The prompt, as shown by `CctuiPeers` or `CctuiHistory` |
| `allow`      | boolean | required | `true` to allow, `false` to deny                       |

## CctuiUsage

Shows the account of the session, its usage limits, the spending of the session, the child places in use, and which models are blocked by a limit now.

| Parameter | Type   | Default       | Meaning                 |
| --------- | ------ | ------------- | ----------------------- |
| `model`   | string | current model | Ask about another model |

**Result:** one line of summary, then all values as JSON. A session without a cctui account gets an error, because cctui does not limit it.

## CctuiPeers

Lists the sessions that this one can reach. No parameters.

**Result:** for each session the id, name, harness, machine, state (`live`, `ended` or `archived`) and relation. A session that waits for an answer is marked with its prompt. At most 200 sessions of the own server are listed.

| Relation                     | Meaning                                                            |
| ---------------------------- | ------------------------------------------------------------------ |
| `parent`, `child`, `sibling` | Same family of sessions                                            |
| `room`                       | In the same room                                                   |
| `earlier-child`              | Child of an earlier session that this one continues. Reading only. |
| `remote`                     | On another server, with an id like `remote:<id>`                   |
| `remote-room`                | A room on another server. Write to it with `CctuiRoom`.            |

## CctuiSend

Sends a message to another session, where it starts a turn. The call does not wait for an answer. The other agent answers with its own `CctuiSend` if it wants to.

| Parameter    | Type   | Default  | Meaning                     |
| ------------ | ------ | -------- | --------------------------- |
| `session_id` | string | required | A session from `CctuiPeers` |
| `message`    | string | required | The text, at most 32 KiB    |

**Limits:** 10 messages a minute for each session, together with room posts. An ended or archived session cannot get messages. The text must not contain cctui's own markers.

**Result:** delivered. For a session on another server the message can also be queued, or held for review by the user. See [Linked servers](/linked-servers/).

## CctuiHistory

Reads the conversation of another session, also of an archived one. The user sees that it was read.

| Parameter    | Type            | Default    | Meaning                                                                                                            |
| ------------ | --------------- | ---------- | ------------------------------------------------------------------------------------------------------------------ |
| `session_id` | string          | required   | A session from `CctuiPeers`, or the own id                                                                         |
| `limit`      | integer         | 200        | Number of events, at most 1000                                                                                     |
| `before`     | integer         | none       | Only events older than this number, to page back                                                                   |
| `after`      | integer         | none       | Only events newer than this number, oldest first                                                                   |
| `roles`      | list of strings | all        | For example `["user", "assistant"]`                                                                                |
| `format`     | string          | `markdown` | `markdown` or `json`                                                                                               |
| `thread`     | boolean         | `false`    | Read this session and all earlier ones it continues. Shows only user and assistant messages unless `roles` is set. |
| `cursor`     | string          | none       | With `thread`: the value from the previous page                                                                    |

The roles are `user`, `context`, `assistant`, `peer`, `thinking`, `tool`, `result`, `mcp`, `error`, `summary`, `compact` and `system`.

**Limits:** 30 calls a minute, and about 64 KiB of text for each. A longer page is cut and tells how to get the rest. A session on another server can be read only if its owner shares the conversation. For those, only `before` and `limit` have an effect.

## CctuiRoom

Works with a room that the user put this session in. See [Peers and rooms](/rooms/).

| Parameter | Type   | Default             | Meaning                                                  |
| --------- | ------ | ------------------- | -------------------------------------------------------- |
| `action`  | string | required            | `post`, `peek` or `members`                              |
| `message` | string | required for `post` | The text, at most 32 KiB                                 |
| `room_id` | string | the only room       | Id or name. Required if the session is in several rooms. |

- `post` starts a turn in every other live session of the room. The result names the sessions that were not reached. They do not get the message later.
- `peek` reads messages of the room, at most 200.
- `members` lists the sessions and says how many a post would reach.

## CctuiUserActionAdd

Puts one thing that the agent needs from the user on a list. The list is shown as a card in the conversation. The call does not wait.

| Parameter  | Type    | Default  | Meaning                                                                        |
| ---------- | ------- | -------- | ------------------------------------------------------------------------------ |
| `title`    | string  | required | One line, cut at 120 characters                                                |
| `detail`   | string  | none     | Markdown: why, the command to run, links                                       |
| `kind`     | string  | `action` | `action` (do something), `input` (tell something) or `decision` (choose)       |
| `blocking` | boolean | `false`  | The agent cannot go on without it. Notifies the user like a permission prompt. |
| `options`  | list    | none     | Two to four answers to tap, each with `label`, `description` and `recommended` |
| `multi`    | boolean | `false`  | Several of the `options` can be chosen                                         |

**Result:** the id of the item and the whole list, with what the user already ticked. The same open title is not added twice. A session holds at most 50 items.

## CctuiUserActionTick

| Parameter | Type   | Default  | Meaning                                |
| --------- | ------ | -------- | -------------------------------------- |
| `id`      | string | required | The item                               |
| `status`  | string | required | `done` or `dropped` (no longer needed) |
| `note`    | string | none     | Short remark                           |

**Result:** the whole list.

## CctuiOutcome

Says how the work of the session ended. The headline is shown on the session in the list. A new call replaces the old outcome. For a dispatched job, the job's callback delivers the first outcome. A later call does not change it.

| Parameter  | Type            | Default  | Meaning                                                         |
| ---------- | --------------- | -------- | --------------------------------------------------------------- |
| `status`   | string          | required | `result` (done), `needs_input` (the user must help) or `failed` |
| `headline` | string          | required | First line only, cut at 200 characters                          |
| `body`     | string          | none     | Markdown, cut at 16,384 characters                              |
| `evidence` | list of strings | none     | Links or paths, at most 20                                      |

## CctuiTimer

Sends the session a message at a later time. The agent sets the timer and ends its turn.

| Parameter    | Type    | Default  | Meaning                                               |
| ------------ | ------- | -------- | ----------------------------------------------------- |
| `delay_secs` | integer | required | 60 seconds to 30 days (2,592,000)                     |
| `prompt`     | string  | required | What the agent reads when it wakes up, at most 16 KiB |

What happens depends on the delay. The border is about 58 minutes for Claude Code, 28 minutes for GPT-5.6 and later, and 3 minutes for other models. Below it, the model provider still has the conversation in its cache.

- **Short delay:** the same session wakes up. It has one such timer, and a new one replaces it. After six wakes without a message from a person, the next timer is refused.
- **Long delay:** the session is archived shortly after the call. At the given time a new session starts with a summary of the old one and gets the prompt. A pinned session is not archived and gets the prompt itself.

```json
{
  "delay_secs": 1200,
  "prompt": "Check whether the build of acme/widgets has finished. If it failed, read the log."
}
```

## CctuiSchedule

Reads and changes the user's schedules: work that starts in a new session each time, without the agent. An agent that only wants to wake up itself uses [CctuiTimer](#cctuitimer).

| Action                                          | What it does                                | Needs your approval |
| ----------------------------------------------- | ------------------------------------------- | ------------------- |
| `list`, `show`                                  | Read the schedules                          | no                  |
| `create`, `update`, `pause`, `resume`, `delete` | Change a schedule                           | yes                 |
| `run_now`                                       | Start one run of a schedule                 | no                  |
| `once`                                          | Start one session at a time, within 30 days | no                  |

| Parameter         | Default             | Meaning                                                                                                                    |
| ----------------- | ------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `schedule`        | none                | Name or id. Required except for `list`, `create` and `once`.                                                               |
| `name`            | none                | Required for `create`                                                                                                      |
| `prompt`          | none                | Required for `create` and `once`, at most 8000 characters                                                                  |
| `times`           | none                | `every day at 07:17`, `every weekday 9:00`, `every monday and friday 18:30`, `every 2 hours`, or a cron line with 5 fields |
| `at`              | none                | For `once`: `in 2 hours`, `tomorrow 07:00`, `2026-12-31 18:30` or an RFC 3339 time                                         |
| `timezone`        | the user's          | The zone of your quiet hours, else of the schedule you changed last                                                        |
| `machine`         | the session's       | Name or id of a machine of the user                                                                                        |
| `working_dir`     | the session's       | Absolute path                                                                                                              |
| `adapter`         | the session's       | The harness                                                                                                                |
| `model`, `effort` | the session's model | `model` is required with another harness                                                                                   |
| `permission_mode` | the session's       | `ask`, `auto` or `yolo`, never more than the session has                                                                   |

A change becomes an item with "Approve" and "Reject" on your list. It shows the times in words, the next three runs, what starts and where, and the old values. It takes effect a few seconds after you approve, when the answer can no longer be taken back, also if the session has ended by then. An answer in your own words changes nothing.

The setting `schedulesWithoutAsking` lets your sessions change schedules without asking. It is off by default, and only a person can turn it on.

`run_now` and `once` count against the agent's limits for [CctuiAgent](#cctuiagent). The session they start is yours, not a child, so its answer does not go back to the agent.

Children, dispatched jobs and sessions that a client key started can only list and show schedules, without the prompts.

```json
{
  "action": "create",
  "name": "Disk check",
  "prompt": "Check the free space on every disk of this machine. Report only what is over 85%.",
  "times": "every day at 07:17"
}
```

## CctuiSpeak

Posts a voice note with its text into the conversation. It needs a speech service on the server, see [Voice](/voice/). Without one, the call returns an error.

| Parameter    | Type    | Default                        | Meaning                                                                        |
| ------------ | ------- | ------------------------------ | ------------------------------------------------------------------------------ |
| `text`       | string  | required                       | Plain sentences, at most 4096 characters                                       |
| `voice`      | string  | voice of the session or server | Voice id                                                                       |
| `when_quiet` | boolean | `false`                        | Also say it in a running voice call when nobody talks. At most 600 characters. |
| `needs_user` | boolean | `false`                        | With `when_quiet`: the agent waits for the user, so this comes first.          |
| `replaces`   | boolean | `false`                        | With `when_quiet`: drop what this session queued before and was not heard.     |

**Result:** the length of the note. A session holds at most 500 notes.

## CctuiContext

Reads and saves notes for later sessions. See [Rules, memories and prompts](/context/).

| Parameter | Type            | Default                        | Meaning                                                                                                                                              |
| --------- | --------------- | ------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `action`  | string          | required                       | `list`, `show`, `save` or `attach`                                                                                                                   |
| `kind`    | string          | `memory` for `show`            | `memory`, `rule` or `prompt`. Filters `list`. Required for `save`, where only `memory` and `rule` are allowed.                                       |
| `name`    | string          | required for `show` and `save` | 1 to 64 characters: `a` to `z`, `0` to `9` and dashes                                                                                                |
| `title`   | string          | the name                       | At most 120 characters                                                                                                                               |
| `body`    | string          | required for `save`            | Markdown. At most 4 KiB for a rule, 64 KiB for a memory.                                                                                             |
| `match`   | object          | matches everything             | When the item applies: lists named `machines`, `groups`, `paths`, `labels`, `adapters`. All given lists must match, and one entry of each is enough. |
| `mode`    | string          | `create`                       | `create`, `replace` or `append`                                                                                                                      |
| `names`   | list of strings | required for `attach`          | Memories to add to this session. The result names the file to read.                                                                                  |

A saved memory is active at once. A rule works only after the user approves it. The same is true for everything a dispatched job saves. An agent cannot delete items. A session can save 20 times an hour, and a user can have 200 items.

## Preview of a local web server

There is no tool for this. An agent uses a command in its shell. It works only if the server has a preview host, see [Configuration](/configuration/).

```sh
cctui-daemon preview open --port 5173
```

The command prints the address of the preview. `cctui-daemon preview close --port 5173` ends it.
