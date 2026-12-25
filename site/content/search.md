---

title: Search
description: Find a session by its text or its properties, and find text inside one conversation.
---

The search field on the **Sessions** page looks through the messages of all sessions you can see. A second search works inside one open conversation.

## Search all sessions

Type words in **Search sessions**. cctui finds sessions where the words are in the messages from you or the agent, in the thinking, in the title, in the path of the folder or in the session id. Text in tool calls and tool output is not searched.

By default only live sessions are searched. To include the archive, switch on **Archived** in **Filter sections**. The other section filters count too.

| You type                      | It finds                                                                                              |
| ----------------------------- | ----------------------------------------------------------------------------------------------------- |
| `retry timeout`               | Sessions with both words, in any message. Each word matches from its start, so `time` finds `timeout` |
| `"retry timeout"`             | This exact text                                                                                       |
| `*out`                        | `out` anywhere, also inside a word                                                                    |
| `retry or timeout`            | Sessions with one of them                                                                             |
| `not retry`, `-retry`         | Sessions without the word                                                                             |
| `(retry or timeout) checkout` | Parentheses group words                                                                               |

Upper and lower case make no difference. `and` is possible but not needed. `and`, `or` and `not` are written all in lower case or all in upper case. To search for one of these words, put it in quotes.

While there is text in the field, buttons below it narrow the search to sessions created in the last 24 hours, 7 days or 30 days. They count whole days in UTC. If a conversation is open, there are also buttons for its machine and folder.

If a search takes too long, it stops and says so. Select **Search older chats** to go on.

![Search results for a word with the filters machine and label](shot:search-results)

## Search by property

Write a field, an operator and a value without spaces: `machine=laptop`. The field suggests names and values while you type. You can mix fields and words.

| Field       | Other name | Finds sessions                                                                                  |
| ----------- | ---------- | ----------------------------------------------------------------------------------------------- |
| `title:`    | `name`     | With this text in the title                                                                     |
| `dir:`      | `cwd`      | With this text in the folder path                                                               |
| `model:`    |            | With this text in the model name                                                                |
| `id:`       |            | With this text in the session id                                                                |
| `machine=`  | `m`        | On this machine                                                                                 |
| `account=`  | `acct`     | That use this account now                                                                       |
| `label=`    | `tag`      | With this label                                                                                 |
| `status=`   |            | `new`, `active`, `inactive`, `archived`, `draft` or `queued`                                    |
| `adapter=`  |            | Of this harness: `claude-code`, `codex`, `opencode`, `gemini`, `qwen`, `goose` or `antigravity` |
| `effort=`   |            | With this effort, for example `high`                                                            |
| `schedule=` | `preset`   | Started by this schedule                                                                        |
| `pinned=`   | `starred`  | `true` or `false`                                                                               |
| `created>=` | `time`     | Created on or after a day                                                                       |

### Operators

- `:` means "contains" for `title`, `dir`, `model` and `id`. For the other fields it means the same as `=`. It does not work with `created`.
- `!=` excludes a value: `machine!=laptop`. For the "contains" fields write `!:`, as in `title!:draft`.
- `in` takes several values: `label in (bug, urgent)`. It works for `machine`, `account`, `label`, `status` and `schedule`.
- `created` takes `>=`, `<=`, `>` and `<`. For a period, use it twice: `created>=2026-01-01 created<=2026-01-31`. Days are in UTC.
- Put a value with spaces in quotes: `label="needs review"`.

`id` and `created` always narrow the whole search. They do not work inside `or`. They filter the rows that are loaded, so select **Load more** if you expect more results.

### Examples

```text
"connection reset" machine=laptop
label in (bug, urgent) not status=archived
dir:/home/alice/widgets created>=2026-01-01
```

An unknown field is not an error. It is searched as text, so a typing mistake usually finds nothing.

## Find in a conversation

Press `Ctrl+F` (`⌘F` on a Mac), or use **More actions**, then **Search in conversation**. Enter goes to the next match and Shift+Enter to the one before. Escape clears the field, then closes it. Messages that are not loaded yet are searched too.

Here all words must be in the same message, and they match anywhere in a word. `or`, `not` and parentheses work as above. Text in tool calls is not searched, but you can list the calls of one tool.

| Field     | Finds                                                                                                                                       |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| `role=`   | Messages of one kind: `user`, `assistant`, `thinking`, `tool`, `mcp`, `result`, `error` and others from the suggestions. Other name: `type` |
| `tool=`   | Calls of one tool, for example `tool=Bash`. A `*` at the end matches several: `tool=mcp__github__*`                                         |
| `after=`  | Messages from this day on, for example `after=2026-01-15`                                                                                   |
| `before=` | Messages before this day                                                                                                                    |
| `pinned=` | `true` or `false`                                                                                                                           |

You can use `:` in place of `=`. `after` and `before` work only here. For the session list use `created`.

## When search is missing

- No search field: an administrator switched off the `transcript_search` feature. You can still list the archive and use the section and label filters. See [Features](/features/).
- Old messages are not found after an update or after search was switched on: the server builds the index in the background, and results grow with time.
- A long message is indexed only up to 64 KiB of text.
