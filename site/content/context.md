---

title: Rules, memories and prompts
description: Give sessions standing instructions, notes and prompt templates, and approve what agents propose.
---

The **Context** page holds texts you want to use in more than one session. You write them once, and cctui gives them to the sessions they are meant for, whichever coding agent runs.

## The kinds of text

| Kind            | How a session gets it                                   | Largest size |
| --------------- | ------------------------------------------------------- | ------------ |
| Rule            | Added to every new session that matches, without asking | 4 KiB        |
| Memory          | Offered at launch. A session gets it only when picked   | 64 KiB       |
| Prompt template | Picked at launch, becomes the first message             | 64 KiB       |

A rule is an entry with **Enforced** turned on. A memory is the same entry with it turned off.

Skills are folders of instructions that an agent opens when a task needs them. They are not on this page: they come with [plugins](/plugins/).

## Create an entry

1. Open **Context** and choose **New entry**.
2. Enter a slug, which is a short name of lowercase letters, digits and dashes. A title is optional.
3. Write the text under **Content**.
4. Turn on **Enforced** if every matching session must have it.
5. Under **Applies to**, choose where it counts. Save.

A new entry applies to all sessions on your machines. Do not store passwords or keys here: the text goes to the model provider.

![The Context page with one rule open](shot:context-page)

## Choose where an entry applies

Under **Applies to** you can pick machines or groups of machines. Create a group with **+ New** in the list on the left. **Only when (optional)** narrows it further:

- Working directories: the directory itself and everything below it.
- Labels of the session.
- Harnesses, which are the coding agents.
- **Also my dispatched workers**: sessions that run on a dispatcher, such as Kubernetes. Off by default.

An entry applies when all the conditions you filled in match. Within one condition, one match is enough. An empty condition matches everything.

An admin can also set **Whose machines** to **all users' machines**. Only a rule reaches other users this way.

## What a session receives

The launch form shows how many rules apply. In its **Context** field you pick memories and a prompt template. Entries that match the directory are marked **matches this cwd**, but they are not added until you pick them. A profile can have entries pinned, see [Launching sessions](/launching/).

At the start, cctui puts a short block of text before the agent's first turn. It holds:

- the rules, in full
- the path of a file with the picked memories, which the agent is told to read first
- how to use cctui's own tools

A prompt template can contain `{{cwd}}`, `{{name}}` and `{{topic}}`. They are replaced at launch. An unknown placeholder stays as it is.

A session keeps the memories it started with. Rules are read again each time the session is started or resumed, so a change does not reach an agent that is running now.

To start a session without most rules, open **Session settings…** in the conversation menu and turn off **Standing rules**. This counts from its next start.

## When rules do not fit

One session takes at most 16 KiB of rules. The rest is left out in a fixed order, by title. cctui warns you when you save a rule that no longer fits, and the launch form shows which ones are left out. The agent is told their names and can read them.

Turn on the pin beside **Enforced** for rules that must go in first.

## What agents can save

Agents have a tool named `CctuiContext`. With it they list, read and save entries, and add memories to their own session. They cannot delete.

| What the agent saves              | What happens                                      |
| --------------------------------- | ------------------------------------------------- |
| A memory                          | Saved at once. New sessions still have to pick it |
| A rule, new or changed            | Waits for you                                     |
| Anything from a dispatched worker | Waits for you                                     |

A waiting proposal appears in the notification bell and under the **Pending** filter. Open the entry, go to **Revisions**, compare the texts, and choose **Approve** or **Reject**. Until then the old version stays in use.

**Revisions** also keeps earlier versions. **Restore** makes one current again.

## Containers and workers

Dispatched workers can get a whole folder of instructions, skills and tool servers at start, a context pack. It is separate from this page and set up by whoever runs the workers. See [docs/context-packs.md](https://github.com/DorskFR/cctui/blob/main/docs/context-packs.md).
