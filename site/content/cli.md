---

title: Command reference
description: All commands and options of cctui, cctui-daemon and cctui-admin.
---

cctui has three command line programs. `--help` after any command shows its options, and `--version` shows the version.

| Program        | For                                   | How to get it                                                                                          |
| -------------- | ------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| `cctui`        | Read and drive sessions in a terminal | [GitHub releases](https://github.com/DorskFR/cctui/releases), see [Terminal client](/terminal-client/) |
| `cctui-daemon` | Run agents on a machine               | The install script, see [Enroll a machine](/enroll/)                                                   |
| `cctui-admin`  | Manage users, machine keys and skills | Build it from the source, see [below](#cctui-admin)                                                    |

## cctui

Without a command, `cctui` opens the session list.

| Command                       | What it does                                              |
| ----------------------------- | --------------------------------------------------------- |
| `cctui`                       | Open the session list                                     |
| `cctui login`                 | Sign in through the browser, or with a key                |
| `cctui logout`                | Forget the stored sign-in                                 |
| `cctui open <session id>`     | Open one conversation, also an archived one               |
| `cctui diagnose <session id>` | Print what the daemon and the server know about a session |
| `cctui update`                | Install the version that the server runs                  |

| Option               | Command  | Meaning                                                                             |
| -------------------- | -------- | ----------------------------------------------------------------------------------- |
| `--filter <query>`   | all      | Open the list with this search                                                      |
| `--server <address>` | `login`  | The server. Default: the stored one, then `CCTUI_URL`, then `http://localhost:8700` |
| `--key [<key>]`      | `login`  | Use an existing key. Without a value, the command asks for it                       |
| `--revoke`           | `logout` | Also make the key invalid on the server                                             |
| `--seq <number>`     | `open`   | Start at this position in the transcript                                            |
| `--force`            | `update` | Install the version even if it is older                                             |

```sh
cctui login --server https://cctui.example.com
cctui --filter "machine:laptop status:active"
```

| Variable                   | Meaning                                                   |
| -------------------------- | --------------------------------------------------------- |
| `CCTUI_URL`, `CCTUI_TOKEN` | Server and key, in place of the stored sign-in            |
| `CCTUI_CHANNEL`            | `beta` lets a stable client update to a beta version      |
| `CCTUI_TAG`                | The release that an update installs, for example `v1.2.3` |
| `CCTUI_TUI_CONFIG`         | Path of the configuration file                            |

## cctui-daemon

The daemon reads `daemon.toml`. On Linux it is in `~/.config/cctui/`, on a Mac in `~/Library/Application Support/cctui/`. `--config <path>` before the command, or `CCTUI_DAEMON_CONFIG`, names another file.

| Command                         | What it does                                                                   |
| ------------------------------- | ------------------------------------------------------------------------------ |
| `enroll [<user@host>]`          | Register this machine, or another one over SSH                                 |
| `run`                           | Connect and run agents. The service does this for you                          |
| `status`                        | Show the configuration without the key, the service and the version            |
| `update`                        | Install the newest release and keep live sessions                              |
| `doctor`                        | Check folder access, network access and the Claude Code version                |
| `service install`               | Install and start the service for your user                                    |
| `service uninstall`             | Stop and remove the service                                                    |
| `service restart`               | Restart it. This ends live Codex and opencode sessions                         |
| `service status`                | Show the state and the last log lines                                          |
| `service unit`                  | Print the service file, to install it by hand                                  |
| `preview open`, `preview close` | Show a local web server through cctui, or stop that. For use inside a session  |
| `scrub-transcripts`             | Mask secrets in the Claude Code transcripts on this machine and print a report |
| `selfcheck`                     | Test that the program can start                                                |

### Options of enroll

| Option                            | Meaning                                                                                |
| --------------------------------- | -------------------------------------------------------------------------------------- |
| `--server-url <address>`          | The server. Required                                                                   |
| `--token <key>`                   | A key with the `enroll` scope. Required                                                |
| `--name <name>`                   | Name of the machine. Required for this machine, optional over SSH                      |
| `--kind <kind>`                   | `persistent` (default), or `ephemeral` for a machine that will disappear               |
| `--permanent`                     | Ask for a machine key that never expires. This needs a sign-in with all of your scopes |
| `--verify-timeout-secs <seconds>` | SSH only: how long to wait for the machine to connect. Default 90                      |

```sh
cctui-daemon enroll --server-url https://cctui.example.com --token <key> --name laptop
cctui-daemon service install
```

Over SSH, one command installs the daemon, registers the machine and starts the service. The other machine needs Linux with systemd:

```sh
cctui-daemon enroll alice@build-server --server-url https://cctui.example.com --token <key>
```

### Other options

| Option             | Command             | Meaning                                                                              |
| ------------------ | ------------------- | ------------------------------------------------------------------------------------ |
| `--no-auto-update` | `run`               | Do not look for updates                                                              |
| `--grant`          | `doctor`            | Mac only: ask for the privacy permissions again                                      |
| `--yes`            | `doctor`            | With `--grant`: also restart the daemon, which ends live Codex and opencode sessions |
| `--yes`            | `service restart`   | Do not ask for confirmation                                                          |
| `--port <port>`    | `preview`           | The local port. Required                                                             |
| `--session <id>`   | `preview`           | The session. Default: `CCTUI_SESSION_ID`, which is set inside a session              |
| `--dry-run`        | `scrub-transcripts` | Report only, change nothing                                                          |

```sh
cctui-daemon scrub-transcripts --dry-run
```

`scrub-transcripts` never changes the file of a live session, and it only reports on Codex transcripts.

| Variable                                | Meaning                                                          |
| --------------------------------------- | ---------------------------------------------------------------- |
| `CCTUI_SERVER_URL`, `CCTUI_MACHINE_KEY` | Server and machine key for `run`, in place of the file. Set both |
| `CCTUI_DAEMON_CHANNEL`                  | `stable` or `beta`                                               |
| `CCTUI_DAEMON_AUTOUPDATE`               | `0` turns automatic updates off                                  |
| `CCTUI_DAEMON_AUTOUPDATE_INTERVAL_SECS` | Time between checks. Default 300. A value below 30 is ignored    |

`--help` also lists internal commands such as `ask-hook` and `mcp-agent`. The daemon calls them itself.

## cctui-admin

This program is not part of the releases. Build it with Rust from a copy of the repository:

```sh
git clone https://github.com/DorskFR/cctui
cd cctui
cargo build --release -p cctui-admin
./target/release/cctui-admin --version
```

| Option               | Meaning                                                     |
| -------------------- | ----------------------------------------------------------- |
| `--server <address>` | The server, or `CCTUI_URL`. Default `http://localhost:8700` |
| `--token <key>`      | The key, or `CCTUI_ADMIN_TOKEN`                             |

`user` and `machine` need the key of an administrator.

| Command                      | What it does                                                                                                                                 |
| ---------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| `user create <name>`         | Create a user and print the key once. `--save` also stores it as the sign-in of this computer                                                |
| `user list`                  | List users with their ids                                                                                                                    |
| `user revoke <id>`           | Block a user                                                                                                                                 |
| `user rotate <id>`           | Give a user a new key                                                                                                                        |
| `user machines <id>`         | List the machines of a user                                                                                                                  |
| `machine rename <id> <name>` | Set a display name. `--clear` in place of the name removes it                                                                                |
| `machine rotate <id>`        | Give a machine a new key                                                                                                                     |
| `machine revoke <id>`        | Block a machine                                                                                                                              |
| `usage`                      | Show the usage limits of your accounts. `--json` prints a stable format for scripts                                                          |
| `skills list`                | List the skills stored on the server                                                                                                         |
| `skills push <name>`         | Upload `~/.claude/skills/<name>/`. `--root <folder>` reads another folder, `--version <label>` names the version. This needs `tar` with zstd |
| `enroll`                     | Create a machine key and write it to `machine.json`. `--hostname <name>` sets the name, `--user-token <key>` or `CCTUI_USER_TOKEN` the key   |

```sh
export CCTUI_URL=https://cctui.example.com
export CCTUI_ADMIN_TOKEN=<admin key>
./target/release/cctui-admin user create alice
```

> [!NOTE]
> `cctui-admin enroll` does not set up the daemon: the daemon reads `daemon.toml`, not `machine.json`. To add a machine, use `cctui-daemon enroll`.

Without `--token`, `usage` and `skills` use the stored key in `machine.json` or `user.json`, together with the server address in that file. `--server` then has no effect.
