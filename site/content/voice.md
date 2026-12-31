---

title: Voice
description: Dictate messages, have replies read aloud, and talk with one or several sessions.
---

You can dictate a message, listen to replies, or hold a spoken conversation with a session. All of it needs a speech service that you run or rent. cctui does not include one, and voice is off until an admin sets it up.

## Set up the speech service

The service must offer the OpenAI audio API for speech-to-text, text-to-speech, or both. This needs admin rights.

1. Open **Settings › Instance › Integrations › Speech service**.
2. Turn on **Enable voice features**.
3. Enter the **Base URL**, for example `https://speech.example.com/v1`, and the **API key** if the service needs one.
4. Pick a **Speech-to-text model** and a **Text-to-speech model**. **Refresh models and voices** loads the lists from the service.
5. Pick a **Voice**, then choose **Test**. You hear a sentence.

| Configured          | What users get              |
| ------------------- | --------------------------- |
| Speech-to-text only | Dictation                   |
| Text-to-speech only | Reading aloud, voice notes  |
| Both                | All of that, and live voice |

**Summary model** is optional. With it, long messages can be read as a short summary first.

What you say and what is read aloud goes to this service. The browser gives a page the microphone only over HTTPS or on `localhost`.

## Dictate a message

The microphone button is beside the message box. Tap it, speak, and tap again to stop. Or hold it while you speak. The text appears in the message box, where you can correct it before you send it. To send without a check, press **Send** while you record.

With **Send dictation automatically** in your voice settings, every dictation is sent as soon as you stop the recording. It is off by default.

## Listen to a reply

Each reply has a **Read aloud** button. If a summary model is set, the first tap on a long message reads a summary. Tap again, or press long, for the full text.

Agents can also post a voice note: a short recording with its text, shown in the conversation. It does not play by itself unless you turn on **Auto-play voice notes**.

## Live voice

In live voice you speak and the session answers aloud. The microphone stays open, and a pause ends your turn.

1. Open the arrow beside the microphone button.
2. Choose **Voice**, or **Whisper** if you talk quietly.
3. The first time, give the session a short name, a color and a voice, then choose **Start talking**.

The session becomes a round bubble that stays on every page. Tap it for its menu: name, voice, speed, mute, **Open session** and **End voice**. A change of voice or speed counts at once. Drag the bubble to move it, or onto the cross to end voice.

What you said shows in the conversation as soon as it has left for the session. During the call the message field shows the wave and what the voice is doing. Tap it to type: a typed message goes to the session that is open, the call goes on, and what you attach goes with the next message, typed or spoken.

To be unheard for a while, say "mute" or "mute yourself". No session gets what you say then, and nothing of it is shown or kept. Short sounds still go to your cctui server and on to the speech service, which listens for "unmute" or "I'm back". In French, say "coupe le micro" and "réactive le micro". Within a sentence, "mute" is part of your message. A tap on **Mute** turns the microphone off altogether, and only a tap turns it on again.

Each time the page says "Muted" or "Unmuted", in the voice of the call. While a reply is read, or if the speech service does not answer, you hear two tones instead: falling for muted, rising for unmuted. **When you mute or unmute** in your voice settings changes this to the tones alone, or to nothing.

Permission requests are not answered by voice. Answer them on screen.

![The voice menu open beside the microphone button](shot:voice-menu)

### Talk with several sessions

Start live voice in up to five sessions. What you say goes to one of them, the large bubble. Tap another bubble to change, or say it:

| Say                        | Effect                                          |
| -------------------------- | ----------------------------------------------- |
| "Switch to Backlog"        | You talk with Backlog                           |
| "Ask Backlog what is left" | The same, and it gets the question              |
| "Next"                     | You hear the next waiting answer                |
| "Wrong session"            | The session is told to ignore your last message |
| "Go back"                  | You return to the session before                |
| "Never mind"               | Drops the message or question that is open      |

Commands work in English and French. If it is not clear who you mean, cctui asks. Pick names that do not sound alike and do not start ordinary sentences.

Other sessions can speak up after a few seconds of silence. Turn this off with **Let others speak up** in the bubble menu. They also stay silent during your [quiet hours](/notifications/#quiet-hours-and-the-hourly-cap).

Only one device has the voice. If you start it on your phone, the computer stops, with a button to take it back. Your other pages show **In a call on …**, with a button that ends the call there.

## Stop a reply

**Stop reading** above the message field silences the reply on every page. The agent works on, and its next answer is read as usual.

Say "stop", "wait" or "hold on" while a reply is read, and nothing else: the reading stops at once. In French, say "arrête" or "attends". The list is yours to change under **Stop words**. This works with **Interrupt by talking** off too: then the agent works on, and its next answer is read again. A word that the reply itself is saying does not stop it.

cctui can only stop on what the speech-to-text model hears. Words of another language, such as ストップ, work with a model that knows it.

With **Interrupt by talking** on, anything you say over a reply stops it, and the agent with it.

## Settings

The voice menu, behind the arrow, sets the voice and speed of this conversation only. **Default** follows your own settings. It also has the microphone and, where the browser allows it, the speaker.

Your own settings are in **Settings › Notifications & Voice › Voice**:

| Setting                  | Default          | Effect                                                                                           |
| ------------------------ | ---------------- | ------------------------------------------------------------------------------------------------ |
| **Echo cancelling**      | On               | Keeps the microphone from hearing replies. Saved per device. Off can sound better on headphones  |
| **Spoken language**      | Auto             | Auto, English or French                                                                          |
| **Voice**                | Instance default | Used where a conversation has none of its own                                                    |
| **Playback speed**       | 1×               | 0.75× to 2×                                                                                      |
| **Interrupt by talking** | Off              | Speaking over a reply stops it. Works best with headphones                                       |
| **Talk for at least**    | 0.4 s            | How long you talk over a reply before it stops, 0.1 to 2 s                                       |
| **How loud**             | Normal           | **Any voice** compares nothing with the reply, **Louder** wants you clearly louder than its echo |
| **Stop words**           | stop, wait, …    | Said alone over a reply, one of them silences it at once                                         |
| **Wait before replying** | 1 s              | How long a reply waits after you stop talking                                                    |
| **End of turn after**    | 2 s              | The silence that ends your turn                                                                  |
| **Spoken reply style**   | Brief            | How long spoken replies should be                                                                |

## If something is missing

- No microphone button: speech-to-text is off, or the service is not set up.
- No arrow beside the microphone button: live voice needs both models.
- The microphone does not start: allow it for this site in the browser, and check that the address starts with `https://`.
- The reply interrupts itself: set **How loud** to **Louder**, use headphones, or turn off **Interrupt by talking**.
- Talking does not stop the reply: set **How loud** to **Any voice** if you wear headphones, and **Talk for at least** lower. The server's log has a line for each reply that was talked over for more than a second and went on, with the reason.
- On Android, **Speaker** set to **Headphones** sends replies to Bluetooth headphones. Echo cancelling is then off.
