---

title: Peers and rooms
description: Let your sessions send messages to each other, and decide with rooms which ones may do so.
---

Sessions can write to each other and read each other's conversation, also between machines and harnesses. The sessions that one session can reach are its peers. A room is a group of sessions that you put together, so that they become peers.

## Who may talk to whom

A session can always reach:

- the session that started it, and the ones it started itself (see [Subagents](/subagents/))
- its siblings: sessions with the same parent
- the sessions in the same room
- a session on another server that you linked to it (see [Linked servers](/linked-servers/))

All other sessions are out of reach, also your own. A room holds only your own sessions. An agent cannot join or leave a room by itself, but it can start a child directly in a room it is in.

## Put sessions in a room

### Several at once

1. On the **Sessions** page, choose **Select multiple** and select the sessions.
2. Choose **Move … to a room** in the bar.
3. Type a name for a new room and press Enter, or pick an existing one. The sessions leave the rooms they were in.

### One session

1. Open the session and choose **Room…** in the menu **More actions**.
2. Type a name, or pick a room from the list. The session leaves the rooms it was in.
3. To keep it in its other rooms too, use the plus button **Also join, and stay in the other rooms** instead.

**No room** takes the session out of all rooms. The room name is shown on the session, and you can group the session list by **Room**.

## What happens then

When a session joins, it gets a message with the name of the room, the list of members and how to write to them. Its conversation shows the line **Added to a room** if **System markers** are switched on under **Filters** in the conversation. They are off at first.

Then tell the agents what to do together, for example:

```text
The session "api" in your room changes the endpoints. Ask it when it is done,
then update the client.
```

An agent can write to one session or to the whole room. Each message starts a turn in every session that gets it, and so it costs tokens there. What an agent writes in its own conversation does not reach the room.

You read the messages in the conversations of the sessions that got them. Room messages carry the name of the room. There is no page with all messages of a room, and you cannot write to a room yourself: write to a session instead.

## What the receiving agent sees

The message arrives as a turn, marked with the sender's name, harness and machine. The agent is told that it comes from another session and not from you. It keeps its own permission mode. A message cannot contain cctui's own markers, so an agent cannot pretend to be cctui or another sender.

If a session reads the conversation of another, its own conversation shows a line about it, also only with **System markers** on.

## Limits

| Limit                                                   | Value                         |
| ------------------------------------------------------- | ----------------------------- |
| Sessions in a room                                      | 32, an admin can set 2 to 100 |
| Rooms for one session                                   | 10                            |
| Rooms you can have, without archived ones               | 50                            |
| Messages an agent sends, to sessions and rooms together | 10 a minute                   |
| Size of one message                                     | 32 KiB                        |

The admin setting is **Sessions per room** in **Settings › Instance › Limits › Rooms**. Archived sessions do not count.

## Messages that do not arrive

A message to an archived or ended session, or to a machine that is offline, is not kept. The sender gets an error, or for a room a list of the sessions that were not reached. It must send again later. An idle session wakes up when a message arrives.

A session that was idle for long must send its whole context to the model again, which costs more. To decide about such messages yourself, switch on **Hold messages of agents and automations to sessions with an expired cache** in **Settings › Sessions › Conversation › Messages and prompts of agents**. It is off by default. A message you do not decide about within a day is dropped.

## Rename, archive or delete a room

The buttons are next to the room in the same menu.

- **Archive room** also archives the sessions in it and stops them. Pinned sessions and sessions that are in another room too keep running.
- **Delete room** removes the room and its messages. The sessions keep running.
