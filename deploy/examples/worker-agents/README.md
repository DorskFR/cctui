# Worker image with agents

`ghcr.io/dorskfr/cctui-worker` is a barebone base: the cctui binaries, the
entrypoint scripts and the tools they call. It ships no agent CLI, and a
worker without one refuses to start a session (see "No agent installed" in
[docs/worker-contract.md](../../../docs/worker-contract.md)). Build your worker
`FROM` it with the agents you use. This Dockerfile does that with one switch
per section.

```sh
docker build \
  --build-arg BASE_IMAGE=ghcr.io/dorskfr/cctui-worker:<version> \
  --build-arg WITH_OPENCODE=1 \
  -t registry.example.com/my-worker:<version> \
  deploy/examples/worker-agents
```

Pin `BASE_IMAGE` to the cctui release your server runs: the entrypoint and the
daemon in the base must match the server.

## Switches

| Build arg         | Default | Adds                                                                                        |
| ----------------- | ------- | ------------------------------------------------------------------------------------------- |
| `WITH_CLAUDE`     | `1`     | Claude Code (`claude`, native binary) and `ripgrep`                                         |
| `WITH_CODEX`      | `1`     | Codex (`codex`, the standalone package under `CODEX_PACKAGE_DIR`) and `procps`              |
| `WITH_OPENCODE`   | `0`     | opencode v2 (`opencode`)                                                                    |
| `WITH_ACP_AGENTS` | `0`     | Node (Alpine's `nodejs` LTS package), gemini-cli and qwen-code (`gemini`, `qwen`)           |
| `WITH_GOOSE`      | `0`     | goose (`goose`)                                                                             |
| `WITH_TOOLS`      | `1`     | `gh`, `ripgrep`, `git-lfs`, `openssh-client`                                                |

`1` turns a section on; any other value leaves it out.

Every agent is the latest release at build time: there is no version to
bump, and rebuilding picks up new releases. Downloads are checksum-verified:
Claude Code against its release manifest, the GitHub releases (codex, opencode,
goose) by `fetch-release.sh` against the sha256 digest GitHub records for the
asset and, when the release publishes one, its `SHA256SUMS`; npm checks the
gemini and qwen tarballs against the registry's integrity hashes. GitHub API
calls are anonymous unless the build passes a token, which lifts the rate
limit:

```sh
GITHUB_TOKEN=... docker build --secret id=github_token,env=GITHUB_TOKEN ...
```

`scripts/check-worker-image-harness.sh <image>` checks that every agent in a
built image runs and prints a version; CI runs it on the all-on build.
Compatibility with new releases is checked by tests and at runtime, not by
the version number (see [docs/harness-parity.md](../../../docs/harness-parity.md)).

## Adding another agent

Add a section that installs the binary, owns its system packages, verifies
the download and checks `--version`:

```dockerfile
FROM ghcr.io/dorskfr/cctui-worker:<version>
USER root
RUN apk add --no-cache <deps> \
    && curl -fsSL <release-url> -o /usr/local/bin/<agent> \
    && echo "<sha256>  /usr/local/bin/<agent>" | sha256sum -c - \
    && chmod 0755 /usr/local/bin/<agent> \
    && <agent> --version
```

For an agent released on GitHub, `fetch-release.sh` resolves the newest
release matching a tag pattern and verifies it; mount it for the one `RUN`:

```dockerfile
RUN --mount=type=bind,source=fetch-release.sh,target=/tmp/fetch-release.sh \
    sh /tmp/fetch-release.sh <owner/repo> '^v[0-9]+\.[0-9]+\.[0-9]+$' <asset> /tmp/<agent>.tar.gz \
    && tar -xzf /tmp/<agent>.tar.gz -C /usr/local/bin <agent> \
    && rm /tmp/<agent>.tar.gz \
    && <agent> --version
```

The entrypoint and the daemon look an agent up by its adapter's default name
(`claude`, `codex`, `opencode`, `gemini`, `qwen`, `goose`) on `PATH`, then in
`~/.local/bin`, `/usr/local/bin`, `/usr/bin` and `/bin`. Install the binary, or
a symlink, under that name: an agent installed elsewhere or under another name
is not found at boot.

Landlock lets the agent read `/usr`, `/lib`, `/bin`, `/sbin` and `/etc`. An
agent or toolchain installed elsewhere (e.g. `/opt/<agent>`) must be listed in
`CCTUI_WORKER_EXTRA_RO` (colon-separated), or the agent cannot run it.

## Contract rules a derived image keeps

- **User.** The image starts as root: the entrypoint bootstraps the sandbox
  (iptables, overlayfs, the context pack), then `cctui-supervisor` drops to
  uid 1000. End on `USER root` (or no `USER`) and leave the `worker` user
  (uid/gid 1000) and `/workspace`, `/opt/context` ownership as the base sets
  them. A pod that must start as uid 1000 sets it in its `securityContext`
  (docs/worker-contract.md, Non-root start).
- **Entrypoint.** Do not override `ENTRYPOINT`; extend boot with hooks in
  `/opt/worker-entrypoint.d/` instead.
- **Label.** Keep `dev.cctui.contract=1`. It is inherited; do not reset it.
