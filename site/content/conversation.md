---

title: Conversation
description: Read what an agent does, write to it, stop it, and continue its work in another session.
---

The conversation shows one session: what you wrote, what the agent answered, and the tools it used. It updates while the agent works. For sessions on an account of cctui, you see an answer while the model writes it. You can write at any time, also from another device.

![A conversation with text, a tool call, a diff and the message field](shot:conversation)

## Read the transcript

Text, thinking, tool calls and their results appear in order. File edits are shown as diffs. Older messages load when you scroll up. Tap the status above the message field, such as **Idle**, for the list of what happened in the session.

The buttons **Assistant**, **User** and **Tools** above the transcript show or hide these messages. **Filters** has the full list of message types. Calls to MCP tools and system markers are hidden at first, so switch them on there if something seems to be missing.

Each message has buttons to copy, quote, pin or bookmark it. **Pins** lists the pinned messages of this session. To find text, press `Ctrl+F` (`⌘F` on a Mac), see [Search](/search/#find-in-a-conversation).

## Write a message

Type in the field at the bottom and press Enter. On a phone, use **Send**. Shift+Enter makes a new line.

- **Attach files**: use the paperclip, paste, or drop files on the conversation. A long pasted text becomes an attached file.
- **Mention a session**: type `#` and pick a session. Its id goes into the message, so that the agent can find it.
- **Earlier messages**: press the Up arrow in the field.
- **Hide a value**: put it between `<redacted>` and `</redacted>`, or select it and press `Ctrl+Shift+R`. It is then masked in the stored transcript.
- **Commands** of the harness, such as `/compact`: type them as a message. What works depends on the harness.

An unsent message is kept as a draft and follows you to your other devices.

A message can show **sending…**, **queued** (the agent takes it when it is ready) or **⚠ Not delivered**, with **Retry** next to it.

### Send later

Open the menu next to **Send** and choose a time, or **Custom time…** (up to 30 days ahead). The message waits above the field. There you can edit it, send it now or cancel it.

**Send and archive when done** in the same menu archives the session when this turn ends without a question or an error.

## Stop the agent

The stop button in the header interrupts the running turn. The session stays open, and you can write again.

## When the cache has expired

Model providers keep the context of a conversation for a limited time, the prompt cache. After that, the next message sends the whole context again at full cost. cctui shows this with ❄️ on the send button. cctui counts 60 minutes for Claude Code, 30 minutes for Codex with GPT-5.6 or later, and 5 minutes for everything else.

> [!WARNING]
> By default, **Send** then starts a new session with your message and archives this one. This happens only where the cache lasts 30 minutes or more. Elsewhere **Send** stays in the session, and a banner offers the new one. The new session gets the text of the conversation, without tool calls. To stay in the session, choose **Send here instead**.

Change the default in **Settings › Sessions › When a session has been idle**. **Off** always sends to the open session.

**More actions**, **Keep the session ready…** sends a tiny message at intervals while the session is idle. Each one is a turn that uses some of your quota.

## Change model or effort

Select the model in the session details, at the right of the header. Codex, Gemini CLI, Qwen Code, Goose and Antigravity can change it for the next turn. Claude Code cannot: cctui opens the fork dialog, where you choose another model for a copy. OpenCode keeps its model, also in a fork.

## Continue in another session

| Action                   | What it does                                                                                      | Works with                   |
| ------------------------ | ------------------------------------------------------------------------------------------------- | ---------------------------- |
| **Follow-up session…**   | Starts a new session with the text of this one as its brief                                       | All harnesses                |
| **Fork conversation**    | Copies the history into a new session. The original does not change                               | Claude Code, Codex, OpenCode |
| **Resume**               | Starts an archived session again                                                                  | All except OpenCode          |
| **New from same script** | Opens the New session dialog with the same machine, folder and model. Only in an archived session | All harnesses                |

In Claude Code you can fork a part of the conversation: choose **Fork conversation**, then select messages. An archived session can be forked only in Claude Code.

## Files, terminal and export

- Select a file path in the transcript to view or download the file. The machine must be online, the file at most 32 MiB, and the path in a folder that the machine allows.
- **Terminal** shows the terminal of the harness beside the transcript. You cannot type in it. For Codex and others it shows a log of the traffic, because they have no terminal screen.
- **More actions** has **Copy shareable link** (the reader must sign in and have access), **Copy conversation as Markdown** and **Export conversation**, which downloads an HTML file.

## If the agent stays silent

- Look above the message field and in the bell: a question or a permission can be open.
- If the machine is offline, the agent gets nothing until the machine is back.
- If the account was rejected or is at its limit, a banner says so. You can sign in again or switch to another account. See also [Troubleshooting](/troubleshooting/).
