# Redaction markers

Secret redaction (`cctui-crypto::redact`) masks matches as
`[REDACTED:<category>]`. Two inline markers adjust it.

| Marker | Effect | Where it applies |
|---|---|---|
| `<redacted>…</redacted>` | The body is always masked as `[REDACTED:user]`, whatever the detector set. | Everywhere. |
| `<unredacted>…</unredacted>` | The body is exempt from the heuristic detectors only (`high_entropy_base64`, `high_entropy_hex`). The marker stays in the text. | Display only: the daemon's live event scrub (messages, tool output, streamed text, terminal). |

`<unredacted>` rules:

- Known-credential detectors still mask inside it: provider key prefixes
  (`sk-ant-`, `ghp_`, `AKIA`…), cctui tokens, private keys, JWTs, signed URL
  parameters, `NAME=secret` assignments, user patterns and vault literals.
- An unclosed marker exempts nothing. Markers do not nest: an open followed by
  another open before a close is ignored. A body longer than 4 KiB exempts
  nothing.
- Opt-in per compiled pattern set (`CompiledPatterns::honouring_unredacted`).
  The gateway's outbound scrub, the daemon's on-disk transcript sweep, the
  server re-scrub and the privacy scan do not enable it, so the marker never
  weakens what reaches a model provider or the stored-data sweeps.

## Sign-in URLs

The public OAuth parameters (`code_challenge`, `state`, `client_id`,
`redirect_uri`, `scope`) of allow-listed sign-in URLs (`claude.com`,
`claude.ai`, `platform.claude.com`, `console.anthropic.com`,
`auth.openai.com`, GitHub login) are never matched by the heuristic detectors,
so the link stays usable. Other parameters, such as `code` or a token, are
still redacted.

When a watched session terminal prints such a URL, the daemon raises a
`sign_in_link` event and the web UI shows a sign-in card above the terminal
with Open and Copy. The code the provider returns is typed in the composer and
sent like a message.
