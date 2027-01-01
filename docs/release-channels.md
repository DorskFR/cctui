# Release channels

The tag decides the channel. `scripts/release-channel.sh` refuses any other shape.

| Tag             | Channel | GitHub release             | Image tags moved       |
|-----------------|---------|----------------------------|------------------------|
| `vX.Y.Z`        | stable  | full release, marked latest | `:X.Y.Z`, `:latest`   |
| `vX.Y.Z-beta.N` | beta    | pre-release, never latest   | `:X.Y.Z-beta.N`, `:beta` |
| `vX.Y.Z`, dispatched with `candidate` | stable | pre-release, never latest | `:X.Y.Z`, `:candidate` |

Both channels go through the same green-CI gate, and every asset is minisign-signed
and verified the same way. A release rebuilds only what changed since the
previous release; see [Component-scoped releases](#component-scoped-releases).

[release-branches.md](./release-branches.md) says which branch a release comes from
and what happens to that branch afterwards.

## Which machines take a beta

A daemon updates to whatever version its server runs. It asks for the manifest
with `GET /api/v1/manifest/daemon?channel=<its channel>`; a beta server answers
`204 No Content` to any caller that does not ask for `beta`, including daemons
too old to send a channel, so they are never offered the beta. Both sides check:
the daemon also refuses a beta version itself when it follows stable. A machine
follows `stable` unless it opts in:

```toml
# ~/.config/cctui/daemon.toml
channel = "beta"
```

or `CCTUI_DAEMON_CHANNEL=beta` in the service environment. `cctui-daemon status`
prints the channel in effect; `cctui-daemon --version` prints the build's own
channel, e.g. `cctui-daemon 0.21.0-beta.1 (beta)`.

| Machine | Server offers         | Result                    |
|---------|-----------------------|---------------------------|
| stable  | newer stable          | installs                  |
| stable  | any beta              | stays put                 |
| beta    | newer beta or stable  | installs                  |
| any     | older version         | stays put (see rollback)  |

The TUI follows the same rule: a stable build never updates onto a beta server
unless `CCTUI_CHANNEL=beta` is set.

A server running a beta therefore only moves beta machines; stable machines on
it hold their version, logging that nothing is offered, until it returns to
stable. Remote `enroll` installs the channel the target already follows, so a
fresh or stable target cannot be enrolled against a beta server.

## Worker images

`ghcr.io/dorskfr/cctui-worker` is a barebone base with no agent CLI and no
general tooling (docs/worker-contract.md, Bundled tools and derived images).
A deployment runs an image built `FROM` it that installs its agents, from
`deploy/examples/worker-agents` or its own Dockerfile. The sample installs the
latest release of each agent; the release builds it with every switch on,
checks that every agent runs and reports a version, and publishes only the
base.

The harbor worker bake is keyed by the full version: `make release
VERSION=X.Y.Z-beta.N` builds on `cctui-worker:X.Y.Z-beta.N` and pushes the same
tag, which can never collide with a stable `X.Y.Z`. Never pass a `TAG=` override
for a beta, and point only beta worker profiles at beta tags.

A release that carries `cctui-worker` needs no bake: the worker profiles keep
the previous bake. The deployment repo's `make rollout VERSION=X.Y.Z[-beta.N]`
bakes only when `cctui-worker` is rebuilt. It then bumps
the pins of the rebuilt components, commits, pushes, refreshes Argo and waits
for the rollout.

## Promotion and rollback

- **Beta → its stable.** `X.Y.Z` sorts above `X.Y.Z-beta.N`, so once the server
  runs `X.Y.Z`, every machine on it (beta or stable) updates normally.
- **Beta → an older stable** (abandoning the beta). Point the server back at the
  older release, then on each beta machine run the updater once with the
  downgrade override:

  ```sh
  CCTUI_DAEMON_ALLOW_DOWNGRADE=1 cctui-daemon update
  ```

  Without it the daemon refuses anything older than what it runs. Set `channel`
  back to `stable` if the machine should leave the beta lane.
- **Promoting without a rebuild is not possible.** The version, and so the
  channel, is compiled into every binary, so `vX.Y.Z` never carries anything
  from a beta: the first stable of a line is always a full build from its own tag.
  Tag the same commit the beta came from to ship identical code.
- **A candidate → the stable.** To test the final images before anybody gets them,
  dispatch the release workflow on `main` with `tag: vX.Y.Z` and `candidate: true`.
  No update check, `install.sh` or `:latest` offers a candidate. Note the digests
  of the five images, test those, then promote the same bytes:

  ```sh
  docker buildx imagetools create --tag "$image:latest" --tag "$image:X.Y" "$image@$digest"
  gh release edit vX.Y.Z --prerelease=false --latest
  gh workflow run site.yml
  ```

  Never dispatch it a second time without `candidate`: that builds other images
  and leaves the pre-release mark. A candidate that fails stays a pre-release, and
  the repair gets the next number.

## Component-scoped releases

`scripts/release-scope.sh` diffs the release commit against the previous
published release and decides, per component, whether to rebuild it or carry it
forward. A beta carries from the newest lower release of either channel; a
stable only from a stable, so it never reports a beta version. Version-only edits to `Cargo.toml`, `Cargo.lock`
and `webui/package*.json` do not count as changes.

| Changed since the previous release      | Rebuilt                                    | Carried             |
|-----------------------------------------|--------------------------------------------|---------------------|
| `webui/` only                           | `cctui-ui`                                 | every Rust image, all binaries |
| any Rust input (`crates/`, `Cargo.*`, `migrations/`, `keys/`, `packaging/`, `plugins/`, …) | every binary and every Rust image | `cctui-ui` unless `webui/` changed |
| a Rust image's Dockerfile or entrypoints | that image, around the previous release's binaries | everything else |
| `.dockerignore`, `release.yml`, the scope scripts | every image (Rust images around the previous binaries) | binaries |
| nothing                                 | nothing                                    | everything          |

Carrying a component means:

- **Images** — the previous release's image is tagged `:X.Y.Z[-beta.N]` and the
  channel tag, so every image still exists under every version.
- **Binaries** — the previous release's signed assets (`cctui-*`, `SHA256SUMS`,
  `*.minisig`) are attached to the new release unchanged.

Rust is all or nothing because every binary embeds the workspace version and the
server's daemon manifest serves the assets of the server's own version. A
carried server, daemon or worker therefore still reports the **previous
version**: `/api/v1/version` stays at the release that last changed Rust, and
daemons stay on it, which is correct because their code did not change. Only
`cctui-ui` reports the new version, through its header stamp. A carried server
also keeps the Claude Code `User-Agent` version baked in at its last build.

Each release attaches `release-scope.json` (`version`, `prev_tag`, `rust`, and
`modes` per image: `build`, `prevbins` or `retag`) and states what it rebuilt in
its notes. The infra rollout reads it to bump only the rebuilt components.
Every release, rebuilt or carried, also attaches `workerprofile-crd.yaml`, the
WorkerProfile CRD at the release commit, for operators to apply.

To rebuild everything, dispatch the release workflow with `full: true`, e.g.
when the previous release's images are missing or broken.

Builds start as soon as their own inputs exist: `cctui-ui` right after the scope
is resolved, the Rust images once the binaries are built. Every image is pushed
by digest only, untagged. The `ci-green` gate holds back only the tagging, a
manifest copy that takes seconds, and the GitHub Release. The release is
published last, once every image has passed the trivy gate and been tagged: a
vulnerable image holds back the signed binaries too, and the next release never
carries from a release whose images are missing.

## A release without Mac files

GitHub cancels a job that waits 15 minutes for a macOS runner. The release then
goes out without the Mac files and says so in its notes. `release-mac.yml` runs
after every release run, and on a schedule, repeats that build for the newest release of each channel, and
the repeated run adds the files, renews `SHA256SUMS` and removes the line. After
20 hours it gives up: the Linux binaries of the run are kept for a day only.
Macs pick the files up with their next update check.

GitHub starts such workflows from the default branch only, so `release-mac.yml` and
`scripts/release-mac.sh` count as they are on `main`.

## macOS code signing and privacy grants

Darwin release binaries are ad-hoc signed (`codesign --sign -` in `release.yml`),
so their code signature changes on every build. macOS keys Local Network grants
on the main executable's Mach-O UUID instead, so `release.yml` pins a constant
`LC_UUID` on each darwin binary (`scripts/pin-macho-uuid.sh`) before signing.
A Mac approves cctui-daemon once and the grant survives every self-update.
Changing a pinned UUID revokes that grant on every Mac.

Folder (TCC) grants follow the code signature and are still lost on update.
The daemon detects the resulting denials with its machine-health probe and
`cctui-daemon doctor --grant` re-requests them. A stable Developer ID identity
would make them survive too; that (Apple Developer Program membership,
notarization in CI, secret handling for the identity) has not been done yet.

### Local Network for `claude`

A `claude` started by launchd (`dev.claude.daemon`) is judged on its own: macOS
maps its Mach-O UUID to a bundle id and looks up the Local Network rule for
`com.anthropic.claude-code`. When the UUID is registered only to another bundle
(the Claude Code URL Handler embeds the same binary), macOS denies every
connection to a LAN server without a prompt, and `bg` sessions report a firewall
or proxy error. Adding `ClaudeCode.app` by hand in System Settings → Local
Network changes nothing.

`cctui-daemon doctor` reads the claude binary's `LC_UUID` and the rules in
`/Library/Preferences/com.apple.networkextension.plist` (world-readable, via
`plutil`) and prints one of: allowed, denied, unregistered, registered but
undecided, or no rule. It only asks for a fix when the server resolves to a
private or link-local address.

`doctor --grant` opens `~/.local/share/claude/ClaudeCode.app` through Launch
Services (`open -g`), which registers the UUID, relaunches an idle claude daemon and
re-reads the rules. Allow the Local Network prompt for ClaudeCode on claude's
next connection to the server. It never edits system plists. If no prompt
appears, open the app from Finder (Local Network → right-click ClaudeCode → Show
in Finder → double-click), or set the machine's claude-code adapter to
`mode: "sdk"`, which runs `claude` under cctui-daemon's grant. A claude update
ships a new UUID: the daemon re-runs the check when it sees a new claude CLI
version and logs a warning naming the fix, and the spawn watchdog's Local
Network hint points at `doctor --grant`.

`doctor` also prints the rule of `com.openai.codex.cli`, the identity macOS gives
`codex`. An undecided rule blocks it as well, because codex has no window and
macOS never asks. When the server is on the local network it names the switch:
System Settings → Privacy & Security → Local Network, Codex on.

#### Capturing the real plists for the test fixtures

The fixtures in `crates/cctui-daemon/tests/fixtures/local_network/` are
synthesized. To replace them, on a Mac whose server is on the LAN and whose
`claude` is not yet registered (fresh install, or right after a claude update):

```sh
mkdir -p ~/ln-capture && cd ~/ln-capture
claude_bin=$(realpath "$(command -v claude)")
dwarfdump --uuid "$claude_bin" > uuid.txt
for f in com.apple.networkextension com.apple.networkextension.uuidcache; do
  p=/Library/Preferences/$f.plist
  [ -e "$p" ] && plutil -convert xml1 -o - "$p" > "before-$f.xml"
done
cctui-daemon doctor > doctor-before.txt 2>&1
```

Then register it (`cctui-daemon doctor --grant`, or double-click
`ClaudeCode.app` in Finder), allow the prompt on claude's next connection, and
capture the after state:

```sh
cd ~/ln-capture
for f in com.apple.networkextension com.apple.networkextension.uuidcache; do
  p=/Library/Preferences/$f.plist
  [ -e "$p" ] && plutil -convert xml1 -o - "$p" > "after-$f.xml"
done
cctui-daemon doctor > doctor-after.txt 2>&1
```

Copy the files into the repo and point the tests at claude's UUID from
`uuid.txt`:

```sh
cp ~/ln-capture/before-com.apple.networkextension.xml \
  crates/cctui-daemon/tests/fixtures/local_network/unregistered.plist
cp ~/ln-capture/after-com.apple.networkextension.xml \
  crates/cctui-daemon/tests/fixtures/local_network/registered.plist
```

Set `CLAUDE_UUID` in `doctor/local_network.rs`'s tests to that UUID. If an
`*-uuidcache.xml` was captured, the mapping may live there: add it as a
fixture and assess it together with the main plist. Strip rules for other apps
before committing if they reveal anything private.
