---

title: Subagents
description: How one session starts and follows others, and how you limit their number, depth, spending and permissions.
---

A session can start other sessions and use their answers. Such a session is called a child, or subagent. It is a full cctui session: you can open it, write to it, interrupt it and archive it. The agent does this with the tool `CctuiAgent`, which cctui gives to sessions it starts.

## Start one

Ask for it in your message. Name the harness and the model if they matter to you.

```text
Start two subagents with CctuiAgent. One reviews the changes in src/api, the other
checks the tests. Use Codex for the review. Then give me one summary.
```

The parent waits for each child and gets its last message as the result. It can run several children at the same time and send a child more messages later. If the wait ends before the child does, the child goes on, and its answer arrives in the parent as a message.

## What you see

Children are nested under their parent in the session list. A badge shows how many there are and how many run. If a child waits for you, for example at a permission prompt, the parent is marked too. Open a child to read it or to answer its prompt.

Some harnesses also start subagents of their own inside the same process. The limits below do not apply to them, and you cannot detach them.

## What a child gets

- **Machine:** always the machine of its parent.
- **Folder:** the parent's folder, unless the agent names another.
- **Harness:** any that is switched on for that machine, see [Harnesses](/harnesses/).
- **Model:** the agent must name one. There is no default.
- **Account:** the parent's account. If that account has no credential for the child's harness, cctui takes another account from the parent's pool. Without a pool the start is refused. A child of a session without a cctui account has none either.
- **Permission mode:** the parent's, or a stricter one. A child is never more permissive than its parent. A child of a **Whip** session runs in **Yolo**.
- **Context:** the rules that match it. Memories come only with a named profile.

## Agent profiles

The agent can name a profile for a child. If the name is one of your profiles in **Settings › Sessions › Launch & profiles**, the child gets the context saved in it. The harness, model and account in the profile are not used: the agent sets these itself.

For OpenCode the name can also be an OpenCode agent. `cctui-reviewer` is a read-only reviewer that comes with cctui.

## Limits

An admin sets them in **Settings › Instance › Limits › Sessions that start others**.

| Setting               | Default   | Environment variable              |
| --------------------- | --------- | --------------------------------- |
| **Sessions at once** | unlimited | `CCTUI_SPAWN_MAX_CHILDREN`        |
| **Levels deep**         | 3         | `CCTUI_SPAWN_MAX_DEPTH`           |
| **Budget for all of them (USD)** | unlimited | `CCTUI_SPAWN_MAX_TREE_BUDGET_USD` |

- A value in the settings wins over the environment variable of the server. [Set a variable](/configuration/#set-a-variable) says where the variable goes.
- **Sessions at once** counts for each parent. A finished child keeps its place until it is archived. A failed or killed one does not.
- **Levels deep** 3 means children, their children, and one more level.
- **Budget for all of them (USD)** is shared by all sessions below the first one. It counts the budgets that were given out, also if a child used less.
- New limits apply to sessions you start afterwards.

The agent can also give one child its own budget in dollars. cctui stops requests above it. This works only for a child that runs on a cctui account.

> [!NOTE]
> The budget of a single child is kept in the server's memory. After a restart of the server, children that already run have no such budget any more.

## Detached sessions

A detached session was started by an agent but belongs to you. It has its own place in the list, and its answer does not go back to the session that started it. Archiving that session leaves it alone.

- Ask the agent for a separate session, or
- open a child and choose **Detach** in the menu **More actions**.

You cannot undo it. The session still takes a place in the child limit of the session that started it until you archive it. It is not possible on machines that exist only for one dispatched job.

## Let a parent answer prompts

By default only you answer the permission prompts of a child. To allow a parent to do it:

1. Open **Settings › Sessions › Conversation › Messages and prompts of agents**.
2. Switch on **Agents may answer their children's tool permissions**, and if you want **Agents may trust folders for their children**.
3. Open the parent session and choose **Answers its children's prompts** in the menu **More actions**.

The parent can then deny a request of its own direct child. It can allow one only if it runs in **Yolo** or **Whip** itself. Questions and plans stay with you. The child's conversation says who answered, if **System markers** are switched on under **Filters**.

## Clean up

If you archive a parent, its children are archived with it, and running ones are stopped. Agents can archive their own children, but never a session you pinned.

The parameters of the tools are in [MCP tools](/mcp-tools/).
