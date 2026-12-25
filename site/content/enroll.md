---

title: Enroll a machine
description: Install the cctui daemon on Linux or macOS, connect it to your server, check it and remove it.
---

To enroll a machine means to install `cctui-daemon` on it and to register it on your server. You do this once per machine. The [Quick start](/) does it for the computer that runs the server.

## Before you start

- The machine runs Linux on x86_64 or arm64, or macOS on Apple silicon.
- `curl` is installed. On Ubuntu, `sudo apt install curl` adds it. On Linux, you also need systemd with user services, which most desktop and server distributions have.
- At least one agent is installed, for example `claude`, `codex` or `opencode`, and it works in a terminal.
- The machine can reach the server. `http://localhost:8088` works only on the computer that runs the server. For other machines, first follow [Use a domain with TLS](/install/#use-a-domain-with-tls).

Run every command as the user who runs your agents, without `sudo`.

## Enroll from the web page

### 1. Create the command

Open cctui at an address that the machine can reach: the command contains the address from your browser. Open the account menu at the top right, then **Settings**. If you signed in with the admin token, you are an admin. As an admin, open **Users & keys**. As another user, open **Accounts** and look under **Profile**. The card **Enroll a machine** shows a command. Press **Create token** to put a token in it, then **Copy**.

![The card "Enroll a machine" with a complete command](shot:enroll-command)

The token works for 15 minutes. The machine gets a key of its own, which does not expire with the token.

### 2. Run it on the machine

Paste the command into a terminal on the machine. It looks like this, with your own address and token. It installs the daemon of the same version as your server.

```sh
curl -fsSL https://github.com/DorskFR/cctui/releases/download/v<version>/install.sh | sh -s -- --server-url https://cctui.example.com --token <token>
```

The last line is `Done. <name> shows up in cctui within a few seconds.` If you see another message at the end, look it up in [The installer stops](/troubleshooting/#the-installer-stops). On a Mac, one more step follows: [Full Disk Access](#full-disk-access-on-a-mac).

The machine belongs to the user who created the token. That user and the admins see its sessions.

## Enroll without the web page

You can also run the installer with the admin token or with the token of a user. This command takes the newest stable release.

```sh
curl -fsSL https://github.com/DorskFR/cctui/releases/latest/download/install.sh | sh -s -- --server-url http://localhost:8088 --token <token> --name <machine-name>
```

| Option         | Meaning                                                     |
| -------------- | ----------------------------------------------------------- |
| `--server-url` | Address of the server, as this machine reaches it. Required |
| `--token`      | The token. Required                                         |
| `--name`       | Name shown in cctui. Default: the host name                 |
| `--again`      | Enroll a machine that is enrolled already, with a new key   |

A command with a token in it stays in the history of your shell. Prefer the 15-minute token over the admin token. To keep the token out of the history and the process list, put it into `CCTUI_ENROLL_TOKEN` first and leave out `--token`:

```sh
printf 'Token: '; stty -echo; read -r CCTUI_ENROLL_TOKEN; stty echo; export CCTUI_ENROLL_TOKEN
```

Close the terminal afterwards, or run `unset CCTUI_ENROLL_TOKEN`. `cctui-daemon enroll` reads it too.

`--again` adds a new entry. The old one stays in the list and its key stays valid until you [revoke it](#2-revoke-its-key).

## What it installs

The installer needs no admin rights. It checks the download against the checksums of the release.

|                          | Linux                                         | macOS                                             |
| ------------------------ | --------------------------------------------- | ------------------------------------------------- |
| Program                  | `~/.local/bin/cctui-daemon`                   | `~/.local/bin/cctui-daemon`                       |
| Settings and machine key | `~/.config/cctui/daemon.toml`                 | `~/Library/Application Support/cctui/daemon.toml` |
| Service                  | `~/.config/systemd/user/cctui-daemon.service` | `~/Library/LaunchAgents/dev.cctui.daemon.plist`   |
| Launcher                 | none                                          | `~/Applications/cctui-launcher.app`               |
| Logs                     | systemd journal                               | `~/Library/Logs/cctui-daemon.err.log`             |

On Linux, the installer asks systemd to keep your services running after you log out. If it says "Could not enable lingering", run `sudo loginctl enable-linger "$USER"`. On a Mac, the service runs while you are logged in to the desktop.

When you use Claude Code, the daemon also sets up a second service that keeps Claude's own background process running: `claude-daemon.service` on Linux, `dev.claude.daemon` on macOS.

The daemon updates itself to the version of your server. See [Updates](/updates/).

## Full Disk Access on a Mac

macOS protects the folders Desktop, Documents and Downloads. If it refuses the daemon access to one of them, cctui starts no Claude Code session on this Mac, in any folder. Do this step once, at the Mac:

1. Open System Settings, Privacy & Security, Full Disk Access, and press **+**.
2. In the file window, press Cmd+Shift+G and paste `~/Applications/cctui-launcher.app`.
3. Press Open, and check that the switch of `cctui-launcher` is on.
4. In a terminal, run `~/.local/bin/cctui-daemon service restart` and answer `y`.

If your server is on the local network, macOS can also ask for Local Network access. Allow it.

## Check it

In cctui, open **Settings › Accounts › Machines**. The machine is listed under **My machines** as `online`. On the machine:

```sh
~/.local/bin/cctui-daemon status
~/.local/bin/cctui-daemon doctor
```

`status` shows the server address and says `service: running`. `doctor` shows the installed version of Claude Code and tests access to folders. On a Mac it also tests the network. You want the line `machine health: ok`. `claude: cli not found` matters only if you use Claude Code.

If something is wrong, see [Troubleshooting](/troubleshooting/).

## Service commands

| Command                          | What it does                                               |
| -------------------------------- | ---------------------------------------------------------- |
| `cctui-daemon service status`    | State of the service and the last log lines                |
| `cctui-daemon service restart`   | Restarts it. This ends running Codex and OpenCode sessions |
| `cctui-daemon service install`   | Writes the service again and starts it                     |
| `cctui-daemon service uninstall` | Stops and removes the service                              |

If your shell does not find `cctui-daemon`, write `~/.local/bin/cctui-daemon`. To follow the log on Linux, run `journalctl --user -t cctui-daemon -f`.

## Enroll another machine over SSH

From a machine that has `cctui-daemon`, you can install it on a second Linux machine. You need SSH access with a key, without a password prompt. Connect once with `ssh <user>@<host>` first, so that SSH knows the host.

```sh
~/.local/bin/cctui-daemon enroll <user>@<host> --server-url https://cctui.example.com --token <token>
```

This checks the machine, installs the daemon and its service, and waits until it is connected. It does not work for a Mac: run the installer there.

## Remove a machine

### 1. Remove the daemon

On Linux:

```sh
~/.local/bin/cctui-daemon service uninstall
rm ~/.local/bin/cctui-daemon ~/.config/cctui/daemon.toml
```

On macOS:

```sh
~/.local/bin/cctui-daemon service uninstall
rm ~/.local/bin/cctui-daemon "$HOME/Library/Application Support/cctui/daemon.toml"
```

If you do not want Claude's background service either, remove it too. This ends running Claude sessions. On Linux:

```sh
systemctl --user disable --now claude-daemon.service
```

On macOS:

```sh
launchctl bootout gui/$(id -u)/dev.claude.daemon
rm ~/Library/LaunchAgents/dev.claude.daemon.plist
```

### 2. Revoke its key

Open **Settings › Accounts › Machines** and press **Revoke** at your machine. An admin opens **Settings › Users & keys**, the user, then the **Machines** tab, and presses the trash can (**Revoke**) in the row of the machine. Its key stops working. To delete the entry as well, press **Show revoked**, then the trash can (**Purge**) in the same row.

If the machine is lost or stolen, do this step first.
