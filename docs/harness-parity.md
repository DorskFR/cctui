# Harness parity

cctui drives three agent harnesses from one daemon, plus a fourth adapter
that covers a whole family: **claude-code** (a supervised `claude` daemon
reached over a control socket), **codex** (the `codex app-server` JSON-RPC
protocol), **opencode** (`opencode serve` over HTTP + SSE) and **ACP** (any
Agent Client Protocol agent over stdio JSON-RPC: gemini-cli, qwen-code,
goose and antigravity are registered rows; one `AcpAdapter`, one row per agent, see
`docs/adr/0003-acp-adapter.md` and
the agent table below). They are meant to sit behind adapters of the
same shape, so a session-level capability is written once in adapter-neutral
code and each harness contributes only a small primitive.

This document records where that holds today and where it does not. It is a
map of the code, not a wish list; the ranked gaps at the end are what the shape
is still missing.

## ACP agent rows

Opt-in on every machine (`default_enabled = false`). Each row drives the
agent's current release; the sample worker image installs the latest.

| Row      | Upstream               | Launch         | Modes (ask / auto / yolo)                                                                        | Auth and env                                                                                                                                                                                                                                                                                         | Context file  | Models                                                               | Usage                                                                                                      | Re-attach                                 |
| -------- | ---------------------- | -------------- | ------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------- | -------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------- | ----------------------------------------- |
| `gemini` | `@google/gemini-cli`   | `gemini --acp` | legacy `session/set_mode`: `default` / `autoEdit` / `yolo`; `plan` has no posture, whip refused  | Account-bound: the Google family's `GOOGLE_GEMINI_BASE_URL` + `GEMINI_API_KEY` as minted (the base URL alone selects gemini-cli's `gateway` auth type, which sends the key as `x-goog-api-key`). Own login: `GEMINI_API_KEY`, `GOOGLE_API_KEY` or `GOOGLE_APPLICATION_CREDENTIALS` in the daemon env | `GEMINI.md`   | legacy `models` + `session/set_model`                                | metered by the gateway from `usageMetadata`, priced from the account catalog; agent-side counts suppressed | `session/load`                            |
| `qwen`   | `@qwen-code/qwen-code` | `qwen --acp`   | legacy `session/set_mode`: `default` / `auto-edit` / `yolo`; `plan` has no posture, whip refused | `openai` only (Qwen OAuth ended 2026-04-15). Account-bound: the OpenAI family's `OPENAI_BASE_URL` + `OPENAI_API_KEY` as minted, `OPENAI_MODEL` from the spawn model. Own login: `OPENAI_API_KEY` in the daemon env                                                                                   | `QWEN.md`     | catalog from config options, legacy `models` fallback                | `usage_update` tokens, no cost                                                                             | `session/load`                            |
| `goose`  | `aaif-goose/goose`     | `goose acp`    | config option `mode`: `approve` / `smart_approve` / `auto`; `chat` has no posture, whip refused  | Account-bound: `GOOSE_PROVIDER=openai`, `OPENAI_HOST` = the family base url, `OPENAI_BASE_PATH=chat/completions`, `OPENAI_API_KEY`, `GOOSE_MODEL` from the spawn model. Own login: `GOOSE_PROVIDER` + the provider's key                                                                             | `.goosehints` | catalog from config options (`provider`, `model`, `thinking_effort`) | `usage_update` tokens, cost when goose prices it                                                           | `session/load` only (no `session/resume`) |

qwen and goose carry the OpenAI family: a spawn resolves a model even when none
was asked for (neither agent has a default for a gateway-bound provider), an
account-bound launch with an empty or half-minted env is refused before the
process starts, and the codex `service_tier` is gated on the codex adapter
rather than on the family. Their usage rows come from the agent: the gateway
tees only the metered families' responses (Fireworks, Google), so the
server-side double-count suppression (`gateway_metered` on the harness row)
applies to gemini and not to them. goose's MCP transport is stdio or http (no
sse), which the `CctuiAgent` relay satisfies.

## How to read the matrix

- **yes** — works for that harness.
- **partial** — works, but with a caveat named in the notes.
- **no** — not wired up.
- **n.a.** — the harness has no such concept, so there is nothing to wire.

The **Shape** column is the important one:

- **neutral** — one implementation in adapter-neutral code; adapters supply a
  primitive at most.
- **per-harness** — each adapter carries its own implementation of the same
  idea.
- **claude-only** — implemented inside the claude-code adapter with no neutral
  seam, so the others cannot reuse it even if they wanted to.

The **ACP** column reads for every agent row at once: the adapter is shared,
so a cell differs per agent only where the note says so.

## Command surface

Every adapter implements `SessionDriver` (`adapter_runtime.rs`), and
`dispatch_command` is the single exhaustive `match` over `AdapterCommand`. A
method an adapter does not override answers `Unsupported`, which surfaces as a
failed `CommandResult`. That much of the shape is genuinely shared.

| Capability                 | claude-code | codex | opencode | ACP | Shape                             | Notes                                                                                                                                                                                                                                                                                        |
| -------------------------- | ----------- | ----- | -------- | --- | --------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Spawn`                    | yes         | yes   | yes      | yes | neutral trait, per-harness body   | Four unrelated launch bodies; only the trait and the dispatch are shared. ACP: one agent process per session, `initialize` → `session/new` → mode → first `session/prompt`.                                                                                                                  |
| `Fork`                     | yes         | yes   | yes      | no  | per-harness                       | claude re-slices a transcript (`fork_slice`), codex calls `thread/fork`, opencode creates a child session. ACP answers `Unsupported` until `session/fork` leaves the spec's unstable set.                                                                                                    |
| `SendMessage` / `Reply`    | yes         | yes   | yes      | yes | per-harness                       | ACP: `session/prompt`, text plus image blocks when the agent advertises `promptCapabilities.image`; a reply during a turn is queued.                                                                                                                                                         |
| `Interrupt`                | yes         | yes   | yes      | yes | per-harness                       | ACP: `session/cancel`; the agent answers the prompt with `stopReason: cancelled`.                                                                                                                                                                                                            |
| `Kill`                     | yes         | yes   | yes      | yes | per-harness                       | opencode and ACP signal the whole process group; both children lead their own. ACP sends `session/close` first when the agent advertises it.                                                                                                                                                 |
| `Remove`                   | yes         | yes   | yes      | yes | per-harness                       | ACP treats it as a kill.                                                                                                                                                                                                                                                                     |
| `Rename`                   | yes         | yes   | no       | no  | per-harness                       | opencode and ACP return `Unsupported`; ACP reads the agent's own `session_info_update` title instead.                                                                                                                                                                                        |
| `SetModel`                 | partial     | yes   | no       | yes | per-harness                       | claude refuses in place and directs the caller to fork. ACP uses `set_config_option`, else the legacy `set_model`.                                                                                                                                                                           |
| `Resume`                   | yes         | yes   | no       | yes | per-harness                       | opencode answers `Unsupported`. ACP re-attaches through `session/resume` or `session/load`.                                                                                                                                                                                                  |
| `ResumeMarks` / `AckMarks` | yes         | yes   | no       | no  | per-harness                       | Transcript offset bookkeeping; opencode and ACP stream and keep none.                                                                                                                                                                                                                        |
| `PermissionResponse`       | yes         | yes   | yes      | yes | per-harness                       | ACP: `session/request_permission` answered with the `allow_once` / `reject_once` option; yolo answers itself.                                                                                                                                                                                |
| `Diagnose`                 | yes         | yes   | yes      | yes | per-harness                       | Report _shape_ is shared (`cctui_proto::diagnose`); every field is filled per harness. opencode and ACP answer `n.a.` for the claude-specific facts and carry their own section (`opencode`, `acp`: agent name and version, raw `initialize`, modes, pending permissions, last priced cost). |
| `WatchPty` (live terminal) | yes         | yes   | yes      | yes | neutral channel, per-harness body | `AdapterCtx::pty_watch`, `adapters/pty_watch.rs` and `adapters/ring_view.rs` are neutral; codex, opencode and ACP supply only a traffic snapshot, claude streams its PTY. `AdapterFactory::pty_watch` declares participation.                                                                |

## Launch-time capabilities

| Capability                                      | claude-code | codex   | opencode | ACP     | Shape                               | Notes                                                                                                                                                                                                                                                                                                                                                                                                                     |
| ----------------------------------------------- | ----------- | ------- | -------- | ------- | ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Permission modes                                | yes         | yes     | partial  | partial | neutral enum, per-harness mapping   | `PermissionMode` is neutral; `codex_sandbox_approval()` maps it for codex, claude maps it onto settings + whip phrases, opencode only picks an _agent profile_ (`agent_of`) and cannot express the full range. ACP carries a table per agent row (`acp/modes.rs`: mode id, config option or launch flag) and **refuses at spawn** a mode the row cannot express instead of widening it; whip is refused everywhere today. |
| Spawn modes (interactive / one-shot child)      | yes         | yes     | yes      | partial | per-harness                         | opencode derives "one-shot" from `parent_local_id` and ends the session on idle-after-assistant. ACP sessions are interactive only until the `CctuiAgent` relay ticket.                                                                                                                                                                                                                                                   |
| Gateway / account binding                       | yes         | yes     | yes      | partial | **neutral**                         | `adapters/gateway_env.rs` + `ServerClient::gateway_env`, each adapter calling its own `resolve_launch`. Fail-closed everywhere: an account-bound session with empty gateway env refuses to launch. ACP pulls the launch context but requires no gateway keys until the OpenAI-wire and Google family tickets land.                                                                                                        |
| Bootstrap uploads / images                      | yes         | yes     | yes      | yes     | **neutral**                         | `adapters/uploads.rs` stages for every harness: `stage_bootstrap` at spawn, `stage_files` for mid-chat attachments (claude's `control/settings.rs` delegates to it). ACP sends images as prompt blocks when the agent advertises `promptCapabilities.image` and lists other files by path.                                                                                                                                |
| Plugin skills                                   | yes         | yes     | yes      | no      | **neutral**                         | `plugins::resolve_session_skills`; claude consumes it as `plugin_dirs`, codex as `developerInstructions` + `shell_environment_policy`, opencode as `skills.paths`. ACP has no instruction channel for them yet.                                                                                                                                                                                                           |
| Child env scrub (secrets never reach the agent) | yes         | yes     | yes      | yes     | **neutral**                         | `childenv::ScrubChildEnv` is applied at every process spawn.                                                                                                                                                                                                                                                                                                                                                              |
| MCP relay (`CctuiAgent`) declaration            | yes         | yes     | yes      | yes     | **neutral**                         | `adapters/agent_mcp.rs::AgentMcp` renders per-harness config (claude `mcp_config`, codex config overrides, opencode config block) from one capability. ACP declares the relay in `mcpServers` of `session/new`.                                                                                                                                                                                                           |
| MCP-readiness launch gate                       | yes         | yes     | yes      | n.a.    | **neutral**                         | `preflight.rs` holds the first turn until the session's relay has answered `initialize`, with `mcpready.rs` behind it. claude-code arms the same wait through its `SessionStart` hook instead, because it holds turn 1 in-band; `CCTUI_MCP_READY_WAIT_SECS` is one knob for all three. ACP declares no relay yet, so there is nothing to wait for.                                                                        |
| Usage-limit launch hold                         | yes         | yes     | yes      | yes     | **neutral**                         | `launchgate.rs` decides, `preflight.rs` waits and reports the hold on the session card. claude-code holds before its control-socket dispatch; codex, opencode and ACP hold after the session registers and before turn 1 — the turn is what would eat the 429, and before `SessionStarted` they have no card for the wait to land on.                                                                                     |
| Spawn preamble / `<cctui-session-context>`      | yes         | partial | partial  | partial | neutral block, per-harness delivery | `preamble.rs` is the neutral carrier and every harness has a delivery primitive, but only the rules, attached context and the image-marker line travel through it today; the image line rides only a block that is sent anyway. Name, model·effort, permission mode, env var _names_, attached files and the `CctuiAgent` paragraph are still assembled by claude's `build_session_context` alone.                        |
| Agent-posted images (`![alt](/abs/path.png)`)   | yes         | yes     | yes      | yes     | **neutral**                         | `imagepost.rs` runs in the supervisor's per-adapter event pump, so every harness's assistant prose is rewritten to `cctui-img://`: claude's `role: assistant`, codex's raw `agentMessage` item, and the `content` mirror opencode and ACP render from. `CctuiSend` bodies and a child's answer carry owner-qualified `cctui-img://<session>/<id>` refs. See [worker-contract](worker-contract.md#agent-posted-images).    |
| Version gate (harness binary vs running daemon) | yes         | yes     | n.a.     | no      | per-harness                         | `version_gate.rs` and `codex_version_gate.rs` are separate implementations; opencode has none. ACP reports `agentInfo.version` per session and has no gate yet.                                                                                                                                                                                                                                                           |

### Compatibility

No harness version is pinned: the sample worker image installs the latest
release of each agent, and support is stated as the protocol features cctui
uses, checked by tests and at runtime.

| Harness                          | Supported                                                                                                                  | Checked by                                                                                                                                                |
| -------------------------------- | -------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| claude-code                      | current releases                                                                                                           | `scripts/check-worker-image-harness.sh` runs it in the all-on image                                                                                       |
| codex                            | any release whose stable app-server protocol has the methods in `contract::CLIENT_METHODS` and `contract::SERVER_REQUESTS` | `scripts/check-codex-protocol.sh` against the latest release (schema-drift workflow); `scripts/check-codex-schema-drift.sh` for the settings catalog keys |
| opencode                         | v2 (`opencode serve`)                                                                                                      | the adapter detects the server API at runtime                                                                                                             |
| gemini, qwen, goose, antigravity | current releases speaking ACP                                                                                              | the ACP `initialize` handshake per session                                                                                                                |

Two codex minimums remain, each guarding a protocol feature, never bumped on a
release: `CODEX_TURNS_LIST_MIN_VERSION` (0.151.0, the first stable
`thread/turns/list`; older servers are flagged in diagnose and read history
from the rollout) and `CODEX_HOOKS_MIN_VERSION` (0.166.0, the first to enforce
`thread/start` hooks; an older one refuses a session that carries hook rules).

## Observation and lifecycle

| Capability                         | claude-code | codex | opencode | ACP     | Shape                              | Notes                                                                                                                                                                                                                                                                                                                                                           |
| ---------------------------------- | ----------- | ----- | -------- | ------- | ---------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Session start time                 | yes         | yes   | yes      | yes     | per-harness stamp, neutral read    | Adapters stamp `started_at_ms` (codex, opencode, ACP) or `created_at` (claude) into `SessionMeta::extra`.                                                                                                                                                                                                                                                       |
| Start time across a daemon restart | yes         | yes   | yes      | yes     | per-harness                        | claude re-reads it from the worker's own `state.json`; codex, opencode and ACP persist it in their durable registries (`codex/persist.rs`, `opencode/persist.rs`, `acp/persist.rs`).                                                                                                                                                                            |
| Durable session registry           | yes         | yes   | yes      | yes     | per-harness                        | claude's workers are separate processes discovered by roster; codex snapshots `SessionRegistry` to `codex-sessions.json`; opencode records its sessions to `opencode-sessions.json` and re-attaches them after a re-exec (an in-flight turn is lost). ACP records its sessions (`acp/persist.rs`) and restores them through `session/resume` or `session/load`. |
| Re-announce on reconnect           | yes         | yes   | yes      | yes     | neutral contract, per-harness body | `AdapterCtx::connected` fires per connection; each adapter re-announces its own live sessions.                                                                                                                                                                                                                                                                  |
| Turn-end signal to clients         | yes         | yes   | yes      | yes     | **neutral**                        | `adapters/turn_end.rs`, gated on the server's `turn_end` capability: claude from its Stop hook, codex from `turn/completed`, opencode from `session.idle`, ACP from the `session/prompt` response (`stopReason`).                                                                                                                                               |
| Turn-end for subagent follow       | yes         | yes   | yes      | yes     | **neutral**                        | `childwatch::note_turn_end` is fed through `adapters/turn_end.rs` by every adapter; the precise end reaches a `CctuiAgent` follow whatever the harness.                                                                                                                                                                                                         |
| Subagent follow (`CctuiAgent`)     | yes         | yes   | yes      | yes     | **neutral**                        | `agenttool.rs` + `childwatch.rs`; adapters contribute only `parent_local_id` on `SessionStarted`.                                                                                                                                                                                                                                                               |
| Ask / plan / permission prompts    | yes         | yes   | yes      | partial | neutral events, per-harness source | `AdapterEvent::Ask`/`Permission` are neutral; claude sources them from `askhook`, codex from app-server notifications, opencode from SSE, ACP from `session/request_permission`. ACP `elicitation/*` → `AskQuestion` is a follow-up.                                                                                                                            |
| Stop hooks / whip                  | yes         | no    | no       | no      | claude-only                        | `whipstop.rs` is a claude hook binary; nothing equivalent exists for the others, which is why whip is refused for ACP rows.                                                                                                                                                                                                                                     |
| Diagnose rings + redaction         | n.a.        | yes   | yes      | yes     | **neutral**                        | `adapters/traffic_rings.rs`, transport-tagged per entry; codex records JSON-RPC and stderr, opencode records HTTP, SSE and stderr, ACP taps its stdio JSON-RPC and stderr.                                                                                                                                                                                      |
| Harness sandbox health             | n.a.        | yes   | n.a.     | n.a.    | per-harness                        | codex probes bubblewrap at adapter start, reports it on the machine and fails `auto` spawns fast; the other harnesses have no sandbox of their own.                                                                                                                                                                                                             |
| Transcript backfill                | yes         | yes   | no       | no      | per-harness                        |                                                                                                                                                                                                                                                                                                                                                                 |
| Live status / tempo classification | yes         | yes   | yes      | yes     | neutral event, per-harness body    | ACP: `active` while a prompt is in flight, `idle` on its answer, `current_mode_update` as a posture change.                                                                                                                                                                                                                                                     |

## Gaps and duplications worth fixing, ranked

1. **The spawn preamble carries only rules, attached context and the image
   line.** The neutral seam exists — `preamble.rs` plus a delivery primitive
   per harness — but the
   rest of what claude's `build_session_context` assembles (name,
   model·effort, permission posture, env var names, staged attachments, the
   `CctuiAgent` paragraph) is still built inside the claude-code adapter.
   Moving that assembly onto the neutral block would let codex and opencode
   agents see what a claude agent already sees, for roughly the cost of moving
   one function.

2. **Two version gates, one idea.** `claude_code/version_gate.rs` and
   `codex/codex_version_gate.rs` are independent implementations of "the
   harness binary moved under a running session"; opencode and ACP have
   neither.

3. **Permission modes are not equally expressible.** opencode collapses the
   neutral `PermissionMode` onto an agent profile, so a mode the user picked
   can silently mean something coarser. ACP takes the other stance and
   refuses what its row cannot express; the two should converge, and the
   session card should show the agent-side mode either way.

4. **Diagnose is a shared report shape filled four ways.** The proto type is
   neutral and codex, opencode and ACP share one ring buffer with redaction,
   but the rest of each report is still filled per harness.

5. **ACP agents have no channel for plugin skills yet.**
