# syntax=docker/dockerfile:1

# ---- build the static SPA ----
# Build context is the repo ROOT (see `make ui/image/build`).
FROM node:26.12.1-alpine@sha256:ae8e1c19d56886270987e99b3cfcef13a919f0655b376ae322bc64ada76f88cd AS deps-manifest
WORKDIR /src
COPY webui/package.json webui/package-lock.json ./
# Every release bumps the version; blanking it keeps the npm ci layer cached.
RUN node -e 'for (const f of ["package.json", "package-lock.json"]) { \
      const j = JSON.parse(require("fs").readFileSync(f)); \
      j.version = "0.0.0"; if (j.packages?.[""]) j.packages[""].version = "0.0.0"; \
      require("fs").writeFileSync(f, JSON.stringify(j, null, 2) + "\n"); }'

FROM node:26.12.1-alpine@sha256:ae8e1c19d56886270987e99b3cfcef13a919f0655b376ae322bc64ada76f88cd AS build
WORKDIR /app/webui
COPY --from=deps-manifest /src/package.json /src/package-lock.json ./
# --ignore-scripts: the `prepare` script compiles the paraglide i18n catalog,
# which needs project.inlang/ + messages/ that aren't copied yet.
RUN npm ci --ignore-scripts
COPY webui/ ./
# Stamp the client build version (shown in the header next to the server
# version). Passed by `make ui/image/build` as the workspace version.
ARG CLIENT_VERSION=dev
ENV CLIENT_VERSION=$CLIENT_VERSION
# Bindings are committed (generated from the Rust structs); no Rust toolchain
# needed here. Build the adapter-static SPA into /app/webui/build.
RUN npm run prepare && npm run build

# ---- serve ----
FROM nginx:1.31.10-alpine@sha256:7fc0fb4af7bf006aeb31aea88069976060f8f0a0a86b667126742cc17f4e31ae
RUN apk upgrade --no-cache
# nginx.conf is a template: the image's entrypoint renders it into
# conf.d/default.conf at start, substituting CCTUI_FRAME_ANCESTORS only (the
# filter keeps nginx's own $variables and any other env var untouched).
ENV CCTUI_FRAME_ANCESTORS="" \
	NGINX_ENVSUBST_FILTER="^CCTUI_FRAME_ANCESTORS$"
COPY webui/nginx.conf /etc/nginx/templates/default.conf.template
COPY --from=build /app/webui/build /usr/share/nginx/html
# config.js is overridable at deploy time (mount over this path) to point the
# SPA at a different API origin without rebuilding the image.
EXPOSE 8080
