---

title: Architecture
description: The parts of cctui, how they connect, where data is stored, and what happens when a part is down.
---

cctui is one server, one PostgreSQL database, and a small program called the daemon on every machine where agents run. All other parts are clients of the server. The daemon connects out to the server, so your machines need no open port.

![The server in the middle, with clients, machines, workers and model providers around it](shot:architecture)

## The parts

| Part                      | What it does                                                                              | Where it runs                                                                 |
| ------------------------- | ----------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------- |
| Server, `cctui-server`    | HTTP API, live connections, permissions, accounts, and the gateway to the model providers | A container, port 8700                                                        |
| PostgreSQL                | Stores all lasting data of the server                                                     | Your database                                                                 |
| Web UI                    | The pages in the browser                                                                  | Static files in a second container. The local stack publishes it on port 8088 |
| Daemon, `cctui-daemon`    | Starts and watches the agents of one machine                                              | Each machine, under your user                                                 |
| Terminal client, `cctui`  | Sessions and conversations in a terminal                                                  | Anywhere                                                                      |
| Admin tool, `cctui-admin` | Users, machine keys and usage from a shell                                                | Anywhere                                                                      |
| Dispatcher                | Starts a throwaway worker for each task                                                   | Your Kubernetes cluster                                                       |
| Guard proxy               | Checks and signs the network traffic of a worker                                          | Beside each worker                                                            |

You need the server, PostgreSQL, the web UI and one daemon. The others are optional. See [Kubernetes](/kubernetes/) for dispatchers and the guard proxy.

## Who connects to whom

| From                              | To                        | Connection                                                    |
| --------------------------------- | ------------------------- | ------------------------------------------------------------- |
| Browser, terminal client          | Server                    | HTTPS for requests, WebSocket for live events                 |
| Admin tool, your scripts          | Server                    | HTTPS. See [API](/api/)                                       |
| Daemon                            | Server                    | WebSocket, opened by the daemon and kept open                 |
| Dispatcher                        | Server                    | WebSocket, opened by the dispatcher and kept open             |
| Worker                            | Server                    | The same as a daemon, through the guard proxy                 |
| Agent with a cctui account        | Server, then the provider | HTTPS to the gateway. The server adds the provider credential |
| Agent on the login of the machine | The provider              | HTTPS, directly. cctui is not in between                      |
| Server                            | PostgreSQL                | The database connection                                       |

The browser must reach the web UI and the server under one address. A reverse proxy sends `/api/`, `/gateway/` and a few other paths to the server and the rest to the web UI. See [Configuration](/configuration/) for the list. Daemons, workers and agents that use the gateway need to reach the server address too.

## What happens when an agent asks for permission

1. The agent wants to use a tool. The daemon holds the call and sends a request to the server.
2. The server shows the request in every client you have open. A client that connects later gets it too.
3. You answer in one of them.
4. The server sends the answer to the daemon, and the agent goes on.

## Where data lives

| Data                                                   | Place                                                                   |
| ------------------------------------------------------ | ----------------------------------------------------------------------- |
| Users, keys, machines, settings, sessions, transcripts | PostgreSQL                                                              |
| Provider credentials                                   | PostgreSQL, encrypted with `CCTUI_VAULT_KEY`                            |
| Images from transcripts                                | PostgreSQL by default, or a folder or an S3 bucket if you configure one |
| The agent's own files and your code                    | The machine. cctui reads the transcripts and copies them to the server  |
| Server address and machine key                         | `daemon.toml` on the machine, readable by your user only                |

Back up PostgreSQL and keep a copy of `CCTUI_VAULT_KEY`. Without that key the stored provider credentials cannot be read. See [Configuration](/configuration/).

## When a part is down

| Part        | Effect                                                                                                                                                                                                                                  |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Server      | You cannot see or control sessions. Agents on the login of the machine keep working. Agents that use a cctui account cannot reach their model. Daemons and dispatchers try again after 5 seconds, then more slowly, up to once a minute |
| PostgreSQL  | The server cannot serve requests. `/readyz` answers `503`                                                                                                                                                                               |
| Daemon      | The machine shows as offline. A message to its sessions fails with an error. A new session waits for the machine for up to 24 hours                                                                                                     |
| Machine     | The same as the daemon, and its agents stop                                                                                                                                                                                             |
| Dispatcher  | New dispatches fail after 45 seconds. Workers that already run keep their own connection to the server                                                                                                                                  |
| Guard proxy | Its worker has no network                                                                                                                                                                                                               |

After a break the daemon reads on in the transcripts and sends what is missing.

A restart of the daemon service ends live Codex and opencode sessions on that machine. Claude Code sessions survive. An update with `cctui-daemon update` keeps them all. See [Updates](/updates/).

## More than one server

One server is enough for most installations. You can run several copies on the same database, but each copy then needs `CCTUI_POD_IP`, so that they can pass commands to each other. Without it, a command that arrives at one copy does not reach a daemon that is connected to another.

To let sessions on two separate cctui installations talk to each other, see [Linked servers](/linked-servers/).
