---

title: Install the server
description: Run the cctui server with Docker Compose, sign in, put it behind a domain, back it up and remove it.
---

The [Quick start](/) runs these steps for you. This page explains them: the cctui server, its web page and a PostgreSQL database run with Docker Compose, from published images. The daemon that runs your agents is a separate step: [Enroll a machine](/enroll/).

## Requirements

- Linux or macOS with Docker and the Compose plugin. `docker compose version` and `docker ps` must both work, without `sudo`. To install both, follow [Docker's own guide](https://docs.docker.com/get-started/get-docker/). On a Mac, start Docker first.
- `git`, `make` and `openssl`. On Ubuntu, run `sudo apt install git make openssl`. On macOS, `xcode-select --install` provides `git` and `make`, and `openssl` is there already.
- Free ports 8088 and 8700. You use 8088. Port 8700 is the server without the web page.

> [!NOTE]
> The cctui images exist for x86_64 (amd64) only. On an arm64 computer, Docker must emulate it. Docker Desktop on a Mac can do this. On Linux, [set up QEMU for Docker](https://docs.docker.com/build/building/multi-platform/#qemu) first.

If `docker ps` says "permission denied" on Linux, see [Troubleshooting](/troubleshooting/#permission-denied-from-docker).

## Start it

Run this as your normal user, in the folder where you want to keep cctui. You need the new `cctui` folder again for every later command.

```sh
git clone https://github.com/DorskFR/cctui
cd cctui
make local/up
```

The first run writes `deploy/local/.env` with two random values:

| Variable             | What it is                                                              |
| -------------------- | ----------------------------------------------------------------------- |
| `CCTUI_ADMIN_TOKENS` | The admin token. You sign in with it.                                   |
| `CCTUI_VAULT_KEY`    | The vault key. The server encrypts stored provider credentials with it. |

Then it downloads the images and starts three containers. The last line shows the address and the admin token:

```text
cctui up: http://localhost:8088 (admin token: <admin-token>)
```

Copy the token from this line. `make local/ps` must now list three containers as `Up`. If something failed, see [Troubleshooting](/troubleshooting/#the-server-does-not-start).

Both ports accept connections from this computer only.

## Sign in

Open `http://localhost:8088`. Paste the admin token into **Token** and press **Sign in**. If the page says "Could not reach the server.", wait a few seconds: the server prepares its database at the first start.

To read the token again later, run this in the `cctui` folder:

```sh
grep CCTUI_ADMIN_TOKENS deploy/local/.env
```

The admin token has every right on the server and does not expire. It is enough for one person who tries cctui. For daily use and for other people, create users: open the account menu at the top right, **Settings › Users & keys**, then **New user**. The user's token is shown once. If you want to work as such a user, sign in as that user before you enroll a machine: a machine belongs to the user who enrolls it. See [Users, keys and sign-in](/sign-in/).

Next step: [Enroll a machine](/enroll/).

## Daily commands

Run these in the `cctui` folder.

| Command           | What it does                                         |
| ----------------- | ---------------------------------------------------- |
| `make local/ps`   | Shows the state of the containers                    |
| `make local/logs` | Follows the logs. Stop with Ctrl+C                   |
| `make local/down` | Stops the server and keeps the data                  |
| `make local/up`   | Starts it, or applies changes in `.env`              |
| `make local/pull` | Downloads newer images. Run `make local/up` after it |

Make a backup before you update. See [Updates](/updates/).

## Use a domain with TLS

You need this to reach cctui from a phone or to enroll machines on other networks. You need a domain name that points to the server and a reverse proxy that handles TLS. The example uses [Caddy](https://caddyserver.com/) on the same computer and the name `cctui.example.com`.

### 1. Tell the server its public address

Add this line to `deploy/local/.env`:

```text
CCTUI_EXTERNAL_URL=https://cctui.example.com
```

Then apply it:

```sh
make local/up
```

This address must also work from the machines that run agents: sessions that use an [account](/accounts/) send their model requests to it. The server accepts live connections from browser pages at this address. If you open the page at other addresses too, list all of them, separated by commas, in `CCTUI_ALLOWED_ORIGINS`.

### 2. Forward the domain to cctui

Send everything to port 8088. It serves the web page and passes the rest on to the server. In a `Caddyfile`:

```text
cctui.example.com {
	reverse_proxy 127.0.0.1:8088
}
```

Caddy gets the certificate and passes WebSocket connections by itself. With another proxy, you must:

- Pass WebSocket upgrades (`Upgrade` and `Connection` headers, HTTP/1.1) and allow long connections.
- Set `X-Forwarded-Proto` to `https`. The server then marks its sign-in cookie as secure.
- Allow request bodies of at least 24 MB, for attached files.

### 3. Set the number of proxies

The server limits failed sign-ins per client address. Behind a proxy it sees one address for everybody. To correct this, add the number of proxies in front of cctui to `deploy/local/.env`, then run `make local/up`:

```text
CCTUI_TRUSTED_PROXY_HOPS=1
```

Read [Security](/security/) before you open cctui to the internet.

## Use it on a local network without TLS

Set these lines in `deploy/local/.env`, with the address of the computer in place of `<server-ip>`, and run `make local/up`:

```text
CCTUI_BIND_ADDR=0.0.0.0
CCTUI_EXTERNAL_URL=http://<server-ip>:8088
```

Tokens and conversations then travel unencrypted. Do this only on a network you trust.

## Back up

You need two things together:

- The database. It holds sessions, users, settings, encrypted credentials and, by default, the images from conversations.
- `deploy/local/.env`. Without the vault key in it, the stored provider credentials cannot be read again.

```sh
docker compose -f deploy/local/docker-compose.yaml --env-file deploy/local/.env exec -T postgres pg_dump -U postgres -Fc cctui > cctui.dump
cp deploy/local/.env cctui.env
```

Keep both files private. If you upload skills with `cctui-admin`, they are files in the server container, outside the database, and are lost when the container is replaced. Keep your own copy of them.

### Restore

Use the same cctui version. Put the saved `.env` back at `deploy/local/.env` first. This replaces the data in the database:

```sh
make local/up
docker compose -f deploy/local/docker-compose.yaml --env-file deploy/local/.env stop cctui-server
docker compose -f deploy/local/docker-compose.yaml --env-file deploy/local/.env exec -T postgres pg_restore -U postgres -d cctui --clean --if-exists --exit-on-error < cctui.dump
make local/up
```

Run the last command only when the restore has ended without an error. After an error, repeat the restore: a server that runs on half a database misses data and may take images for leftovers.

## Remove it

`make local/down` removes the containers and keeps the data. To delete the data too:

```sh
docker compose -f deploy/local/docker-compose.yaml --env-file deploy/local/.env down -v
rm deploy/local/.env
```

> [!WARNING]
> This deletes every session, user and account on this server. Remove the daemon from your machines as well: see [Remove a machine](/enroll/#remove-a-machine).

## Look around with demo data

This starts the same server and adds invented machines, sessions and accounts. It also needs `bash`, `curl` and Node.js 18 or later.

```sh
make local/demo
```

The demo sessions do not run: you can read them, but no agent answers. Do not load the demo into a server you already use. To get rid of it, remove the server with its data as described above.
