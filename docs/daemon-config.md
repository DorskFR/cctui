# Daemon configuration

Two layers configure `cctui-daemon`, and they answer different questions.

## `daemon.toml`

In `~/.config/cctui/` on Linux and `~/Library/Application Support/cctui/` on macOS.

Machine identity and update policy, written by `cctui-daemon enroll`.

| Key               | Meaning                                                                                                                       |
| ----------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| `server_url`      | The cctui server this machine connects to.                                                                                    |
| `machine_key`     | Enrolment secret. `CCTUI_MACHINE_KEY` + `CCTUI_SERVER_URL` replace both for dispatched worker pods, which never run `enroll`. |
| `machine_id`      | Filled in from `daemon_auth`.                                                                                                 |
| `read_file_roots` | Extra roots the linked-file viewer may read from.                                                                             |
| `channel`         | `stable` or `beta`; see [release-channels.md](./release-channels.md).                                                         |

## `adapters_enabled` (server-side)

Per-machine, per-adapter rows held on the server and pushed down in the
`Reconcile` frame. They decide which adapters run and how. They are _server_
state: an operator sitting at the machine cannot edit them, which is why the
knobs whose failure mode is local get an environment override below.

Which adapters run follows the harness table (`cctui-proto`, served at
`GET /api/v1/harnesses`): a harness with `default_enabled` runs on every machine
unless a row disables it; a default-off harness runs only on machines with a
row enabling it. Rows are written by an admin through

```
GET    /api/v1/machines/{machine_id}/adapters
PUT    /api/v1/machines/{machine_id}/adapters/{adapter}   {"enabled": bool, "config": {...}}
DELETE /api/v1/machines/{machine_id}/adapters/{adapter}
```

or from Settings › Instance › Machines & harnesses › Agents on each machine. A `PUT` with only one field
keeps the other as stored; `DELETE` drops the row and the table default applies
again. Every write pushes a fresh `Reconcile` to the machine's daemon; running
sessions are left alone.

`config` is a JSON object the adapter interprets. `claude_bin`
(claude-code), `codex_bin` (codex) and `bin` (all others) name the binary, as a
path or a name; without one it is the program's usual name. Further keys are the
claude-code `mode` and `supervise_daemon` below and `codex_sandbox_fallback`
([codex-sandbox.md](./codex-sandbox.md)).

## Environment overrides

Set these in the machine's service environment (`systemctl --user edit
cctui-daemon.service`, or the container's env).

| Variable                        | Effect                                                  |
| ------------------------------- | ------------------------------------------------------- |
| `CCTUI_DAEMON_CHANNEL`          | Overrides `channel`.                                    |
| `CCTUI_CLAUDE_SUPERVISE_DAEMON` | Overrides the claude-code adapter's `supervise_daemon`. |

### `CCTUI_CLAUDE_SUPERVISE_DAEMON`

Whether this machine's cctui-daemon may boot and supervise the on-demand
`claude daemon` at all. Accepts `1`/`true`/`yes`/`on` and `0`/`false`/`no`/`off`
(case-insensitive, trimmed); unset or empty leaves the server-side
`supervise_daemon` value alone, and an unparseable value is ignored with a
warning. It is the last word: it beats `adapters_enabled.config`.

**On (the default).** The adapter keeps a supervisor resident:

- with a usable service manager (systemd user manager, or launchd on macOS) it
  installs and runs `claude-daemon.service` / `dev.claude.daemon`, refreshes the
  unit in place when the template changes, and cycles it onto a new claude CLI
  when nothing is running;
- without one (worker containers: no `/run/systemd/system`, no user bus) it
  spawns `claude daemon run` as a detached child instead;
- either way, a missing `control.sock` triggers a rate-limited relaunch.

**Off.** cctui-daemon never starts, restarts or installs anything claude-side.
It only ever _connects_ to whatever `control.sock` it finds. This is a real,
supported mode, and it is what the conformance and driver tests run in — but
nothing else will start the claude daemon for you, so something outside cctui
must keep it alive (your own unit, a `tmux` session, `claude daemon run` by
hand). While no supervisor answers, `list` and `dispatch` fail and the roster
flushes; the daemon logs it and retries, and recovers by itself as soon as a
socket appears. Sessions already adopted by a live claude daemon are untouched.

Turn it off when something else owns the claude daemon's lifecycle on that
machine, or to stop cctui writing a user unit on a box where you manage
services yourself.

## macOS: Full Disk Access

macOS grants access to protected folders (Desktop, Documents, Downloads) to the
program launchd started, and remembers it by its code hash. Every daemon update
has a new hash, so a grant for `cctui-daemon` is lost with each one.

`cctui-daemon service install` therefore writes
`~/Applications/cctui-launcher.app` and starts the daemon through it. The
launcher never changes, so one grant lasts: System Settings → Privacy & Security
→ Full Disk Access → + → `cctui-launcher.app`. If your server is on the local
network, macOS also asks once more for Local Network access.

An existing install keeps running as it is until you run `service install`
again. `cctui-daemon doctor` says whether the daemon runs under the launcher and
what the service, not your terminal, can read.
