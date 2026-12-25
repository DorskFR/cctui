---

title: What cctui is
description: What cctui is, what it runs, what you need, and where to start.
---

cctui lets you follow and start coding agent sessions on your own machines from one place. You host it yourself. A session is one conversation with a coding agent, such as Claude Code or Codex, in one folder on one machine.

## The parts

- **The server** stores sessions, users and settings in a PostgreSQL database.
- **The daemon**, `cctui-daemon`, is a background program. It runs once on each machine where agents work, and it starts and follows the agents there.
- **The web page** shows the sessions of all your machines. You read a session, write to it, answer its questions and start new ones. It works on a phone too.
- **The terminal client**, `cctui`, does the same work in a terminal.

The daemon connects to the server. The server never connects to the daemon, so you open no port on the machines where the agents run.

![The session list with sessions from several machines](shot:home-sessions)

## What it runs

cctui does not contain a coding agent. It uses the command-line agents that you install on your machines. cctui calls such an agent a harness.

| Harness                                   | Default                               |
| ----------------------------------------- | ------------------------------------- |
| Claude Code, Codex, OpenCode              | On, when the program is installed     |
| Gemini CLI, Qwen Code, Goose, Antigravity | Off. You turn each one on per machine |

An agent works with the files and the rights of the user who runs the daemon. cctui adds no sandbox around it on your own machines. See [Harnesses](/harnesses/) for what each one supports, and [Permissions](/permissions/) for how an agent asks before it acts.

Agents can also run in short-lived Kubernetes pods. That needs a cluster and extra setup: see [Kubernetes](/kubernetes/).

## What you need

- A computer with Docker for the server. Linux and macOS work.
- One or more machines for the agents: Linux on x86_64 or arm64, or a Mac with Apple silicon. This can be the same computer as the server.
- At least one of the agents above, installed on each of those machines. Follow the instructions of the agent's maker.
- A login or an API key for the agent. An agent that is already signed in on the machine works as it is.

There is no daemon for Windows or for Macs with an Intel processor.

## State of the project

cctui is at an early stage. It changes often, and a release can change how something works. One person maintains it. Keep a backup, and read the [release notes](https://github.com/DorskFR/cctui/releases) before you update.

The code is public on [GitHub](https://github.com/DorskFR/cctui) under the MIT license.

## Where to go next

1. [Install the server](/install/) with Docker Compose.
2. [Enroll a machine](/enroll/) so that the server knows it.
3. [Start a first session](/first-session/) and answer its permission question.

Then, when you need it:

- [Accounts](/accounts/) to use a subscription or an API key on several machines.
- [Sessions](/sessions/) and [Conversation](/conversation/) for daily use.
- [Configuration](/configuration/) for all settings of the server and the daemon.
- [Security](/security/) before you make the server reachable from other computers.
- [Troubleshooting](/troubleshooting/) when something does not work.
