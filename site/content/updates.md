---

title: Updates
description: Update the server, the daemons and the coding agents, choose a release channel, and go back to an older version.
---

You update the server. The daemons on your machines then update themselves to the version of the server.

## Update the server

Back up the database first. An update can change it, and there is no way to change it back.

### Save the database

In the folder of the repository:

```sh
docker compose -f deploy/local/docker-compose.yaml --env-file deploy/local/.env \
  exec -T postgres pg_dump -U postgres -Fc cctui > cctui.dump
```

Keep a copy of `deploy/local/.env` too. Without its vault key the stored credentials in the backup cannot be read.

### Get the new version

```sh
git pull
make local/pull
make local/up
```

If you changed files such as `docker-compose.yaml`, `git pull` can stop with a conflict. Save your changes first with `git stash` and bring them back with `git stash pop`.

`make local/pull` downloads the images and `make local/up` restarts what changed. The server changes the database when it starts. Agents on your machines keep running, and the web page reconnects.

### Check it

Open **Settings › About**. **Version** shows what is running. If the server does not start, look at `make local/logs`.

## Image tags

| Tag            | Content               |
| -------------- | --------------------- |
| `latest`       | Newest stable release |
| `X.Y.Z`        | One stable release    |
| `beta`         | Newest beta release   |
| `X.Y.Z-beta.N` | One beta release      |

The server image is `ghcr.io/dorskfr/cctui` and the web UI image is `ghcr.io/dorskfr/cctui-ui`. Use the same tag for both. To stay on one version, write both into `deploy/local/.env` and run `make local/up`:

```text
CCTUI_SERVER_IMAGE=ghcr.io/dorskfr/cctui:<version>
CCTUI_UI_IMAGE=ghcr.io/dorskfr/cctui-ui:<version>
```

A release that changes only the web UI contains the server of the release before. The server then keeps showing the older version number. This is normal, and the update is not offered again.

## Daemons

Each daemon asks its server for a new version every 5 minutes. It downloads the program, checks the signature and starts it in place. If agents are working, it waits for them, at most 30 minutes. If the new program does not work, the daemon puts the old one back.

To update now, run this on the machine:

```sh
cctui-daemon update
```

`cctui-daemon status` shows the installed version, the running version and the channel. To turn automatic updates off, set `CCTUI_DAEMON_AUTOUPDATE=0`, see [Configuration](/configuration/#daemon).

The machine must reach `github.com` for the download. If it cannot, set `CCTUI_GITHUB_TOKEN` on the server. The server then passes the files on.

On a Mac, an update can take away access to folders. `cctui-daemon doctor` shows this. If the service was installed before cctui had its launcher app, run `cctui-daemon service install` once more.

The [terminal client](/terminal-client/) also follows the version of the server when you start it.

## Coding agents

cctui can keep Claude Code and Codex up to date. This is off by default. An admin turns it on in **Settings › Instance › Machines & harnesses › Automatic agent updates**, for all machines or for single ones. It runs the update command of each agent, every 24 hours by default. The background service of an agent restarts only when nothing is running.

`CCTUI_HARNESS_AUTOUPDATE=0` on a machine forbids it there. Workers in containers are never updated, they use the agents in their image.

## Stable and beta

A machine follows the stable channel. To let it install beta versions, add this line to its `daemon.toml` and restart the daemon:

```toml
channel = "beta"
```

The channel does not choose the version. A daemon always follows its server. If you run a beta server, only machines on the beta channel update, and the others keep their version. The server announces only stable releases. You install a beta by its image tag.

## Update from the web UI

The server asks GitHub every 6 hours for a newer stable release and shows it in the account menu. An admin can then select **Update**. For this, one of your machines must be able to update the server.

### Choose the machine

Open **Settings › Instance › General › Self-update machine**. Choose the enrolled machine and the folder of your deployment.

### Write an update command

Set these variables for the daemon on that machine, as described in [Configuration](/configuration/#daemon). The user of the daemon must be able to run `git`, `make` and `docker`. The command below fits a clone of the repository in `/srv/cctui`:

```text
[Service]
Environment="CCTUI_UPDATE_DIR=/srv/cctui"
Environment="CCTUI_UPDATE_COMMAND=git pull && make local/pull && make local/up"
```

The daemon runs the command and waits until the server reports the new version. If that fails, it runs the rollback command, if you set one. The web UI shows the end of the output. After a release that changes only the web UI the server never reports the new version, so the run ends as failed although the web UI is new. Do not pin the image tags in `.env` if you use this command, and keep the clone free of local changes.

| Variable                           | Default              | Meaning                                  |
| ---------------------------------- | -------------------- | ---------------------------------------- |
| `CCTUI_UPDATE_COMMAND`             | -                    | Command that installs the new version    |
| `CCTUI_UPDATE_ROLLBACK_COMMAND`    | -                    | Command that brings the old version back |
| `CCTUI_UPDATE_DIR`                 | folder of the daemon | Where both commands run                  |
| `CCTUI_UPDATE_TIMEOUT_SECS`        | `900`                | Longest time for each command            |
| `CCTUI_UPDATE_HEALTH_URL`          | the server           | Address that must report the new version |
| `CCTUI_UPDATE_HEALTH_TIMEOUT_SECS` | `600`                | How long to wait for the new version     |

The commands get the new version in `CCTUI_UPDATE_VERSION`. The [update hook guide](https://github.com/DorskFR/cctui/blob/main/docs/update-hook.md) has examples for Kubernetes and systemd.

> [!WARNING]
> Without an update command, **Update** starts an agent in Yolo mode on that machine. It reads the notes there and works out how to update. It uses your account and has all rights of the user on that machine.

If you update with your own tools, you need none of this. `CCTUI_UPDATE_CHECK=0` turns the question to GitHub off.

## Go back to an older version

1. Set both image tags in `deploy/local/.env` to the older version.
2. Run `make local/up`.
3. Look at `make local/logs`.

Changes to the database go only forward. Most of them add something, and the older server then starts and writes a warning. If a change removed something it needs, the older server does not start and says so. You must then restore the backup from before the update. Everything that happened since then is lost.

Daemons never install an older version by themselves. If one must go back, run this on the machine:

```sh
CCTUI_DAEMON_ALLOW_DOWNGRADE=1 cctui-daemon update
```

## More than one server

If an update removes something from the database, the new server waits until older servers have disconnected. It writes this to its log every 30 seconds. Stop the older servers to let it continue.
