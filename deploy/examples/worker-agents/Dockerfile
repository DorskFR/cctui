# syntax=docker/dockerfile:1
# A cctui worker with agent CLIs and tooling, built FROM the barebone
# cctui-worker. Each WITH_* switch (1 = on) adds one section; see README.md.
#
#   docker build --build-arg WITH_OPENCODE=1 -t my-worker deploy/examples/worker-agents
ARG BASE_IMAGE=ghcr.io/dorskfr/cctui-worker:latest
FROM ${BASE_IMAGE}

ARG WITH_CLAUDE=1
ARG WITH_CODEX=1
ARG WITH_OPENCODE=0
ARG WITH_ACP_AGENTS=0
ARG WITH_GOOSE=0
ARG WITH_TOOLS=1

# The base starts as root so the entrypoint can bootstrap the sandbox before it
# drops to uid 1000; this image keeps that.
USER root

# gh, ripgrep, git-lfs and openssh-client (git over SSH).
RUN [ "${WITH_TOOLS}" = 1 ] || exit 0; \
    apk add --no-cache git-lfs openssh-client-default ripgrep github-cli \
    && gh --version && rg --version && git lfs version

# Every agent is the latest release at build time; scripts/check-worker-image-harness.sh
# asserts each one runs. GitHub downloads go through fetch-release.sh, which
# verifies them against the digests the release publishes. An optional
# `github_token` build secret lifts the anonymous GitHub API rate limit.

# Claude Code: the native binary from Anthropic's release CDN, not the npm
# package, so it never resolves a node from PATH. Checksum-verified against the
# release manifest. ripgrep is what it shells out to for search.
RUN [ "${WITH_CLAUDE}" = 1 ] || exit 0; \
    apk add --no-cache ripgrep \
    && base="https://downloads.claude.ai/claude-code-releases" \
    && case "$(apk --print-arch)" in \
         x86_64) platform=linux-x64-musl ;; \
         aarch64) platform=linux-arm64-musl ;; \
         *) echo "claude: unsupported arch" >&2; exit 1 ;; \
       esac \
    && version="$(curl -fsSL --retry 3 "${base}/latest")" \
    && echo "${version}" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+' \
    && sha="$(curl -fsSL --retry 3 "${base}/${version}/manifest.json" \
        | jq -er --arg p "$platform" '.platforms[$p].checksum')" \
    && curl -fsSL --retry 3 "${base}/${version}/${platform}/claude" -o /usr/local/bin/claude \
    && echo "${sha}  /usr/local/bin/claude" | sha256sum -c - \
    && chmod 0755 /usr/local/bin/claude \
    && claude --version

# Codex: the standalone package from the GitHub release, not the npm package
# (a node entrypoint that breaks under a node shim on PATH). `codex app-server
# daemon` only runs from a complete standalone install, which the entrypoint
# links from CODEX_PACKAGE_DIR; it lives under /usr so Landlock can read it.
# procps provides the `ps` that `codex app-server daemon start` needs.
# No static ~/.codex/config.toml: the entrypoint merges the gateway provider in.
ENV CODEX_PACKAGE_DIR=/usr/local/lib/codex
RUN --mount=type=bind,source=fetch-release.sh,target=/tmp/fetch-release.sh \
    --mount=type=secret,id=github_token \
    [ "${WITH_CODEX}" = 1 ] || exit 0; \
    apk add --no-cache procps-ng \
    && arch="$(apk --print-arch)" \
    && case "$arch" in \
         x86_64) target=x86_64-unknown-linux-musl ;; \
         aarch64) target=aarch64-unknown-linux-musl ;; \
         *) echo "codex: unsupported arch '$arch'" >&2; exit 1 ;; \
       esac \
    && sh /tmp/fetch-release.sh openai/codex '^rust-v[0-9]+\.[0-9]+\.[0-9]+$' \
        "codex-package-${target}.tar.gz" /tmp/codex.tar.gz \
    && mkdir -p "$CODEX_PACKAGE_DIR" \
    && tar -xzf /tmp/codex.tar.gz -C "$CODEX_PACKAGE_DIR" \
    && ln -s bin/codex "$CODEX_PACKAGE_DIR/codex" \
    && ln -sf "$CODEX_PACKAGE_DIR/bin/codex" /usr/local/bin/codex \
    && rm /tmp/codex.tar.gz \
    && codex --version

# opencode v2, driven over `opencode serve`. The repository also publishes
# other release lines, hence the tag pattern. No model id and no opencode
# config: the adapter writes a per-session opencode.json.
RUN --mount=type=bind,source=fetch-release.sh,target=/tmp/fetch-release.sh \
    --mount=type=secret,id=github_token \
    [ "${WITH_OPENCODE}" = 1 ] || exit 0; \
    apk add --no-cache libgcc libstdc++ \
    && arch="$(apk --print-arch)" \
    && case "$arch" in \
         x86_64)  target=x64-musl ;; \
         aarch64) target=arm64-musl ;; \
         *) echo "opencode: unsupported arch '$arch'" >&2; exit 1 ;; \
       esac \
    && sh /tmp/fetch-release.sh anomalyco/opencode '^v2\.[0-9]+\.[0-9]+$' \
        "opencode-linux-${target}.tar.gz" /tmp/opencode.tar.gz \
    && tar -xzf /tmp/opencode.tar.gz -C /usr/local/bin opencode \
    && chmod 0755 /usr/local/bin/opencode \
    && rm /tmp/opencode.tar.gz \
    && opencode --version

# Node, then gemini-cli and qwen-code (crates/cctui-daemon/src/adapters/acp/rows.rs).
# Node is Alpine's nodejs LTS package, so the image scan inventories it.
# Node also lets context packs run npx-based MCP servers.
# The agents live in their own npm prefix, and the `gemini` / `qwen` commands
# are wrappers that exec this node by absolute path: an npm bin stub resolves
# `node` through PATH, which a node shim (mise) in a derived image would break.
# qwen runs without its optional image resizer sharp, whose bundled librsvg
# carries a HIGH advisory.
ENV ACP_AGENTS_PREFIX=/usr/local/lib/acp-agents
RUN [ "${WITH_ACP_AGENTS}" = 1 ] || exit 0; \
    apk add --no-cache nodejs npm \
    && node --version && npx --version \
    && npm install -g --prefix "$ACP_AGENTS_PREFIX" --no-fund --no-audit --loglevel=error \
        @google/gemini-cli@latest \
        @qwen-code/qwen-code@latest \
    && rm -rf "$ACP_AGENTS_PREFIX/lib/node_modules/@qwen-code/qwen-code/node_modules/sharp" \
              "$ACP_AGENTS_PREFIX/lib/node_modules/@qwen-code/qwen-code/node_modules/@img" \
    && npm cache clean --force \
    && rm -rf /root/.npm \
    && for agent in gemini qwen; do \
         entry="$(readlink -f "$ACP_AGENTS_PREFIX/bin/$agent")"; \
         [ -f "$entry" ] || { echo "$agent: no bin entry under $ACP_AGENTS_PREFIX" >&2; exit 1; }; \
         printf '#!/bin/sh\nexec /usr/bin/node "%s" "$@"\n' "$entry" > "/usr/local/bin/$agent"; \
         chmod 0755 "/usr/local/bin/$agent"; \
       done \
    && gemini --version \
    && qwen --version

# goose: the static musl binary from the GitHub release.
RUN --mount=type=bind,source=fetch-release.sh,target=/tmp/fetch-release.sh \
    --mount=type=secret,id=github_token \
    [ "${WITH_GOOSE}" = 1 ] || exit 0; \
    arch="$(apk --print-arch)" \
    && case "$arch" in \
         x86_64)  target=x86_64-unknown-linux-musl ;; \
         aarch64) target=aarch64-unknown-linux-musl ;; \
         *) echo "goose: unsupported arch '$arch'" >&2; exit 1 ;; \
       esac \
    && sh /tmp/fetch-release.sh aaif-goose/goose '^v[0-9]+\.[0-9]+\.[0-9]+$' \
        "goose-${target}.tar.gz" /tmp/goose.tar.gz \
    && mkdir -p /tmp/goose \
    && tar -xzf /tmp/goose.tar.gz -C /tmp/goose \
    && install -m 0755 /tmp/goose/goose /usr/local/bin/goose \
    && rm -rf /tmp/goose /tmp/goose.tar.gz \
    && goose --version

# The pod is sandboxed by landlock + seccomp + the guard-proxy with
# deny-by-default egress, so an agent's own sandbox fails every command and a
# telemetry exporter only hangs. gemini and qwen must not re-exec through a
# different node; goose has no secret service to keep its keys in.
ENV GEMINI_SANDBOX=false \
    GEMINI_TELEMETRY_ENABLED=false \
    GEMINI_CLI_NO_RELAUNCH=1 \
    QWEN_SANDBOX=false \
    QWEN_TELEMETRY_ENABLED=false \
    QWEN_USAGE_STATISTICS_ENABLED=false \
    QWEN_CODE_NO_RELAUNCH=1 \
    GOOSE_DISABLE_KEYRING=1 \
    GOOSE_TELEMETRY_ENABLED=false
