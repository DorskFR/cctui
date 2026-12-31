---

title: Accounts
description: Use a Claude or ChatGPT subscription or an API key on all your machines, group accounts in pools, and share them.
---

An account is a provider login or API key that you store on the cctui server. Sessions on any of your machines can use it. You do not need one to start: without accounts, an agent uses its own login on the machine.

This page is about **Accounts** in the navigation. **Settings › Accounts** is another page: your own profile, keys and machines.

## Do you need one?

| Situation                                               | Where the login comes from     |
| ------------------------------------------------------- | ------------------------------ |
| You signed in to the agent on each machine              | The machine. No account needed |
| You want one login for several machines                 | An account                     |
| You have several subscriptions and want cctui to choose | Several accounts, or a pool    |
| You want to use an API key or your own model server     | An account                     |
| The agent runs in a Kubernetes pod                      | An account                     |

With an account, the agent does not receive your credential. It gets a temporary key for its session and sends its model requests to your cctui server. The server puts the credential in and forwards the request. This has two results:

- The machine must reach the address in `CCTUI_EXTERNAL_URL`. See [Use a domain with TLS](/install/#use-a-domain-with-tls).
- If the server is down, sessions that use an account cannot reach their model.

Credentials are stored encrypted with the vault key of the server.

## Which provider for which agent

| Provider                      | You need             | Agents                  |
| ----------------------------- | -------------------- | ----------------------- |
| Claude (anthropic)            | A Claude login       | Claude Code             |
| Codex (openai)                | A ChatGPT login      | Codex                   |
| Anthropic-compatible endpoint | A base URL and a key | Claude Code             |
| OpenAI-compatible endpoint    | A base URL and a key | Codex, Qwen Code, Goose |
| Fireworks                     | An API key           | OpenCode                |
| Gemini (google)               | A Gemini API key     | Gemini CLI, Antigravity |

One account can hold one credential of each type. For example, the account `alice` can hold a Claude login and a ChatGPT login. A Claude login and an Anthropic-compatible endpoint are the same type, so they need two accounts.

## Add a Claude login

1. Open **Accounts** and press **New account**.
2. Enter a **Name**. As an admin, check **Owner**: choose the user who starts the sessions.
3. Choose the provider **Claude (anthropic)** and press **Sign in with Claude**. A new tab opens.
4. Allow the access in that tab and copy the code it shows.
5. Paste it into **Code from claude.ai** and press **Save**.

If no tab opens, your browser blocked it. Allow pop-ups for cctui and use **Open claude.ai again**.

## Add a ChatGPT login

1. Open **Accounts**, press **New account** and enter a **Name**.
2. Choose the provider **Codex (openai)** and press **Sign in with ChatGPT**.
3. Allow the access in the new tab. The tab then fails to load a page at `localhost:1455`. This is expected.
4. Copy the full address from the address bar of that tab.
5. Paste it into **URL from ChatGPT** and press **Save**.

## Add an API key or your own endpoint

1. Open **Accounts**, press **New account** and enter a **Name**.
2. Choose the provider.
3. Fill in **Base URL**, if the provider needs one, and the key in **Credential (optional)**.
4. For an endpoint, choose the **Auth scheme** that it expects: **Bearer token** or **API key**.
5. Press **Save**.

For an API key from Anthropic, use **Anthropic-compatible endpoint** with the base URL `https://api.anthropic.com` and the scheme **API key**.

The server refuses a base URL that is not `https` or that points into a private network. For a model server on your own network, an admin first adds its host in **Settings › Instance › Gateway & network › Allowed private servers**. An entry is a host or `host:port`, for example `192.168.1.50:11434`. The server must be able to reach that address. Inside the Docker setup, `localhost` means the container.

After you save, cctui opens the page of the account. There you set its models, model aliases, limits and environment variables. An endpoint usually needs its models listed under **Models**, so that you can choose them at launch. Use the exact model names of the endpoint.

## Choose an account at launch

The account is part of the [launch profile](/launching/). **Account** offers:

| Choice                               | What happens                                                                                                                     |
| ------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------- |
| **Auto**                             | cctui takes an account of the right type with the most allowance left. If there is none, the agent uses the login on the machine |
| An account                           | This account                                                                                                                     |
| A pool                               | One account of the pool                                                                                                          |
| **No account — machine's own login** | The login on the machine, always                                                                                                 |

> [!NOTE]
> As soon as you have one account for an agent, **Auto** uses it. Machines with their own login change to the account at the next launch.

**Auto** can also pick an account that somebody shared with you. To keep an account out of automatic choices and pools, open its menu on **Accounts** and choose **Exclude from pools**. You can still select it by name.

## Pools

A pool is a named group of accounts. cctui chooses one of them for each launch, and never one outside the pool.

1. On **Accounts**, press **Add pool**.
2. Type a name and press Enter.
3. Drag accounts into it. An account belongs to one pool at a time.

![The accounts page with a pool and two accounts outside it](shot:accounts-pool)

Press the pencil of the pool (**Edit pool**) to set how it chooses:

- **The one with the most left** takes the account with the most room.
- **In order, first with room** uses the first account until it is used up, then the next.

**Move running sessions** is off by default. When it is on, a running session continues on another account of the pool after its account is refused.

How cctui measures what is left is described in [Usage](/usage/).

## Share an account

The owner can let another user of the same server use an account. On the card of the account, press **Manage sharing**, enter the user's name and press **Share**. **Revoke** ends it.

The other user can start sessions with the account but cannot see the credential or change the account. The use counts against your subscription. Check the terms of your provider before you share a personal subscription.

## Sign in again

A provider can end a login. The account then shows "Credential rejected — reauthenticate", and its sessions stop with an error. Press **Reauthenticate** on the account and repeat the sign-in. Then send your last message again.
