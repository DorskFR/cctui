---

title: Plugins
description: Install plugins, turn them on, and know what they are allowed to do.
---

A plugin adds something to cctui while it runs. No new image and no restart is needed. A plugin can bring:

- a pane beside the conversation
- a page of its own, with an entry in the navigation
- buttons on the agent's messages
- skills, which are instructions your agents can use
- settings that reach your sessions as environment variables

## Trust

> [!WARNING]
> A plugin is not sandboxed. Its code runs in the page with your sign-in and can do everything you can do in cctui. Install only plugins whose author you trust.

Two switches stand between a plugin and a user. An admin installs it and enables it for the instance. After that, each user turns it on for themselves. A plugin is off at both places until then.

## Install a plugin

You need admin rights.

1. Open **Settings › Instance › Plugins**.
2. Under **Available**, choose **Install**. The list comes from the cctui project. Each archive is checked against a fixed checksum.
3. Under **Installed**, turn the switch on to enable it for everyone.

For a plugin that is not in the list, use **Install from URL or file**. It takes a gzipped tar archive from an `https` address or as an upload, up to 5 MB. There is no checksum in this case. Installing the same plugin again replaces it.

When a newer version is in the list, the button reads **Update to** with the version.

Some plugins need settings for the whole instance. Choose **Configure** beside the plugin. Secrets you enter there are stored encrypted and never shown again. They need `CCTUI_VAULT_KEY` on the server, see [Configuration](/configuration/).

![The plugin list of an admin with one plugin available](shot:plugins-admin)

## Turn it on for yourself

Open **Settings › Plugins** and turn the plugin on. Its own settings appear below the switch. Each setting shows the environment variable it becomes in your sessions. Other users do not see your values.

A pane appears as a button in the conversation header. A page appears in the navigation. Skills and variables reach a session when it starts, so restart a session that is already running to use them.

## Remove a plugin

Turning off your own switch removes it for you. As an admin, turn off the switch under **Installed** to disable it for everyone, or choose × to uninstall it. Uninstalling also deletes its instance settings.

## Write a plugin

A plugin is a folder with a `plugin.json`:

```json
{
  "id": "hello",
  "name": "Hello",
  "description": "A pane that says hello",
  "version": "0.1.0",
  "cctuiApi": 1,
  "web": "web/index.js",
  "skills": ["hello"],
  "settings": [
    {
      "key": "greeting",
      "label": "Greeting",
      "env": "HELLO_GREETING",
      "type": "string"
    }
  ]
}
```

- `id` has lowercase letters, digits and dashes, and is the name of the folder.
- `web` is a JavaScript module with the pane, page or message buttons. Leave it out for a plugin with only skills.
- Each skill is a file `skills/<name>/SKILL.md`. In this example that is `skills/hello/SKILL.md`.
- Every file named in `plugin.json` must exist, or the install is refused.

Pack the folder and upload it under **Install from URL or file**:

```sh
tar -czf hello.tar.gz hello
```

While you develop, you can point the server at a folder of plugins with `CCTUI_PLUGINS_DIR`. Those plugins are always enabled for the instance and cannot be uninstalled in the page.

The module interface, plugin backends and all manifest fields are described in [docs/plugins.md](https://github.com/DorskFR/cctui/blob/main/docs/plugins.md). For a plugin in use, see [Yubisashi](/yubisashi/).
