---

title: Quick start
description: From nothing to a first running session on one computer, with one block to copy.
---

cctui lets you follow and start coding agent sessions, such as Claude Code, from a web page that you host yourself. [What cctui is](/about/) says more.

You need Linux or macOS with Docker, `git`, `make`, `openssl` and `curl`, and Claude Code installed and signed in. [Install the server](/install/#requirements) has the details. With another agent, follow the steps one by one instead: [Install the server](/install/), [Enroll a machine](/enroll/), [Start a first session](/first-session/).

Paste this into a terminal, as your normal user:

```sh
git clone https://github.com/DorskFR/cctui && cd cctui
make quickstart
```

The first run downloads the images, which takes a few minutes. You can run `make quickstart` again at any time: it skips what is there already.

## What it does

1. Checks that everything it needs is installed.
2. Starts the server, its web page and a database: [Install the server](/install/).
3. Installs the daemon and connects this computer to the server: [Enroll a machine](/enroll/). On a Mac, [one more step](/enroll/#full-disk-access-on-a-mac) can follow.
4. Starts Claude Code in the new folder `~/cctui-test` and asks it for a small file: [Start a first session](/first-session/).

If this computer already belongs to another cctui server, it stops and changes nothing. Each command is in [quickstart.sh](https://github.com/DorskFR/cctui/blob/main/deploy/local/quickstart.sh).

## What you should see

The last two lines show the address and, below it, the token. Copy the token, open the address, paste the token into **Token** and press **Sign in**. Open **Sessions**, then the session in `cctui-test`. Press **Trust** if Claude asks about the folder, then **Allow** for the file. The agent writes `hello.txt`.

You are signed in as `admin`, and this computer belongs to that user. This is fine if only you use the server. Otherwise, [move to a user of your own](/sign-in/#from-the-quick-start-to-your-own-user).

If it stops earlier, the last message says why. More help is in [Troubleshooting](/troubleshooting/).
