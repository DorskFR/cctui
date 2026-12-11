# syntax=docker/dockerfile:1
# cctui admission webhook image. Serves the mutating (/mutate) and validating
# (/validate) webhooks over TLS; the /validate handler reads WorkerProfile CRs
# via the in-cluster client. No credentials are baked in — TLS material and the
# sidecar image override arrive at runtime via env and mounted secrets.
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
    cargo build --release -p cctui-orchestrator \
    && mkdir -p /out \
    && cp target/release/cctui-orchestrator /out/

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
COPY --from=bins /cctui-orchestrator /usr/local/bin/cctui-orchestrator
USER 10001
WORKDIR /
ENTRYPOINT ["/usr/local/bin/cctui-orchestrator"]
