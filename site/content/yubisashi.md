---

title: Yubisashi
description: Point at an element of your running web app and send its source location to the agent.
---

Yubisashi is a plugin for work on web apps. It shows your running app in a pane beside the conversation. You click an element, and the message box gets a description of it, with the source file and line where they can be found. You add what should change and send.

## What must be set up

| What                           | Who   | How                                                                                                                                    |
| ------------------------------ | ----- | -------------------------------------------------------------------------------------------------------------------------------------- |
| Previews on the server         | Admin | Set `CCTUI_PREVIEW_HOST`, see below                                                                                                    |
| The plugin                     | Admin | Install and enable it, see [Plugins](/plugins/)                                                                                        |
| Your switch                    | You   | Turn on **yubisashi** in **Settings › Plugins**                                                                                        |
| Node.js with `npx`             | You   | On the machine where the session runs                                                                                                  |
| Claude Code, Codex or OpenCode | You   | Other harnesses do not get the skills of plugins. OpenCode must run in **Yolo**, see [Harnesses](/harnesses/#what-each-harness-can-do) |

### Set the preview host

A preview gives a development server on the agent's machine its own web address, through cctui. No port of that machine is opened. Previews are off until the server has a pattern for these addresses. The pattern contains `{id}` and has no scheme and no port.

On your own computer this is enough, without DNS or a certificate. The Docker Compose files in `deploy/local` already set it:

```sh
CCTUI_PREVIEW_HOST=cctui-pv-{id}.localhost
```

This works only in a browser on the same computer. For a server with a domain name:

```sh
CCTUI_PREVIEW_HOST=cctui-pv-{id}.example.com
```

Then point a wildcard DNS record `*.example.com` at the server, send those host names to it in your reverse proxy, and use a certificate that covers them. WebSocket connections must pass. Restart the server after the change.

## Review an app

1. Start the session after you turned the plugin on, so that the agent has the skill.
2. Open the **yubisashi** pane with its button above the transcript. If no preview runs, the agent is asked to start one.
3. Wait until your app appears. The agent starts your development server behind a small proxy.
4. Press the button **Comment on an element**, or the C key, and click an element. Shift-click adds more.
5. Write your comment in the message box and send it.

The agent edits the code, and the app reloads in the pane if your development server supports it.

To start it by hand, run this in the session, in the directory of the app. Replace `npm run dev` with your own command:

```sh
npx -y @dorsk/yubisashi dev -- npm run dev
```

## Other tools in the pane

- The ruler measures sizes and distances between two elements.
- **Let the agent look** allows the agent to read the page as you see it: elements, styles and screenshots, and to open other pages of the app. It is on by default. The pane lists what the agent did.
- **Share this tab with the agent** gives it exact screenshots. The browser asks you first. It is not available on phones and on pages without HTTPS, except `localhost`.

## Limits

- Only the owner of the session can open its previews.
- The source line is found when the app runs in development mode with a framework that records it, such as Svelte. In other cases you get the selector and a piece of HTML.
- A preview closes when the session ends or the machine stays disconnected.
- A session can have eight previews. Ports below 1024 are refused.

## If the app does not appear

- "Previews are off on this cctui instance": `CCTUI_PREVIEW_HOST` is not set, or the server was not restarted.
- "Picker not detected": the app is served without the yubisashi proxy. Ask the agent to start it with yubisashi.
- "Hot reload lost": choose **Reload page**.
- The pane stays empty on a server with a domain name: check the DNS record, the certificate and the reverse proxy for the preview address.
