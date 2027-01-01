---

title: Start a session
description: Use the New session dialog, save profiles and drafts, and start sessions on a schedule or from a webhook.
---

You start an agent from the **Sessions** page with **+ New session**. You need at least one [enrolled machine](/enroll/) with a coding agent on it.

## Start one

1. Select **+ New session**.
2. Choose the machine and enter the **Working directory**. cctui suggests folders and shows the git branch.
3. Enter a name if you like.
4. Write the prompt. Without a prompt the agent starts and waits.
5. Check the profile below the prompt. It decides which agent runs and what it may do.
6. Select **Launch**, or press `Ctrl+Enter` (`⌘Enter` on a Mac).

Below the profile you can add **Labels**, **Files**, **Env vars** and **Context** (rules and notes, see [Context](/context/)). The working directory is where the agent starts. It is not a wall: what the agent can reach outside depends on the [permission mode](/permissions/#choose-a-permission-mode).

If the machine is offline, the session is queued and starts when the machine is back. After 24 hours it is given up. If a launch fails, the dialog or a message shows the reason.

**Dispatch** next to **Machine** sends the work to a dispatcher, which starts a worker for it. You see this choice only if a dispatcher is connected. See [Kubernetes](/kubernetes/).

## Profiles

![A launch profile with harness, account, model, effort and permission mode](shot:profile-editor)

A profile saves how an agent runs. Select the profile to pick another one, edit it, or create one with **New profile**.

| Setting             | Meaning                                                                                                                                                                      |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Harness**         | The coding agent program, for example Claude Code or Codex. Only those enabled on the machine are listed. See [Harnesses](/harnesses/)                                       |
| **Account**         | Who pays. **Auto** lets the server choose, a pool is a group of accounts, and **No account — machine's own login** uses the login on the machine. See [Accounts](/accounts/) |
| **Model**           | **Default** leaves the choice to the harness or account                                                                                                                      |
| **Effort**          | How much the model thinks. Not all harnesses have it                                                                                                                         |
| **Fast mode**       | Codex only: faster, uses more of your quota                                                                                                                                  |
| **Permission mode** | What the agent may do without asking. See [Permissions](/permissions/)                                                                                                       |
| **Pinned context**  | Rules and notes that every session with this profile gets                                                                                                                    |
| **Auto follow-up**  | Go on in a new session when the context gets too large                                                                                                                       |

**Use once** applies your changes to this launch only. **Save to profile** keeps them.

## Drafts

cctui saves the form while you type. **Draft** puts it aside without starting anything. A draft needs a machine, a folder and a prompt.

Drafts are not shown at first: switch on **Drafts** in **Filter sections** on the Sessions page. There you launch, edit or discard them.

## Start later, or archive at the end

The menu next to **Launch** has these options:

- A time, or **Custom time…** up to 30 days ahead. The launch waits as a draft, and you can cancel it there.
- **Repeat…** makes a schedule from the form.
- **Auto-archive when done** archives the session when it finishes well. A session with a question or an error stays in the list.

## Schedules

A schedule starts a new session again and again with the same prompt.

1. Open **Schedules** and select **New schedule**.
2. Enter a name, the prompt, and the machine and folder.
3. Under **Repeat** choose **Hourly**, **Daily**, **Weekdays**, **Weekly** or **Custom**. Custom takes a cron expression with five fields.
4. Check the **Timezone**.
5. Decide what happens if the last run still works: skip this run or start another one.

**Run now** starts it at once, also when it is paused. **Recent runs** shows what happened, with a link to each session.

A run that asks for a permission waits until you answer.

An agent can propose a schedule. It takes effect when you approve it under **Needs you**, see [CctuiSchedule](/mcp-tools/#cctuischedule).

## Webhooks

A webhook lets another service start a session with an HTTP request, for example an issue tracker. The server must be reachable from that service.

1. Open **Webhooks** and select **New webhook**.
2. Pick a preset or create one. A preset is a saved launch: machine, folder, profile settings and prompt. Every schedule is one too. For a webhook, its permission mode must be **Ask** or **Auto**, and it must accept external sources.
3. Write the **Prompt template**. The form explains how to insert fields from the request.
4. Set **Calls per minute**, and a **Spend at most (USD)** if you want one.
5. Save, and copy the secret. It is shown once.

The other service sends its request to the **Delivery URL**. It must sign the raw body with the secret (HMAC-SHA256); the dialog with the secret names the header. **Recent deliveries** shows if a call was accepted, and why not.

> [!WARNING]
> The text of a webhook comes from outside, and the agent reads it as part of its prompt. Give such a preset only the rights it needs.

## Macros

A macro is a saved prompt with all its settings. It starts from a menu on the Sessions page. Switch it on in **Settings › Sessions › Show the Macros menu**, and add macros there. The session is archived when it finishes well.

## Share from your phone

If you installed the web app on an Android phone, cctui is in the share menu. Shared text and files open in the New session dialog.

## Limits

An administrator can switch off parts of this page: `machine_spawn`, `profiles`, `drafts`, `scheduling`, `automation` and `uploads`. The controls are then missing. See [Features](/features/).
