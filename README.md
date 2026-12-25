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

You need Docker with the Compose plugin, `git`, `make` and `openssl`. The images are for x86_64; on an arm64 computer, run `export DOCKER_DEFAULT_PLATFORM=linux/amd64` first.

```sh
git clone https://github.com/DorskFR/cctui && cd cctui
make local/up
```

This starts the server, the web page and PostgreSQL, and prints the address, `http://localhost:8088`, and the admin token you sign in with.

Then connect the machine that runs your agents. This can be the same computer. It must run Linux (x86_64 or arm64) or macOS on Apple silicon:

```sh
curl -fsSL https://github.com/DorskFR/cctui/releases/latest/download/install.sh |
  sh -s -- --server-url http://localhost:8088 --token <admin-token>
```

[Install the server](site/content/install.md) and [Enroll a machine](site/content/enroll.md) describe the same steps with a domain, TLS, backups and removal. `make local/demo` fills a new server with invented data to look around.

## Documentation

The documentation is in [site/content](site/content/index.md). To read it as a website:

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
