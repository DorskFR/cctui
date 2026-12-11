# syntax=docker/dockerfile:1
# cctui kubernetes dispatcher image. The standalone, enrolled
# dispatcher that connects out to a cctui-server, serves dispatch commands, and
# spawns worker Jobs in-cluster (cloning a suspended source CronJob's template).
#
# It is **enrolled**: the dispatcher key + namespace + source CronJob live in
# its config file (CCTUI_DISPATCHER_CONFIG, default ~/.config/cctui/dispatcher),
# mounted into the pod rather than baked into the image. No credentials here.
#
# ⚠️ This repo is PUBLIC. Keep it free of any private/homelab registries,
# hosts, or namespaces — neutral placeholders only.

FROM rust:1.97.1-slim-trixie@sha256:8e8cf8f7fd54a2d23d5a743b3a03f56e26b6c774276c33fa0595111704ebb15c AS builder

WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY migrations/ migrations/
COPY keys/ keys/

# sqlx runs in offline mode so no database is needed at build time.
ENV SQLX_OFFLINE=true
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release -p cctui-dispatcher-kube \
    && mkdir -p /out \
    && cp target/release/cctui-dispatcher-kube /out/

# Release builds replace this stage with prebuilt binaries (build context `bins`).
FROM scratch AS bins
COPY --from=builder /out/ /

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd AS distroless

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS rootfs
ARG CA_CERTS_REFRESH=2026-10-22
RUN echo "ca-certificates refresh ${CA_CERTS_REFRESH}" && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
RUN sed -i 's#^mozilla/emSign#!mozilla/emSign#' /etc/ca-certificates.conf \
    && update-ca-certificates --fresh >/dev/null \
    && ! ls /etc/ssl/certs | grep -qi emsign
COPY --from=distroless /etc/passwd /etc/group /rootfs/etc/
RUN echo 'cctui:x:10001:10001::/home/cctui:/sbin/nologin' >> /rootfs/etc/passwd \
    && echo 'cctui:x:10001:' >> /rootfs/etc/group \
    && install -D -m 0644 /etc/ssl/certs/ca-certificates.crt /rootfs/etc/ssl/certs/ca-certificates.crt \
    && install -d -m 0700 -o 10001 -g 10001 /rootfs/home/cctui

FROM distroless
COPY --from=rootfs /rootfs/ /
COPY --from=bins /cctui-dispatcher-kube /usr/local/bin/cctui-dispatcher-kube
USER 10001
WORKDIR /
ENTRYPOINT ["/usr/local/bin/cctui-dispatcher-kube", "run"]
