# syntax=docker/dockerfile:1
# Local builds (`make image/build`) compile in the builder stage below. Release
# builds pass `--build-context bins=<dir>` with a prebuilt cctui-server
# (scripts/release-build-server.sh), which replaces the `bins` stage.
FROM rust:1.97.1-slim-trixie@sha256:8e8cf8f7fd54a2d23d5a743b3a03f56e26b6c774276c33fa0595111704ebb15c AS builder

ARG CCTUI_GIT_HASH=unknown
ENV CCTUI_GIT_HASH=${CCTUI_GIT_HASH}
ARG CCTUI_CLAUDE_CLI_VERSION=
ENV CCTUI_CLAUDE_CLI_VERSION=${CCTUI_CLAUDE_CLI_VERSION}

WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY keys/ keys/
COPY migrations/ migrations/
COPY plugins/ plugins/

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release -p cctui-server \
    && mkdir -p /out \
    && cp target/release/cctui-server /out/

FROM scratch AS bins
COPY --from=builder /out/ /

FROM ghcr.io/dorskfr/base-glibc:2.44@sha256:a37fb741af1fe63b6e8ed1876b705eac009a33db11b4a59167c406e3917b01bc AS base

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS rootfs
ARG CA_CERTS_REFRESH=2026-10-22
RUN echo "ca-certificates refresh ${CA_CERTS_REFRESH}" && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
RUN sed -i 's#^mozilla/emSign#!mozilla/emSign#' /etc/ca-certificates.conf \
    && update-ca-certificates --fresh >/dev/null \
    && ! ls /etc/ssl/certs | grep -qi emsign
COPY --from=base /etc/passwd /etc/group /rootfs/etc/
RUN echo 'cctui:x:10001:10001::/home/cctui:/sbin/nologin' >> /rootfs/etc/passwd \
    && echo 'cctui:x:10001:' >> /rootfs/etc/group \
    && install -D -m 0644 /etc/ssl/certs/ca-certificates.crt /rootfs/etc/ssl/certs/ca-certificates.crt \
    && install -d -m 0700 -o 10001 -g 10001 /rootfs/home/cctui \
    && install -d -m 0755 -o 10001 -g 10001 /rootfs/skills /rootfs/archive

FROM base
COPY --from=rootfs /rootfs/ /
COPY --from=bins /cctui-server /usr/local/bin/cctui-server
ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
USER 10001
WORKDIR /
EXPOSE 8700
CMD ["cctui-server"]
