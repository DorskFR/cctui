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

# Claude Code: the native binary from Anthropic's release CDN, not the npm
# package, so it never resolves a node from PATH. Checksum-verified against the
# release manifest. ripgrep is what it shells out to for search.
# A concrete x.y.z MINIMUM, not an exact pin: derived images may refetch the
# harness. scripts/check-claude-version-drift.sh enforces the floor, and
# scripts/check-worker-image-harness.sh runs it against a built image.
ARG CLAUDE_CODE_VERSION=2.1.304
RUN [ "${WITH_CLAUDE}" = 1 ] || exit 0; \
    apk add --no-cache ripgrep \
    && base="https://downloads.claude.ai/claude-code-releases" \
    && case "$(apk --print-arch)" in \
         x86_64) platform=linux-x64-musl ;; \
         aarch64) platform=linux-arm64-musl ;; \
         *) echo "claude: unsupported arch" >&2; exit 1 ;; \
       esac \
    && case "${CLAUDE_CODE_VERSION}" in \
         latest|stable) version="$(curl -fsSL "${base}/${CLAUDE_CODE_VERSION}")" ;; \
         *) version="${CLAUDE_CODE_VERSION}" ;; \
       esac \
    && echo "${version}" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+' \
    && sha="$(curl -fsSL "${base}/${version}/manifest.json" \
        | jq -er --arg p "$platform" '.platforms[$p].checksum')" \
    && curl -fsSL "${base}/${version}/${platform}/claude" -o /usr/local/bin/claude \
    && echo "${sha}  /usr/local/bin/claude" | sha256sum -c - \
    && chmod 0755 /usr/local/bin/claude \
    && claude --version

# Codex: the standalone package from the GitHub release, not the npm package
# (a node entrypoint that breaks under a node shim on PATH). `codex app-server
# daemon` only runs from a complete standalone install, which the entrypoint
# links from CODEX_PACKAGE_DIR; it lives under /usr so Landlock can read it.
# procps provides the `ps` that `codex app-server daemon start` needs.
# No static ~/.codex/config.toml: the entrypoint merges the gateway provider in.
# A concrete x.y.z MINIMUM that must equal contract::CODEX_MIN_VERSION
# (crates/cctui-daemon/src/adapters/codex/contract.rs);
# scripts/check-codex-version-drift.sh enforces both.
ARG CODEX_VERSION=0.163.0
ENV CODEX_PACKAGE_DIR=/usr/local/lib/codex
RUN [ "${WITH_CODEX}" = 1 ] || exit 0; \
    apk add --no-cache procps-ng \
    && arch="$(apk --print-arch)" \
    && case "$arch" in \
         x86_64) target=x86_64-unknown-linux-musl;  sha=582646c6bf0561eb0de540f7fc85b9121b0091a826bc6e96830b7f1722122182 ;; \
         aarch64) target=aarch64-unknown-linux-musl; sha=9d8ecf2d19d3e184877983902d6c85de48b3888dcb72c382a8a0c975845927fb ;; \
         *) echo "codex: unsupported arch '$arch'" >&2; exit 1 ;; \
       esac \
    && curl -fsSL "https://github.com/openai/codex/releases/download/rust-v${CODEX_VERSION}/codex-package-${target}.tar.gz" \
        -o /tmp/codex.tar.gz \
    && echo "${sha}  /tmp/codex.tar.gz" | sha256sum -c - \
    && mkdir -p "$CODEX_PACKAGE_DIR" \
    && tar -xzf /tmp/codex.tar.gz -C "$CODEX_PACKAGE_DIR" \
    && ln -s bin/codex "$CODEX_PACKAGE_DIR/codex" \
    && ln -sf "$CODEX_PACKAGE_DIR/bin/codex" /usr/local/bin/codex \
    && rm /tmp/codex.tar.gz \
    && codex --version

# opencode, driven over `opencode serve`. The release carries no SHA256SUMS
# asset, so the digests are recorded per arch and refreshed with the version.
# No model id and no opencode config: the adapter writes a per-session
# opencode.json. Keep in lockstep with client::OPENCODE_PINNED_VERSION
# (crates/cctui-daemon/src/adapters/opencode/client.rs).
ARG OPENCODE_VERSION=1.19.3
RUN [ "${WITH_OPENCODE}" = 1 ] || exit 0; \
    apk add --no-cache libgcc libstdc++ \
    && arch="$(apk --print-arch)" \
    && case "$arch" in \
         x86_64)  target=x64-musl;   sha=6c84c607077057cf5c8c63704e373d0053684bf29b397979f661d7fe68925487 ;; \
         aarch64) target=arm64-musl; sha=39c9ff1ea47fd59752613079f97bef40a2d14c30bc6bb5772a91d9d708e2d0b3 ;; \
         *) echo "opencode: unsupported arch '$arch'" >&2; exit 1 ;; \
       esac \
    && curl -fsSL "https://github.com/anomalyco/opencode/releases/download/v${OPENCODE_VERSION}/opencode-linux-${target}.tar.gz" \
        -o /tmp/opencode.tar.gz \
    && echo "${sha}  /tmp/opencode.tar.gz" | sha256sum -c - \
    && tar -xzf /tmp/opencode.tar.gz -C /usr/local/bin opencode \
    && chmod 0755 /usr/local/bin/opencode \
    && rm /tmp/opencode.tar.gz \
    && opencode --version

# Node, then gemini-cli and qwen-code (crates/cctui-daemon/src/adapters/acp/rows.rs).
# Node is Alpine's nodejs LTS package, so the image scan inventories it.
# Node also lets context packs run npx-based MCP servers.
# The agents are exact pins (scripts/check-worker-image-harness.sh). They live
# in their own npm prefix, and the `gemini` / `qwen` commands are wrappers that
# exec this node by absolute path: an npm bin stub resolves `node` through
# PATH, which a node shim (mise) in a derived image would break.
# qwen-code pins its optional image resizer sharp to a release whose bundled
# librsvg carries a HIGH advisory; qwen runs without it.
ARG GEMINI_CLI_VERSION=0.64.0
ARG QWEN_CODE_VERSION=0.25.3
ENV ACP_AGENTS_PREFIX=/usr/local/lib/acp-agents
RUN [ "${WITH_ACP_AGENTS}" = 1 ] || exit 0; \
    apk add --no-cache nodejs npm \
    && node --version && npx --version \
    && npm install -g --prefix "$ACP_AGENTS_PREFIX" --no-fund --no-audit --loglevel=error \
        "@google/gemini-cli@${GEMINI_CLI_VERSION}" \
        "@qwen-code/qwen-code@${QWEN_CODE_VERSION}" \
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

# goose: the static musl binary from the GitHub release. No SHA256SUMS asset, so the digests are recorded per arch with the version.
ARG GOOSE_VERSION=1.55.0
RUN [ "${WITH_GOOSE}" = 1 ] || exit 0; \
    arch="$(apk --print-arch)" \
    && case "$arch" in \
         x86_64)  target=x86_64-unknown-linux-musl;  sha=fade147bd5ebc020ecea05453b0905397f1ebb01ee3de2f3678570c5c3502ed7 ;; \
         aarch64) target=aarch64-unknown-linux-musl; sha=56b1f79254aef3ddfec1532b7703c1cea9599a3299e716e141f3965801f77786 ;; \
         *) echo "goose: unsupported arch '$arch'" >&2; exit 1 ;; \
       esac \
    && curl -fsSL "https://github.com/aaif-goose/goose/releases/download/v${GOOSE_VERSION}/goose-${target}.tar.gz" \
        -o /tmp/goose.tar.gz \
    && echo "${sha}  /tmp/goose.tar.gz" | sha256sum -c - \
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
