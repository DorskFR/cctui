# AGENTS.md

Guidance for agents and contributors working in this repository.

See [DESIGN.md](./DESIGN.md) for the webui design conventions (Svelte 5,
Tsumikit, atomic design).

## Decisions of the owner

These hold until the owner says otherwise. A ticket that asks for the opposite is
wrong: say so and ask, don't build it.

- **The Sessions page shows sessions only.** No failure lists, no cards, no
  notices above, between or below them; what a session needs stands on its own
  row, everything else goes into the bell. See DESIGN.md, "The Sessions page
  shows sessions only". (CCT-1958, CCT-2379, CCT-2654)
- **Look at what exists first.** No new tabs or segmented switchers, no labelled
  buttons for rare things. (CCT-2380)
- **Lists have low rows**: title on one line, text on one line, actions as text
  links or small icons and only where they apply. (CCT-2380)
- **A compact session row stays one row.** Short of room, the less important goes
  first: context, tokens, model. (CCT-1951)
- **No room badge** in the title line, the session list or the phone's second
  line. (CCT-2441)
- **The dotted underline of times stays as it is.** (CCT-2086)
- **Message actions show on hover, not behind a menu.** (CCT-2086)
- **The header keeps the theme and font pickers and the bell**; Settings are in
  the user menu. (CCT-2086, CCT-2089, CCT-2375)
- **The header of an open session keeps only Stop and Archive**: no font size and no
  search button. (CCT-2086)
- **Section controls of the session list are always visible**, not only on hover.
  (CCT-2087)
- **Sessions come as List or Cards.** Tiles stay removed. (CCT-2374)
- **A new version is an arrow on the logo**, not a pill. (CCT-2392)
- **The voice menu stays one plain block**, without headings or explanations, and
  without an echo-cancelling row. (CCT-2421)
- **The help of a setting is never cut.** All of it stands under the label, on every
  settings page and at every width. (CCT-2698)
- **A number is set on a slider with steps**, its value beside it, not on a few
  buttons to choose from. (CCT-2698)
- **During a call the message field stays one line, and typing and pasting always
  work.** (CCT-2596, CCT-2626)
- **What works keeps its look.** No part of a page is restyled unless the owner
  asked for it or it is broken, not in a design pass, an audit or a kit update
  either. A touch area may grow, the drawn size stays. A change that makes
  something look different that nobody complained about needs a before and after
  picture before the merge.
- **The worker guard only watches Claude; every other agent it refuses.** Strict
  for Claude stays opt-in, switched on per profile. The others (Codex, OpenCode
  and the ACP agents) have no watch mode. (CCT-2608)

A decision heard in a ticket or a conversation is added here in the same change
that follows it.

If a command fails with `Permission denied`, run `cctui-guard why` to see the
reason, the current workflow step and the capabilities it grants. Do not retry
the command another way: move to the step that grants the capability, or report
that you are blocked.

## Repo layout

- `crates/cctui-server` — the server host and binary: application state
  (`AppState`, `CoreState`), every domain context implementation, route tables,
  the daemon peer transport, the `workspace` schema stream, full-host assembly
  and the cross-domain contract tests.
- `crates/cctui-server-dispatch` — dispatchers, dispatch records and policy,
  worker identity, machine launches, child sessions and their limits, execution
  targets and their routes; reaches the host through `DispatchCore` and the
  `hooks` traits, depends only on the kernel.
- `crates/cctui-server-accounts` — identity, provider accounts, credentials,
  usage, passkeys and the provider gateway with their routes; reaches the host
  through `AccountsHost`, depends only on the kernel.
- `crates/cctui-server-kernel` — foundations every server crate shares (bus,
  auth/authz, config, errors, schema runner, lifecycle events, session registry,
  pending commands, shared stores, peer delivery and rate limits, the `core`
  schema stream and the shared account, session, presence and notification types); depends on
  no other server crate.
- `crates/cctui-server-search` — transcript search index, backfill and its
  `workspace_search` schema stream; depends only on the kernel.
- `crates/cctui-server-blobs` — content-addressed blob store, its HTTP routes,
  image externalization and the blob/image backfills; depends only on the kernel.
- `crates/cctui-server-voice` — live voice socket, `/voice/*` routes and the
  speech client; reaches sessions through `VoiceContext`, depends only on the kernel.
- `crates/cctui-server-extras` — Langfuse tracing, storage stats and lifecycle,
  plugins (registry, archives, catalog, settings, host tokens, store, proxy and
  routes), skills, previews, WS presence, rooms and the cctuiverse federation
  with peer messaging; reaches the host through `ExtrasContext` and its `hooks`
  traits (sessions, blobs), depends only on the kernel.
- `crates/cctui-server-notify` — notifications (store, routing, channels: in-app,
  ntfy, email, Web Push; producers, expiry, retention), their routes and the
  session user-action list; reaches the host through `NotifyContext` and its
  `hooks` traits (sessions, dispatch), depends only on the kernel.
- `crates/cctui-server-sessions` — sessions: daemon transport and ingest,
  lifecycle, spawn and child sessions, follow-ups, keep-alive, presets, the
  inbox and scheduled messages, hooks, context, settings and the session
  routes; reaches the host through `SessionsContext` and its `ports` traits
  (accounts, blobs, dispatch, extras, notify, search, host), depends only on
  the kernel.
- `crates/cctui-daemon` — long-lived per-machine daemon that spawns/observes sessions.
- `crates/cctui-admin`, `crates/cctui-proto` — share the workspace version.
- `crates/cctui-tui` — the terminal client (`cctui`). Maintained; see
  [The TUI is a first-class client](#the-tui-is-a-first-class-client).
- `webui/` — the web UI (Svelte 5 + Tsumikit). See DESIGN.md.
- `migrations/` — sqlx Postgres migrations, applied on server start. See
  [docs/database-performance.md](docs/database-performance.md) for reading
  `pg_stat_statements` and index usage before adding or dropping an index.
  The legacy `migrations/` stream is frozen at 191; new schema changes go in the
  owning package's `crates/<package>/schema/NNNN_name.sql`, registered in its
  `src/schema.rs`. A package's separate stream lives in
  `crates/<package>/schema/<stream>/NNNN_name.sql`, numbered from 0001 and
  registered in `src/schema/<stream>.rs`. `scripts/check-migrations.sh` holds
  each directory to its registry and rejects collisions and gaps.

## Other instances use what this one doesn't

cctui is installed by other people, with other harnesses, accounts, profiles,
restrictions and settings than the deployment you happen to see. It reports
nothing back to this project, so nobody can tell from here that something is
unused.

- **Never remove something because one instance doesn't use it.** That holds for
  harnesses, profiles, policies, settings, routes, commands, environment
  variables and their tests. Removing a feature is the maintainer's decision,
  never part of a clean-up.
- **Save code by merging, not by dropping.** Where two features are one concept,
  make them one and tell them apart by a flag, the way context rules and
  memories are. Every function stays, and stored data, older clients and older
  daemons keep working.
- **Telemetry would be opt-in.** Should cctui ever count anything about an
  instance, it asks openly first, for example in the welcome experience, and
  stays off until somebody says yes.

## The TUI is a first-class client

`crates/cctui-tui` is a supported client, not a leftover. It talks to the same
HTTP API and WebSocket as the webui, and it is the only client available over
plain SSH. Treat a TUI regression the way you would a webui regression.

### Crate layout

- `src/app/` — the store. `state.rs` holds `App`; `action.rs` defines the
  `Action` vocabulary every input source funnels into and the `Effect` set that
  is the only route to the network; `reduce.rs` is
  `reduce(&mut App, Action) -> Vec<Effect>` and is **pure** — no clock (read
  `App::clock_ms`), no IO, no `await`; `effects.rs` runs effects sequentially on
  a worker task, off the key-handling path; `router.rs` is the view stack;
  `toast.rs` is the status-line primitive; `server_event.rs` turns a
  `ServerEvent` into actions; `line.rs` turns an `AgentEvent` into a rendered
  conversation line.
- `src/keys.rs` — pure terminal-input-to-`Action` mapping, testable without a
  terminal. Key handlers dispatch actions; they never call the network.
- `src/views/` — one module per view, plus `views::render` which dispatches on
  the router. `src/widgets/`, `src/theme.rs` — shared chrome.
- `src/ui/` — vendored Codex render modules (markdown, diffs, wrapping), held
  outside the pedantic lints.
- `src/main.rs` — CLI, terminal setup and the select loop. New state belongs in
  the store, not here.

### Server and proto changes must reach the TUI

`app/server_event.rs` matches `ServerEvent` **exhaustively**, so a new variant
will not compile until the TUI does something with it. There are exactly two
acceptable answers:

1. **Handle it** — dispatch an action, however small (a toast counts).
2. **Waive it** — give the variant its own match arm with a one-line reason on
   the arm, e.g. `waived("the TUI has no drafts view")`. The waiver list is
   meant to be read in review; do not add a variant to someone else's arm to
   make it compile.

The same applies to `cctui-proto` wire shapes: `src/server_event_contract.rs`
constructs one sample per `ServerEvent` variant and decodes it through the
TUI's own `client::decode_frame`. Adding a variant breaks that file's
compilation until it has a sample. Keep `VARIANT_COUNT` in step.

Nothing the TUI receives may be dropped silently. Frames that fail to decode
become `Incoming::Undecodable`, and unreadable agent events are counted; both
log and bump a status-line counter.

### Prompt wrappers cctui injects

Every wrapper cctui puts into an agent's prompt is namespaced `cctui-*` so it
cannot be mistaken for harness markup: `<cctui-session-context>`,
`<cctui-previous-conversation session=".." id="..">`, `<cctui-peer-message>`,
`<cctui-room>`, `<cctui-room-joined>`. The names live in
`cctui_proto::injected` (Rust) and the webui's `src/lib/injected.ts`; change
both together. Stored history is immutable, so readers keep accepting the
legacy `session-context`, `previous-conversation` and `cross-session-message`
forever. Only wrappers that lead a turn are context; a tag quoted mid-message
is the human's prose (`split_injected`).

### The parity manifest

`crates/cctui-tui/parity.toml` has one entry per route in
`cctui_proto::api::routes::ROUTES` and per `ServerEvent` variant, each marked
`tui = "handled"` (naming the module), `"planned"` (naming the epic ticket that
will handle it) or `"waived"` (with a reason). `src/parity.rs` fails
`cargo test` when a route or variant is missing, when an entry names a route
that no longer exists, when a handled route is not mentioned by the module it
names, or when a handled `ws_event` disagrees with the arms in
`app/server_event.rs`.

Adding a route to the table therefore means adding an entry here, and shipping
a handler means flipping its `planned` entry to `handled` in the same change.

### Testing

Views are covered by `insta` snapshots rendered into a ratatui `TestBackend`
(`src/testsupport.rs`, `src/view_snapshots.rs`). Fixtures must not depend on
the wall clock — anything derived from `now` makes a snapshot drift. Regenerate
with `cargo insta accept` and review the diff; never hand-edit a `.snap`.
Reducer and keymap changes belong in the unit tests next to them.

## Package manager: webui is npm

`webui` is a SvelteKit app whose toolchain (adapter-static, paraglide,
Playwright) is exercised on npm and is pinned by `webui/package-lock.json`. Its
`package.json` declares `packageManager` and a `preinstall` guard that refuses
another tool with a readable message: a foreign lockfile silently resolves a
different dependency tree. `make webui/install` is the supported entry point.

## Versioning

**Bump the version alongside the change that needs it.** Don't leave version
bumps for a separate follow-up — they belong in the same change as the code.

- **Rust crates** share a single workspace version in the root `Cargo.toml`
  (`[workspace.package].version`); all crates inherit it. After bumping, run
  `cargo update -p cctui-server -p cctui-daemon -p cctui-tui -p cctui-admin -p cctui-proto --precise <ver>`
  so `Cargo.lock` matches.
- **webui** has its own `webui/package.json` `version`; bump it when the UI changes.
- Bump the semver in the appropriate manifest for whatever you touched. Use
  semver intent: patch for fixes, minor for features, major for breaking changes.

## Pull requests

- Code changes go through a **branch → PR**, and the **version bump lives in the
  same PR** as the change — not a separate one.
- Open a PR against the open release branch (`X.Y.Z`), never against `main`: only a
  release branch of this repo can be merged there. A released branch is final and takes
  no change. See [docs/release-branches.md](./docs/release-branches.md).
- Keep PRs focused; reference the relevant ticket in the title where applicable.
- The git hooks are listed in `kihon.toml` and run by
  [kihon](https://github.com/DorskFR/kihon): formats, lint, private names, migrations.
  Clippy and tests run in CI. `kihon check` runs the push checks without a push.
- Test fixtures use neutral names such as acme/widgets and /home/alice; a local
  pre-commit check rejects known private names.

### Local loop: red, green, push

CI runs the full suites; locally run only the tests the change touches.

1. **Red.** Write the regression test and run just that test; watch it fail.
   Give a test that could loop or hang a short timeout so red takes seconds.
2. **Green.** Write the fix and rerun the same test.
3. **Commit and push.** Hooks only run checks that take seconds (fmt, biome,
   the CSS/i18n/forbidden-terms scripts, schema drift when the settings
   catalog changed). Tests, clippy and builds run in CI on the PR.

Useful single-target commands:

- webui: `npx vitest run <file>` or `npx vitest related --run <files>` in
  `webui/`; add `npm run check` when types or `.svelte` props changed.
- Rust: `cargo test -p <crate> <test name>`.

Don't run the whole webui suite or `make test` before pushing; read the CI
result instead.

## Self-update

The webui's "Update" button (`POST /api/v1/version/self-update`) has two paths,
and the deterministic one is the default whenever it is available.

**Prefer the update hook.** A daemon with `CCTUI_UPDATE_COMMAND` set advertises
it on every heartbeat; the server then hands that machine the target version and
it runs the operator's own command, verifies the served version, and rolls back
on failure. No model, no account, the same bytes every release. The contract and
per-platform recipes live in [docs/update-hook.md](./docs/update-hook.md); the
code is `crates/cctui-daemon/src/updatehook.rs` and
`crates/cctui-server/src/routes/update_hook.rs`.

Don't teach the server how any deployment updates. There are as many answers as
there are installations, and the operator already knows theirs.

Daemons self-update from the server's manifest, not from GitHub: machines stay
on whatever version the server deployment runs, so a daemon fix reaches them
only once the server is deployed at that version.

### Agent fallback: model floor

With no hook on the target machine, the button spawns a YOLO agent there
instead. That agent reads a deployment's runbook and acts on infrastructure, so
it must **never run on a small model**:

- Claude: always a tier **above Sonnet** (Opus or better), `medium` effort.
- OpenAI: a GPT-5-class frontier model, `medium` effort; never a `mini` / `nano`
  variant.

The floor lives in `launch_profile()` in
`crates/cctui-server/src/routes/self_update.rs`. **Raise it whenever a newer
generation replaces those names** — treat it as part of any model-catalog bump,
and never lower it to save cost.

## Releases

After a PR merges, **cut a release so the package is built/published**:

- **Check TUI parity before tagging.** `cargo test -p cctui-tui` must be green,
  and `git diff <last tag>.. -- crates/cctui-tui/parity.toml` must be read, not
  skimmed: every `planned` entry whose ticket shipped in this release has to be
  `handled` by now. The manifest test is the gate — a route or `ServerEvent`
  variant that reached the API without an entry fails it, and so does a
  `handled` entry with no handler behind it. Fix the manifest, don't waive to
  get green.
- Tag the new version on the default branch; CI builds and publishes the
  artifacts/images for that tag.
- Pick the channel with the tag: `vX.Y.Z` is stable, `vX.Y.Z-beta.N` is a beta
  pre-release. See [docs/release-channels.md](./docs/release-channels.md).
- The webui ships as its own image/overlay independent of the server.
- Verify the release actually rolled out before considering the work done —
  don't stop at "PR merged" or "tag pushed".
