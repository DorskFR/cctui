---

title: Terminal client
description: Install cctui, sign in, and follow, answer and start sessions from a terminal.
---

`cctui` is a client for the terminal. It shows the same sessions as the web UI and covers daily work: read, reply, approve, start and stop. Setup and administration stay in the web UI.

![The session list of the terminal client, grouped by status](shot:terminal-sessions)

## Install

There are builds for Linux (`linux-amd64`, `linux-arm64`) and for Macs with Apple silicon (`darwin-arm64`). The install script for the daemon does not install this client, so download it yourself.

### Download the program

Replace `linux-amd64` with your platform:

```sh
mkdir -p ~/.local/bin
curl -fL -o ~/.local/bin/cctui https://github.com/DorskFR/cctui/releases/latest/download/cctui-linux-amd64
chmod +x ~/.local/bin/cctui
```

`~/.local/bin` must be in your `PATH`. Your user must be able to write to the folder, because the client updates itself there.

### Sign in

```sh
cctui login --server https://cctui.example.com
```

The command prints an address and a short code. Open the address in a browser where you are signed in to cctui, compare the code and approve. The code is valid for 10 minutes.

If you have no browser session, use a key. This command asks for the key, so that it does not land in your shell history:

```sh
cctui login --server https://cctui.example.com --key
```

The client stores the key in `~/.config/cctui/user.json`, readable by you only. `cctui logout --revoke` deletes the file and makes the key invalid.

### Start

```sh
cctui
```

You can also open the list with a search, or go to one session:

```sh
cctui --filter "label:backend"
cctui open <session id>
```

## Views

`1`, `2` and `3` switch between the main views. `?` shows all keys of the client.

| View          | Key                  | Content                                                  |
| ------------- | -------------------- | -------------------------------------------------------- |
| **Sessions**  | `1`                  | The session list                                         |
| **Overview**  | `2`                  | Counts and the cost of today's sessions                  |
| **Machines**  | `3` or `M`           | Machines and their state. `Enter` starts a session there |
| Conversation  | `Enter` on a session | The transcript, questions and the message field          |
| Context       | `C`                  | Rules and memories                                       |
| Notifications | `B`                  | Notifications, with numbered answers                     |
| Session info  | `i`                  | Details of the session. `D` shows a diagnosis            |

Inside a conversation, `1` to `9` jump to another session, and `M` changes the model.

## Keys

### Session list

| Key                | Action                                      |
| ------------------ | ------------------------------------------- |
| `j`, `k` or arrows | Move                                        |
| `/`                | Search. `Ctrl+A` includes archived sessions |
| `Ctrl+N`           | Start a session                             |
| `Ctrl+G`           | Go to the next session that waits for you   |
| `f`, `o`, `v`      | Choose sections, sort, group                |
| `p`, `r`, `l`      | Pin, rename, label                          |
| `x`, `u`           | Archive or unarchive, undo                  |
| `X`                | Kill the session, after a confirmation      |
| `Space`            | Select several rows                         |
| `q`                | Quit                                        |

### Conversation

| Key                              | Action                                         |
| -------------------------------- | ---------------------------------------------- |
| Any letter that is not a command | Start to write a message                       |
| `Enter`                          | Send. `Ctrl+J` makes a new line                |
| `Esc`                            | Leave the message field, then the conversation |
| `Ctrl+C`                         | Interrupt the agent                            |
| `Ctrl+E`                         | Write the message in `$EDITOR`                 |
| `Ctrl+O`, `Ctrl+V`               | Attach a file, paste an image                  |
| `o`, `z`                         | Expand one line, expand all                    |
| `M`, `A`                         | Change the model, change the account           |
| `Ctrl+A`                         | Turn auto-approve on or off                    |
| `Ctrl+F`, `r`                    | Fork, resume an ended session                  |
| `T`                              | Watch the live terminal                        |
| `y`, `Y`                         | Copy the line, copy the code                   |

### Requests from the agent

| Request    | Keys                                                                                             |
| ---------- | ------------------------------------------------------------------------------------------------ |
| Permission | `y` allows, `n` denies, `A` allows and turns on auto-approve                                     |
| Question   | `1` to `9` or `Space` select, `o` writes an own answer, `Enter` sends                            |
| Plan       | `1` approves and accepts edits, `2` approves and asks for edits, `3` keeps planning, `r` refines |

`Esc` leaves a question or plan for later. `Tab` goes back to it.

### New session

Fill in the fields with `Tab`, then press `Ctrl+S` to launch. The fields are machine, folder, name, harness, model, effort, mode, prompt, labels, environment variables and files.

## Configuration file

The file is optional. On Linux it is `~/.config/cctui/tui.toml`, on a Mac `~/Library/Application Support/cctui/tui.toml`. `CCTUI_TUI_CONFIG` names another file.

```toml
theme = "auto"

[preferences]
timestamps = true
compact_rows = true
notifications = "osc"
machine_column = true

[keys.session-list]
"ctrl+k" = "kill-session"
"X" = "none"
```

| Setting          | Values                                                                                        |
| ---------------- | --------------------------------------------------------------------------------------------- |
| `theme`          | `light`, `dark` or `auto`                                                                     |
| `timestamps`     | Show times in conversations                                                                   |
| `compact_rows`   | One line per session                                                                          |
| `notifications`  | `off`, `bell`, or `osc` for the bell and a desktop notification, if your terminal supports it |
| `ascii_glyphs`   | Plain characters in place of symbols                                                          |
| `machine_column` | Show the machine in each row                                                                  |
| `inline_images`  | Draw images. Without the setting, the client asks the terminal                                |

A table `[keys.<view>]` changes keys. The left side is the key, the right side the action, and `none` removes a key. The names of all views and actions are in [keymap.rs](https://github.com/DorskFR/cctui/blob/main/crates/cctui-tui/src/config/keymap.rs). A mistake in the file shows as a message. The client starts anyway.

Theme, row density and notifications come from your settings on the server if the file does not set them.

## Not in the terminal client

- Accounts, usage history, users, keys and passkeys. You can change the account of a session.
- Dispatches to workers, schedules, webhooks and the activity page.
- Launch profiles, drafts of new sessions and bookmarks.
- Follow-up sessions and settings for one session.
- Rooms and linked servers.
- Plugins, previews of web pages, voice input and speech.
- Creating and editing context. You can approve, reject, delete and attach it.

## Updates and problems

At each start the client compares its version with the server and installs the version of the server if that is newer. A stable client does not install a beta version. If the update fails, the old program keeps running.

- **It connects to `localhost:8700`**: you are not signed in. Run `cctui login --server <address>`. `CCTUI_URL` and `CCTUI_TOKEN` override the stored sign-in.
- **`key rejected`**: the key was revoked or has expired. Sign in again.
- **A copied text does not arrive**: the terminal must allow programs to write to the clipboard.
- **A session behaves oddly**: `cctui diagnose <session id>` prints what the daemon and the server know about it.

All commands are in the [command reference](/cli/).
