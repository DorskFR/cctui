---

title: Start a first session
description: Start an agent on your machine from the web page, answer its permission question and send it a message.
---

This page starts one agent in an empty folder from the web page, lets it ask for permission, and answers it. It takes an [installed server](/install/) and an [enrolled machine](/enroll/). If you used the [Quick start](/), its session already waits for you: go on at [Answer the questions](#answer-the-questions).

## Before you start

This test needs Claude Code or Codex. OpenCode does not ask for permission: in the mode **Ask** it only reads.

The agent must work on the machine without cctui. Open a terminal there, start `claude` or `codex` once, and sign in if it asks. cctui uses that login when you have not added an [account](/accounts/).

Create a folder for the test on that machine:

```sh
mkdir -p ~/cctui-test
cd ~/cctui-test && pwd
```

The second command prints the full path, for example `/home/alice/cctui-test`. You need it below.

## Open the launch form

In cctui, open **Sessions** and press **+ New session**. On a narrow screen the button shows only **+**.

On a new server, the page also lists "Three steps to a first session". You can skip **Connect a provider account**: the login on the machine is enough.

If the form says "No machines enrolled", go back to [Enroll a machine](/enroll/).

![The launch form with a machine, a folder and a prompt filled in](shot:first-session-form)

## Fill it in

### 1. Machine and folder

In **Working directory**, pick the machine and type the full path of the test folder. A name is optional.

### 2. Prompt

In **Prompt (optional)**, write what the agent has to do:

```text
Create a file named hello.txt that contains one short greeting. Then show me its content.
```

### 3. Profile

A profile is a saved set of choices: which agent, which account, which model, and how much the agent may do without asking. cctui creates one named **Default** for you. It starts Claude Code.

The profile is below the prompt. Press the gear on it (**Adjust profile**) and set:

- **Harness**: the agent that you installed.
- **Account**: leave **Auto**. Without accounts in cctui, this means the login on the machine.
- **Permission mode**: **Ask**. The agent then asks before it acts.

Press **Use once** to apply this to one launch, or **Save to profile** to keep it.

## Launch and watch

Press **Launch**. The session appears in the list after a few seconds. Click it to open the conversation. You see the agent's text and each tool it uses, such as reading a file or running a command.

If the machine is offline, cctui keeps the launch and starts it when the daemon is back.

## Answer the questions

Claude Code asks once per new folder whether you trust it. The card says "Claude is asking whether to trust" and the folder. Press **Trust**.

Then the agent wants to write the file. A card marked **permission** shows the tool and what it wants to do. Read it, then press **Allow** or **Deny**.

![A permission card with the buttons Deny and Allow](shot:first-session-permission)

The agent waits until you answer. You do not have to keep the page open. The same question is also in the bell at the top of the page, under **Waiting for you**.

With **Allow**, the agent continues and writes `hello.txt`. You can check it on the machine:

```sh
cat ~/cctui-test/hello.txt
```

If the agent writes the file without a question, look at its own settings on the machine. Rules there that allow a tool, for example in `~/.claude/settings.json`, also apply here.

## Continue

To send the agent another message, write in the field at the bottom of the conversation and press **Send**. For example: "Translate the greeting into French." The session keeps its context. After an hour without a message, **Send** starts a new session with the text of this one: [Conversation](/conversation/#when-the-cache-has-expired) says why and how to change it.

When you are done, press **Archive** at the top of the conversation or in its menu. This stops the session. It leaves the list, and you can still find and read it. See [Sessions](/sessions/).

## If it does not start

| What you see                                    | What to do                                                                                                              |
| ----------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| "Directory not found on" and the machine's name | Correct the path. It must exist on that machine and start with `/`                                                      |
| "is not installed on this machine"              | The daemon does not find the agent. See [Troubleshooting](/troubleshooting/#the-agent-is-not-installed-on-this-machine) |
| "The daemon could not start the session:"       | Read the text below it. It comes from the machine                                                                       |
| A message about signing in or error 401         | Start the agent in a terminal on the machine and sign in                                                                |

## Next

- [Permissions](/permissions/) explains the other modes. **Yolo** gives the agent full access without questions.
- [Start a session](/launching/) covers profiles, drafts and scheduled launches.
- [Notifications](/notifications/) tells you when an agent waits for you.
