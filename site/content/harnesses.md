---

title: Harnesses
description: Which coding agents cctui can run, what each one can do, and how to choose the binary and the mode.
---

A harness is the agent program that runs in a session, for example Claude Code or Codex. cctui does not contain these programs. You install them on your machine, and the cctui daemon starts and controls them. You choose the harness for each new session in the field **Harness**.

## Supported harnesses

| Harness     | Program    | Accounts it uses in cctui | On by default |
| ----------- | ---------- | ------------------------- | ------------- |
| Claude Code | `claude`   | Anthropic                 | yes           |
| Codex       | `codex`    | OpenAI                    | yes           |
| OpenCode    | `opencode` | Fireworks                 | yes           |
| Gemini CLI  | `gemini`   | Google                    | no            |
| Qwen Code   | `qwen`     | OpenAI family             | no            |
| Goose       | `goose`    | OpenAI family             | no            |
| Antigravity | `agy`      | Google                    | no            |

The last four speak the Agent Client Protocol (ACP), a common protocol between coding agents and the programs that control them. cctui drives them all in the same way. Other ACP agents are not supported: the list is built into cctui.

## Switch a harness on

An admin does this once for each machine.

1. Install the program on the machine. The daemon must find it on its `PATH`.
2. Open **Settings › Instance › Machines & harnesses › Agents on each machine**.
3. Find the machine and switch the harness on. The badge **installed** shows that the daemon found the program.
4. Give the session an account of the right provider, see [Accounts](/accounts/). ACP agents can also use their own login: run the program once on the machine and sign in.

If the program is not installed, new sessions with this harness are refused on that machine. Running sessions are not affected by a change here.

## Choose the binary

If the program is not on the daemon's `PATH`, or you want another version, select **Edit config** next to the harness and enter the path. The key depends on the harness.

| Harness     | Key          |
| ----------- | ------------ |
| Claude Code | `claude_bin` |
| Codex       | `codex_bin`  |
| All others  | `bin`        |

```json
{ "claude_bin": "/home/alice/.local/bin/claude" }
```

## What each harness can do

|                                                 | Claude Code                                                 | Codex                       | OpenCode                    | ACP agents        |
| ----------------------------------------------- | ----------------------------------------------------------- | --------------------------- | --------------------------- | ----------------- |
| Send messages and interrupt                     | yes                                                         | yes                         | yes                         | yes               |
| Answer permission prompts in cctui              | yes                                                         | yes                         | it does not ask             | yes               |
| Add files during a conversation                 | yes                                                         | yes                         | yes                         | yes               |
| Fork a conversation                             | yes, also a part of it or a closed one                      | yes, the whole conversation | yes, the whole conversation | no                |
| Resume a stopped session from cctui             | yes                                                         | yes                         | no                          | yes               |
| Change the model in a running session           | no, fork instead                                            | yes                         | no                          | yes               |
| Live view                                       | the terminal, in mode **Background** only                   | protocol messages           | protocol messages           | protocol messages |
| Permission modes                                | Ask, Auto, Yolo, Whip                                       | Ask, Auto, Yolo, Whip       | Ask, Auto, Yolo, Whip       | Ask, Auto, Yolo   |
| Start [subagents](/subagents/) with cctui tools | yes                                                         | yes                         | yes                         | yes               |
| Show sessions you started outside cctui         | background jobs of Claude Code only, in mode **Background** | yes                         | no                          | no                |

The same permission mode does not mean the same thing everywhere. **Auto** in particular follows the harness. See [Permissions](/permissions/).

> [!WARNING]
> OpenCode in **Ask** or **Auto** runs as a read-only code reviewer: it cannot edit files. For work that changes files, start it in **Yolo**, where it asks for nothing.

## How Claude Code runs

cctui can run Claude Code in three ways. The setting is in **Settings › Sessions › Launch & profiles › How Claude runs**. It is your own setting, needs no admin rights, and applies to all your machines. Other harnesses ignore it.

| Mode                     | How it runs                                            | What differs                                                                                               |
| ------------------------ | ------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------- |
| **Background (default)** | Claude Code's own background service keeps the session | Live terminal view. Finds background jobs that you started outside cctui. Text appears in finished blocks. |
| **Without a terminal**                  | One long-running process for each session              | No terminal view. Text appears while it is written.                                                        |
| **One run per message**             | One new process for each turn                          | No terminal view. Text appears while it is written. An interrupt ends the process of that turn.            |

Keep **Background** unless you have a reason to change. An admin can fix the mode for one machine with the key `mode` in the config of Claude Code. The values are `bg`, `sdk` and `oneshot`. This wins over the personal setting.

## Updates

cctui expects current releases. Update the programs yourself. For Claude Code and Codex the daemon can do it: an admin switches on **Automatic agent updates** in **Settings › Instance › Machines & harnesses**. It is off by default. To forbid it on one machine, set `CCTUI_HARNESS_AUTOUPDATE=0` in the environment of its daemon. See [Updates](/updates/).

## When a session does not start

- The harness is missing in the list: it is switched off for that machine.
- The message says the program was not found: the daemon has another `PATH` than your terminal. Set the full path as shown above.
- An ACP agent says that you are not logged in: run the program once on that machine and sign in, or choose an account.
