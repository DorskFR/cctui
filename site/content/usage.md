---

title: Usage and limits
description: Read the usage windows of an account, see what sessions cost, and set limits that stop them.
---

cctui shows how much of each account's quota is used, and what sessions cost in dollars. You can set limits below the provider's own, so that agents leave room for your other work.

An account here is a provider login or API key stored in cctui. See [Accounts](/accounts/).

## Usage windows

A subscription has a quota per window of time. The provider decides its size and when it resets.

| Window               | Meaning                              |
| -------------------- | ------------------------------------ |
| **5h**               | The short window of about five hours |
| **7d** or **Weekly** | The weekly window for all models     |
| A model name         | A weekly window for that model only  |

An account paid per token has dollar windows in place of percentages: **Session**, **5h**, **7d** and **Monthly**.

The gauge in the header shows the fullest window of your accounts. On a narrow screen it is a dot with a number. Click it for the details. The bars on the **Accounts** page show every window with the time until its reset.

### Where the numbers come from

For subscriptions, cctui asks the provider. The reading counts everything done with that login, also work outside cctui. For accounts paid per token, cctui adds up the tokens of its own sessions, so work outside cctui is missing.

A reading is kept for three minutes. When a read fails, cctui waits 3 to 30 minutes before it asks again, or up to an hour if the provider asks for that. The bars can be behind for that time.

A compatible endpoint has no windows unless you choose a source under **Read the limits from** in its provider settings and the endpoint supports it. An account without a reading shows "No usage data".

## Cost in dollars

Dollar amounts are estimates. cctui multiplies the recorded tokens by the prices in the account's model list. A model without a price counts as $0. The invoice of the provider is the correct figure.

A conversation shows one of these in its header:

- An amount with **harness**: tokens times the prices in the model list.
- An amount with **Langfuse**: the cost recorded by Langfuse, if the server is connected to it.
- **Billed to plan**: tokens were used and no price applies, as with a subscription.

## The Usage page

Open **Usage** in the navigation. From top to bottom it shows:

- Counts of working sessions, sessions that need input, and machines online.
- Sessions started today, yesterday, this week and this month.
- Tokens for the last hour, today, 24 hours, 7 days and 30 days.
- **Unused quota, last 7 days**: what was left in each window when it reset.
- **Usage analytics** for 24 hours, 7 days or 30 days: tokens and cost over time, output per model, activity by hour.
- **Read again at full price**: tokens sent again at the higher price because the prompt cache had expired.

![The Usage page with counts, token windows and analytics](shot:usage-page)

**Stats panel** in **Settings › Layout › Side panels** keeps the main figures beside the session list, on wide screens.

## Soft limits

A soft limit is a limit set in cctui, below the provider's. Open **Accounts**, open the settings of the provider under the account, and choose **Limits**.

| Setting                              | Effect                                                                                                                   |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------ |
| Cap on the bar                       | The highest share of the window cctui uses                                                                               |
| **Stop at ($)**                          | The highest spend in a dollar window                                                                                     |
| **At most … times an even pace**                         | Refuses requests when the window is used faster than evenly. 1.5 means 50% faster. It starts after a tenth of the window |
| **No stop in the last … minutes**                     | Ignores the cap in the last minutes before the reset                                                                     |
| **Requests per minute**, **Tokens per minute** | Shared by all sessions on this account                                                                                   |

Empty means no limit. A limit on one model's window stops only that model.

When a cap is reached, cctui refuses the next model request with error 429 and the conversation shows **Limit reached on** with the account name. You can wait for the reset, raise the cap, or switch the conversation to another account of the same provider. The conversation keeps its history. An account pool can do the switch for you, see [Accounts](/accounts/).

> [!NOTE]
> Soft limits need a usage reading. If cctui has none for a window, it lets requests through. Use the provider's own limits where a hard stop matters.

An admin can set a default dollar budget for a session together with the agents it starts: **Settings › Instance › Limits › Sessions that start others**, field **Budget for all of them (USD)**. It counts only models that have a price. The models of a subscription have none at first, so their sessions do not reach this budget.

## Send new sessions to another account

A redirect moves new sessions from one account to another, for example until a weekly window resets.

1. On **Accounts**, open the menu of the account and choose **Redirect…**.
2. Pick the target, the provider, and how long: 1, 5 or 24 hours, or **No expiry**.
3. Choose **Set redirect**.

The account shows the redirect as a badge. Remove the badge to end it. Running sessions do not move, unless the server runs with `CCTUI_GATEWAY_FAILOVER=1` and their account reaches a limit.

## Keep the prompt cache warm

Providers keep the context of a conversation in a cache for a limited time. The next message after that costs more, because the whole context is written again.

Open the menu of a conversation and choose **Keep the session ready…**. Turn on **Keep the session ready**, then pick an interval and when to stop. The default is six messages without a reply from you.

Each tick is a turn and uses tokens. Ticks pause while the session needs input or is blocked, and when a usage window of its account is over 90%.
