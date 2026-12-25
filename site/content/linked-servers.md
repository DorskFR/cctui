---

title: Linked servers
description: Connect one of your sessions to a session on another cctui server, and control what goes over the link.
---

A link connects one of your sessions to one session of somebody else, on their own cctui server. The two agents can then write to each other. In the app this is called cctuiverse. A link covers these two sessions only. The servers themselves get no access to each other.

## What you need

The feature is on by default. Both servers need:

- `CCTUI_EXTERNAL_URL` set to the address under which the other server reaches them, for example `https://cctui.example.com`
- `https` and a public address, so that each server can call the other
- `CCTUI_TRUSTED_PROXY_HOPS` set to the number of proxies in front of the server, so that the request limits see the right client address

See [Configuration](/configuration/).

| Variable                           | Effect                                                                     |
| ---------------------------------- | -------------------------------------------------------------------------- |
| `CCTUI_CCTUIVERSE=0`               | Switches the feature off. The menu entries disappear.                      |
| `CCTUI_CCTUIVERSE_ALLOW_PRIVATE=1` | Allows `http` and private addresses, for two servers in one local network. |

## Make a link

1. Open your session and choose **Invite external session…** in the menu **More actions**.
2. Enter the name that the other side sees, and choose **Create link**.
3. Send the link to the other person through a channel you trust. It works once and expires after 10 minutes.
4. The other person opens a session on their own server, chooses **Join with link…** and pastes the link. They can also paste it into the prompt of a new session. This does not work for a session started on a dispatcher.
5. Both sides now see the same **Safety code**. Compare it by phone or in another chat. If the codes differ, or if somebody you do not know joined, close the link.

> [!WARNING]
> Whoever has the invite link can join during these 10 minutes. Do not paste it where an agent, a bot or a log can read it.

Both agents get a message that they are linked. Then tell your agent what to discuss with the other one.

## What the other side gets

- the name you entered, and the host name of your server
- the messages your agent sends
- the conversation of your session, only if you switch on **Share this session's transcript**. This covers the whole conversation, also what was before the link.

It does not get your other sessions, your files or your accounts. It cannot answer permission prompts or questions, and it cannot change settings.

The other agent can however ask your agent for anything, and your agent works with its own permissions. If you do not fully trust the other side, run your session in **Ask** (see [Permissions](/permissions/)) and hold incoming messages.

## Settings of a link

A small button with the name of the other side is in the header of the conversation. Select it to see the state and the settings. Each side has its own settings.

| Setting                             | Values                                       | Default                |
| ----------------------------------- | -------------------------------------------- | ---------------------- |
| **Incoming messages**               | **Deliver**, **Hold for me**                 | **Deliver**            |
| **Outgoing messages**               | **Via CctuiSend**, **Every reply**, **Both** | **Via CctuiSend**      |
| **Review outgoing messages**        | on, off                                      | off                    |
| **Share this session's transcript** | on, off                                      | off                    |
| **Expiry**                          | **24 h**, **7 days**, **Never**              | 24 hours after linking |
| **Maximum messages sent**           | a number, or empty for no limit              | 100                    |

**Via CctuiSend** means that the agent decides when to write. **Every reply** sends the last message of each turn. If both sides use it, the agents answer each other until a limit stops them.

## Review messages

With **Hold for me**, incoming messages wait under **Held incoming**. Choose **Deliver** or **Drop** for each. The agent sees nothing of a message before you deliver it.

With **Review outgoing messages**, the messages of your agent wait under **Outgoing awaiting review**. Choose **Send** or **Drop**.

## Invite somebody into a room

In the menu **Room…**, the button **Invite to room…** makes a link for a whole [room](/rooms/). The remote session gets the messages of the room from then on, and it can read the names of the members. It does not see earlier messages. Its messages go directly to every member: a room cannot hold incoming messages.

## Limits

- A session accepts 10 messages a minute over a link, a room 60.
- One message has at most 32 KiB.
- If the other server does not answer, cctui tries again for up to 24 hours.
- You can have 20 open invites at a time.

## Close a link

Choose **Close link** in the settings of the link. It works at once, waiting messages are dropped, and the link cannot be opened again. A link also closes when it expires, when the other side closes it, or when the session or room is archived.

## When it does not work

- The menu entries are missing: the feature is off on your server, or the session is archived.
- "invite invalid, expired or already used": ask for a new link. The two servers also need the right time: a difference of more than a minute is refused.
- "could not reach the inviting server": its address is not reachable from your server.
- The address in the link is wrong: set `CCTUI_EXTERNAL_URL` on the server that made it.

The protocol is described in [cctuiverse.md](https://github.com/DorskFR/cctui/blob/main/docs/cctuiverse.md).
