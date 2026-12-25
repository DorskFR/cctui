---

title: Appearance and phone use
description: Change theme, text size and language, arrange the panels, and install cctui on a phone.
---

The web page works on a computer and on a phone. This page covers how it looks, how to install it as an app, and the keyboard shortcuts.

## Theme, text size and language

Open **Settings › Appearance**. Theme and text size are also in the header.

| Setting                | What it changes                                                                                                               |
| ---------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| **Theme**              | The colors. **Auto (system)** follows the light or dark mode of your device and uses the last light and dark theme you picked |
| **Look**               | Surfaces, edges and shadows. Colors stay the same                                                                             |
| **Motion**             | Small animations on buttons and cards                                                                                         |
| **Sound**              | Short sounds on clicks and results. Off by default                                                                            |
| **Font size**          | The size of the whole interface                                                                                               |
| **Interface language** | English or French, or the language of the browser                                                                             |
| **Toast position**     | Where short messages appear on a wide screen                                                                                  |

**Look**, **Motion** and **Sound** are saved in this browser only. The others are saved to your account and follow you to other devices.

Under **Conversation display** you can color messages by type, and keep the first message visible at the top.

## Arrange the screen

**Settings › Layout** has the position of the navigation, the width of the session list and the density of its rows.

Under **Side panels** you can keep up to three things beside the session list: the launch form, the stats, and the open conversation. Choose left or right for each. Drag the edge of a panel to resize it. Side panels are for wide screens. On a narrow screen the usual dialogs come back.

## On a phone

The navigation moves to a bar at the bottom, and a conversation opens over the list. Swipe a session to archive it. The matrix view of the **Context** page and the side panels are missing.

![The session list on a phone](shot:phone-sessions)

## Install as an app

An installed cctui opens in its own window, without the browser bars. The server must use HTTPS.

- iPhone or iPad: in Safari, tap Share, then Add to Home Screen. iOS delivers push notifications only to the installed app.
- Android: in Chrome, open the menu and choose to install the app or add it to the home screen.
- Computer: in Chrome or Edge, use the install button in the address bar.

cctui still needs its server. Without a connection you cannot follow or start sessions.

### Share to cctui

Where the system lets web apps receive shares, such as Android, the installed app appears in the share menu. Share text, a link, an image, a PDF, or a text or JSON file. cctui opens the launch form with it filled in. Nothing starts until you submit the form.

iOS does not offer this for web apps.

## Keyboard shortcuts

On a Mac, use ⌘ in place of Ctrl.

| Keys         | Where                    | Effect                                                                         |
| ------------ | ------------------------ | ------------------------------------------------------------------------------ |
| Enter        | Message box              | Send. Shift+Enter starts a new line. On a touch screen Enter starts a new line |
| Ctrl+Enter   | Message box, launch form | Send or launch                                                                 |
| Ctrl+F       | Open conversation        | Find in this conversation                                                      |
| Ctrl+E       | Open conversation        | Stop the running turn and archive the session                                  |
| Ctrl+/       | Message box              | Turn the selected lines into a quote, or back                                  |
| Ctrl+Shift+R | Message box              | Mark the selected text as secret, see [Security](/security/)                   |
| Esc          | Open conversation        | Close it                                                                       |
| /            | Context page             | Search                                                                         |
| j and k      | Context page             | Next and previous entry                                                        |

Ctrl+E can be turned off with **Archive shortcut** in **Settings › Sessions › Conversation**. The shortcuts cannot be changed.
