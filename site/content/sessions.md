---

title: Sessions
description: Find your way in the session list, see what waits for you, and keep the list short.
---

A session is one conversation with a coding agent on one machine. The **Sessions** page lists the sessions of all your machines. Select one to open its [conversation](/conversation/).

## Sections

The list is grouped by status. A section without sessions is not shown.

| Section         | What is in it                                                                                                                                                                       |
| --------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Starred**     | Sessions you pinned, whatever their status                                                                                                                                          |
| **Needs input** | The agent asks something, or its last result was a failure or a request for you                                                                                                     |
| **Working**     | The agent is busy                                                                                                                                                                   |
| **Completed**   | The agent is idle and wants nothing from you                                                                                                                                        |
| **Dispatched**  | Sessions that run in short-lived workers, for example in [Kubernetes](/kubernetes/). Without such a setup you never see this section. Those that need you are under **Needs input** |

Each section header has a count, a sort menu, a button that hides the rows, and a button that archives the whole section. A session that another session started is shown below its parent. Three or more of them fold behind a count. See [Subagents](/subagents/).

## See what needs you

The bell in the header collects what waits for an answer, from all sessions, under **Waiting for you**: permissions, questions, plans, folders to trust, and tasks an agent left for you. You can answer many of them there. If the text is cut off, open it before you approve. See [Permissions](/permissions/).

A card can also show **needs you** with a number. That is the count of tasks the agent put on its list for you.

## Read a row

- The dot shows if the agent process is alive. Point at it to see the session id, the machine, the account and the last sign of life.
- A row in **Working** is dimmed when nothing happened for 30 minutes. The agent can be stuck, or the connection can be lost.
- An ended session has a badge with the reason, for example **completed**, **crashed**, **out of memory** or **machine offline**.
- A finished session can show its outcome: a short line in which the agent says what it did (✓), that it needs you (✋) or that it failed (✗). Agents can leave it out.
- **queued** means that the machine is offline. The session starts when the machine is back.

## Filter, group and sort

- **Filter sections** (funnel button) selects what the list contains: **Starred**, **Live**, **Dispatched**, **Drafts**, **Archived**. By default the first three are on. **Unread only** hides sessions without new messages.
- In the same menu, **Only scheduled** shows sessions that a schedule started, and **Only mine** all others.
- **Filter by label** shows only sessions with one of the chosen labels.
- **View** switches between **List** and **Cards**.
- **More actions** has the grouping (status, label, working directory, machine or room), the color of the rows and **Select multiple**.

![The menu Filter sections, open above the session list](shot:sessions-filter)

To find a session by its text, see [Search](/search/).

## Name, label and pin

1. Open the session.
2. Select its title to rename it, or use **More actions**, then **Rename**.
3. Use **More actions**, then **Labels** to attach or create a label.
4. Use **More actions**, then **Pin session** to put it in **Starred**.

A pinned session is never archived automatically, and it is left out when you archive several sessions at once.

To keep one message instead of a whole session, use the bookmark button below the message. The **Bookmarks** page keeps a copy of the text, also when the session is deleted later.

## Archive

Archiving stops the agent and takes the session off the list. The transcript stays, and you can still search it.

- One session: the archive button in the conversation, or `Ctrl+E` (`⌘E` on a Mac). The shortcut also stops a running turn. On a phone, swipe the row.
- Several sessions: **More actions**, **Select multiple**, then **Archive**. Shift-click selects a range.
- A whole section: the archive button in its header.

After you archive, a message offers to undo it for a few seconds. The agent is stopped only after that time, so an undo keeps it. If you unarchive a session later, it is back in the list, but its agent does not run. To see archived sessions, switch on **Archived** in **Filter sections**. An archived conversation is read-only. To go on with it, see [Continue in another session](/conversation/#continue-in-another-session).

> [!NOTE]
> A session without a sign of life for 24 hours is archived automatically. The conversation shows a notice in the last two hours. The administrator of the server can change the time with the [variable](/configuration/#set-a-variable) `CCTUI_SESSION_ARCHIVE_TTL_HOURS`; `0` switches it off.

Finished sessions of a dispatcher are archived about three minutes after they end. Change this in **Settings › Sessions › Dispatched sessions**.

## Limits

- Labels, pins and bookmarks are missing when the server runs without the `organising` feature. See [Features](/features/).
- The list shows all sessions on your machines. If you let another user start sessions on your machine, you see those too. An administrator sees the sessions of all users, and can hide users and machines from their own list in **Settings › Instance › Show sessions in my list**.
