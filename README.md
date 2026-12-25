# cctui

cctui lets you follow and start coding agent sessions on your own machines from one place. It is a server that you host, a small daemon on each machine where agents run, a web page and a terminal client.

It runs the agents that you have installed: Claude Code, Codex, OpenCode, and through the Agent Client Protocol also Gemini CLI, Qwen Code, Goose and Antigravity.

![The session list of the web page, with sessions from several machines](site/static/shots/home-sessions.webp)

<sub>The picture shows invented data.</sub>

## What it does

- Shows the transcript of every session as it is written, in the browser or in a terminal, also on a phone.
- Lets you answer permission prompts and questions, write to a session and interrupt it.
- Starts sessions on any connected machine, or in short-lived Kubernetes pods.
- Gives sessions tools to start other sessions and to write to each other.
- Keeps provider logins on the server, shows how much of their quota is used, and stops requests at limits you set.
- Keeps all transcripts in PostgreSQL and searches them.

What an agent may do depends on the permission mode you start it with. cctui adds no sandbox of its own on your machines. Read [Security](site/content/security.md) before you make a server reachable from outside.

## Install

### Quick start

You need Linux, or a Mac with Apple silicon, with [Docker](https://docs.docker.com/get-started/get-docker/) and its Compose plugin, `git`, `make`, `openssl` and `curl`, and Claude Code installed and signed in. Run this as your normal user:

```sh
git clone https://github.com/DorskFR/cctui && cd cctui
make quickstart
```

This starts the server, the web page and PostgreSQL, connects this computer, and starts Claude Code in the new folder `~/cctui-test`. The first run downloads the images, which takes a few minutes. The last two lines show the address, `http://localhost:8088`, and the admin token.

Open the address and sign in with the token. Open **Sessions**, then the session in `cctui-test`. Press **Trust** if Claude asks about the folder, then **Allow** for the file it wants to write.

On a Mac, cctui needs one more step if macOS refuses it a folder: [Full Disk Access](site/content/enroll.md#full-disk-access-on-a-mac).

### Step by step

Take this way for another agent, such as Codex, or for agents on another machine. Start only the server:

```sh
make local/up
```

The last line shows the address and the admin token. Then connect the machine that runs your agents. It must run Linux (x86_64 or arm64) or macOS on Apple silicon. `http://localhost:8088` works only on the computer that runs the server:

```sh
curl -fsSL https://github.com/DorskFR/cctui/releases/latest/download/install.sh |
  sh -s -- --server-url http://localhost:8088 --token <admin-token>
```

To start a session, sign in and open **Sessions**. Press **+ New session**, pick the machine, type the full path of a folder that exists there and write a prompt. The profile below the prompt sets the agent and how much it may do without asking. Press **Launch**.

`make local/demo` fills a new server with invented data to look around.

## Documentation

The documentation is in [site/content](site/content), one file per page. These pages help most at the start:

- [Install the server](site/content/install.md): requirements, a domain with TLS, backups, removal
- [Enroll a machine](site/content/enroll.md): what the installer does, checks, removal
- [Start a first session](site/content/first-session.md)
- [Permissions](site/content/permissions.md) and [Security](site/content/security.md)
- [Updates](site/content/updates.md)
- [Troubleshooting](site/content/troubleshooting.md)

The links from one page to another and the pictures work only in the website. To read it on your computer, with Node.js:

```sh
cd site && npm ci && npm run dev
```

Notes for operators and contributors, such as wire formats and design decisions, are in [docs](docs).

## State of the project

cctui is at an early stage and changes often. One person maintains it. A release can change how something works, and database changes go only forward: make a backup before you update. The [releases](https://github.com/DorskFR/cctui/releases) list what changed.

## Development

You need Rust (nightly for formatting), Docker and Node.js.

```sh
make setup            # PostgreSQL, migrations, build
make run/server       # server on port 8700
make webui/install
make webui/dev        # web page on port 5273
```

[AGENTS.md](AGENTS.md) describes the layout of the repository and how changes are made.

## License

[MIT](LICENSE)
