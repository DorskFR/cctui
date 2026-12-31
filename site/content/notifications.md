---

title: Notifications
description: Choose which events reach you in the browser, on your phone, through ntfy or by email.
---

cctui can tell you when a session waits for you or something failed. Every notification is listed in the bell in the header. You decide which ones also reach you outside the page, and when.

## The bell

The bell shows sessions that wait for an answer first, then the news. You can answer simple requests there, such as **Allow** or **Deny**. When something is answered in another place, it closes here too.

**Clear all** empties the list. cctui asks first if a session still waits on one of the entries.

## Channels

| Channel          | What it does                                             | What it needs                                                   |
| ---------------- | -------------------------------------------------------- | --------------------------------------------------------------- |
| **In-app**       | The bell, while cctui is open                            | Nothing                                                         |
| **Browser push** | A notification on this device, also with the page closed | HTTPS or `http://localhost`, and your permission in the browser |
| **ntfy**         | A message to a topic of an ntfy server                   | A topic on ntfy.sh or your own server                           |
| **Email**        | An email with title, one line of text and links          | An SMTP server set by the admin. Off by default                 |

**Notify on input needed** is separate: it shows a desktop notification while cctui is open in a tab.

## Turn on push

Open **Settings › Notifications & Voice**, then **Endpoints**. An endpoint is a place where notifications are sent.

### This browser

Turn on **Push to this browser** and allow notifications when the browser asks. Do this on each device. On an iPhone or iPad, [install cctui as an app](/appearance/#install-as-an-app) first and turn it on there.

The push itself carries only a general title such as "Approval needed" and no text from the agent. For a permission request, your browser then reads the command from cctui with your sign-in and shows it with **Allow** and **Deny**. The command can appear on a locked screen. If you do not want this, hide notification content in the settings of your device.

### An ntfy topic

Enter the server URL, for example `https://ntfy.sh`, and a topic. Add an access token if the topic needs one, then choose **Add ntfy topic**. The title and text of the notification are sent to that server. On a public server, anyone who knows the topic can read them.

If your ntfy server is on a private network address, an admin must add it to the allowed upstream hosts in **Settings › Instance › Gateway & network**.

### An email address

Enter the address, choose **Add email**, and turn on the **Email** channel. If the server has no SMTP settings, you see "email is not configured on this server".

Use **Send test** beside an endpoint to check it.

## What you are told, and when

**When to notify** is a table with a row per kind of event and a column per channel. Each cell is **Off**, **Now**, or after some minutes. With a delay, nothing is sent if you read or answer the notification before.

These are the defaults for browser push, ntfy and email. In-app is always **Now**.

| Kind                     | Sent when                                                | Default      |
| ------------------------ | -------------------------------------------------------- | ------------ |
| **Approval**             | A session ends its work with a request for your decision | After 5 min  |
| **Needs input**          | A permission, question or plan waits for you             | After 10 min |
| **Blocking user action** | An agent waits for something you must do                 | After 10 min |
| **User action**          | An agent lists something for you to do, without waiting  | Off          |
| **Session stuck**        | Automatic resume gave up after a lost connection         | Now          |
| **Inbox stuck**          | Messages for an automated session are held up            | Now          |
| **Dispatch failed**      | A session could not start on a dispatcher                | Now          |
| **System alert**         | The daemon of a machine keeps restarting                 | Now          |
| **Limit reset expiring** | A usage reset you can claim expires within days          | Now          |

If nobody is at an open session, **Approval**, **Needs input** and **Session stuck** are sent at once. You count as there while the page is visible and you used it in the last five minutes, or while you talk in a voice call on it.

![The table with a cell for each kind and channel](shot:notification-matrix)

## Quiet hours and the hourly cap

With **Quiet hours**, browser push, ntfy and email wait until the window ends. Set start, end and time zone. Critical notifications, which are failed dispatches, are still sent.

**Pushes per hour** is 20 by default. Above it, new notifications stay in the bell for the rest of the hour.

## For the admin

In-app needs no setup, and browser push only HTTPS. The server creates the key for browser push itself.

For email, set both variables for the server. In the local stack they go into `docker-compose.yaml`, not into `.env`: see [Set a variable](/configuration/#set-a-variable).

```sh
CCTUI_SMTP_URL=smtps://<user>:<password>@mail.example.com:465
CCTUI_SMTP_FROM=cctui@example.com
```

`CCTUI_NTFY_URL` and `CCTUI_NTFY_TOKEN` together add a fixed ntfy topic. It belongs to one user, the oldest active one, which is usually the built-in `admin`. It gets only the notifications of that user and those that belong to nobody. It appears in the endpoints of that user as **Set by the server**. `CCTUI_NTFY_URL` contains the topic, for example `https://ntfy.example.com/cctui`. Other users add their own topics in the settings. On this topic, a notice that waits for you holds its title, the name of the session and a button that opens it. It has no text of the agent and no button that acts.

Saving an ntfy access token needs `CCTUI_VAULT_KEY`, see [Configuration](/configuration/).
