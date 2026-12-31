---

title: Permissions
description: Answer what agents ask, and decide what they may do without asking.
---

An agent can stop and ask before it runs a command or changes a file. cctui shows the request in the conversation and in the bell, on every device where you are signed in. The agent waits until you answer. To get a message on your phone, set up [Notifications](/notifications/).

![The bell with a permission request, a question and a task that wait for an answer](shot:waiting-bell)

## Answer a request

| Card             | What you can do                                                                                                     |
| ---------------- | ------------------------------------------------------------------------------------------------------------------- |
| **permission**   | Read the tool and its input, then **Allow** or **Deny**. Some harnesses offer their own choices                     |
| **❓ Question**  | Pick an option or write under **Other…**, then **Send answer**                                                      |
| **📋 Plan**      | **Yes, and stop asking**, **Yes, and manually approve edits**, **No, keep planning**, or write what to change       |
| **folder trust** | Claude Code asks this once for a new folder. **Trust** lets it read, edit and run files there                       |
| **🙋 Needs you** | Tasks and questions the agent left for you. Tap one of its answers or write your own, or tick a task when it is done. You can undo an answer for six seconds. **Blocking** means the agent cannot go on without it |

While a permission request waits, the terminal of the session shows nothing. Answer it in cctui, or press Esc in the terminal. It waits for up to 24 hours.

A very long request is cut and then ends in "…". If you need the rest, look at the tool call in the transcript.

## Choose a permission mode

You set the mode when you start a session, in its profile. See [Start a session](/launching/). You cannot change the mode of a running session, but you can switch on auto-approve.

| Harness                            | Ask                                                                            | Auto                                                                    | Yolo                                 |
| ---------------------------------- | ------------------------------------------------------------------------------ | ----------------------------------------------------------------------- | ------------------------------------ |
| Claude Code                        | Asks before commands, edits, web requests and subagents                        | A classifier of Claude Code approves safe actions and blocks risky ones | No questions, full access            |
| Codex                              | Sandbox limited to the folder, asks before commands that are not known as safe | The same sandbox, asks when it needs more                               | No questions, no sandbox             |
| OpenCode                           | Read-only reviewer agent                                                       | The same as Ask                                                         | Agent that can edit and run commands |
| Goose                              | Asks before each tool                                                          | Asks only before risky tools                                            | No questions                         |
| Gemini CLI, Qwen Code, Antigravity | Asks                                                                           | Accepts edits, asks before commands                                     | No questions                         |

**Whip 🐎** is a fourth mode. In Claude Code it is Yolo, and the agent may also not ask questions or stop early with a phrase such as "ready for your review". Edit the phrases in **Settings › Sessions › Whip mode (🐎)**. Codex and OpenCode treat it as Yolo. The other harnesses do not have it.

> [!WARNING]
> In Yolo and Whip the agent can do everything that your user on that machine can do. Use them only where you accept this.

Details to know:

- Claude Code can write a plan first and wait for your yes (plan mode). This does not work in Yolo and Whip.
- In Yolo and Whip, cctui refuses an `rm` that Claude Code sees as dangerous, for example with an unset variable as its target. The agent is told to write it in a safer way.
- On some Linux systems the sandbox of Codex cannot start. cctui then refuses to start Codex in Auto. See [the sandbox guide](https://github.com/DorskFR/cctui/blob/main/docs/codex-sandbox.md).
- A session that an agent starts cannot have more rights than its parent.

## Auto-approve one session

The switch **Auto-approve** above the transcript answers all permission requests of that session with yes. Questions, plans and folder trust still wait for you.

It is separate from the permission mode and works for requests that come after you switch it on. It stays on, also after a restart of the cctui server, until you switch it off. Only a person can switch it on.

## Rules for all sessions

### Deny rules

**Settings › Sessions › Launch & profiles › Deny rules** blocks things in all your Claude Code sessions, whatever their mode. There are ready rules for AWS credentials, SSH keys and force push. All are off at first. Your own rules use the syntax of Claude Code:

```text
Bash(npm publish *)
Read(~/notes/**)
```

A rule counts from the next start of a session. An agent can still get around it with a script, so a deny rule does not replace access rights on the machine.

### Rules of an account

Open **Accounts** and select an account. These rules count for every session on it:

- **Tool guard** stops a tool call that contains a word or pattern you forbid, or names a pull request or issue of a GitHub owner you protect. The turn ends with an explanation. It works for model traffic that goes through cctui, so it does not cover sessions that use the login of the machine.
- **Hooks** runs your own command at an event, for example before a tool. A `PreToolUse` command that ends with exit code 2 blocks the call. Hooks work in Claude Code and Codex. For other harnesses the session shows **unguarded by hooks**.
- **Auto mode**, in the Claude provider settings, changes what the classifier of Claude Code allows.

## Let an agent answer for its children

By default only you answer. In **Settings › Sessions › Conversation › Messages and prompts of agents** you can permit agents to answer the tool permissions or folder trust of sessions they started. Then switch on **Answers its children's prompts** in the menu of each session that may do so. Questions and plans stay with you.

## If an answer does not arrive

If the machine goes offline, the answer cannot be delivered and the request comes back in the bell. Answer again when the machine is online.
