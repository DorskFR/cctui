<img src="docs/assets/icon.svg" width="64" height="64" alt="cctui logo">

# cctui

Follow, answer and start coding agents on all your machines, from one page that you host yourself.

[![Release](https://img.shields.io/github/v/release/DorskFR/cctui)](https://github.com/DorskFR/cctui/releases/latest)
[![CI](https://github.com/DorskFR/cctui/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/DorskFR/cctui/actions/workflows/ci.yml?query=branch%3Amain)
[![Docs](https://img.shields.io/website?url=https%3A%2F%2Fdorskfr.github.io%2Fcctui%2F&up_message=online&label=docs)](https://dorskfr.github.io/cctui/)
[![License](https://img.shields.io/github/license/DorskFR/cctui)](LICENSE)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/tour-dark.webp">
  <img alt="The session list. A session opens, its agent asks for permission to run a test, a click on Allow, the test passes and the agent starts a subagent." src="docs/assets/tour-light.webp" width="960">
</picture>

<sub>The real page of 0.36.0 with invented data.</sub>

**[Quick start](https://dorskfr.github.io/cctui/)** ·
**[Documentation](https://dorskfr.github.io/cctui/about/)** ·
**[Security](https://dorskfr.github.io/cctui/security/)** ·
**[Updates](https://dorskfr.github.io/cctui/updates/)** ·
**[Releases](https://github.com/DorskFR/cctui/releases)**

## What you get

- **One list for every agent.** Claude Code, Codex, OpenCode, Gemini CLI, Qwen Code, Goose and Antigravity, on any number of machines.
- **Answers from anywhere.** Permission prompts, questions and messages, at your desk or on your phone. By voice too, with a speech service.
- **Sessions where you need them.** Start one on any connected machine, or in a short-lived Kubernetes pod.
- **Agents that work together.** A session can start others and write to them.
- **An eye on the limits.** Several accounts, how much of each is used, and a stop where you set it.
- **Everything kept.** All transcripts in your own PostgreSQL, with search.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/phone-dark.webp">
  <img alt="Three phone screens: the session list, a permission prompt with Deny and Allow, and the form for a new session" src="docs/assets/phone-light.webp" width="900">
</picture>

A server, a small daemon on each machine, this page and a [terminal client](https://dorskfr.github.io/cctui/terminal-client/). cctui adds no sandbox on your machines: read [Security](https://dorskfr.github.io/cctui/security/) before others can reach your server.

## Quick start

You need Linux or a Mac with Docker, `git`, `make`, `openssl` and `curl`, and Claude Code installed and signed in.

```sh
git clone https://github.com/DorskFR/cctui && cd cctui
make quickstart
```

It starts the server, connects this computer and starts a first session. The last two lines show the address, `http://localhost:8088`, and the token to sign in with. With another agent or another machine, go [step by step](https://dorskfr.github.io/cctui/install/).

## State of the project

Early, and changing often; a small project. Database changes go only forward, so [make a backup](https://dorskfr.github.io/cctui/install/#back-up) before you update.

## Development

You need Rust (nightly for formatting), Docker and Node.js.

```sh
make setup            # PostgreSQL, migrations, build
make run/server       # server on port 8700
make webui/install
make webui/dev        # web page on port 5273
```

[AGENTS.md](AGENTS.md) describes the layout and how changes are made. Wire formats and decisions are in [docs](docs).

## License

[MIT](LICENSE)
