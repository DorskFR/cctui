# Claude-code harness modes: `bg`, `oneshot`, `sdk`

The `claude-code` adapter can run `claude` in one of three **modes**. A mode is
an internal driver choice _inside_ the `claude-code` adapter — it does **not**
change the `adapter_id`, so switching modes never re-keys or orphans existing
sessions. The server sends the same mode-agnostic
`AdapterCommand`/`AdapterEvent` verbs (Spawn / Reply / Kill / Fork / Interrupt /
SetModel / …) regardless of mode; only the daemon-side driver differs.

The active mode is a **per-user** setting, `user_settings.data.harnessMode` ∈
{`bg`, `sdk`, `oneshot`} (default `bg`). On change it is bridged into
each owned daemon's `DaemonAdapterConfig.config["mode"]` and pushed as a fresh
Reconcile, so every connected daemon picks up the new mode live. A
per-machine `adapters_enabled.config` may still override for machine pinning.

Driver selection lives in `crates/cctui-daemon/src/adapters/claude_code/mode.rs`
(`Mode::from_config`), which maps the string to `Mode::Bg` /
`Mode::Oneshot` / `Mode::Sdk` (plus the legacy UDS listener).

---

## 1. What each mode is

### `bg` (default) — `claude daemon` + control-socket PTY worker

Driver: `control.rs` (`control::Driver`). The daemon talks to a long-lived
`claude daemon` over its control socket and spawns/observes background (`--bg`)
PTY workers. Status/tempo/detail come from polling the daemon's `list` plus
reading `~/.claude/jobs/<short>/state.json`; message/tool/token events come from
**tailing the on-disk JSONL transcript** and normalizing each line through
`transcript::parse_line`.

- **Observability / transcript story:** rich, but **disk-coupled**. It depends
  on `state.json` (status, `resumeSessionId`, cwd) and the JSONL transcript
  file being present and tailed. This is the historical strength that made
  `--bg` win over `-p` (a `-p` run never registered in `state.json`, so no
  transcript surfaced).
- Multi-turn is native: the worker idles awaiting input between turns; no
  respawn per reply.

A permission question waits in cctui for up to a day, and meanwhile the session's
own terminal does not show it: answer it in cctui, or press Esc there to stop the turn.

### `oneshot` — `claude -p … --resume` per turn

Driver: `oneshot.rs` (`OneshotDriver`). Each **turn** is a fresh, transient
`claude --print --output-format stream-json --verbose` child:

- **Spawn:** `claude -p <prompt> … --session-id <pre-minted uuid>` in the
  session cwd. The pre-minted id flows from `Spawn.session_id` exactly as `bg`
  uses it so the gateway-token binding stays intact.
- **Reply:** re-invoke `claude -p <text> --resume <session_id>` — a **new child
  per turn**, keyed on the same session id.
- On the terminal `result` frame it emits an idle `Status` (not
  `SessionEnded`), so the conversation stays resumable, mirroring how `--bg`
  idles awaiting input. A failed turn surfaces `SessionEnded{Crashed}`.
- **Observability / transcript story:** events are read **directly** from the
  child's stdout stream-json frames via `streamjson::parse_stream_line` — **no
  `state.json` and no transcript-tail dependency**. Resume still relies on
  claude's own on-disk conversation store (`--resume <id>`).

### `sdk` — persistent stream-json child

Driver: `headless.rs` (`SdkDriver`). The daemon owns **one long-lived** `claude
--print --input-format stream-json --output-format stream-json --verbose` child
**per session**, driven the way the Claude Agent SDK's streaming-input mode is
(direct wire, no TS/Python SDK sidecar):

- **Spawn:** launch the persistent child with the pre-minted `--session-id` and
  send the first user turn on stdin.
- **Reply / SendMessage:** write a `{"type":"user",…}` envelope to the child's
  stdin — **no respawn**. The `result` frame is a _turn boundary_, not process
  exit; the child stays alive awaiting the next stdin turn.
- **Interrupt:** `control_request{subtype:"interrupt"}` on stdin (child stays
  alive).
- **SetModel:** in-place via `control_request{subtype:"set_model"}` when a model
  is given; effort-only changes have no control lever and fall back to "fork to
  change model".
- **Crash recovery:** on-demand **cold-resume** — a dead child (crash / daemon
  restart) is relaunched with fresh fail-closed gateway env on the next
  Reply/Resume (`--resume <id>`), not eagerly restarted by a ticker (eager
  restart risks a 401 relaunch loop).
- **Observability / transcript story:** structured events straight off stdout
  via the shared codec — **no `state.json`, no transcript tail**. Resume uses
  claude's on-disk conversation (`--resume`).

Both headless drivers reuse the same ask/permission **hook listener** the `bg`
driver uses (`super::run_hook_listener`): headless runs fire
`PreToolUse`/`AskUserQuestion` hooks via an injected `--settings` file, and the
`PermissionResponse` decision is carried by the hook's bidirectional long-poll.
Ask/Plan forms don't render headless, so they surface as the existing live
cards.

---

## 2. Fidelity matrix

| Capability                   | `bg`                                             | `oneshot`                                               | `sdk`                                                   |
| ---------------------------- | ------------------------------------------------ | ------------------------------------------------------- | ------------------------------------------------------- |
| Multi-turn without respawn   | Yes (idle PTY worker)                            | **No** — new `claude -p` child per turn (`--resume`)    | Yes (persistent child; `result` = turn boundary)        |
| Native `TokenUsage` events   | Yes (transcript tail → `transcript::parse_line`) | Yes (assistant frames → shared codec)                   | Yes (assistant frames → shared codec)                   |
| Native `SessionModel` events | Yes (transcript)                                 | Yes (`system`/init + per-assistant model)               | Yes (`system`/init + per-assistant model)               |
| Permissions / Ask / Plan     | `--settings` hook + PTY keystroke fallback       | `--settings` hook only (no PTY fallback)                | `--settings` hook only (no PTY fallback)                |
| Interrupt                    | control socket / worker                          | terminate the in-flight `-p` child (== Kill)            | `control_request{interrupt}` (child stays alive)        |
| Fork                         | Yes                                              | `--resume <parent> --fork-session --session-id <child>` | `--resume <parent> --fork-session --session-id <child>` |
| Resume                       | Yes (from `state.json` / `--resume`)             | Yes (`--resume`, no-op empty turn)                      | Yes (cold-launch `--resume`, no user turn)              |
| SetModel in place            | No — fork to change model                        | No — fork to change model                               | **Yes** (model only; effort-only → fork)                |
| Crash recovery               | daemon supervises worker                         | none needed (child is per-turn)                         | on-demand cold-resume w/ fresh gateway env              |
| `state.json` dependency      | **Yes** (status + resume + cwd)                  | **No**                                                  | **No**                                                  |
| Transcript-file dependency   | **Yes** (event source)                           | No (events from stdout)                                 | No (events from stdout)                                 |

---

## 3. Metering / cost findings

### Why the gateway is what matters

cctui does **not** run workers against Anthropic directly. Every mode launches
`claude` with `ANTHROPIC_BASE_URL` + `ANTHROPIC_AUTH_TOKEN` pointing at cctui's
**own gateway** (OAuth-account passthrough, minted per session via
`resolve_launch_env` → `server.gateway_env`, fail-closed). So how a
run is metered/billed depends on **how the gateway and the bound account treat
the traffic**, not on any consumer-plan page or on whether the CLI was invoked
as `-p` vs `--bg`. The transport shape (PTY worker vs `-p` vs persistent
stream-json) does not by itself change which credit pool is drawn — that is a
property of the account/gateway, and must be confirmed first-hand.

### Historical context (why `bg` was chosen)

The worker moved from `claude -p` to `claude --bg` for two reasons:

1. **Observability** — `-p` never registered in `state.json`, so no transcript
   surfaced. Stream-json output now gives the daemon structured events directly,
   removing this reason for the headless modes.
2. **Billing** — `-p` "billed as API" while `--bg` "rode the subscription." The
   Anthropic headless/SDK metered-billing split announced **2026-06-15 was
   paused**, so reason (2) is currently **moot**.

> **Re-verify if the billing split un-pauses.** If Anthropic re-enables the
> headless/SDK metered-billing split, the `-p`/stream-json paths (`oneshot`,
> `sdk`) could once again be metered differently from the interactive `--bg`
> path even through the gateway. Re-run the measurement below before trusting
> the "no difference" conclusion.

### Measurement method (to run)

The empirical live-metering measurement has **not yet been run**. Do not quote
numbers until it is. Method:

1. Pick a dedicated **test** OAuth account bound through the gateway.
2. Run an **identical** short task (same prompt, same cwd, same model/effort)
   three times, once under each `harnessMode` (`bg`, `oneshot`, `sdk`), each
   against that test account through the gateway.
3. For each run capture the gateway/account signal: gateway request logs, the
   account usage-window delta (the same windows the UI surfaces), and any
   provider-side usage counter — before vs after.
4. Compare: confirm `oneshot`/`sdk` do **not** silently draw from a different
   pool than `bg` today, and record the per-mode delta.

### Results (to be measured)

| Mode      | Metered pool observed | Usage-window delta | Notes    |
| --------- | --------------------- | ------------------ | -------- |
| `bg`      | _to be measured_      | _to be measured_   | baseline |
| `oneshot` | _to be measured_      | _to be measured_   |          |
| `sdk`     | _to be measured_      | _to be measured_   |          |

---

## 4. TokenUsage / SessionModel parity (from the code)

The soft limit and the usage windows depend on each mode
emitting `AdapterEvent::TokenUsage` and `AdapterEvent::SessionModel`. All three
modes converge on the **same normalizer**, so parity holds:

- **`bg`** — tails the on-disk JSONL transcript and runs each line through
  `transcript::parse_line`. That function emits `TokenUsage` from an assistant
  message's `usage` block (`input_tokens`, `output_tokens`,
  `cache_read_input_tokens`, `cache_creation_input_tokens`) — one row per
  message, skipped when all four are zero — and `SessionModel` from the
  message's `model`.
- **`oneshot`** — each `-p` child's stdout goes through
  `streamjson::parse_stream_line`. `assistant`/`user` frames carry the same
  `message` shape as transcript lines and are handed to the **same**
  `transcript::parse_line`, so `TokenUsage` maps identically; `SessionModel`
  comes both from the `system`/init frame's `model` and per-assistant model.
- **`sdk`** — identical: the persistent child's stdout runs through the same
  `streamjson::parse_stream_line` → `transcript::parse_line`, plus the init
  frame's `SessionModel`.

Verdict: **all three modes emit `TokenUsage` and `SessionModel`**, so the
soft-limit and usage windows keep working across modes.

### Follow-ups (flagged, not fixed here)

- **`result`-frame usage is not parsed.** `streamjson`'s handling of the
  `result` frame reads only `subtype`/`is_error` for the end reason; it ignores
  the cumulative `usage` / `total_cost_usd` the CLI reports there. This is
  consistent with `bg` (per-assistant-message accounting, no double count), but
  if a future assistant frame ever omits `usage` while the `result` frame
  carries the only totals, headless modes would under-count. Worth a reconcile
  check once live metering is measured.
- **Stale `#![allow(dead_code)]` note in `streamjson.rs`.** The module header
  still says the codec is "not yet wired into a live driver," but `oneshot` and
  `sdk` now consume it. Cosmetic — update the comment.
- **`stream_event` deltas are intentionally dropped** (the coalesced
  `assistant` frame is the source of truth). No token impact, but note that any
  usage that ever appeared _only_ on a delta would be missed.
- **`sdk` `can_use_tool` stdio channel** is not wired — permissions go through
  the shared `--settings` hook path instead. No token/model parity impact;
  noted for completeness.

---

## 5. When to pick which

- **`bg` (default, recommended).** The safe default. Most battle-tested,
  supports the PTY keystroke permission fallback and the full observability
  story. Choose it unless you have a specific reason not to. Its cost is the
  `state.json` + transcript-file coupling.
- **`sdk`.** Best headless option when you want persistent multi-turn without
  disk coupling: structured events straight off stdout, in-place `set_model`,
  interrupt without teardown, on-demand crash cold-resume. Prefer over
  `oneshot` for interactive, long-lived conversations.
- **`oneshot`.** Simplest, most stateless: one `claude -p` per turn, no
  long-lived child to supervise. Good for short, one-and-done or scripted
  tasks. Every reply pays a fresh process launch, and there is no PTY keystroke
  permission fallback (permissions must be answered via the hook path).

For anything where metering certainty matters, keep `bg` until the §3
measurement is done — and re-check if the billing split un-pauses.

---

## 6. Hook enforcement per harness (probed 2026-11-04)

Claude Code 2.1.318, codex-cli 0.166.0. Codex cases run against a scripted mock Responses API, with hooks injected the way the daemon
does it (`thread/start` `params.config.hooks` + `bypass_hook_trust = true`).

| #   | Question                                            | Claude Code                                                                                                                                                                                                                                                                                                                | Codex                                                                                                                                                                                                                                                                                                                                                                                    | Workaround                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| --- | --------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 1   | Spawned agents run the parent's hooks               | **Yes**: an Agent-tool subagent's Bash fires the `--settings` PreToolUse (with `agent_id`) and is blocked                                                                                                                                                                                                                  | **Yes**: a `spawn_agent` child inherits `params.config.hooks` and `bypass_hook_trust`; its PreToolUse fires (parent `session_id`, child `agent_id`) and exit 2 blocks. A repo-defined agent role whose `config_file` sets `features.hooks = false` does not shed them                                                                                                                    | none needed                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| 2   | Injected hooks add to, or replace, file hooks       | Add: `--settings` hooks and project hooks both run                                                                                                                                                                                                                                                                         | Add: user `hooks.json`, project `.codex/hooks.json` and injected hooks (source `sessionFlags`) all run. `bypass_hook_trust` also runs **untrusted** user/project hooks. **Not add-only**: `features.hooks = false` in a trusted project's `.codex/config.toml`, or in `$CODEX_HOME/config.toml`, drops every hook including the injected ones (an untrusted project's config is ignored) | send `features.hooks = true` in `params.config` (or launch with `--enable hooks`); both outrank project and user config                                                                                                                                                                                                                                                                                                                                                                                            |
| 3   | A repo/user setting switches off `--settings` hooks | **Yes, hole**: `disableAllHooks: true` in project `settings.json`, `settings.local.json` or user `settings.json` silences them. `allowManagedHooksOnly` in a project file is ignored                                                                                                                                       | n/a (see row 2)                                                                                                                                                                                                                                                                                                                                                                          | put `"disableAllHooks": false` in the `--settings` file (outranks project/local/user); `--setting-sources` also excludes the offending layer                                                                                                                                                                                                                                                                                                                                                                       |
| 4   | Codex JSON decisions match Claude's                 | reference behaviour                                                                                                                                                                                                                                                                                                        | PreToolUse `permissionDecision: "deny"` blocks and feeds the reason to the model. `additionalContext` reaches the model from SessionStart, UserPromptSubmit and PostToolUse. Stop `decision: "block"` continues the turn (second Stop has `stop_hook_active`). **`"ask"` is unsupported and fails open: the tool runs.** A hook that exits 1 or prints invalid JSON also fails open      | map `ask` → `deny` in the Codex converter; shims must exit 2 on internal errors                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| 5   | MCP tool calls reach PreToolUse                     | supported (not re-probed)                                                                                                                                                                                                                                                                                                  | **Yes**: `tool_name: "mcp__<server>__<tool>"`; exit 2 and JSON deny both stop the call before the server sees it. **Hole**: `write_stdin` into an interactive `exec_command` session never fires PreToolUse, so a `Bash` content guard sees `bash -i` but not the commands typed into it                                                                                                 | No launch switch removes `write_stdin` while a shell tool exists: `features.unified_exec = false` falls back to the model's catalog shell type, which is still `exec_command` + `write_stdin`, and only `features.shell_tool = false` (no shell at all) drops it. Codex rejects non-empty `write_stdin` into a session opened with `tty: false`, so next to every shell guard the converter adds `cctui-daemon hook-shim no-interactive-shell`, which refuses commands that open an interactive program (steering) |
| 6   | The agent edits hook config mid-session             | **Hole**: an agent-written `disableAllHooks: true` in `.claude/settings.json` takes effect on the **next turn of the same process** and on every `--resume`. The `--settings` file is not reloaded in-process but is re-read by every relaunch, and it sits agent-writable in `~/.config/cctui/hook-settings-<short>.json` | Hooks are snapshotted per thread at `thread/start`: mid-thread edits (adding or disabling) do nothing. Every **new thread** on the same app-server reads the edited project/`$CODEX_HOME` config, so an agent-written `features.hooks = false` persists to future sessions                                                                                                               | Claude: `"disableAllHooks": false` in `--settings`, and regenerate the settings file on every launch/resume (or pass it as inline JSON). Codex: `features.hooks = true` in `params.config`                                                                                                                                                                                                                                                                                                                         |

**Verdict.** As shipped today, inherited hooks are **steering, not enforcement**, on both harnesses: a repo,
user or agent-written setting turns them off (Claude rows 3 and 6, Codex rows 2 and 6). With the row workarounds applied,
config tampering stops working and inheritance holds on both harnesses (row 1). Claude hooks are then
enforcement against a config attack, but a hook that crashes still fails open. Codex hooks stay **steering** for shell
content because of `write_stdin` (row 5) and fail-open errors (row 4). Neither harness can stop an
obfuscated shell command from defeating a content-matching guard. Enforcement still has to come from
the exec-interception/sandbox layer.

### Guard steering shims

Each shim turns its harness's pre-tool callback into `POST $CCTUI_GUARD_URL/check?dialect=…` and adds
no logic of its own. They live in `deploy/guard-shims/` and fail closed: only an explicit guard allow lets
the call run. A deny, an `ask`, an unset `CCTUI_GUARD_URL`, an unreachable or hung guard (10 s,
`CCTUI_GUARD_TIMEOUT`), a non-2xx answer, an unreadable answer and malformed hook input all block. The guard's
deny reason reaches the model verbatim, which is the steering channel. Only Claude's shim can also just
watch: then it refuses nothing and stops nothing, whatever fails.

| Shim                              | Seam                                                                  | Covers                                                                                                                                                                                | Blocks with                                                                                                                                                                                                                                                            |
| --------------------------------- | --------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `opencode/plugins/cctui-guard.js` | `tool.execute.before` plugin, `dialect=opencode`                      | every OpenCode tool. Built-in names are sent as Claude's (`bash` → `Bash`, `edit` → `Edit`, …, `filePath` also as `file_path`) so guard rules match. MCP tools pass through unchanged | a thrown `Error` whose message is the reason                                                                                                                                                                                                                           |
| `codex/pretool.sh`                | `PreToolUse` in `$CODEX_HOME/hooks.json`, no matcher, `dialect=codex` | `Bash`, `apply_patch`, `mcp__<server>__<tool>`, verbatim                                                                                                                              | exit 2, reason on stderr. `ask` is never emitted (row 4)                                                                                                                                                                                                               |
| `claude/pretool.sh`               | `PreToolUse` command hook, `dialect=claude`                           | every Claude tool                                                                                                                                                                     | exit 2, reason on stderr. The worker registers it **watching** by default: what a step forbids is logged as `WATCH [Step n] … would be refused` and as verdict `watch` in the decision log, but runs. `CCTUI_GUARD_CLAUDE=enforce` in the pod's environment refuses it |

The worker entrypoint installs the shims only when the guard is running, since they
would block every tool without one. Claude's is part of the image's managed settings (`/etc/claude-code/managed-settings.json`), which outrank every other settings file and which the agent can't write; it asks the guard on the socket `/var/run/workflow-guard/guard.sock`. An image without that file gets the hook in `settings.json`, beside the hooks of the context pack. It copies the plugin into `OPENCODE_CONFIG_DIR`, because OpenCode sessions get an
ephemeral `XDG_CONFIG_HOME`. It registers the Codex shim once in `$CODEX_HOME/hooks.json` and sets
`features.hooks = true` in the managed `config.toml` block.

Remaining Codex gaps:

- `write_stdin` into an interactive `exec_command` session never fires `PreToolUse` (row 5), and the
  `exec_command` payload does not carry `tty`. The Codex converter adds a `Bash` PreToolUse rule,
  `hook-shim no-interactive-shell`, to every policy that guards shell calls. It refuses interactive
  shells (`bash -i`, a bare `sh`), REPLs started without a script (`python3`, `node`, `psql db`),
  full-screen programs (`vim`, `less`, `tmux`, `ssh`) and `docker exec -it`, and follows `-c`,
  `eval` and command substitutions. Piped, redirected and heredoc input passes. It is steering
  only: any program can read a tty, so commands typed into one stay unchecked.
- A user `hooks.json` hook only runs once Codex trusts it. The daemon sends `bypass_hook_trust` with every
  session that carries hook rules, and the server puts at least its own "no direct harness" rule into every
  launch, so the shim runs. The session's header would say _unchecked_ if it did not.
- How Codex treats a hook it kills on its own timeout was not probed. The shim's 10 s curl timeout keeps
  it well under the hook timeout.

## 7. Enforcement is harness-independent; hooks steer

Two layers enforce a guarded dispatch, and neither depends on the harness:

- **Egress.** `cctui-guard-proxy` fences the pod's network. The step's granted
  capabilities (plus any one-off `[network]` host) are the only hosts it lets
  through.
- **Exec.** With `CCTUI_GUARD_EXEC=1`, a seccomp user-notification filter sends
  every `execve` of the agent tree to `cctui-guard`, which allows it only when
  a capability of the active step grants that binary, subcommand and flags
  (`worker-contract.md`, "Exec interception"). Claude Code, Codex and OpenCode
  all reach `git`, `gh` and `curl` through `execve`, so the same step denies
  the same command on every harness. A process that shares its memory with
  another task can still rewrite an allowed exec's argv before the kernel
  re-reads it (see "Limits" there), so this layer backs the egress proxy
  rather than replacing it.

The per-harness pre-tool hooks of §6 are **steering**: they refuse a tool call
before it runs, with the same capability-worded reason the exec layer writes to
stderr, so the model learns early and the decision log names the tool. A repo
or agent setting can switch them off (§6 rows 2, 3, 6). That costs the early
refusal, not the enforcement. When a command fails with `Permission denied`,
the agent runs `cctui-guard why` (the pack's `AGENTS.md`/`CLAUDE.md` say so) to
see the step, its granted capabilities and the recent denials.

Residual gap: tools a harness runs **in-process** never exec, so only the hooks
see them. `Edit`/`Write`/`apply_patch` file writes are bounded by Landlock (the
RW paths), not by the step. `WebFetch` and MCP calls are bounded by the egress
fence (the host must be granted), not by the step's tool list. Inside those
bounds, a harness whose hooks are off can edit any writable file and call any
reachable MCP server in any step.
