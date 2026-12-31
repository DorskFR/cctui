---

title: Troubleshooting
description: Common failures of the server, the daemon and the agents, with their cause and how to fix them.
---

Look for the message or the symptom that you see. Commands for the server run in the `cctui` folder. Commands for the daemon run on the machine, as the user who enrolled it.

## Where to look first

| What                                      | Command                                    |
| ----------------------------------------- | ------------------------------------------ |
| Server containers                         | `make local/ps`                            |
| Server log                                | `make local/logs`                          |
| Daemon settings and version               | `~/.local/bin/cctui-daemon status`         |
| Daemon log                                | `~/.local/bin/cctui-daemon service status` |
| Folder access, Claude Code, macOS network | `~/.local/bin/cctui-daemon doctor`         |

## The server does not start

### "permission denied" from Docker

The full message names `docker.sock`.

**Cause:** on Linux, your user may not use Docker.

**Fix:** add your user to the group `docker`, then log out and in again. Members of this group have the same power as root on this computer. Do not run `make local/up` with `sudo`: the settings file then belongs to root.

```sh
sudo usermod -aG docker "$USER"
```

### "Cannot connect to the Docker daemon"

**Cause:** Docker is not running.

**Fix:** on a Mac, start Docker Desktop or the Docker program that you use. On Linux, run `sudo systemctl start docker`. Then run `make local/up` again.

### "openssl is needed to generate deploy/local/.env"

**Fix:** install `openssl` and run `make local/up` again.

### "no matching manifest for linux/arm64"

**Cause:** the cctui images exist for x86_64 only, and your computer has an arm64 processor.

**Fix:** cctui asks Docker for the x86_64 images by itself, unless `DOCKER_DEFAULT_PLATFORM` is set to something else. Remove that setting in this terminal and get the newest files:

```sh
unset DOCKER_DEFAULT_PLATFORM
git pull
make local/up
```

### "run make local/up to generate deploy/local/.env"

**Cause:** the admin token or the vault key is missing or empty in `deploy/local/.env`.

**Fix:** if this server has no data yet, delete the file and start again. If it has data, put your saved vault key back in the file instead.

```sh
rm deploy/local/.env
make local/up
```

### "refusing to start: CCTUI_VAULT_KEY"

**Cause:** the vault key is missing, is not hexadecimal, or is shorter than 32 bytes (64 characters).

**Fix:** restore the key from your backup of `deploy/local/.env`. For a new server without data, use the output of `openssl rand -hex 32`. If the key is lost, the stored provider credentials cannot be recovered: set a new key and sign in to every [account](/accounts/) again.

### "port is already allocated"

**Cause:** another program uses port 8088 or 8700.

**Fix:** set other ports in `deploy/local/.env`. The address must match the first port. Then run `make local/up` again and open the address in its last line, here `http://localhost:8089`.

```text
CCTUI_UI_PORT=8089
CCTUI_SERVER_PORT=8701
CCTUI_EXTERNAL_URL=http://localhost:8089
```

## The web page

### "Invalid or unauthorized token."

**Cause:** the token is wrong, expired or revoked. The key of a machine cannot sign in.

**Fix:** use the admin token from `deploy/local/.env`, or ask an admin for a new user token.

### The page opens, but nothing updates

The developer tools of the browser show error 403 for a WebSocket connection.

**Cause:** you opened the page at an address that the server does not know. It refuses live connections from other addresses.

**Fix:** add the address, exactly as in the address bar and without a path, to `CCTUI_ALLOWED_ORIGINS` in `deploy/local/.env`. Separate several with commas. Then run `make local/up`. If the error is not 403, check that your proxy passes WebSocket upgrades: see [Use a domain with TLS](/install/#use-a-domain-with-tls).

### Attaching a file fails with error 413

**Cause:** a proxy in front of cctui refuses the size.

**Fix:** allow request bodies of at least 24 MB in that proxy.

## The machine

### The installer stops

| Message                                                | Fix                                                                                                                                                                                 |
| ------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| "there is no cctui-daemon for"                         | This system is not supported. See [Enroll a machine](/enroll/#before-you-start)                                                                                                     |
| "cannot download"                                      | Check the internet connection. On a Mac, the release may not have its Mac build yet: try later                                                                                      |
| "this machine is enrolled already"                     | Add `--again` to enroll it with a new key. The old entry stays in the list until you revoke it                                                                                     |
| "run it as the user who runs your agents, not as root" | Run it without `sudo`                                                                                                                                                               |
| "error sending request"                                | The machine cannot reach the address after `--server-url`. `localhost` works only on the computer that runs the server                                                              |
| "enroll failed (401"                                   | The token is wrong or older than 15 minutes. Create a new one                                                                                                                       |
| "enroll failed (403"                                   | The token has no `enroll` right, or it is the key of a machine                                                                                                                      |
| "the service did not start"                            | On Linux, `systemctl --user status` must work. Log in as the user directly, not with `su`. The machine is enrolled already, so then run `~/.local/bin/cctui-daemon service install` |

### The machine is offline

**Cause:** the daemon does not run or cannot reach the server. A machine without contact is `stale` after 5 minutes and `offline` after an hour.

**Fix:** run `~/.local/bin/cctui-daemon service status` and read the last log lines.

- The service is stopped: run `~/.local/bin/cctui-daemon service install`.
- "daemon connection failed" or "daemon_auth failed": check that the address in `cctui-daemon status` opens from this machine. `localhost` is correct only on the server itself.
- It goes offline when you log out of Linux: run `sudo loginctl enable-linger "$USER"`.

### "daemon_auth rejected"

**Cause:** the server does not accept the key of the machine. Somebody revoked it, or the server has a new database.

**Fix:** create a new command on the card **Enroll a machine** and add `--again` at its end.

### macOS: "folder access denied" or "macOS needs permission approvals"

**Cause:** macOS blocks the daemon or Claude Code from a protected folder or from the local network. With a blocked network cctui starts no Claude Code session on this Mac until it is fixed; with a blocked folder only the sessions inside that folder are refused.

**Fix:** do the step [Full Disk Access](/enroll/#full-disk-access-on-a-mac), then run this at the Mac and accept its questions:

```sh
~/.local/bin/cctui-daemon doctor --grant
```

The line "the running daemon" is the one that counts: the command makes the daemon check again, and prints what is still missing. "from this terminal" can say "ok" at the same time, because macOS gives the terminal its own permissions.

## The agent

### The agent is not installed on this machine

The message contains "was not found on the daemon's PATH".

**Cause:** the program is missing, or it is in a folder that the service does not search. The service does not read your shell's startup files. This is common for programs installed with `nvm` or another version manager.

**Fix:** in a terminal where the agent works, install the service again. It takes over the search path of that terminal. The restart ends running Codex and OpenCode sessions.

```sh
~/.local/bin/cctui-daemon service install
~/.local/bin/cctui-daemon service restart
```

### The agent is not signed in, or shows error 401

**Cause:** without an account in cctui, the agent needs its own login on the machine. With an account, the provider rejected the stored login.

**Fix:** on the machine, start the agent in a terminal and sign in. For an account, press **Reauthenticate** on the page **Accounts**. Then send your message again.

### Sessions fail only with an account

**Cause:** the machine cannot reach the address in `CCTUI_EXTERNAL_URL`, or your proxy does not forward everything to cctui.

**Fix:** check both with [Use a domain with TLS](/install/#use-a-domain-with-tls). Start a new session afterwards. If the message says that the gateway refused the base URL, an admin must add the host to **Allowed private servers**: see [Accounts](/accounts/#add-an-api-key-or-your-own-endpoint).

### "codex's sandbox (bubblewrap) cannot start on this host"

**Cause:** the Linux system blocks a function that the Codex sandbox needs. Ubuntu 24.04 and later do this by default. Only the mode **Auto** is refused.

**Fix:** use the mode **Ask**, or allow it on the machine as described in [codex-sandbox.md](https://github.com/DorskFR/cctui/blob/main/docs/codex-sandbox.md). This needs admin rights.

## Versions do not match

### The daemon has another version than the server

The daemon follows its server. It checks regularly and never installs an older version. To update now:

```sh
~/.local/bin/cctui-daemon update
```

If it stays behind, the server may run a beta. Machines install a beta only when you allow it: see [Updates](/updates/).

### "daemon on ..., CLI on ...: restart it when idle"

**Cause:** Claude Code was updated, but its background process still runs the old version.

**Fix:** usually none. cctui restarts it when no Claude session is running. An admin can request this in **Settings › Instance › Machines & harnesses** with **Restart when idle**.

## Report a problem

Open an issue on [GitHub](https://github.com/DorskFR/cctui/issues). Add the output of `cctui-daemon status` and the log lines around the failure. Remove tokens, addresses and private text first.
