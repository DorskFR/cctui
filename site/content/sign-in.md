---

title: Users, keys and sign-in
description: Create users, sign in with a token or a passkey, approve devices, and revoke access.
---

Everybody who uses cctui is a user, and a user proves who they are with a key. A key is a long secret text. Keys that cctui creates for users start with `cctui_u_`. cctui has no passwords.

## The admin token

`CCTUI_ADMIN_TOKENS` on the server holds the first key. In the local stack it is in `deploy/local/.env`. It signs in as the built-in user `admin` and always holds every permission.

Use it to create users and for emergencies. Do your daily work with a normal user. You cannot revoke this token in the web UI.

## Create a user

This needs an admin.

1. Open **Settings › Users & keys** and select **New user**.
2. Enter a **User name** and select **Create user**.
3. Copy the key and give it to the person. cctui shows it only once.

The new user can do everything except administer the server. To change this, open the menu of the user and select **Change what this user may do…**. The ceiling is the most that any key of this user may do.

| Scope      | Allows                                                                               |
| ---------- | ------------------------------------------------------------------------------------ |
| `read`     | See sessions, machines and history                                                   |
| `spawn`    | Start sessions                                                                       |
| `dispatch` | Send work to dispatchers, webhooks and the inbox                                     |
| `enroll`   | Enroll machines and dispatchers                                                      |
| `admin`    | Administer every user and the instance. An admin also sees and controls all sessions |

`spawn` or `dispatch` is also needed to send messages and to answer permission requests.

## From the quick start to your own user

The [Quick start](/) signs you in as `admin` and enrolls the computer for that user. If only you use the server, you can stay with it. To work as a normal user:

1. [Create a user](#create-a-user), log out, and sign in with the new key.
2. Open **Settings › Accounts**. On the card **Enroll a machine**, press **Create token**, then **Copy**.
3. Run the command on the computer with `--again` at its end. The computer now belongs to the new user.
4. Sign in with the admin token and [revoke](/enroll/#2-revoke-its-key) the old entry of the machine.

## Kinds of keys

| Key                                            | Lifetime                      | Use                                            |
| ---------------------------------------------- | ----------------------------- | ---------------------------------------------- |
| Primary key of a user                          | Until revoked                 | Sign-in                                        |
| Key from **New key**                           | Until revoked                 | Scripts, with fewer scopes if you like         |
| Token that an admin creates with **New token** | Until revoked                 | Like a key, with the scopes of the user        |
| Browser session after a passkey                | 30 days, or until you log out | Created when you sign in                       |
| Device login                                   | 30 days                       | The terminal client                            |
| Program key                                    | Until the day you choose, a year at most | A program. It starts sessions with one profile, on one machine, in one folder, and sees only those |
| Machine key                                    | Until revoked                 | One daemon. It never holds `admin` or `enroll`. It starts sessions only in the mode **Ask**, and cannot write to sessions or change settings, drafts, schedules or webhooks |
| Dispatcher key                                 | Until revoked                 | One dispatcher                                 |

You create your own keys in **Settings › Accounts**, in the section **Profile**. A key never holds more than your account and your current sign-in. An admin creates keys in **Settings › Users & keys**, for everybody and also for themselves.

**Service tokens** on an account page are different: they let your own programs use the model gateway. They do not open cctui.

## Sign in to the web UI

Paste your key into **Token** and select **Sign in**. The browser keeps it in a cookie that scripts on the page cannot read. Select **Log out** in the account menu to remove it. The key itself stays valid.

## Passkeys

A passkey signs you in with your fingerprint, your face or the PIN of your device. `CCTUI_EXTERNAL_URL` must be the address where you open the web UI, with `https` and a host name. The only address that works without `https` is `localhost`. In the local stack, passkeys work at `http://localhost:8088`, but not at `http://127.0.0.1:8088`. An address with an IP number never works.

1. Sign in with your key.
2. Open **Settings › Accounts › Sign-in & security**.
3. Enter a name and select **Enrol**.
4. Follow your browser, then select **Test**.

![The passkey list with the Enrol and Test buttons](shot:passkeys)

If you signed in more than 10 minutes ago, cctui asks you to sign in again first. The key you use must hold all scopes of your account.

Your token keeps working next to the passkey. Store it in a safe place, it is your way back when you lose the device. An admin can make the sign-in page ask for the passkey at once: **Settings › Instance › General › Always read the passkey on the sign-in screen**.

## Confirm sensitive actions

If you have a passkey, and signed in with it or through Cloudflare Access more than 10 minutes ago, cctui asks for the passkey again before you:

- create a user, a key or a token
- create a service token for an account
- replace the key of a user or a machine
- change scopes
- enroll a machine or a dispatcher
- approve a device
- delete a passkey

One confirmation is good for 10 minutes. A sign-in with a pasted key is not asked, because whoever holds the key could use it directly. So a passkey protects you only if you keep the key out of the browser.

## Sign in on another device

The [terminal client](/terminal-client/) can sign in without a pasted key.

1. Run `cctui login --server https://cctui.example.com`.
2. Open the address it prints in a browser where you are signed in.
3. Check that the code is the same on both sides, then select **Look up** and **Approve**.

The code works for 10 minutes. You can also enter it in **Settings › Accounts › Sign-in & security › Enter a code**. In the local stack the printed address starts with `http://localhost:8088`, so open it on the computer that runs the stack.

> [!WARNING]
> The device gets a key with your permissions. Select **Deny** if you did not start the login yourself.

`cctui logout --revoke` signs the client out and revokes its key.

## Take access away

You can revoke your own keys and machines in **Settings › Accounts**, and remove your own passkeys. The rest needs an admin.

| You want to                  | Do this                                                                                             |
| ---------------------------- | --------------------------------------------------------------------------------------------------- |
| Stop one key                 | **Users & keys**, the user, **Keys**, **Revoke key**                                                |
| Stop the key of this browser | **Settings › Accounts › Profile › Revoke and sign out**                                             |
| Stop a user for a while      | Menu of the user, **Disable sign-in**. This also stops the keys of their machines                   |
| Remove a user                | Menu of the user, **Revoke user…**. You cannot undo this. Then **Delete permanently…** is available |
| Cut off a machine            | The user, **Machines**, **Revoke**. To use the machine again, [enroll](/enroll/) it again           |
| Remove a passkey             | **Delete** next to it. Browser sessions that it opened end                                          |

A revoked key stops at once. With more than one server replica it can take up to 30 seconds.

## If you lost your last key

- **You still have a passkey.** Sign in with it and create a new key.
- **You are a normal user.** Ask an admin. They open your user in **Users & keys**, select **New key** and give you the key.
- **The admin token is lost.** Read it where the server gets it, for example in `deploy/local/.env`. If it is not there, set a new one as described in the next section. Users, machines and history stay.

If somebody else may have the lost key, revoke it too.

## Change the admin token

Create a value with `openssl rand -hex 32`, put it in `CCTUI_ADMIN_TOKENS` in place of the old one and restart the server. In the local stack, change it in `deploy/local/.env` and run `make local/up`. The old token then no longer works. Do not reuse a value that you removed before.

## The command line tool

`cctui-admin` does the same for scripts. The releases do not contain it. Build it from the repository, you need Rust:

```sh
cargo build --release -p cctui-admin
export CCTUI_URL=https://cctui.example.com
export CCTUI_ADMIN_TOKEN=<admin token>
./target/release/cctui-admin user create alice
./target/release/cctui-admin user list
```

`user rotate <user id>` replaces the primary key of a user. `machine rotate <machine id>` replaces a machine key: write the new one into `machine_key` in the [config file](/configuration/#daemon) of that machine and restart its daemon. [Command line](/cli/) lists all commands.
