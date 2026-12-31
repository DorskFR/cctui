---

title: Security
description: What cctui can do on your machines, who can see what, how secrets are kept, and what leaves your server.
---

cctui starts programs on your machines from a web page. Whoever can sign in as you can run commands as you. Read this page before you open your server to a network.

## What cctui can do on a machine

The daemon runs as your user. It starts coding agents, reads their transcripts, lists folders and shows files. It needs no root rights and opens no port to the network: it connects to the server.

An agent has the rights of that user. What it may do without asking depends on the [permission mode](/permissions/#choose-a-permission-mode). In **Yolo** it can do everything that you can do in a terminal. To limit it for certain, use a separate user, a virtual machine or a container.

The file viewer opens only files that a message in a running session names. They must be in the folder of the session, its git repository, the home folder of the session's user, the temporary folders or a folder that you [added](/configuration/#daemon). It refuses common places for secrets, such as `.ssh`, `.aws` and `.env` files. This limits the viewer only. An agent can still read those files.

## Who can see and control what

- You see and control the sessions on your own machines.
- An admin sees and controls the sessions and machines of all users.
- Other users see nothing of yours, unless you share it.

You can share an account with another user on the **Accounts** page. They use it for their sessions and never see its credentials. An admin can share a machine in **Settings › Users & keys**, the user, **Machines**. **Use (read only)** shows the state of the machine and the names of folders in its home folder. **Spawn sessions** also lets the person start sessions there. These sessions belong to the owner of the machine.

> [!WARNING]
> A person with **Spawn sessions** on your machine runs agents with the rights of your system user. Share a machine only with people you would give a shell.

## Where secrets are

| Secret                                                                          | Where it is                                          |
| ------------------------------------------------------------------------------- | ---------------------------------------------------- |
| Provider logins and API keys, environment variables of accounts, the speech key | Database, encrypted with the vault key               |
| Keys of users, machines and dispatchers                                         | Database, only as a SHA-256 hash                     |
| Vault key and admin token                                                       | Environment of the server                            |
| Machine key                                                                     | Config file of the daemon, readable only by its user |
| Transcripts, prompts and tool output                                            | Database, not encrypted by cctui                     |

Protect the database and its backups. Transcripts contain source code, and sometimes secrets.

### The vault key

`CCTUI_VAULT_KEY` encrypts the stored credentials (ChaCha20-Poly1305). A new installation does not start without a valid key.

Keep a copy of the key, apart from the database backups. If you lose it, nobody can read the stored credentials. Users, sessions and history are still there. Set a new key, start the server, then connect each provider account again and enter the other stored secrets again. Browser push stays broken until you set your own key in `CCTUI_VAPID_PRIVATE_KEY` and turn push on again in each browser. There is no command that changes the key and keeps the credentials.

## Secret redaction

The daemon looks for secrets in messages and tool output before it sends them to the server. It replaces a secret with a mark such as `[REDACTED:github_token:9f2a]`. This is on by default. You change it in **Settings › Context & privacy**, in the section **Privacy**.

| Setting                             | Default | Effect                                                                               |
| ----------------------------------- | ------- | ------------------------------------------------------------------------------------ |
| **Hide secrets in sessions**           | on      | Masks secrets before they are stored and shown                                       |
| **Hide them from the model too**     | off     | Also masks them in requests to the model provider, for sessions that use the gateway |
| **Clean the agents' own files too** | off     | Also rewrites the files that the agent keeps on your machine                         |
| **Extra patterns**                  | empty   | More regular expressions, one per line                                               |

These settings belong to each user. **Scan stored transcripts** applies the current rules to old messages. It shows a preview first. A rewritten message cannot be restored.

To hide a text of your own message from the transcript, write it as `<redacted>text</redacted>`. The agent still gets the text.

Redaction works with patterns. It misses secrets that look like normal text, and it can mask harmless text. By default the model provider still gets the secret, because the agent has already read it. Replace a secret that appeared in a transcript.

## Rules for agents

Several kinds of rules stop unwanted actions. All of them prevent accidents. None of them stops an agent that tries to get around them.

| Rules          | Where you set them                                       | Limits                                                                                                                                                                                       |
| -------------- | -------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Deny rules** | **Settings › Sessions › Launch & profiles › Deny rules** | Claude Code only, also in Yolo. They count from the next start of a session. A script can get around them                                                                                    |
| **Hooks**      | Page of an account                                       | Your commands run at events of a session. Exit code 2 before a tool call blocks it. For Claude Code and Codex. Other agents run without hooks, and the session says so                       |
| **Tool guard** | Page of an account                                       | The gateway stops tool calls that contain forbidden words or patterns. It sees only what the model writes, and only for sessions on that account. You can switch it off for a single session |

In Claude Code and Codex, cctui adds one hook itself. It refuses shell commands that start Claude Code, Codex, OpenCode or Gemini CLI, because that agent would run outside these rules. Kubernetes workers have a stronger guard with network rules, see [Kubernetes](/kubernetes/).

## The gateway

A session on a cctui account does not get the login of the provider. It gets a credential that works only at the gateway of your server, and the server adds the login. When the session ends, its credential is revoked.

Prompts and answers of these sessions pass through your server. Sessions that use the agent's own login on the machine talk to the provider directly.

An account can point to another endpoint. The server refuses addresses that are private or not `https`, so that users cannot reach your internal network through it. An admin allows exceptions in **Settings › Instance › Gateway & network**.

## What leaves your server

| To                                       | What                                                                        | Turn it off                                         |
| ---------------------------------------- | --------------------------------------------------------------------------- | --------------------------------------------------- |
| Model providers                          | Requests of your sessions, and usage questions for your accounts            | Remove the account                                  |
| `api.github.com`                         | A question for new releases, every 6 hours                                  | `CCTUI_UPDATE_CHECK=0`                              |
| `status.claude.com`, `status.openai.com` | A question for incidents, every minute                                      | `CCTUI_PROVIDER_STATUS=0`                           |
| `raw.githubusercontent.com`              | A question for the list of plugins, for the plugin page                     | `CCTUI_PLUGIN_CATALOG_URL=off`                      |
| Address of a plugin                      | A download when an admin installs it. A plugin can also have its own server | Do not install plugins                              |
| `registry.npmjs.org`                     | A question for the newest Codex version, for the model list                 | Set `CCTUI_CODEX_CLIENT_VERSION` to a fixed version |
| Push service of your browser             | Notifications, if you turn them on. Text of the agent is left out           | Do not subscribe                                    |
| ntfy or your mail server                 | Title, text and links of notifications, also text that an agent wrote       | Off until configured                                |
| Webhook of a dispatched session          | Its result or error                                                         | Off unless the caller of the API names an address   |
| S3 storage                               | Images from transcripts                                                     | Off until configured                                |
| Speech service                           | Your recordings, and texts that are read aloud                              | Off until configured                                |
| Emoji service                            | Names of sessions, for users who turn on emoji names                        | Off until configured                                |
| Langfuse, trace collector                | Usage and timing. Langfuse gets prompts only if you allow it                | Off until configured                                |
| Linked servers                           | What you share in a [linked room](/linked-servers/)                         | `CCTUI_CCTUIVERSE=0`                                |

The daemon connects to your server. It also downloads its updates from `github.com`, unless the server has a GitHub token and passes them on. The agents make their own connections. cctui sends no usage statistics to its authors.

## Signed updates

The daemon and the terminal client check a signature (minisign) and a checksum before they install an update. The public key is part of the program. The install script checks only the checksum. Container images are not covered by this signature.

## Hardening checklist

- Serve cctui over `https`. Between the daemon and the server there is no extra protection beyond this connection and the machine key.
- Keep the server in a private network or VPN, or put a login proxy in front. Machines must still reach the server.
- Do not publish the database port, and use your own database password.
- Set `CCTUI_TRUSTED_PROXY_HOPS` to the number of proxies in front, so that rate limits work per caller.
- Create a normal user for daily work. Use the admin token only for administration.
- Give each person a user, and scripts a key with few scopes.
- Use passkeys and keep the keys out of the browser.
- Run the daemon as a user that can reach only what the agents need.
- Leave `CCTUI_METRICS_PUBLIC` off, or block `/metrics` from outside.
- Back up the database and the vault key, in two different places.
- Look at **Settings › Users & keys** from time to time, and at **Settings › About › Open events**.

If a machine is lost, revoke it as described in [Users, keys and sign-in](/sign-in/#take-access-away).
