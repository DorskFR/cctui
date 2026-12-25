---

title: Quick start
description: From nothing to a first running session on one computer, with one block to copy.
---

cctui lets you follow and start coding agent sessions, such as Claude Code, from a web page that you host yourself. [What cctui is](/about/) says more.

You need Linux or macOS with Docker, `git`, `make`, `openssl` and `curl`, and Claude Code installed and signed in. [Install the server](/install/#requirements) has the details, also for arm64 computers.

Paste this into a terminal (bash or zsh), as your normal user:

```sh
git clone https://github.com/DorskFR/cctui && cd cctui && make local/up &&
token=$(sed -n 's/^CCTUI_ADMIN_TOKENS=//p' deploy/local/.env) &&
until curl -fs -o /dev/null localhost:8088/api/v1/version; do sleep 1; done &&
curl -fsSL https://github.com/DorskFR/cctui/releases/latest/download/install.sh |
  sh -s -- --server-url http://localhost:8088 --token "$token" &&
machine=$(~/.local/bin/cctui-daemon status | sed -n 's/^machine_id: //p') &&
mkdir -p ~/cctui-test &&
curl -fsS -o /dev/null localhost:8088/api/v1/sessions/spawn \
  -H "Authorization: Bearer $token" \
  --form-string 'request={"machine_id": "'"$machine"'", "working_dir": "'"$HOME"'/cctui-test",
    "permission_mode": "ask", "prompt": "Create hello.txt with one short greeting."}' &&
echo "Open http://localhost:8088 and sign in with $token"
```

It starts the server, connects this computer to it and starts a session in the new folder `~/cctui-test`. The first run downloads the images, which takes a few minutes.

## What you should see

The last line shows the address and the token. Copy the token, open the address and sign in. Open **Sessions**, then the session in `cctui-test`. Press **Trust** if Claude asks about the folder, then **Allow** for the file. The agent writes `hello.txt`.

If the block stops earlier, look up its last message in [Troubleshooting](/troubleshooting/).

## Each step explained

- [Install the server](/install/): the settings, daily commands, a domain, backups and removal.
- [Enroll a machine](/enroll/): what the installer adds, the extra step on a Mac, and more machines.
- [Start a first session](/first-session/): the same session from the web page, and with another agent.
