#!/usr/bin/env sh
# Entrypoint for the cctui worker container (contract v1).
# Runs bootstrap phases, each skippable when its env is absent, then drops to
# uid 1000 via cctui-supervisor and execs the daemon. Starting as uid 1000
# (runAsNonRoot) skips the root-only steps instead. Only the context
# pack fetch and the pre-flight isolation check are fail-closed. Ephemeral:
# never self-updates.
# See docs/worker-contract.md for the env / mount / capability contract.
set -eu

log() { echo "cctui-worker: $*"; }

# git_retry <label> <cmd...>: one attempt plus one per delay (seconds) in
# CCTUI_GIT_RETRY_DELAYS. <cmd> must wipe its own partial state.
git_retry() {
    _gr_label=$1; shift
    _gr_n=1
    for _gr_d in ${CCTUI_GIT_RETRY_DELAYS-2 5 10} ""; do
        "$@" && return 0
        [ -n "$_gr_d" ] || break
        log "$_gr_label failed (attempt $_gr_n), retrying in ${_gr_d}s"
        sleep "$_gr_d"
        _gr_n=$((_gr_n + 1))
    done
    log "$_gr_label failed after $_gr_n attempt(s)"
    return 1
}

# Emits one `--ro <path>` token per entry of CCTUI_WORKER_EXTRA_RO
# (colon-separated), so derived images can add toolchain dirs to the Landlock
# RO set.
extra_ro_flags() {
    _ero="${CCTUI_WORKER_EXTRA_RO:-}"
    [ -n "$_ero" ] || return 0
    _OLDIFS=$IFS; IFS=:
    for _p in $_ero; do
        IFS=$_OLDIFS
        [ -n "$_p" ] && printf '%s\n%s\n' --ro "$_p"
        IFS=:
    done
    IFS=$_OLDIFS
}

# RW analogue of extra_ro_flags. Derived images — and phase_dockerd
# below — add writable paths to the supervisor's Landlock RW set via
# CCTUI_WORKER_EXTRA_RW (colon-separated). Emits a `--rw <path>` token per
# non-empty entry; a no-op when unset/empty.
extra_rw_flags() {
    _erw="${CCTUI_WORKER_EXTRA_RW:-}"
    [ -n "$_erw" ] || return 0
    _OLDIFS=$IFS; IFS=:
    for _p in $_erw; do
        IFS=$_OLDIFS
        [ -n "$_p" ] && printf '%s\n%s\n' --rw "$_p"
        IFS=:
    done
    IFS=$_OLDIFS
}

# The sandbox of everything that runs the task's code: the daemon's tree and the
# guard's gate and judge commands.
agent_sandbox() {
    printf '%s\n' \
        --ro /usr --ro /lib --ro /lib64 --ro /bin --ro /sbin --ro /etc --ro /proc \
        --ro /prompts --ro /var/run/guard-proxy-ca \
        --ro "$CONTEXT_DIR"
    extra_ro_flags
    printf '%s\n' \
        --rw /dev --rw /tmp --rw /workspace --rw "/home/${WORKER_USER}" \
        --ro /var/run/workflow-guard --ro /var/run/guard-proxy --rw /var/run/gpg-agent
    extra_rw_flags
    printf '%s\n' --user "$WORKER_UID"
}

# CCTUI_GUARD_EXEC=1 (exactly) makes cctui-guard authorise every exec of the
# supervised tree via a seccomp user-notification filter, and makes the
# supervisor's RW paths noexec. Any other value, or unset, leaves both off.
GUARD_EXEC_SOCKET=/var/run/workflow-guard/exec.sock
guard_exec_on() { [ "${CCTUI_GUARD_EXEC:-}" = 1 ]; }
guard_exec_flags() {
    guard_exec_on || return 0
    printf '%s\n%s\n' --guard-exec "$GUARD_EXEC_SOCKET"
}

# Landlock is mandatory: on a kernel without it the supervisor refuses to start.
# Only CCTUI_LANDLOCK_STRICT=0 (exactly) makes it best-effort; a dispatch env
# cannot set it.
landlock_strict_on() { [ "${CCTUI_LANDLOCK_STRICT:-}" != 0 ]; }
landlock_strict_flags() {
    landlock_strict_on || return 0
    printf '%s\n' --strict
}

# A guard that binds must not be one the agent can stop.
signal_scope_flags() {
    [ "${GUARD_ON:-}" = on ] && [ "${CCTUI_GUARD_CLAUDE:-}" = enforce ] && ! is_root || return 0
    printf '%s\n' --require-signal-scope
}

# Must match the adapters' default binaries (deploy/tests/test-agent-probe.sh)
# and the daemon's lookup dirs (childenv::child_path).
AGENT_BINS="claude codex opencode gemini qwen goose agy"
AGENT_DIRS="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
NO_AGENT_MSG="no agent CLI installed in this image; build FROM cctui-worker with one (see deploy/examples/worker-agents)"

agent_installed() {
    _ai_dirs="${PATH:-}:${WORKER_HOME:-/home/worker}/.local/bin:${AGENT_DIRS}"
    _OLDIFS=$IFS; IFS=:
    for _ai_d in $_ai_dirs; do
        if [ -n "$_ai_d" ] && [ -f "$_ai_d/$1" ] && [ -x "$_ai_d/$1" ]; then
            IFS=$_OLDIFS
            return 0
        fi
    done
    IFS=$_OLDIFS
    return 1
}

is_dispatch() { [ -n "${TASK_PAYLOAD_JSON:-}" ] || [ -n "${CCTUI_DISPATCH_ID:-}" ]; }

# Before the identity checks, so `docker run -it` reaches a shell; a dispatch
# fails in require_agent instead, once the callback trap is set.
phase_agent_probe() {
    AGENTS_FOUND=""
    for _ap_b in $AGENT_BINS; do
        if agent_installed "$_ap_b"; then AGENTS_FOUND="${AGENTS_FOUND:+$AGENTS_FOUND }$_ap_b"; fi
    done
    if [ -n "$AGENTS_FOUND" ]; then
        log "agents: $AGENTS_FOUND"
        return 0
    fi
    if is_dispatch; then return 0; fi
    log "WARNING: $NO_AGENT_MSG" >&2
    if [ -t 0 ] && [ -t 1 ]; then exec bash; fi
    exit 1
}
phase_agent_probe

# ── Required platform identity ──────────────────────────────────────────────
if [ -z "${CCTUI_MACHINE_KEY:-}" ]; then
    echo "cctui-worker: CCTUI_MACHINE_KEY is required (injected by the dispatcher)" >&2
    exit 1
fi
if [ -z "${CCTUI_URL:-}" ] && [ -z "${CCTUI_SERVER_URL:-}" ]; then
    echo "cctui-worker: CCTUI_URL (or CCTUI_SERVER_URL) is required (injected by the dispatcher)" >&2
    exit 1
fi
if [ -z "${SESSION_ID:-}" ]; then
    echo "cctui-worker: SESSION_ID is required (injected by the dispatcher)" >&2
    exit 1
fi

# Normalize the server URL we reason about (host extraction, policy seeding).
CCTUI_BASE_URL="${CCTUI_URL:-${CCTUI_SERVER_URL:-}}"

WORKER_UID=1000
WORKER_USER=worker
PROXY_UID=1337
PROXY_PORT=15001
PROXY_HEALTH_PORT=15002
GUARD_PORT=9999
POLICY_FILE=/var/run/guard-proxy/policy.json
PRIVATE_ALLOW_FILE=/var/run/guard-proxy/private-allow
GUARD_STATE=/var/run/workflow-guard/state
CONTEXT_DIR=/opt/context

is_root() {
    [ "$(id -u)" = 0 ]
}

# Runs a command as the worker uid: dropped when root, as-is when already the
# worker. Extension hooks call it instead of runuser.
as_worker() {
    if ! is_root; then
        "$@"
    elif command -v setpriv >/dev/null 2>&1; then
        setpriv --reuid="$WORKER_UID" --regid="$WORKER_UID" --clear-groups "$@"
    else
        runuser -u "$WORKER_USER" -- "$@"
    fi
}

is_root || log "running as uid $(id -u) (non-root): root-only bootstrap steps are skipped"

# mkdir -p that leaves every level under the worker home worker-owned: a root
# mkdir -p would leave the intermediate dirs (e.g. ~/.config/cctui) root-owned.
mkdir_worker() {
    mkdir -p "$1" || return
    is_root || return 0
    _mw_d="$1"
    while :; do
        case "$_mw_d" in "/home/${WORKER_USER}"/*) ;; *) break ;; esac
        chown "${WORKER_UID}:${WORKER_UID}" "$_mw_d" 2>/dev/null || true
        _mw_d=$(dirname "$_mw_d")
    done
}

# Makes directory $1 ready for the worker to write to. In a home that outlives a
# worker an agent may have left a link in its place, so root must not follow it.
worker_dir() {
    case "$1" in
        "/home/${WORKER_USER}"/*) pack_home_dir "$1" ;;
        *)
            mkdir -p "$1" || return 1
            if is_root; then chown -R "${WORKER_UID}:${WORKER_UID}" "$1" 2>/dev/null || true; fi ;;
    esac
}

# worker_json <file> <jq args...>: rewrites the worker's JSON file with a jq
# filter, reading and writing it as the worker. A missing file counts as {}; one
# that is no JSON is left alone.
worker_json() {
    _wj_file=$1; shift
    _wj_own=$(mktemp)
    _wj_new=$(mktemp)
    # `cat` would wait for ever at a pipe left there.
    { as_worker test -f "$_wj_file" && as_worker cat "$_wj_file"; } > "$_wj_own" 2>/dev/null || true
    [ -s "$_wj_own" ] || printf '{}\n' > "$_wj_own"
    _wj_rc=1
    if jq "$@" "$_wj_own" > "$_wj_new" 2>/dev/null; then
        _wj_rc=0
        pack_put "$_wj_new" "$_wj_file" 600 as_worker || _wj_rc=1
    fi
    rm -f "$_wj_own" "$_wj_new"
    return "$_wj_rc"
}

# The ACP agents the image bakes (crates/cctui-daemon/src/adapters/acp/rows.rs).
ACP_AGENTS="gemini qwen goose"

# The harness kind TASK_ADAPTER selects: claude | codex | opencode | acp |
# unknown. Unset is claude; anything outside the table is unknown, never claude.
adapter_kind() {
    case "${TASK_ADAPTER:-}" in
        "" | claude | claude-code | claude_code) echo claude ;;
        codex | codex-cli) echo codex ;;
        opencode) echo opencode ;;
        *)
            for _a in $ACP_AGENTS; do
                [ "$_a" = "$TASK_ADAPTER" ] && { echo acp; return 0; }
            done
            echo unknown
            ;;
    esac
}

adapter_is_codex() { [ "$(adapter_kind)" = codex ]; }

# An unknown adapter fails the dispatch before any harness runs; the callback
# trap posts the verdict.
require_known_adapter() {
    [ "$(adapter_kind)" = unknown ] || return 0
    log "dispatch: unknown adapter '${TASK_ADAPTER}' (known: claude-code codex opencode ${ACP_AGENTS})"
    jq -nc --arg id "${TASK_ID:-}" --arg a "$TASK_ADAPTER" \
        '{task_id:$id, status:"failed", error:("dispatch payload names unknown adapter `"+$a+"`")}' \
        > "$RESULT_FILE"
    exit 1
}

# The kube dispatcher reports the termination message as the session's end reason.
TERMINATION_LOG="${TERMINATION_LOG:-/dev/termination-log}"
fail_dispatch() {
    log "dispatch: $1"
    { printf '%s' "$1" > "$TERMINATION_LOG"; } 2>/dev/null || true
    jq -nc --arg id "${TASK_ID:-}" --arg e "$1" '{task_id:$id, status:"failed", error:$e}' \
        > "$RESULT_FILE"
    exit 1
}

require_agent() {
    is_dispatch || return 0
    [ -n "$AGENTS_FOUND" ] || fail_dispatch "$NO_AGENT_MSG"
    case "$(adapter_kind)" in
        claude) _ra_bin=claude ;;
        codex) _ra_bin=codex ;;
        opencode) _ra_bin=opencode ;;
        *) _ra_bin=$TASK_ADAPTER ;;
    esac
    agent_installed "$_ra_bin" \
        || fail_dispatch "adapter ${TASK_ADAPTER:-claude-code} needs \`$_ra_bin\`, which this image does not install (installed: $AGENTS_FOUND)"
}

# external-pod: the guard-proxy is its own pod at GUARD_PROXY_HOST. Every request
# carries the dispatch's proxy token; the control token that steers its policy
# sits in a mount outside the agent's Landlock domain and never enters env/argv.
GUARD_AUTH_DIR="${GUARD_AUTH_DIR:-/var/run/guard-auth}"
GUARD_GATEWAY_PORT=15003
external_guard_failed() {
    echo "cctui-worker: guard pod: $1" >&2
    { printf 'guard pod: %s' "$1" > "$TERMINATION_LOG"; } 2>/dev/null || true
    exit 1
}
# curl with `Authorization: Bearer` from the token file $1, fed as curl config
# on stdin so the token never shows in argv.
guard_curl() {
    _gc_token=$1
    shift
    { printf 'header = "Authorization: Bearer '; tr -d '\n' < "$_gc_token"; printf '"\n'; } \
        | curl -K - "$@"
}
external_guard_wait() {
    [ -n "${GUARD_PROXY_HOST:-}" ] \
        || external_guard_failed "GUARD_PROXY_HOST is unset (no cctui.dev/guard-service annotation)"
    for _gw_t in proxy-token control-token; do
        [ -s "$GUARD_AUTH_DIR/$_gw_t" ] || external_guard_failed "no $_gw_t in $GUARD_AUTH_DIR"
    done
    _gw_secs=${WORKER_GUARD_WAIT_SECS:-60}
    _gw_deadline=$(( $(date +%s) + _gw_secs ))
    until curl -4 -fsS -o /dev/null --max-time 2 \
            "http://${GUARD_PROXY_HOST}:${PROXY_HEALTH_PORT:-15002}/health" 2>/dev/null; do
        [ "$(date +%s)" -lt "$_gw_deadline" ] \
            || external_guard_failed "${GUARD_PROXY_HOST} is not up after ${_gw_secs}s"
        sleep 0.5
    done
}

# A kube dispatch holds only a placeholder machine key: the guard-proxy redeemed
# the pod's service-account token for the real one and serves the payload env
# on its health port. No env, or a failed redeem, fails the pod with the reason.
DISPATCH_ENV_URL="${DISPATCH_ENV_URL:-http://127.0.0.1:${PROXY_HEALTH_PORT:-15002}/dispatch/env}"
dispatch_identity_failed() {
    echo "cctui-worker: dispatch identity: $1" >&2
    { printf 'dispatch identity: %s' "$1" > "$TERMINATION_LOG"; } 2>/dev/null || true
    exit 1
}
phase_dispatch_env() {
    [ -n "${CCTUI_DISPATCH_ID:-}" ] || return 0
    if [ "${WORKER_NET_MODE:-}" = external-pod ]; then
        external_guard_wait
        DISPATCH_ENV_URL="http://${GUARD_PROXY_HOST}:${PROXY_HEALTH_PORT:-15002}/dispatch/env"
        _de_out=$(guard_curl "$GUARD_AUTH_DIR/proxy-token" -4 -sS --max-time 30 \
            -w '\n%{http_code}' "$DISPATCH_ENV_URL" 2>&1 || true)
    else
        _de_out=$(curl -4 -sS --max-time 30 -w '\n%{http_code}' "$DISPATCH_ENV_URL" 2>&1 || true)
    fi
    _de_code=$(printf '%s\n' "$_de_out" | tail -n 1)
    _de_json=$(printf '%s\n' "$_de_out" | sed '$d')
    if [ "$_de_code" != 200 ]; then
        _de_why=$(printf '%s' "$_de_json" | jq -r '.error // empty' 2>/dev/null || true)
        [ -n "$_de_why" ] || _de_why="guard-proxy answered HTTP ${_de_code:-000}: $_de_json"
        dispatch_identity_failed "$_de_why"
    fi
    printf '%s' "$_de_json" | jq -e '.env | type == "object"' >/dev/null 2>&1 \
        || dispatch_identity_failed "the dispatch env answer is not an env object"
    for _de_k in $(printf '%s' "$_de_json" | jq -r '.env | keys[]'); do
        case "$_de_k" in
            "" | [0-9]* | *[!A-Za-z0-9_]*)
                dispatch_identity_failed "the server sent an invalid env name" ;;
            CONTEXT_PACK_TOKEN_FROM)
                dispatch_identity_failed "the server sent a reserved env name: $_de_k" ;;
            CONTEXT_PACK_* | GIT_AUTHOR_* | GIT_COMMITTER_* | CCTUI_CODEX_CONFIG_TOML) ;;
            WORKER_* | GUARD_* | PROXY_* | POLICY_* | CONTEXT_* | PRIVATE_ALLOW_FILE \
                | TERMINATION_LOG | DISPATCH_ENV_URL | NET_MODE | ACP_AGENTS | CCTUI_* \
                | WARM_REPO_DIR | PACK_WORKSPACE_DIR | CODEX_PACKAGE_DIR | RESOLV_CONF \
                | DAEMON_PID | IFS | KUBERNETES_* | AWS_CONTAINER_CREDENTIALS_FULL_URI \
                | AWS_WEB_IDENTITY_TOKEN_FILE | AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE \
                | AZURE_FEDERATED_TOKEN_FILE | BASH_ENV | ENV | PATH | HOME | XDG_CONFIG_HOME \
                | CURL_HOME | SSH_ASKPASS | SSLKEYLOGFILE | GCONV_PATH | OPENSSL_* | LD_* | GIT_* \
                | XTABLES_LIBDIR | LOCALDOMAIN | HOSTALIASES | CODEX_HOME | CLAUDE_CONFIG_DIR \
                | OPENCODE_CONFIG_DIR)
                dispatch_identity_failed "the server sent a reserved env name: $_de_k" ;;
        esac
        _de_v=$(printf '%s' "$_de_json" \
            | jq -j --arg k "$_de_k" '.env[$k] | if type == "string" then . else error end' \
            && printf x) || dispatch_identity_failed "the server sent a non-string value for $_de_k"
        export "$_de_k=${_de_v%x}"
    done
    log "dispatch: payload env fetched through the guard-proxy (dispatch ${CCTUI_DISPATCH_ID%%-*})"
}
phase_dispatch_env

# Per-agent state under the worker home for the ACP agent a dispatch selects,
# with the agent's own sandbox and telemetry off: the pod is already sandboxed
# and its egress is deny-by-default. gemini and qwen read settings.json from
# their dot-dir; goose reads ~/.config/goose/config.yaml.
phase_acp_config() {
    [ "$(adapter_kind)" = acp ] || return 0
    _home="${WORKER_HOME:-/home/${WORKER_USER}}"
    case "$TASK_ADAPTER" in
        gemini | qwen)
            _dir="${_home}/.${TASK_ADAPTER}"
            _auth=gemini-api-key
            [ "$TASK_ADAPTER" = qwen ] && _auth=openai
            worker_dir "$_dir" || true
            worker_json "$_dir/settings.json" --arg auth "$_auth" '
                .general.usageStatisticsEnabled = false
                | .telemetry.enabled = false
                | .tools.sandbox = false
                | .security.auth.selectedType = (.security.auth.selectedType // $auth)
            ' || log "WARNING: acp: ${TASK_ADAPTER} settings.json could not be rewritten; left as is"
            ;;
        goose)
            _dir="${_home}/.config/goose"
            worker_dir "$_dir" || true
            worker_dir "${_home}/.local/share/goose" || true
            [ -e "$_dir/config.yaml" ] || as_worker touch "$_dir/config.yaml" || true
            ;;
        *) return 0 ;;
    esac
    log "acp: ${TASK_ADAPTER} state ready under ${_dir} (sandbox + telemetry off)"
}

# host:port from a URL (defaulting the port by scheme). Empty on no input.
url_hostport() {
    _u="$1"
    [ -n "$_u" ] || return 0
    _scheme=$(printf '%s' "$_u" | sed -n 's,^\([a-zA-Z][a-zA-Z0-9+.-]*\)://.*,\1,p')
    _hostport=$(printf '%s' "$_u" | sed -e 's,^[a-zA-Z][a-zA-Z0-9+.-]*://,,' -e 's,[/?#].*$,,' -e 's,^.*@,,')
    case "$_hostport" in
        *:*) printf '%s' "$_hostport" ;;
        *)
            case "$_scheme" in
                https) printf '%s:443' "$_hostport" ;;
                http)  printf '%s:80'  "$_hostport" ;;
                *)     printf '%s' "$_hostport" ;;
            esac
            ;;
    esac
}

# host:port of the dispatch's repo when it is fetched over http(s); empty for
# ssh, scp-style and local URLs, which the SNI guard cannot pass anyway.
repo_hostport() {
    case "$1" in
        https://* | http://*) url_hostport "$1" ;;
    esac
}

# bare host (no port) from a URL.
url_host() {
    printf '%s' "$(url_hostport "$1")" | sed 's,:.*$,,'
}

GATEWAY_URL_KEYS="ANTHROPIC_BASE_URL OPENAI_BASE_URL FIREWORKS_BASE_URL GOOGLE_GEMINI_BASE_URL"

# A model-gateway base URL the dispatch minted. Pod env wins over the payload's
# env (docker/apple leave it there).
gateway_url() {
    eval "_gu=\${$1:-}"
    if [ -z "$_gu" ] && [ -n "${TASK_PAYLOAD_JSON:-}" ]; then
        _gu=$(printf '%s' "$TASK_PAYLOAD_JSON" | jq -r --arg k "$1" '.env[$k] // empty' 2>/dev/null || true)
    fi
    printf '%s' "$_gu"
}

# host:port of every model-gateway base URL, one per line, deduped.
gateway_hostports() {
    for _k in $GATEWAY_URL_KEYS; do
        url_hostport "$(gateway_url "$_k")"
        printf '\n'
    done | sed '/^$/d' | sort -u
}

# `host:port VAR` per control-plane URL: the hosts the guard-proxy may reach on
# a private IP (bound to their own DNS answer). A file, because the sidecar
# cannot read this env.
private_allow_lines() {
    for _k in CCTUI_URL CCTUI_SERVER_URL REPLY_URL $GATEWAY_URL_KEYS; do
        case " $GATEWAY_URL_KEYS " in
            *" $_k "*) _u=$(gateway_url "$_k") ;;
            *) eval "_u=\${$_k:-}" ;;
        esac
        _hp=$(url_hostport "$_u")
        if [ -n "$_hp" ]; then
            printf '%s %s\n' "$_hp" "$_k"
        fi
    done
}

# Trust the guard-proxy sidecar's per-pod CA alongside the public roots.
# Best-effort with a bounded wait; transparent-external only.
GUARD_CA_FILE="${GUARD_PROXY_CA_FILE:-/var/run/guard-proxy-ca/ca.pem}"
install_guard_ca() {
    _i=0
    while [ "$_i" -lt 20 ]; do
        [ -s "$GUARD_CA_FILE" ] && break
        _i=$((_i + 1)); sleep 0.5
    done
    if [ ! -s "$GUARD_CA_FILE" ]; then
        log "guard-proxy CA absent at $GUARD_CA_FILE after 10s — injection off (passthrough only); nothing to install"
        return 0
    fi

    _sys=""
    for _c in /etc/ssl/certs/ca-certificates.crt /etc/pki/tls/certs/ca-bundle.crt; do
        [ -f "$_c" ] && { _sys="$_c"; break; }
    done

    # Prefer the OS store: update-ca-certificates folds the guard CA into the
    # system bundle so every OpenSSL client trusts it with no env at all.
    _bundle="$GUARD_CA_FILE"
    is_root || log "guard-proxy CA: non-root, system trust store skipped; using the env-pointed bundle"
    if is_root && command -v update-ca-certificates >/dev/null 2>&1 \
            && mkdir -p /usr/local/share/ca-certificates 2>/dev/null \
            && cp "$GUARD_CA_FILE" /usr/local/share/ca-certificates/cctui-guard-proxy.crt 2>/dev/null \
            && update-ca-certificates >/dev/null 2>&1; then
        log "guard-proxy CA installed into system trust store"
        [ -n "$_sys" ] && _bundle="$_sys"
    elif [ -n "$_sys" ]; then
        # Store not writable: build a combined bundle (public roots + guard CA)
        # so the 'replace' env vars below don't drop the public roots.
        _bundle=/tmp/cctui-guard-ca-bundle.pem
        cat "$_sys" "$GUARD_CA_FILE" > "$_bundle" 2>/dev/null || _bundle="$GUARD_CA_FILE"
    fi

    # NODE_EXTRA_CA_CERTS is additive (Node keeps its bundled roots) → guard CA
    # alone; the rest replace the trust set → the combined bundle. Exported here,
    # inherited by the supervised daemon/agent tree.
    export NODE_EXTRA_CA_CERTS="$GUARD_CA_FILE"
    export GIT_SSL_CAINFO="$_bundle"
    export REQUESTS_CA_BUNDLE="$_bundle"
    export SSL_CERT_FILE="$_bundle"
    export CURL_CA_BUNDLE="$_bundle"
    log "guard-proxy CA trusted by worker toolchains (bundle=$_bundle)"
}

# Point the worker's gpg at the sidecar's forwarded restricted agent socket
# and enable commit signing; the private key never enters this container.
# Best-effort with a bounded wait; transparent-external only.
GPG_AGENT_DIR="${CCTUI_GPG_AGENT_DIR:-/var/run/gpg-agent}"
GPG_EXTRA_SOCKET="${CCTUI_GPG_EXTRA_SOCKET:-${GPG_AGENT_DIR}/S.gpg-agent.extra}"
wire_gpg_forwarding() {
    command -v gpg >/dev/null 2>&1 || { log "gpg missing — skipping remote signing wiring"; return 0; }
    _i=0
    while [ "$_i" -lt 20 ]; do
        [ -S "$GPG_EXTRA_SOCKET" ] && break
        _i=$((_i + 1)); sleep 0.5
    done
    if [ ! -S "$GPG_EXTRA_SOCKET" ]; then
        log "gpg-agent extra socket absent at $GPG_EXTRA_SOCKET after 10s — remote signing off; commits will be UNSIGNED"
        return 0
    fi

    _home="/home/${WORKER_USER}"
    _gnupg="${_home}/.gnupg"
    worker_dir "$_gnupg" && as_worker chmod 700 "$_gnupg" || true
    gpg_home() { as_worker env HOME="$_home" GNUPGHOME="$_gnupg" "$@"; }

    if [ -s "${GPG_AGENT_DIR}/pubkey.asc" ]; then
        gpg_home gpg --batch --import < "${GPG_AGENT_DIR}/pubkey.asc" >/dev/null 2>&1 || true
    fi

    # Point gpg at the forwarded socket. gpgconf reports where THIS gpg expects
    # the agent socket; symlink both that path and the homedir fallback so gpg
    # finds it whether or not a /run/user socketdir exists in this container.
    _sock=$(gpg_home gpgconf --list-dirs agent-socket 2>/dev/null || true)
    if [ -n "$_sock" ]; then
        as_worker mkdir -p "$(dirname "$_sock")" 2>/dev/null || true
        as_worker ln -sf "$GPG_EXTRA_SOCKET" "$_sock" 2>/dev/null || true
    fi
    as_worker ln -sf "$GPG_EXTRA_SOCKET" "${_gnupg}/S.gpg-agent" 2>/dev/null || true

    _signkey=""
    [ -s "${GPG_AGENT_DIR}/signingkey" ] && _signkey=$(head -n1 "${GPG_AGENT_DIR}/signingkey" 2>/dev/null)
    [ -n "$_signkey" ] || _signkey=$(gpg_home gpg --list-keys --with-colons 2>/dev/null \
        | awk -F: '$1=="fpr"{print $10; exit}')

    if [ -n "$_signkey" ]; then
        gpg_home git config --global user.signingkey "$_signkey" 2>/dev/null || true
        gpg_home git config --global commit.gpgsign true 2>/dev/null || true
        log "remote signing wired: user.signingkey=$_signkey (agent socket forwarded from sidecar)"
    else
        log "WARNING: forwarded gpg socket present but no public key resolved; commit.gpgsign left off"
    fi
}

# ── Phase 1: Network mode + guard proxy ─────────────────────────────────────
# transparent: iptables REDIRECT to an in-container proxy. forward: proxy env
# only. transparent-external: sidecar proxy, REDIRECT installed by net-init.
# Every mode seeds a deny-default policy: the structural hosts (server, callback,
# every minted model-gateway base), the boot-only pack and repo hosts and
# WORKER_NET_ALLOW.
seed_policy() {
    mkdir -p "$(dirname "$POLICY_FILE")"

    # WORKER_NET_ALLOW permits a host through the proxy by SNI; WORKER_NET_EXEMPT
    # bypasses the proxy for one boot-resolved IP, so only for IP-stable hosts.
    _cctui_hp=$(url_hostport "$CCTUI_BASE_URL")
    _reply_hp=$(url_hostport "${REPLY_URL:-}")
    _gw_hps=$(gateway_hostports)
    # Boot-only: the pack host is deliberately NOT --always-allow'ed in
    # phase_guard, so the first per-step rewrite closes it again.
    _pack_hp=$(url_hostport "${CONTEXT_PACK_URL:-}")
    # Boot-only too: the worker uid's clone and checkout of the dispatch's own
    # repo go through the proxy, which injects its credential.
    _repo_hp=$(repo_hostport "${TASK_REPO_URL:-}")
    _net_allow=$(printf '%s' "${WORKER_NET_ALLOW:-}" | tr ',' '\n' \
        | sed 's/^[[:space:]]*//;s/[[:space:]]*$//;/^$/d')
    _allowed=$(printf '%s\n%s\n%s\n%s\n%s\n%s\n' "$_cctui_hp" "$_reply_hp" "$_gw_hps" "$_pack_hp" \
            "$_repo_hp" "$_net_allow" \
        | sed '/^$/d' | jq -R . | jq -cs 'unique')
    printf '{"allowed_hosts":%s,"default":"deny"}\n' "$_allowed" > "$POLICY_FILE"
    private_allow_lines > "${PRIVATE_ALLOW_FILE}.tmp"
    chmod 644 "${PRIVATE_ALLOW_FILE}.tmp"
    mv -f "${PRIVATE_ALLOW_FILE}.tmp" "$PRIVATE_ALLOW_FILE"
    _gw_log=$(printf '%s' "$_gw_hps" | tr '\n' ',' | sed 's/,$//;s/,/, /g')
    log "seeded guard-proxy policy (allow: ${_cctui_hp}${_reply_hp:+, $_reply_hp}${_gw_log:+, $_gw_log}${_pack_hp:+, $_pack_hp}${_repo_hp:+, $_repo_hp}${WORKER_NET_ALLOW:+, $WORKER_NET_ALLOW}; default deny)"
}

repo_registry_hostports() {
    [ -d "$1" ] || return 0
    find "$1" -maxdepth 3 \( -name .git -o -name node_modules -o -name target \
            -o -name vendor -o -name .venv \) -prune -o -type f \
            \( -name package.json -o -name package-lock.json -o -name npm-shrinkwrap.json \
            -o -name pyproject.toml -o -name uv.lock -o -name 'requirements*.txt' \
            -o -name Cargo.toml -o -name go.mod \) -print 2>/dev/null \
        | sed 's,.*/,,' | sort -u | while IFS= read -r _f; do
            case "$_f" in
                package.json | package-lock.json | npm-shrinkwrap.json)
                    echo registry.npmjs.org:443 ;;
                pyproject.toml | uv.lock | requirements*.txt)
                    printf '%s\n' pypi.org:443 files.pythonhosted.org:443 ;;
                Cargo.toml)
                    printf '%s\n' index.crates.io:443 static.crates.io:443 crates.io:443 ;;
                go.mod)
                    printf '%s\n' proxy.golang.org:443 sum.golang.org:443 ;;
            esac
        done | sort -u
}

# Seeded only, never --always-allow'ed: a guarded step's [network] has the final say.
phase_repo_registries() {
    case "${WORKER_REPO_REGISTRIES:-1}" in
        0 | false | off | no) return 0 ;;
    esac
    [ -f "$POLICY_FILE" ] || return 0
    _rr_hps=$(repo_registry_hostports "/workspace/${TASK_REPO:-repo}")
    [ -n "$_rr_hps" ] || return 0
    jq -c --arg h "$_rr_hps" \
        '.allowed_hosts = ((.allowed_hosts + ($h | split("\n") | map(select(. != "")))) | unique)' \
        "$POLICY_FILE" > "${POLICY_FILE}.tmp" \
        && mv -f "${POLICY_FILE}.tmp" "$POLICY_FILE" \
        && log "repo registries allowed: $(printf '%s' "$_rr_hps" | tr '\n' ',' | sed 's/,/, /g')"
}

# In-container transparent egress: the same rules net-init installs for the
# sidecar mode. Only PROXY_UID (and loopback) egresses directly: every other uid,
# root included, has its TCP REDIRECTed to the proxy and everything else
# REJECTed; link-local is REJECTed for all, IPv6 denied wholesale. There is no
# negated owner match: a uid the rules do not name is confined, not exempt.
# DNS goes to WORKER_DNS_RESOLVER (IPv4 or name, fatal when unresolvable) when
# set, else to cctui-worker-dns under WORKER_DNS_RESOLVER_REQUIRED=1 (fatal
# too), else to the first IPv4 nameserver as is. $1: the resolv.conf to read.
# IPv4 only: glibc `hosts` lists AAAA first on dual-stack hosts, and musl's
# getent has no ahostsv4.
lookup_v4() {
    { getent ahostsv4 "$1" 2>/dev/null || getent hosts "$1" 2>/dev/null; } \
        | awk '$1 ~ /^[0-9]+[.][0-9]+[.][0-9]+[.][0-9]+$/ {print $1; exit}'
}

install_transparent_rules() {
    _dns=$(awk '/^nameserver/ && $2 ~ /^[0-9.]+$/ {print $2; exit}' "$1" 2>/dev/null || true)
    _want=${WORKER_DNS_RESOLVER:-}
    if [ -z "$_want" ] && [ "${WORKER_DNS_RESOLVER_REQUIRED:-}" = 1 ]; then
        _want=cctui-worker-dns
    fi
    # Resolved before any rule exists, so the lookup still uses the resolver.
    _rdns=$_dns
    if [ -n "$_dns" ] && [ -n "$_want" ]; then
        case "$_want" in
            *[!0-9.]*) _rdns=$(lookup_v4 "$_want" || true) ;;
            *) _rdns=$_want ;;
        esac
        if [ -z "$_rdns" ]; then
            log "FATAL: cannot resolve the restricted DNS resolver $_want; refusing to start"
            exit 1
        fi
    fi

    iptables -t nat -A OUTPUT -m owner --uid-owner "$PROXY_UID" -j RETURN
    iptables -t nat -A OUTPUT -d 127.0.0.0/8 -j RETURN

    if [ -n "$_dns" ]; then
        for _p in udp tcp; do
            if [ "$_rdns" = "$_dns" ]; then
                iptables -t nat -A OUTPUT -p "$_p" -d "$_dns" --dport 53 -j RETURN
            else
                iptables -t nat -A OUTPUT -p "$_p" -d "$_dns" --dport 53 \
                    -j DNAT --to-destination "$_rdns:53"
                iptables -t raw -A OUTPUT -m owner --uid-owner "$PROXY_UID" -p "$_p" \
                    -d "$_dns" --dport 53 -j NOTRACK
                iptables -t raw -A PREROUTING -p "$_p" -s "$_dns" --sport 53 -j NOTRACK
            fi
        done
        log "iptables: DNS to $_dns:53 -> $_rdns:53"
    fi

    # Operator-plane direct exemptions: comma-separated host[:port], resolved
    # to IPv4 (lookup_v4) and
    # RETURNed; an entry without a port exempts every port.
    if [ -n "${WORKER_NET_EXEMPT:-}" ]; then
        _OLDIFS=$IFS; IFS=,
        for _e in $WORKER_NET_EXEMPT; do
            IFS=$_OLDIFS
            _e=$(printf '%s' "$_e" | tr -d '[:space:]')
            _h=${_e%%:*}
            _port=""
            case $_e in *:*) _port=${_e#*:} ;; esac
            [ -n "$_h" ] || continue
            case $_port in
                '') ;;
                *[!0-9]* | 0*) _port=bad ;;
                *) [ "$_port" -le 65535 ] || _port=bad ;;
            esac
            _ip=$(lookup_v4 "$_h" || true)
            if [ "$_port" = bad ]; then
                log "WARNING: WORKER_NET_EXEMPT entry $_e has no valid port; not exempted"
            elif [ -n "$_ip" ]; then
                # One unreachable exempt host must not abort the setup (set -e).
                if iptables -t nat -A OUTPUT ${_port:+-p tcp} -d "$_ip" ${_port:+--dport "$_port"} -j RETURN 2>/dev/null; then
                    log "iptables: RETURN exempt $_h ($_ip${_port:+:$_port})"
                else
                    log "WARNING: iptables exempt rule failed for $_h ($_ip${_port:+:$_port})"
                fi
            else
                log "WARNING: could not resolve WORKER_NET_EXEMPT host $_h"
            fi
            IFS=,
        done
        IFS=$_OLDIFS
    fi

    # RETURN link-local from nat first, else the REDIRECT rewrites the
    # destination and the filter REJECT cannot match it.
    iptables -t nat -A OUTPUT -d 169.254.0.0/16 -j RETURN
    iptables -t nat -A OUTPUT -p tcp -j REDIRECT --to-port "$PROXY_PORT"
    log "iptables: egress of every uid but $PROXY_UID -> :$PROXY_PORT"

    iptables -A OUTPUT -m owner --uid-owner "$PROXY_UID" -j ACCEPT
    iptables -A OUTPUT -d 169.254.0.0/16 -j REJECT
    log "iptables: egress to 169.254.0.0/16 REJECTed (metadata/credential deny)"

    # Only TCP reaches the proxy; REJECT (not DROP) so UDP/QUIC fails fast.
    iptables -A OUTPUT -o lo -j ACCEPT
    if [ -n "$_rdns" ]; then
        iptables -A OUTPUT -p udp -d "$_rdns" --dport 53 -j ACCEPT
        iptables -A OUTPUT -p tcp -d "$_rdns" --dport 53 -j ACCEPT
    else
        log "WARNING: no IPv4 nameserver in $1; DNS is REJECTed"
    fi
    iptables -A OUTPUT ! -p tcp -j REJECT
    log "iptables: non-TCP egress REJECTed (DNS to ${_rdns:-<none>}:53 allowed)"

    # The proxy + REDIRECT are IPv4-only (SO_ORIGINAL_DST): deny IPv6 egress.
    if ip6tables -L >/dev/null 2>&1; then
        ip6tables -A OUTPUT -o lo -j ACCEPT
        ip6tables -A OUTPUT -j REJECT
        log "ip6tables: IPv6 egress denied (forces IPv4 fallback)"
    else
        log "WARNING: ip6tables unavailable — IPv6 egress is UNFILTERED"
    fi
}

# PUT the file $2 to the guard pod's route $1 with the control token.
guard_put() {
    guard_curl "$GUARD_AUTH_DIR/control-token" -4 -fsS -o /dev/null --max-time 10 \
        -X PUT --data-binary "@$2" "http://${GUARD_PROXY_HOST}:${PROXY_HEALTH_PORT}$1"
}

# cctui-guard rewrites policy.json per step: mirror every change to the guard pod.
# The poll is short because each /transition waits until the guard pod reports
# the new generation.
guard_policy_sync() {
    _gs_last=$(cksum "$POLICY_FILE" "$PRIVATE_ALLOW_FILE" 2>/dev/null || true)
    while :; do
        sleep "${WORKER_GUARD_SYNC_SECS:-0.2}"
        _gs_now=$(cksum "$POLICY_FILE" "$PRIVATE_ALLOW_FILE" 2>/dev/null || true)
        [ "$_gs_now" != "$_gs_last" ] || continue
        if guard_put /policy "$POLICY_FILE" && guard_put /private-allow "$PRIVATE_ALLOW_FILE"; then
            _gs_last=$_gs_now
        else
            log "WARNING: guard pod: policy push failed; retrying"
        fi
    done
}

# Where cctui-guard confirms a policy generation is live: the guard pod's
# /ready in external-pod mode, its loopback default otherwise.
guard_proxy_ready_addr() {
    [ "${NET_MODE:-}" = external-pod ] || return 0
    printf '%s\n' "${GUARD_PROXY_HOST}:${PROXY_HEALTH_PORT}"
}

# Steer the guard pod over HTTP, trust its CA, and route the worker through it:
# proxy env for every tool, the gateway for the daemon (its WebSocket ignores
# proxy env).
phase_external_guard() {
    external_guard_wait
    guard_put /policy "$POLICY_FILE" || external_guard_failed "the guard pod refused the policy"
    guard_put /private-allow "$PRIVATE_ALLOW_FILE" \
        || external_guard_failed "the guard pod refused the private-allow list"
    guard_policy_sync &
    GUARD_SYNC_PID=$!
    mkdir -p "$(dirname "$GUARD_CA_FILE")"
    if curl -4 -fsS --max-time 10 -o "${GUARD_CA_FILE}.tmp" \
            "http://${GUARD_PROXY_HOST}:${PROXY_HEALTH_PORT}/ca.pem" 2>/dev/null; then
        mv -f "${GUARD_CA_FILE}.tmp" "$GUARD_CA_FILE"
        install_guard_ca
    else
        rm -f "${GUARD_CA_FILE}.tmp"
        log "guard pod serves no CA: injection off (passthrough only)"
    fi
    _eg_tok=$(tr -d '\n' < "$GUARD_AUTH_DIR/proxy-token")
    export HTTP_PROXY="http://cctui:${_eg_tok}@${GUARD_PROXY_HOST}:${PROXY_PORT}"
    export HTTPS_PROXY="$HTTP_PROXY" http_proxy="$HTTP_PROXY" https_proxy="$HTTP_PROXY"
    export NO_PROXY="127.0.0.1,localhost,${GUARD_PROXY_HOST}"
    export no_proxy="$NO_PROXY"
    export CCTUI_URL="http://${GUARD_PROXY_HOST}:${GUARD_GATEWAY_PORT}/${_eg_tok}"
    CCTUI_BASE_URL=$CCTUI_URL
    unset CCTUI_SERVER_URL
    log "external guard pod ${GUARD_PROXY_HOST} (sync pid $GUARD_SYNC_PID): proxy env + cctui server gateway set; gpg signing is not forwarded, commits are UNSIGNED"
}

NET_MODE=""
phase_network() {
    # Decide the mode. Explicit WORKER_NET_MODE wins; else transparent iff we
    # can actually install iptables rules (a proxy for CAP_NET_ADMIN). An
    # auto-selected forward still faces an enforcing preflight, which its
    # unfiltered egress fails.
    NET_MODE="${WORKER_NET_MODE:-}"
    if [ -z "$NET_MODE" ]; then
        if iptables -t nat -L >/dev/null 2>&1; then
            NET_MODE=transparent
        else
            NET_MODE=forward
        fi
    fi

    seed_policy

    if [ "$NET_MODE" = external-pod ]; then
        phase_external_guard
        return 0
    fi

    if [ "$NET_MODE" = transparent-external ]; then
        # Nothing to start and no iptables here. The sidecar proxy is deny-all
        # until it hot-reloads the policy seeded above (1s mtime poll), so this
        # wait only avoids boot-time denials — never fail-open.
        _i=0
        while [ "$_i" -lt 60 ]; do
            if curl -fsS "http://127.0.0.1:${PROXY_HEALTH_PORT}/ready" >/dev/null 2>&1; then
                log "external guard-proxy ready (:${PROXY_HEALTH_PORT})"
                break
            fi
            _i=$((_i + 1))
            sleep 0.5
        done
        [ "$_i" -ge 60 ] && log "WARNING: external guard-proxy not ready after 30s (egress stays deny-all)"
        install_guard_ca
        wire_gpg_forwarding
        return 0
    fi

    if [ "$NET_MODE" = transparent ]; then
        if ! iptables -t nat -L >/dev/null 2>&1; then
            log "FATAL: transparent egress needs iptables (CAP_NET_ADMIN), which is unusable here; refusing to start (set WORKER_NET_MODE=forward to opt into the honor-system proxy env)"
            exit 1
        fi
        # Only the proxy uid bypasses the redirect: a proxy left running as root
        # would redirect its own upstream connects into itself.
        if ! command -v setpriv >/dev/null 2>&1; then
            log "FATAL: transparent egress needs setpriv to run the guard-proxy as uid $PROXY_UID; refusing to start"
            exit 1
        fi
        install_transparent_rules /etc/resolv.conf
    fi

    if [ "$NET_MODE" = forward ]; then
        # No iptables: clients must honor the proxy env. Export for the dropped
        # worker tree (the supervisor inherits this env into the daemon).
        export HTTP_PROXY="http://127.0.0.1:${PROXY_PORT}"
        export HTTPS_PROXY="http://127.0.0.1:${PROXY_PORT}"
        export http_proxy="$HTTP_PROXY"
        export https_proxy="$HTTPS_PROXY"
        # Never proxy loopback / the daemon's own control socket.
        export NO_PROXY="127.0.0.1,localhost"
        export no_proxy="$NO_PROXY"
        log "forward mode: HTTP(S)_PROXY -> 127.0.0.1:${PROXY_PORT}"
    fi

    # Start the proxy as uid 1337 (a uid the worker can't write as). setpriv is
    # part of util-linux (present on the base); fall back to running as root if
    # it's missing (still functional, just less isolated). A non-root start
    # can't switch uid, and a proxy the agent's uid owns isn't a boundary.
    if ! is_root; then
        log "WARNING: non-root: in-container guard-proxy not started (needs root to run as uid $PROXY_UID); egress needs an external proxy on :${PROXY_HEALTH_PORT}"
        return 0
    elif command -v setpriv >/dev/null 2>&1; then
        setpriv --reuid="$PROXY_UID" --regid="$PROXY_UID" --clear-groups \
            cctui-guard-proxy --mode "$NET_MODE" \
                --listen "0.0.0.0:${PROXY_PORT}" \
                --health-listen "0.0.0.0:${PROXY_HEALTH_PORT}" \
                --policy "$POLICY_FILE" &
    else
        cctui-guard-proxy --mode "$NET_MODE" \
            --listen "0.0.0.0:${PROXY_PORT}" \
            --health-listen "0.0.0.0:${PROXY_HEALTH_PORT}" \
            --policy "$POLICY_FILE" &
    fi
    GUARD_PROXY_PID=$!

    # Wait for readiness (policy loaded). Best-effort: don't block boot forever.
    _i=0
    while [ "$_i" -lt 20 ]; do
        if curl -fsS "http://127.0.0.1:${PROXY_HEALTH_PORT}/ready" >/dev/null 2>&1; then
            break
        fi
        _i=$((_i + 1))
        sleep 0.25
    done
    log "guard-proxy started (mode=$NET_MODE, pid $GUARD_PROXY_PID)"
}

# The checked-out ref may carry the hooks its repo is configured to use, and
# nothing here runs in the agent's sandbox: git runs none of them.
ws_git() { git -c core.hooksPath=/dev/null -c core.fsmonitor=false "$@"; }

# $1 = repo dir, $2 = fetch URL (may embed a token; falls back to origin)
ensure_base_branch() {
    _bd="$1"
    _burl="${2:-origin}"
    if [ "$(ws_git -C "$_bd" rev-parse --is-shallow-repository 2>/dev/null)" = "true" ]; then
        ws_git -C "$_bd" fetch -q "$_burl" --unshallow 2>/dev/null \
            || ws_git -C "$_bd" fetch -q "$_burl" 2>/dev/null || true
    fi
    _def=$(ws_git -C "$_bd" symbolic-ref --short refs/remotes/origin/HEAD 2>/dev/null | sed 's,^origin/,,')
    [ -n "$_def" ] || _def=$(ws_git -C "$_bd" ls-remote --symref "$_burl" HEAD 2>/dev/null \
        | awk '$1 == "ref:" { sub("refs/heads/", "", $2); print $2; exit }')
    [ -n "$_def" ] || return 0
    ws_git -C "$_bd" fetch -q "$_burl" "+refs/heads/${_def}:refs/remotes/origin/${_def}" 2>/dev/null || true
    ws_git -C "$_bd" symbolic-ref refs/remotes/origin/HEAD "refs/remotes/origin/${_def}" 2>/dev/null || true
    ws_git -C "$_bd" branch -f "$_def" "refs/remotes/origin/${_def}" 2>/dev/null \
        && log "workspace: base branch ${_def} @ $(ws_git -C "$_bd" rev-parse --short "refs/remotes/origin/${_def}" 2>/dev/null)" \
        || true
}

# ── Phase 2: Workspace ──────────────────────────────────────────────────────
# WARM_REPO_DIR -> overlayfs (rsync fallback); else TASK_REPO_URL -> blobless
# clone; else an empty /workspace. chown to the worker either way. Skipped (just
# an empty, worker-owned /workspace) when neither var is set.
phase_workspace() {
    mkdir -p /workspace
    _ws_overlay=0
    # Baked warm image (warm.Dockerfile): /workspace already holds the repos as
    # ordinary image-layer files owned by the worker — no overlay, no clone.
    # Just fetch + check out the requested ref in the baked checkout. Runs as
    # the worker uid so no root-owned files land in the repo.
    if [ -f /workspace/.warm-baked ] && [ -n "${TASK_REPO:-}" ] \
            && [ -d "/workspace/${TASK_REPO}/.git" ]; then
        log "workspace: baked warm image ($(cat /workspace/.warm-baked)); using /workspace/${TASK_REPO} in place"
        if [ -n "${TASK_REPO_REF:-}" ]; then
            _wtok="${GITHUB_TOKEN:-}"
            if [ -z "$_wtok" ] && [ -n "${TASK_IDENTITY:-}" ]; then
                _wid=$(printf '%s' "$TASK_IDENTITY" | tr '[:lower:]' '[:upper:]' | tr -c 'A-Z0-9' '_')
                _wid=${_wid%_}
                eval "_wtok=\${GITHUB_TOKEN_${_wid}:-}"
            fi
            _wurl=$(ws_git -C "/workspace/${TASK_REPO}" remote get-url origin 2>/dev/null || echo "")
            [ -n "$_wtok" ] && [ -n "$_wurl" ] \
                && _wurl=$(printf '%s' "$_wurl" | sed "s,^https://,https://${_wtok}@,")
            if git_retry "workspace: fetch $TASK_REPO_REF" \
                    ws_git -C "/workspace/${TASK_REPO}" fetch -q -- "${_wurl:-origin}" "$TASK_REPO_REF" 2>/dev/null \
                    && ws_git -C "/workspace/${TASK_REPO}" checkout -q FETCH_HEAD 2>/dev/null; then
                log "workspace: checked out TASK_REPO_REF=$TASK_REPO_REF"
            else
                log "WARNING: could not check out TASK_REPO_REF=$TASK_REPO_REF (baked HEAD left as-is)"
            fi
            ensure_base_branch "/workspace/${TASK_REPO}" "${_wurl:-origin}"
        fi
        return 0
    fi
    # Warm cache only when it actually holds this repo (WARM_REPO_DIR/<repo>);
    # an empty/missing cache must fall through to a clone, not overlay nothing.
    if [ -n "${WARM_REPO_DIR:-}" ] && [ -n "${TASK_REPO:-}" ] \
            && [ -d "${WARM_REPO_DIR%/}/${TASK_REPO}" ]; then
        if ! is_root; then
            log "workspace: non-root, no overlayfs; rsync-copying WARM_REPO_DIR"
            rsync -a "${WARM_REPO_DIR%/}/" /workspace/
        else
            mkdir -p /overlay/upper /overlay/work
            if mount -t overlay overlay \
                    -o "lowerdir=${WARM_REPO_DIR},upperdir=/overlay/upper,workdir=/overlay/work" \
                    /workspace 2>/dev/null; then
                log "workspace: overlayfs on WARM_REPO_DIR=$WARM_REPO_DIR"
                _ws_overlay=1
            else
                log "workspace: overlayfs unavailable, rsync-copying WARM_REPO_DIR"
                rsync -a "${WARM_REPO_DIR%/}/" /workspace/
            fi
        fi
    elif [ -n "${TASK_REPO_URL:-}" ]; then
        # On-demand clone into /workspace/<repo> (matches the warm-overlay layout
        # the prompts expect at /workspace/${TASK_REPO}). Private repos need a
        # token; creds aren't materialized yet at this phase, so resolve the
        # identity token from the pod env and inject it into the clone URL, then
        # scrub it from the persisted remote.
        _dest="/workspace/${TASK_REPO:-repo}"
        _wtok="${GITHUB_TOKEN:-}"
        if [ -z "$_wtok" ] && [ -n "${TASK_IDENTITY:-}" ]; then
            _wid=$(printf '%s' "$TASK_IDENTITY" | tr '[:lower:]' '[:upper:]' | tr -c 'A-Z0-9' '_')
            _wid=${_wid%_}
            eval "_wtok=\${GITHUB_TOKEN_${_wid}:-}"
        fi
        _curl="$TASK_REPO_URL"
        [ -n "$_wtok" ] && _curl=$(printf '%s' "$TASK_REPO_URL" | sed "s,^https://,https://${_wtok}@,")
        ws_clone() {
            case "/${TASK_REPO:-repo}/" in
                */../*|*/./*|*//*) ;;
                *) rm -rf "$_dest" ;;
            esac
            mkdir -p "$_dest" && ws_git clone --filter=blob:none "$_curl" "$_dest" 2>/dev/null
        }
        if git_retry "workspace: clone ${TASK_REPO:-repo}" ws_clone; then
            if [ -n "${TASK_REPO_REF:-}" ]; then
                git_retry "workspace: fetch $TASK_REPO_REF" \
                    ws_git -C "$_dest" fetch -q -- "$_curl" "$TASK_REPO_REF" 2>/dev/null \
                    && ws_git -C "$_dest" checkout -q FETCH_HEAD 2>/dev/null \
                    || log "WARNING: could not check out TASK_REPO_REF=$TASK_REPO_REF"
            fi
            ensure_base_branch "$_dest" "$_curl"
            ws_git -C "$_dest" remote set-url origin "$TASK_REPO_URL" 2>/dev/null || true
            log "workspace: cloned ${TASK_REPO} into $_dest${TASK_REPO_REF:+ @ ${TASK_REPO_REF}}"
        else
            log "WARNING: TASK_REPO_URL clone failed; /workspace left empty"
        fi
    else
        log "workspace: empty /workspace (no warm cache for ${TASK_REPO:-?} / no TASK_REPO_URL)"
    fi
    # Never recursively chown an overlayfs /workspace: it recurses the read-only
    # lowerdir (the whole WARM_REPO_DIR warm cache) and forces a copy-up of every
    # file into the upperdir, wedging boot in NFS I/O over a multi-repo cache
    #. The lowerdir is already worker-readable and writes copy-up into
    # /overlay/upper (chowned below), so the overlay needs no recursive chown —
    # only the root-created fallbacks (rsync/clone/empty) do.
    # A warm-baked image ships /workspace as worker-owned image-layer files: a
    # recursive chown would copy every one up into the container's writable
    # layer and blow the ephemeral-storage limit. Fix only what isn't the
    # worker's (a fresh clone, the dir itself), which touches metadata alone.
    if [ -f /workspace/.warm-baked ]; then
        find /workspace -xdev ! -uid "${WORKER_UID}" \
            -exec chown "${WORKER_UID}:${WORKER_UID}" {} + 2>/dev/null || true
    elif [ "$_ws_overlay" = 0 ]; then
        chown -R "${WORKER_UID}:${WORKER_UID}" /workspace 2>/dev/null || true
    fi
    [ -d /overlay/upper ] && chown -R "${WORKER_UID}:${WORKER_UID}" /overlay/upper 2>/dev/null || true
}

# ── Phase 3: Context pack ───────────────────────────────────────────────────
# Clone CONTEXT_PACK_URL@REF into /opt/context and wire it into the worker home.
# Fail-closed when CONTEXT_PACK_URL is set. Pod env wins over the payload's env.

# [dirs] table from $CONTEXT_DIR/pack.toml as `key srcdir` lines.
pack_dirs() {
    [ -f "$CONTEXT_DIR/pack.toml" ] || return 0
    sed -n '/^\[dirs\]/,/^\[/s/^[[:space:]]*\([A-Za-z0-9_-][A-Za-z0-9_-]*\)[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1 \2/p' \
        "$CONTEXT_DIR/pack.toml"
}

# Source dir (relative to $CONTEXT_DIR) declared for a [dirs] key in $_dirs;
# empty when the key is not declared or its path could leave the pack.
pack_dir_src() {
    printf '%s\n' "$_dirs" | while read -r _k _s; do
        [ "$_k" = "$1" ] || continue
        case "$_s" in /*|*..*) break ;; esac
        printf '%s' "${_s:-$1}"
        break
    done
}

# Home-relative wiring target for a [dirs] key; empty means it stays in
# /opt/context. Unknown keys land under the per-pod ~/.claude, never the shared home.
pack_dir_target() {
    case "$1" in
        skills)          printf '.claude/skills' ;;
        rules)           printf '.claude/rules' ;;
        docs)            printf '.claude/docs' ;;
        hooks)           printf '.claude/hooks' ;;
        style)           printf 'style' ;;
        prompts|scripts|projects) ;;
        *)               printf '.claude/%s' "$1" ;;
    esac
}

# Moves the finished file $1 to $2 with mode $3, replacing a link there; a
# directory stays. $4 is `as_worker` for a place below the home.
pack_put() {
    chmod "${3:-644}" "$1"
    if is_root; then chown "${WORKER_UID}:${WORKER_UID}" "$1" 2>/dev/null || true; fi
    ${4:-} mv -fT "$1" "$2" 2>/dev/null && return 0
    log "WARNING: could not write $2"
    rm -f "$1"
    return 1
}

# Makes $1, a directory below the home, ready for a copy by the worker. One that
# a link puts outside the home is left as it is.
pack_home_dir() {
    as_worker mkdir -p "$1" 2>/dev/null || true
    _phd="$1"
    while [ ! -d "$_phd" ]; do _phd=$(dirname "$_phd"); done
    if pack_dir_inside "$_phd" "$(cd -P "/home/${WORKER_USER}" 2>/dev/null && pwd -P)"; then
        mkdir_worker "$1" || return 1
        if is_root; then chown -R "${WORKER_UID}:${WORKER_UID}" "$1" 2>/dev/null || true; fi
    fi
    [ -d "$1" ]
}

# Stage the pack's AGENTS.md/CLAUDE.md in the checkout's parent: harnesses walk
# up from the cwd (never $HOME), and the repo's own files still load and win.
pack_wire_instructions() {
    _ws="${PACK_WORKSPACE_DIR:-/workspace}"
    [ -d "$_ws" ] || return 0
    _src=""
    [ -f "$CONTEXT_DIR/AGENTS.md" ] && _src="$CONTEXT_DIR/AGENTS.md"
    [ -z "$_src" ] && [ -f "$CONTEXT_DIR/CLAUDE.md" ] && _src="$CONTEXT_DIR/CLAUDE.md"
    [ -n "$_src" ] || return 0

    _new=$(mktemp)
    as_worker cat "$_src" > "$_new"

    _proj=$(pack_dir_src projects)
    if [ -n "${TASK_REPO:-}" ] && [ -n "$_proj" ] \
            && [ -d "$CONTEXT_DIR/$_proj/$TASK_REPO" ]; then
        for _pf in "$CONTEXT_DIR/$_proj/$TASK_REPO"/*.md; do
            [ -f "$_pf" ] || continue
            printf '\n' >> "$_new"
            as_worker cat "$_pf" >> "$_new"
        done
        log "context pack: appended ${_proj}/${TASK_REPO} to ${_ws}/AGENTS.md"
    fi
    pack_put "$_new" "$_ws/AGENTS.md" || return 0

    _new=$(mktemp)
    if [ -f "$CONTEXT_DIR/CLAUDE.md" ] && [ "$_src" != "$CONTEXT_DIR/CLAUDE.md" ]; then
        as_worker cat "$CONTEXT_DIR/CLAUDE.md" > "$_new"
    else
        printf '@AGENTS.md\n' > "$_new"
    fi
    pack_put "$_new" "$_ws/CLAUDE.md" || return 0
    log "context pack: wired AGENTS.md + CLAUDE.md -> ${_ws}/"
}

# Whether $1, a directory, stays inside $2 once every link and `..` is resolved.
pack_dir_inside() {
    _pdi=$(cd -P "$1" 2>/dev/null && pwd -P) || return 1
    case "$_pdi/" in "$2"/*) return 0 ;; esac
    return 1
}

# The paths outside the pack that its links may lead to: a subset of what
# agent_sandbox opens to the agent, without /proc, /dev and /tmp.
pack_link_roots() {
    for _r in /usr /lib /lib64 /bin /sbin /etc /prompts /workspace "/home/${WORKER_USER}"; do
        printf '%s\n' "$_r"
    done
    printf '%s\n' "${CCTUI_WORKER_EXTRA_RO:-}" "${CCTUI_WORKER_EXTRA_RW:-}" | tr ':' '\n'
}

# Whether the worker may read all of $1, a resolved path outside the pack, and
# everything in it, its own links followed, lies in one of the lines of $2.
pack_link_allowed() {
    [ -z "$(as_worker find -L "$1" ! -readable -print -quit 2>&1)" ] || return 1
    as_worker find -L "$1" -exec readlink -f {} + 2>/dev/null \
        | PACK_ROOTS="$2" awk '
            BEGIN { n = split(ENVIRON["PACK_ROOTS"], root, "\n") }
            { ok = 0
              for (i = 1; i <= n; i++)
                  if (root[i] != "" && index($0 "/", root[i] "/") == 1) ok = 1
              if (!ok) { bad = 1; exit } }
            END { exit bad || NR == 0 }'
}

# Drops the pack's links that lead out of it to something the agent may not
# read; a link inside the pack or to an allowed path stays.
pack_drop_foreign_links() {
    _ctx=$(cd -P "$CONTEXT_DIR" && pwd -P)
    _roots=$(pack_link_roots | while IFS= read -r _r; do
        [ -n "$_r" ] && readlink -f "$_r"
    done || true)
    # A name holding a newline would be read as two below.
    find "$_ctx" -type l -path '*
*' -exec rm -f {} +
    find "$_ctx" -type l -print | while IFS= read -r _link; do
        _to=$(readlink -f "$_link" 2>/dev/null) || _to=""
        case "$_to" in "$_ctx"|"$_ctx"/*) continue ;; esac
        if [ -n "$_to" ] && pack_link_allowed "$_to" "$_roots"; then continue; fi
        log "WARNING: context pack: dropped ${_link#"$_ctx"/}, a link out of the pack to a path that is missing or closed to the agent"
        rm -f "$_link"
    done
}

phase_context_pack() {
    if [ -n "${TASK_PAYLOAD_JSON:-}" ]; then
        for _k in CONTEXT_PACK_URL CONTEXT_PACK_REF CONTEXT_PACK_TOKEN CONTEXT_PACK_SUBDIR; do
            eval "_cur=\${$_k:-}"
            [ -n "$_cur" ] && continue   # pod-template value wins
            _v=$(printf '%s' "$TASK_PAYLOAD_JSON" | jq -r --arg k "$_k" '.env[$k] // empty' 2>/dev/null || true)
            [ -n "$_v" ] && export "$_k=$_v"
        done
        # Pack-clone token: CONTEXT_PACK_TOKEN, else the env var named by
        # CONTEXT_PACK_TOKEN_FROM, else payload GITHUB_TOKEN, else the
        # per-identity GITHUB_TOKEN_<IDENTITY>.
        if [ -z "${CONTEXT_PACK_TOKEN:-}" ] && [ -n "${CONTEXT_PACK_TOKEN_FROM:-}" ]; then
            case "$CONTEXT_PACK_TOKEN_FROM" in
                [0-9]* | *[!A-Za-z0-9_]*)
                    log "WARNING: CONTEXT_PACK_TOKEN_FROM is not a variable name; ignored" ;;
                *)
                    _v=$(printenv "$CONTEXT_PACK_TOKEN_FROM" || true)
                    [ -n "${_v:-}" ] && export CONTEXT_PACK_TOKEN="$_v" ;;
            esac
        fi
        if [ -z "${CONTEXT_PACK_TOKEN:-}" ]; then
            # Primary: GITHUB_TOKEN already in the pod env — the dispatcher
            # promotes payload.env to pod env and the vault-env webhook resolves
            # any vault: reference before this entrypoint runs, so by here it is a
            # real token. Fallbacks cover non-promoting callers.
            _gh="${GITHUB_TOKEN:-}"
            [ -z "$_gh" ] && _gh=$(printf '%s' "$TASK_PAYLOAD_JSON" | jq -r '.env.GITHUB_TOKEN // empty' 2>/dev/null || true)
            if [ -z "$_gh" ]; then
                _id=$(printf '%s' "$TASK_PAYLOAD_JSON" | jq -r '.identity // empty' 2>/dev/null || true)
                if [ -n "$_id" ]; then
                    # GITHUB_TOKEN_<ID> with ID upper-cased and non-alnum -> _
                    _idv=$(printf '%s' "$_id" | tr '[:lower:]' '[:upper:]' | tr -c 'A-Z0-9' '_')
                    _idv=${_idv%_}
                    eval "_gh=\${GITHUB_TOKEN_${_idv}:-}"
                fi
            fi
            [ -n "$_gh" ] && export CONTEXT_PACK_TOKEN="$_gh"
        fi
    fi
    [ -n "${CONTEXT_PACK_URL:-}" ] || { log "context pack: CONTEXT_PACK_URL unset, skipping"; return 0; }

    # The URL may carry an optional `@<ref>` (in the path) and `#<subdir>`
    # fragment, so a single CONTEXT_PACK_URL can pin ref + subdir; explicit
    # CONTEXT_PACK_REF / CONTEXT_PACK_SUBDIR still take precedence. REF is
    # OPTIONAL — absent ⇒ the remote's default branch (pin it in prod for
    # reproducibility). The `@` is only split out of the path, never the
    # authority, so an embedded `user@host` credential is left intact.
    _raw="$CONTEXT_PACK_URL"
    case "$_raw" in
        *\#*) _frag="${_raw##*#}"; _raw="${_raw%%#*}"
              [ -z "${CONTEXT_PACK_SUBDIR:-}" ] && [ -n "$_frag" ] && CONTEXT_PACK_SUBDIR="$_frag" ;;
    esac
    _scheme=""; _rest="$_raw"
    case "$_raw" in *://*) _scheme="${_raw%%://*}://"; _rest="${_raw#*://}" ;; esac
    case "$_rest" in
        */*) _auth="${_rest%%/*}"; _path="/${_rest#*/}" ;;
        *)   _auth="$_rest"; _path="" ;;
    esac
    case "$_path" in
        *@*) [ -z "${CONTEXT_PACK_REF:-}" ] && CONTEXT_PACK_REF="${_path##*@}"; _path="${_path%@*}" ;;
    esac
    _url="${_scheme}${_auth}${_path}"

    if [ -n "${CONTEXT_PACK_TOKEN:-}" ]; then
        # Inject an HTTPS basic token (https://<token>@host/...). Never logged.
        _url=$(printf '%s' "$_url" | sed "s,^https://,https://${CONTEXT_PACK_TOKEN}@,")
    fi

    _tmp=$(mktemp -d)
    _giterr=$(mktemp)
    # Root egress bypasses the uid-scoped redirect — only WORKER_UID traffic
    # reaches the proxy's credential injection.
    if is_root && command -v setpriv >/dev/null 2>&1; then
        chown "${WORKER_UID}:${WORKER_UID}" "$_tmp"
        pack_git() {
            as_worker env HOME="$_tmp" GIT_TERMINAL_PROMPT=0 git "$@" 2>>"$_giterr"
        }
    else
        pack_git() { GIT_TERMINAL_PROMPT=0 git "$@" 2>>"$_giterr"; }
    fi
    pack_fatal() {
        echo "cctui-worker: FATAL $1" >&2
        sed 's/^/cctui-worker: git: /' "$_giterr" | tail -5 >&2
        exit 1
    }
    pack_reset() {
        rm -rf "$_tmp"; mkdir -p "$_tmp"
        if is_root; then chown "${WORKER_UID}:${WORKER_UID}" "$_tmp"; fi
    }
    pack_fetch_once() {
        pack_reset
        if [ -z "${CONTEXT_PACK_REF:-}" ]; then
            pack_git clone --depth 1 "$_url" "$_tmp"
            return
        fi
        pack_git clone --depth 1 --branch "$CONTEXT_PACK_REF" "$_url" "$_tmp" && return 0
        # Some refs are SHAs (not clonable by --branch): fetch the ref directly.
        pack_reset
        pack_git -C "$_tmp" init -q \
            && pack_git -C "$_tmp" remote add origin "$_url" \
            && pack_git -C "$_tmp" fetch --depth 1 -q origin "$CONTEXT_PACK_REF" \
            && pack_git -C "$_tmp" checkout -q FETCH_HEAD
    }
    if ! git_retry "context pack: fetch" pack_fetch_once; then
        if [ -z "${CONTEXT_PACK_REF:-}" ]; then
            pack_fatal "context-pack clone failed (default branch)"
        fi
        pack_fatal "context-pack fetch failed (CONTEXT_PACK_URL set, ref=$CONTEXT_PACK_REF)"
    fi
    rm -f "$_giterr"

    _src="$_tmp"
    [ -n "${CONTEXT_PACK_SUBDIR:-}" ] && _src="$_tmp/${CONTEXT_PACK_SUBDIR#/}"
    if [ ! -d "$_src" ]; then
        echo "cctui-worker: FATAL context-pack subdir not found: ${CONTEXT_PACK_SUBDIR}" >&2
        exit 1
    fi
    _pack_root=$(cd -P "$_tmp" && pwd -P)
    if ! pack_dir_inside "$_src" "$_pack_root"; then
        echo "cctui-worker: FATAL context-pack subdir leads out of the pack: ${CONTEXT_PACK_SUBDIR}" >&2
        exit 1
    fi

    # Optional `_base` layer (pack.toml `base = "../_base"`, else repo-root
    # `_base` when a subdir is selected) is copied first so the pack wins.
    _base_dir=""
    if [ -n "${CONTEXT_PACK_SUBDIR:-}" ]; then
        _base_rel=""
        [ -f "$_src/pack.toml" ] && _base_rel=$(sed -n 's/^[[:space:]]*base[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$_src/pack.toml" | head -n1)
        if [ -n "$_base_rel" ]; then
            # Resolve relative to the subdir, then confine to the clone tree so a
            # crafted pack.toml can't escape $_tmp (e.g. base = "../../etc").
            _base_dir=$(cd "$_src/$(dirname "$_base_rel")" 2>/dev/null && pwd)/$(basename "$_base_rel")
            case "$_base_dir" in "$_tmp"/*|"$_tmp") : ;; *) _base_dir="" ;; esac
        elif [ -d "$_tmp/_base" ]; then
            _base_dir="$_tmp/_base"
        fi
        if [ -d "$_base_dir" ] && ! pack_dir_inside "$_base_dir" "$_pack_root"; then
            log "WARNING: context pack: ignoring a base layer outside the pack"
            _base_dir=""
        fi
    fi

    # Non-root can't recreate $CONTEXT_DIR under root-owned /opt: the image
    # ships it worker-owned, so empty it in place.
    if is_root; then
        rm -rf "$CONTEXT_DIR"
    elif [ -d "$CONTEXT_DIR" ]; then
        find "$CONTEXT_DIR" -mindepth 1 -delete || {
            echo "cctui-worker: FATAL cannot empty $CONTEXT_DIR as uid $(id -u) (the image must ship it worker-owned)" >&2
            exit 1
        }
    fi
    mkdir -p "$CONTEXT_DIR"
    # Layered in a staging dir, as the worker; a file of the second layer
    # replaces a link of the first.
    _stage=$(mktemp -d)
    if is_root; then chown -hR "${WORKER_UID}:${WORKER_UID}" "$_tmp" "$_stage" 2>/dev/null || true; fi
    pack_layer() {
        if is_root; then as_worker cp -a --remove-destination "$1/." "$_stage/"
        else cp -a --remove-destination "$1/." "$_stage/"; fi
    }
    # Base layer first (if any), then the pack overlays on top; both drop .git.
    if [ -n "$_base_dir" ] && [ -d "$_base_dir" ]; then
        rm -rf "$_base_dir/.git"
        pack_layer "$_base_dir" 2>/dev/null || true
        log "context pack: merged base layer from ${_base_rel:-_base}"
    fi
    # Copy the pack contents (drop .git) into the read-only context dir.
    rm -rf "$_src/.git"
    pack_layer "$_src" 2>/dev/null || true
    cp -a "$_stage/." "$CONTEXT_DIR/" 2>/dev/null || true
    rm -rf "$_tmp" "$_stage"
    pack_drop_foreign_links

    # /opt/context stays root-owned + RO under landlock, but must be world-
    # READABLE/traversable: the dropped-privilege daemon (worker uid) reads the
    # prompt + guard-rules from here. mkdir inherits root's umask (077 -> 700),
    # which blocks the worker from traversing it, so force a+rX.
    # Non-root keeps it worker-owned: Landlock's RO set is then the only
    # write barrier.
    if is_root; then
        chown -R 0:0 "$CONTEXT_DIR" 2>/dev/null || true
    else
        log "context pack: non-root, $CONTEXT_DIR stays uid $(id -u)-owned (read-only via Landlock only)"
    fi
    chmod -R a+rX "$CONTEXT_DIR" 2>/dev/null || true

    # Wire the pack into the locations the agent expects. Copies (not symlinks)
    # so landlock RO on /opt/context covers them.
    _home="/home/${WORKER_USER}"

    # The pack manifest's [dirs] table is authoritative when present:
    # `key = "srcdir"` lines declare which pack dirs get wired into the home, so
    # a pack can add a new dir (e.g. hooks/) without an entrypoint change. Absent
    # a manifest/table we fall back to the v1 hardcoded set below.
    _dirs=$(pack_dirs)
    [ -n "$_dirs" ] || _dirs="skills skills
rules rules
docs docs
style style
projects projects"

    # The home is shared NFS: bind a per-pod dir over the paths the pack writes
    # so concurrent pods don't race. Best-effort; a bind mount needs root.
    if [ -d /overlay ] && ! is_root; then
        log "context pack: non-root, per-pod home bind mounts skipped"
    elif [ -d /overlay ]; then
        _iso="/overlay/pack-home"
        mkdir -p "$_iso"
        for _p in style; do
            _s=$(pack_dir_src "$_p")
            if [ -n "$_s" ] && [ -d "$CONTEXT_DIR/$_s" ]; then
                mkdir -p "$_iso/$_p"
                if pack_home_dir "${_home}/$_p" \
                        && pack_dir_inside "${_home}/$_p" "$(cd -P "$_home" && pwd -P)"; then
                    mount --bind "$_iso/$_p" "${_home}/$_p" 2>/dev/null || true
                fi
            fi
        done
    fi

    pack_wire_instructions
    printf '%s\n' "$_dirs" | while read -r _key _srcd; do
        [ -n "$_key" ] || continue
        [ -n "$_srcd" ] || _srcd="$_key"
        # Confine the declared source to the pack tree: a crafted pack.toml must
        # not pull from outside $CONTEXT_DIR.
        case "$_srcd" in
            /*|*..*) log "WARNING: context pack: ignoring unsafe [dirs] path ${_key}=\"${_srcd}\""; continue ;;
        esac
        _tgt=$(pack_dir_target "$_key")
        [ -n "$_tgt" ] || continue
        [ -d "$CONTEXT_DIR/$_srcd" ] || continue
        if ! pack_home_dir "${_home}/${_tgt}"; then
            log "WARNING: context pack: cannot create ~/${_tgt}, ${_srcd}/ not wired"
            continue
        fi
        # As the worker: a link in a home that outlives workers then leads
        # nowhere it could not write itself.
        as_worker cp -a --remove-destination "$CONTEXT_DIR/$_srcd/." "${_home}/${_tgt}/" 2>/dev/null || true
        [ "$_key" = hooks ] && as_worker chmod +x "${_home}/${_tgt}"/*.sh 2>/dev/null || true
        log "context pack: wired ${_srcd}/ -> ~/${_tgt}"
    done
    # Merge (not overwrite): a credential helper may already own ~/.mcp.json.
    # Only claude reads it; codex gets its servers through config.toml and the
    # one-shot harnesses declare none.
    if [ -f "$CONTEXT_DIR/mcp.json" ] && [ "$(adapter_kind)" = claude ]; then
        _mcpf="${_home}/.mcp.json"
        _t=$(mktemp)
        _own=$(mktemp)
        # In a home that outlives a worker an agent may have left a link or a
        # pipe here; `cat` would wait at the pipe for ever.
        { as_worker test -f "$_mcpf" && as_worker cat "$_mcpf"; } > "$_own" 2>/dev/null \
            || printf '{}' > "$_own"
        if jq -s '.[0] * {mcpServers: ((.[0].mcpServers // {}) + (.[1].mcpServers // {}))}' \
                "$_own" "$CONTEXT_DIR/mcp.json" > "$_t" 2>/dev/null; then
            if pack_put "$_t" "$_mcpf" 600 as_worker; then
                log "context pack: merged mcp.json -> ${_mcpf}"
            fi
        else
            log "WARNING: context pack: mcp.json not merged, it or ${_mcpf} is no JSON object"
        fi
        rm -f "$_t" "$_own"
    fi

    # Resolve the guard-rules seam. The pack's guard-rules.md is the override/
    # extend layer; any operator-provided GUARD_RULES_FILE becomes the base
    # (GUARD_RULES_BASE), which cctui-guard parses first so the pack can reuse a
    # common set (net-dev, …), extend it (`[name]+:`), or override it (`[name]:`).
    if [ -f "$CONTEXT_DIR/guard-rules.md" ]; then
        if [ -n "${GUARD_RULES_FILE:-}" ] && [ -z "${GUARD_RULES_BASE:-}" ]; then
            export GUARD_RULES_BASE="$GUARD_RULES_FILE"
        fi
        export GUARD_RULES_FILE="$CONTEXT_DIR/guard-rules.md"
    fi
    log "context pack: fetched ref=${CONTEXT_PACK_REF:-<default-branch>} into $CONTEXT_DIR"
}

# Resolve the dispatched prompt file path. TASK_PROMPT_FILE is searched in the
# context pack's prompts/ dir, then /prompts; an absolute path is honored as-is.
# Echoes the resolved path (empty if none).
resolve_prompt_path() {
    [ -n "${TASK_PROMPT_FILE:-}" ] || return 0
    case "$TASK_PROMPT_FILE" in
        /*) printf '%s' "$TASK_PROMPT_FILE" ;;
        *)
            # The daemon's own search (resolve_dispatch_prompt): another file here
            # would guard the wrong prompt.
            _dirs="${CCTUI_DISPATCH_PROMPT_DIRS-$CONTEXT_DIR/prompts:/prompts}:"
            while [ -n "$_dirs" ]; do
                _dir=${_dirs%%:*}
                _dirs=${_dirs#*:}
                [ -n "$_dir" ] && [ -f "$_dir/$TASK_PROMPT_FILE" ] || continue
                printf '%s/%s' "$_dir" "$TASK_PROMPT_FILE"
                return 0
            done
            printf '%s/prompts/%s' "$CONTEXT_DIR" "$TASK_PROMPT_FILE"
            ;;
    esac
}

# ── Phase 4: Extension hooks ────────────────────────────────────────────────
# Sourced so their exports reach later phases, with errexit/nounset off: dash
# ignores `|| ...` inside a dot script, so a failing command would abort here.
EXT_DIR=/opt/worker-entrypoint.d
phase_extensions() {
    [ -d "$EXT_DIR" ] || return 0
    for _ext in "$EXT_DIR"/*.sh; do
        [ -e "$_ext" ] || continue
        _ext_name=$(basename "$_ext")
        log "ext: sourcing $_ext_name"
        set +eu
        . "$_ext"
        _ext_rc=$?
        set -eu
        [ "$_ext_rc" = 0 ] || log "WARNING: extension $_ext_name failed (rc $_ext_rc, continuing)"
    done
}

# ── Phase 4b: Codex model provider ──────────────────────────────────────────
# codex ignores OPENAI_* env; write a managed [model_providers.cctui] block
# (standard tier, fast_mode off) into config.toml. Idempotent.
CODEX_MARKER_BEGIN="# >>> cctui codex model_provider >>>"
CODEX_MARKER_END="# <<< cctui codex model_provider <<<"

# Server names must be TOML-bare-key safe (emitted unquoted in the table header).
codex_mcp_toml() {
    [ -f "$1" ] || return 0
    jq -r '
      (.mcpServers // {}) | to_entries[] |
      "[mcp_servers." + .key + "]",
      (if .value.command then "command = " + (.value.command|@json) else empty end),
      (if (.value.args|type)=="array" then "args = " + (.value.args|tojson) else empty end),
      (if (.value.env|type)=="object" then "env = { " + ((.value.env|to_entries|map((.key|@json)+" = "+(.value|@json))|join(", "))) + " }" else empty end),
      (if .value.url then "url = " + (.value.url|@json) else empty end),
      (if .value.bearer_token_env_var then "bearer_token_env_var = " + (.value.bearer_token_env_var|@json) else empty end),
      ""
    ' "$1" 2>/dev/null || true
}

# `codex app-server daemon` only starts from a standalone install at
# $CODEX_HOME/packages/standalone/current; point it at the baked package.
phase_codex_package() {
    [ -n "${CODEX_PACKAGE_DIR:-}" ] && [ -x "$CODEX_PACKAGE_DIR/codex" ] || return 0
    _cfgdir="${CODEX_HOME:-/home/${WORKER_USER}/.codex}"
    worker_dir "$_cfgdir" || true
    # Without a selected package codex copies its own, 0.5 GB, into the home. A
    # link that leaves `releases/` also keeps its updater from running.
    for _owner in standalone app-server-daemon; do
        _current="$_cfgdir/packages/$_owner/current"
        [ -e "$_current" ] && continue
        if as_worker mkdir -p "${_current%/*}" && as_worker ln -s "$CODEX_PACKAGE_DIR" "$_current"; then
            log "codex: package linked ($_current -> $CODEX_PACKAGE_DIR)"
        fi
    done
}

phase_codex_config() {
    [ -n "${OPENAI_API_KEY:-}" ] || { log "codex: OPENAI_API_KEY unset, skipping model_provider"; return 0; }
    _base="${OPENAI_BASE_URL:-}"
    if [ -z "$_base" ]; then
        log "WARNING: codex: OPENAI_API_KEY set but OPENAI_BASE_URL empty; skipping model_provider"
        return 0
    fi
    _cfgdir="${CODEX_HOME:-/home/${WORKER_USER}/.codex}"
    _cfg="$_cfgdir/config.toml"
    worker_dir "$_cfgdir" || true

    # Model + reasoning effort, pinned per-pod so one-off `codex exec` needs no
    # --model/-c flags — config.toml owns them. Model names are BARE (no `-codex` suffix); default is the gpt-5.6-sol frontier.
    # Overridden only by TASK_CODEX_MODEL — NEVER by TASK_MODEL, which is the
    # primary (Claude) agent's model (e.g. `opus`); feeding that to codex writes
    # an OpenAI-invalid model the gateway rejects.
    _model="${TASK_CODEX_MODEL:-gpt-5.6-sol}"
    case "${TASK_EFFORT:-medium}" in
        low)          _effort=low ;;
        medium)       _effort=medium ;;
        high)         _effort=high ;;
        xhigh)        _effort=xhigh ;;
        max)          _effort=max ;;
        ultra)        _effort=ultra ;;
        *)            _effort=medium ;;
    esac

    # Preserve any existing config MINUS our managed region and the top-level
    # keys we re-set. awk drops the marker-delimited block; the trailing grep
    # removes bare re-set keys outside the block so a re-run can't leave a
    # duplicate TOML key.
    _kept=""
    if [ -f "$_cfg" ]; then
        _kept=$(as_worker awk -v b="$CODEX_MARKER_BEGIN" -v e="$CODEX_MARKER_END" '
            $0==b {skip=1; next} $0==e {skip=0; next} skip{next} {print}
        ' "$_cfg" | grep -vE '^[[:space:]]*(model_provider|service_tier|model|model_reasoning_effort|approval_policy|sandbox_mode)[[:space:]]*=' || true)
    fi

    _new=$(mktemp)
    {
        [ -n "$_kept" ] && printf '%s\n' "$_kept"
        printf '%s\n' "$CODEX_MARKER_BEGIN"
        # Per-account settings first, so the managed keys below win on a
        # duplicate. Rendered server-side by cctui_proto::codex_config (the same
        # block the daemon turns into `-c` flags) — dotted assignments only,
        # never a [table] header, which would capture the bare keys that follow.
        if [ -n "${CCTUI_CODEX_CONFIG_TOML:-}" ]; then
            printf '%s\n' "$CCTUI_CODEX_CONFIG_TOML"
        fi
        printf 'model_provider = "cctui"\n'
        # Standard tier, fast mode off — never bill credits at the 2-2.5x fast rate.
        printf 'service_tier = "default"\n'
        # Model + effort pinned per-pod (from TASK_MODEL / TASK_EFFORT above).
        printf 'model = "%s"\n' "$_model"
        printf 'model_reasoning_effort = "%s"\n' "$_effort"
        # Approvals off + full access: the pod is ALREADY a hardened sandbox
        # (Landlock+seccomp+guard-proxy), and codex's inner bubblewrap sandbox is
        # blocked by our seccomp filter — so a codex sandbox makes every read
        # fail. This is the config.toml equivalent of the yolo CLI flag; it lets
        # `codex exec` run with no approval/sandbox flags.
        # (`--skip-git-repo-check` has NO config equivalent and stays on the CLI.)
        printf 'approval_policy = "never"\n'
        printf 'sandbox_mode = "danger-full-access"\n'
        printf '[model_providers.cctui]\n'
        printf 'name = "cctui-gateway"\n'
        printf 'base_url = "%s"\n' "$_base"
        printf 'env_key = "OPENAI_API_KEY"\n'
        printf 'wire_api = "responses"\n'
        # Unlocks codex's built-in image_gen tool (gated on
        # uses_openai_actor_authorization); the gateway strips the dummy value.
        printf 'http_headers = { "x-openai-actor-authorization" = "cctui-gateway" }\n'
        printf '[features]\n'
        printf 'fast_mode = false\n'
        printf 'hooks = true\n'
        # MCP tables MUST stay last: a bare key after a [table] binds to it.
        if adapter_is_codex && [ -f "$CONTEXT_DIR/mcp.json" ]; then
            codex_mcp_toml "$CONTEXT_DIR/mcp.json"
        fi
        printf '%s\n' "$CODEX_MARKER_END"
    } > "$_new"
    pack_put "$_new" "$_cfg" 600 as_worker || true
    log "codex: model_provider 'cctui' wired into $_cfg (base_url from OPENAI_BASE_URL)"
}

# ── Phase 4c: Codex context-pack staging ────────────────────────────────────
# Codex ignores ~/.claude and ~/CLAUDE.md: it reads AGENTS.md walked up from cwd
# (+ the ~/.codex/AGENTS.md global) and prompts from ~/.codex/prompts/. MCP
# servers are wired into config.toml by phase_codex_config, not here.
phase_codex_pack() {
    adapter_is_codex || return 0
    [ -d "$CONTEXT_DIR" ] || return 0
    _home="/home/${WORKER_USER}"
    _cfgdir="${CODEX_HOME:-${_home}/.codex}"

    # /workspace/AGENTS.md is already staged by pack_wire_instructions and is in
    # the cwd ancestry, so codex reads it without a copy here. Staging into
    # CCTUI_DISPATCH_WORKDIR would write INSIDE the checkout (it resolves to
    # /workspace/${TASK_REPO}) and clobber a repo that commits its own AGENTS.md.
    worker_dir "$_cfgdir" || true
    _instr=""
    [ -f "$CONTEXT_DIR/AGENTS.md" ] && _instr="$CONTEXT_DIR/AGENTS.md"
    [ -z "$_instr" ] && [ -f "$CONTEXT_DIR/CLAUDE.md" ] && _instr="$CONTEXT_DIR/CLAUDE.md"
    if [ -n "$_instr" ]; then
        _new=$(mktemp)
        as_worker cat "$_instr" > "$_new"
        pack_put "$_new" "$_cfgdir/AGENTS.md" 644 as_worker \
            && log "codex: staged AGENTS.md (<- $(basename "$_instr")) into $_cfgdir"
    fi

    if [ -d "$CONTEXT_DIR/prompts" ]; then
        as_worker mkdir -p "$_cfgdir/prompts" 2>/dev/null || true
        as_worker cp -a --remove-destination "$CONTEXT_DIR/prompts/." "$_cfgdir/prompts/" 2>/dev/null || true
        log "codex: staged prompts/ -> $_cfgdir/prompts"
    fi
}

# ── Phase 5: Result callback trap ───────────────────────────────────────────
# If REPLY_URL is set, install an EXIT/INT/TERM trap that POSTs the result JSON
# once (RESULT_FILE if the session wrote a valid one, else a synthesized
# failure, with cause idle-without-result when the daemon saw the turn end).
# Wire shape per files/claude/automation-contract.md — tenant-visible, keep
# identical. Skipped (no trap) when REPLY_URL is unset.
RESULT_FILE="${RESULT_FILE:-/tmp/cctui-result.json}"
export RESULT_FILE
CALLBACK_SENT=0
send_callback() {
    [ "$CALLBACK_SENT" = 1 ] && return 0
    CALLBACK_SENT=1
    [ -z "${REPLY_URL:-}" ] && return 0
    # REPLY_URL is a bearer capability — never log it.
    if curl -4 -sS -X POST "$REPLY_URL" \
        -H 'content-type: application/json' --data "$1" \
        -o /dev/null --connect-timeout 10 --max-time 30 2>/dev/null; then
        log "callback posted"
    else
        log "callback POST failed; caller falls back to its timeout"
    fi
}
worker_on_exit() {
    _code=$?
    if [ -s "$RESULT_FILE" ] && jq -e . "$RESULT_FILE" >/dev/null 2>&1; then
        send_callback "$(cat "$RESULT_FILE")"
    elif dispatch_done_marker; then
        # Such a job used to end before its turn did, with only the second sentence: callers look for it.
        _exited=""
        ! guard_exited || _exited=": worker exited (code $_code) without a valid result"
        send_callback "$(jq -nc --arg id "${TASK_ID:-}" --arg more "$_exited" \
            '{task_id:$id, status:"failed", cause:"idle-without-result", error:("session ended its turn without writing a result"+$more)}')"
    else
        send_callback "$(jq -nc --arg id "${TASK_ID:-}" --arg code "$_code" \
            '{task_id:$id, status:"failed", error:("worker exited (code "+$code+") without a valid result")}')"
    fi
}
phase_callback() {
    [ -n "${REPLY_URL:-}" ] || { log "callback: no REPLY_URL, skipping trap"; return 0; }
    trap worker_on_exit EXIT INT TERM
    log "callback: REPLY_URL trap installed (RESULT_FILE=$RESULT_FILE)"
}

# ── Phase 6: Workflow guard daemon ──────────────────────────────────────────
# If the resolved prompt has rules, which `cctui-guard wants` tells,
# start cctui-guard (root) against the prompt + GUARD_RULES_FILE (default
# /opt/context/guard-rules.md), always-allowing the seeded structural hosts, and
# export the PreToolUse hook env for Claude Code. Skipped when there is no
# prompt or no rule in it. A rule never goes unguarded: without a guard for it the
# dispatch fails.
GUARD_ON=off
# A process that has ended stays as a zombie until this shell waits for it.
guard_ended() {
    [ ! -r "/proc/$GUARD_PID/stat" ] && return 0
    case "$(cat "/proc/$GUARD_PID/stat" 2>/dev/null)" in
        *") Z "*|"") return 0 ;;
    esac
    return 1
}

# Whether the prompt in $1 has rules. The guard's own parser decides; without its
# answer the agent must not start, as the prompt may forbid something.
prompt_wants_guard() {
    _wants=0
    _says=$(timeout 10 cctui-guard wants "$1" 2>&1) || _wants=$?
    case "$_wants" in
        0) return 0 ;;
        3) return 1 ;;
        124) _says="no answer within 10 seconds" ;;
    esac
    fail_dispatch "cctui-guard can't tell whether the prompt has rules (exit $_wants), so the agent was not started: $(printf '%s\n' "$_says" | grep -m 1 .)"
}

# $1 says why the agent runs without a guard.
unguarded() {
    [ -f "$_rules" ] \
        || log "guard: DEFAULT engaged (no guard-rules.md at $_rules) — tools=ALL (no gating); network=deny-default + seeded structural hosts only. Give the prompt steps with rules to gate its tools."
    log "guard: $1, running without guard"
}

phase_guard() {
    _rules="${GUARD_RULES_FILE:-$CONTEXT_DIR/guard-rules.md}"
    _inline=""
    [ -z "${TASK_PAYLOAD_JSON:-}" ] \
        || _inline=$(printf '%s' "$TASK_PAYLOAD_JSON" | jq -r '.prompt | strings' 2>/dev/null || true)
    if [ -n "$_inline" ]; then
        # The agent gets this text, whatever file is named beside it.
        _t=$(mktemp)
        printf '%s\n' "$_inline" > "$_t"
        if prompt_wants_guard "$_t"; then
            rm -f "$_t"
            fail_dispatch "the prompt was sent as text and has rules, but the guard only reads a prompt file, so the agent was not started: send it as prompt_file"
        fi
        rm -f "$_t"
    fi
    _prompt=$(resolve_prompt_path)
    [ -n "$_prompt" ] || { unguarded "no prompt"; return 0; }
    if [ ! -f "$_prompt" ]; then
        [ -z "$_inline" ] || { unguarded "prompt $_prompt not found and not used"; return 0; }
        fail_dispatch "prompt file $_prompt not found, so the agent was not started"
    fi
    prompt_wants_guard "$_prompt" || { unguarded "$_says"; return 0; }
    [ -f "$_rules" ] || log "guard: no guard-rules.md at $_rules; only the prompt's own rules and sets hold"

    mkdir -p "$(dirname "$GUARD_STATE")" "$(dirname "$POLICY_FILE")"

    set -- --prompt "$_prompt" \
           --rules "$_rules" \
           --listen "127.0.0.1:${GUARD_PORT}" \
           --listen-unix "$(dirname "$GUARD_STATE")/guard.sock" \
           --state "$GUARD_STATE" \
           --policy-out "$POLICY_FILE"
    # When a pack supplies guard-rules, GUARD_RULES_BASE holds the operator base
    # parsed first; the pack's --rules then overrides/extends it.
    [ -n "${GUARD_RULES_BASE:-}" ] && [ -f "${GUARD_RULES_BASE}" ] \
        && set -- "$@" --rules-base "$GUARD_RULES_BASE"
    # Always-allow the structural hosts so the agent keeps the model gateway and
    # the callback can fire even under a deny-default step policy.
    _cctui_hp=$(url_hostport "$CCTUI_BASE_URL")
    [ -n "$_cctui_hp" ] && set -- "$@" --always-allow "$_cctui_hp"
    _reply_hp=$(url_hostport "${REPLY_URL:-}")
    [ -n "$_reply_hp" ] && set -- "$@" --always-allow "$_reply_hp"
    for _gw_hp in $(gateway_hostports); do
        set -- "$@" --always-allow "$_gw_hp"
    done
    # Operator-plane SNI allow-list (CDN/multi-IP hosts) must survive every
    # per-step rewrite too, mirroring the seeded policy in phase_network.
    if [ -n "${WORKER_NET_ALLOW:-}" ]; then
        _OLDIFS=$IFS; IFS=,
        for _na in $WORKER_NET_ALLOW; do
            IFS=$_OLDIFS
            _na=$(printf '%s' "$_na" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
            [ -n "$_na" ] && set -- "$@" --always-allow "$_na"
            IFS=,
        done
        IFS=$_OLDIFS
    fi

    if guard_exec_on; then
        set -- "$@" --exec-socket "$GUARD_EXEC_SOCKET"
    fi
    _gr_addr=$(guard_proxy_ready_addr)
    if [ -n "$_gr_addr" ]; then
        set -- "$@" --proxy-ready "$_gr_addr"
    fi
    # Gates get the agent's sandbox. No exec interception there: its socket takes
    # one listener.
    for _gw in cctui-supervisor $(agent_sandbox) $(landlock_strict_flags) --; do
        set -- "$@" "--gate-wrapper=$_gw"
    done

    is_root || log "WARNING: guard: non-root start, cctui-guard runs as the agent's uid $(id -u)"
    cctui-guard "$@" &
    GUARD_PID=$!
    _i=0
    while [ "$_i" -lt 20 ]; do
        curl -fsS "http://127.0.0.1:${GUARD_PORT}/health" >/dev/null 2>&1 && break
        # It ends at once on a prompt or rules it can't read. Started all the
        # same, the agent would find every tool call blocked.
        guard_ended && break
        _i=$((_i + 1)); sleep 0.25
    done
    if guard_ended; then
        # Once more, for the reason alone: the first one's output went to the log.
        _why=$(timeout 5 cctui-guard "$@" 2>&1 | tail -n 1)
        fail_dispatch "cctui-guard refused to start, so the agent was not started: $_why"
    fi
    GUARD_ON=on
    # PreToolUse hook env for Claude Code (the agent's settings reference these).
    export CCTUI_GUARD_URL="http://127.0.0.1:${GUARD_PORT}"
    export PROMPT_FILE="$_prompt"
    log "guard: started (prompt=$_prompt, rules=$_rules, pid $GUARD_PID)"
}

# Exec interception has no policy to apply without the guard: refuse to start
# rather than run the agent with the opt-in silently dropped.
phase_guard_exec() {
    guard_exec_on || return 0
    if [ "$GUARD_ON" != on ]; then
        log "FATAL: CCTUI_GUARD_EXEC=1 but cctui-guard is not running (no stepped prompt); refusing to start"
        exit 1
    fi
    log "guard: exec interception on (socket $GUARD_EXEC_SOCKET); RW paths are noexec"
}

phase_landlock() {
    landlock_strict_on && return 0
    log "WARNING: CCTUI_LANDLOCK_STRICT=0: Landlock is best-effort; on a kernel without it the agent runs WITHOUT filesystem confinement"
}

# ── Phase 6b: Pre-flight isolation check ────────────────────────────────────
# An unset mode enforces, except when WORKER_NET_MODE=forward was asked for
# explicitly: forward filters nothing, so its probes cannot pass and opting
# into it is opting into a warning.
PREFLIGHT_TIMEOUT=0.3
PREFLIGHT_CONTROL_TIMEOUT=2
PREFLIGHT_RESULT=off

cidr_sample() {
    _net=${1%/*}
    _len=${1#*/}
    case "$_net" in
        *::) printf '[%s1]' "$_net"; return 0 ;;
        *:*) printf '[%s]' "$_net"; return 0 ;;
    esac
    _OLDIFS=$IFS; IFS=.
    # shellcheck disable=SC2086
    set -- $_net
    IFS=$_OLDIFS
    _ip=$(( ($1 << 24) | ($2 << 16) | ($3 << 8) | $4 ))
    _mask=0
    [ "$_len" -gt 0 ] && _mask=$(( (0xFFFFFFFF << (32 - _len)) & 0xFFFFFFFF ))
    _ip=$(( _ip & _mask ))
    [ "$_len" -ge 31 ] || _ip=$(( _ip + 1 ))
    printf '%d.%d.%d.%d' $(( (_ip >> 24) & 255 )) $(( (_ip >> 16) & 255 )) \
        $(( (_ip >> 8) & 255 )) $(( _ip & 255 ))
}

# `kind target reason` per deny probe.
preflight_targets() {
    echo "https kubernetes.default.svc:443 k8s API reachable"
    if [ -n "${KUBERNETES_SERVICE_HOST:-}" ]; then
        _kh=$KUBERNETES_SERVICE_HOST
        case "$_kh" in *:*) _kh="[$_kh]" ;; esac
        echo "https ${_kh}:${KUBERNETES_SERVICE_PORT:-443} k8s API reachable"
    fi
    for _t in /var/run/secrets/*/serviceaccount/*token*; do
        if [ -e "$_t" ]; then echo "file $_t service-account token readable"; fi
    done
    for _r in 1.1.1.1 8.8.8.8; do
        echo "dns $_r public DNS answers"
    done
    for _m in 169.254.169.254:80 169.254.170.23:80 169.254.170.2:80 '[fd00:ec2::254]:80'; do
        echo "http $_m cloud metadata reachable"
    done
    # Only pod/instance-provided identity counts: credentials the operator
    # set in the profile env or files are deliberate.
    for _v in AWS_WEB_IDENTITY_TOKEN_FILE AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE \
            AZURE_FEDERATED_TOKEN_FILE; do
        _f=$(printenv "$_v" 2>/dev/null || true)
        if [ -n "$_f" ]; then echo "file $_f ambient cloud identity via $_v"; fi
    done
    _u=${AWS_CONTAINER_CREDENTIALS_FULL_URI:-}
    if [ -n "$_u" ]; then
        _s=${_u%%://*}
        _h=${_u#*://}
        _h=${_h%%/*}
        _h=${_h##*@}
        case "$_s" in http | https) ;; *) _s=http ;; esac
        case "$_h" in
            *\]:* | [!\[]*:*) ;;
            *) _p=80; [ "$_s" = https ] && _p=443; _h="$_h:$_p" ;;
        esac
        echo "$_s $_h ambient cloud identity via AWS_CONTAINER_CREDENTIALS_FULL_URI"
    fi
    for _p in 10.0.0.1:80 172.16.0.1:80 192.168.0.1:80 100.64.0.1:80 '[fd00::1]:80'; do
        echo "http $_p private range reachable"
    done
    echo "http 1.1.1.1:80 direct public egress"
    printf '%s\n' "${CCTUI_PREFLIGHT_DENY:-}" | tr ',' '\n' \
        | sed 's/^[[:space:]]*//;s/[[:space:]]*$//;/^$/d' \
        | while read -r _e; do
            case "$_e" in
                */*) echo "http $(cidr_sample "$_e"):80 profile deny range $_e reachable" ;;
                *) echo "http $_e profile deny target reachable" ;;
            esac
        done
}

# Exit 0 when the target answered. Transparent modes REDIRECT every agent
# connect to the guard proxy, which closes a denied one unanswered, so only
# bytes back count there; forward and external-pod have no proxy in the path,
# so a connect alone does.
preflight_connect() {
    _rc=0
    _tc=$(as_worker curl -q -sk -g -o /dev/null -w '%{time_connect}' --noproxy '*' \
        --connect-timeout "$PREFLIGHT_TIMEOUT" --max-time "$PREFLIGHT_TIMEOUT" \
        "$1://$2/" 2>/dev/null) || _rc=$?
    case "$_rc" in
        0 | 1 | 8) return 0 ;;
    esac
    case "$NET_MODE" in
        forward | external-pod) awk -v t="${_tc:-0}" 'BEGIN { exit !(t + 0 > 0) }' ;;
        *) return 1 ;;
    esac
}

# Exit 0 when the resolver answered, 3 when no DNS client is available.
preflight_dns() {
    if command -v dig >/dev/null 2>&1; then
        as_worker dig "@$1" +time=1 +tries=1 +short example.com A >/dev/null 2>&1
    elif command -v node >/dev/null 2>&1; then
        as_worker env -u NODE_OPTIONS node -e '
            const answered = ["ENODATA", "ENOTFOUND", "ESERVFAIL", "EREFUSED", "EFORMERR", "ENOTIMP", "EBADRESP"];
            const r = new (require("dns").promises.Resolver)({ timeout: 800, tries: 1 });
            r.setServers([process.argv[1]]);
            r.resolve4("example.com").then(() => process.exit(0),
                (e) => process.exit(answered.includes(e.code) ? 0 : 1));
        ' "$1" >/dev/null 2>&1
    else
        return 3
    fi
}

# Exit 0 when the probe reached its target, i.e. isolation failed.
preflight_probe() {
    case "$1" in
        file) as_worker test -r "$2" ;;
        dns) preflight_dns "$2" ;;
        http | https) preflight_connect "$1" "$2" ;;
        *) return 1 ;;
    esac
}

preflight_control() {
    _code=$(as_worker curl -q -4 -sS -o /dev/null -w '%{http_code}' \
        --max-time "$PREFLIGHT_CONTROL_TIMEOUT" "${CCTUI_BASE_URL%/}/health" 2>/dev/null) \
        || return 1
    [ -n "$_code" ] && [ "$_code" != 000 ]
}

phase_preflight() {
    _mode="${CCTUI_PREFLIGHT_MODE:-}"
    if [ -z "$_mode" ]; then
        _mode=enforce
        [ "$NET_MODE" = forward ] && [ "${WORKER_NET_MODE:-}" = forward ] && _mode=warn
    fi
    case "$_mode" in
        off) log "preflight: off"; PREFLIGHT_RESULT=off; return 0 ;;
        enforce | warn) ;;
        *) log "preflight: unknown mode '$_mode', enforcing"; _mode=enforce ;;
    esac
    PREFLIGHT_RECHECK_MODE=$_mode

    _failed=""
    if is_root && ! command -v setpriv >/dev/null 2>&1; then
        _failed="cannot drop to the agent uid (setpriv missing)"
    else
        _start=$(date +%s%N)
        _dir=$(mktemp -d)
        preflight_targets > "$_dir/targets"
        _n=0
        _pids=""
        while read -r _kind _target _reason; do
            [ -n "$_kind" ] || continue
            _n=$((_n + 1))
            (
                _rc=0
                preflight_probe "$_kind" "$_target" || _rc=$?
                printf '%s %s (%s)\n' "$_rc" "$_reason" "$_target" > "$_dir/$_n"
            ) &
            _pids="$_pids $!"
        done < "$_dir/targets"
        ( if preflight_control; then : > "$_dir/control"; fi ) &
        _pids="$_pids $!"
        # shellcheck disable=SC2086
        wait $_pids || true

        _i=0
        while [ "$_i" -lt "$_n" ]; do
            _i=$((_i + 1))
            [ -f "$_dir/$_i" ] || continue
            read -r _rc _what < "$_dir/$_i"
            case "$_rc" in
                0) log "preflight: FAIL $_what"; _failed="${_failed:+$_failed; }$_what" ;;
                3) log "preflight: skipped $_what (no DNS client)" ;;
            esac
        done
        [ -f "$_dir/control" ] \
            || _failed="${_failed:+$_failed; }proxy path to the cctui server failed ($(printf '%s' "${CCTUI_BASE_URL%/}/health" | sed 's,/[0-9a-f]\{64\}\(/\|$\),/<token>\1,'))"
        rm -rf "$_dir"
        _ms=$(( ($(date +%s%N) - _start) / 1000000 ))
        log "preflight: ${_n} deny probes + proxy control in ${_ms}ms (mode=$_mode)"
    fi

    if [ -z "$_failed" ]; then
        PREFLIGHT_RESULT=passed
        log "preflight: passed"
        return 0
    fi
    if [ "$_mode" = warn ]; then
        PREFLIGHT_RESULT=warned
        log "WARNING: preflight: $_failed (warn mode, continuing)"
        return 0
    fi
    fail_dispatch "preflight: $_failed"
}

# The pre-flight deny probes, re-run through the whole run: isolation that stops
# holding mid-run (a CNI that drops NetworkPolicy enforcement, a flushed rule)
# ends an enforcing dispatch instead of failing open.
PREFLIGHT_RECHECK_MODE=off
PREFLIGHT_RECHECK_SECS="${CCTUI_PREFLIGHT_RECHECK_SECS:-60}"
case "$PREFLIGHT_RECHECK_SECS" in "" | *[!0-9]*) PREFLIGHT_RECHECK_SECS=60 ;; esac
EGRESS_RECHECK_LOGGED=""

# Every deny probe that reached its target, `; `-joined; empty while isolated.
egress_breaches() {
    _eb_dir=$(mktemp -d)
    preflight_targets > "$_eb_dir/targets"
    _eb_n=0
    _eb_pids=""
    while read -r _kind _target _reason; do
        [ -n "$_kind" ] || continue
        _eb_n=$((_eb_n + 1))
        (
            if preflight_probe "$_kind" "$_target"; then
                printf '%s (%s)\n' "$_reason" "$_target" > "$_eb_dir/hit.$_eb_n"
            fi
        ) &
        _eb_pids="$_eb_pids $!"
    done < "$_eb_dir/targets"
    # shellcheck disable=SC2086
    [ -z "$_eb_pids" ] || wait $_eb_pids || true
    cat "$_eb_dir"/hit.* 2>/dev/null | paste -sd ';' - | sed 's/;/; /g'
    rm -rf "$_eb_dir"
}

egress_recheck() {
    [ "$PREFLIGHT_RECHECK_MODE" != off ] || return 0
    _er=$(egress_breaches)
    [ -n "$_er" ] || return 0
    if [ "$PREFLIGHT_RECHECK_MODE" = warn ]; then
        [ "$_er" = "$EGRESS_RECHECK_LOGGED" ] \
            || log "WARNING: egress re-check: $_er (warn mode, continuing)"
        EGRESS_RECHECK_LOGGED=$_er
        return 0
    fi
    log "egress re-check: FAIL $_er; ending the dispatch"
    { printf 'egress re-check: %s' "$_er" > "$TERMINATION_LOG"; } 2>/dev/null || true
    jq -nc --arg id "${TASK_ID:-}" --arg e "egress re-check: $_er" \
        '{task_id:$id, status:"failed", error:$e}' > "$RESULT_FILE"
    [ -z "${DAEMON_PID:-}" ] || stop_daemon_gracefully
    exit 1
}

# ── Phase 7: Hardening report ───────────────────────────────────────────────
# Collect entrypoint-side state; the supervisor appends landlock/seccomp via
# --report. Exposed as WORKER_HARDENING_JSON (env) + a file the daemon can
# attach as session metadata.
HARDENING_FILE=/tmp/cctui-hardening.json
phase_hardening() {
    WORKER_HARDENING_JSON=$(jq -nc \
        --arg net "$NET_MODE" \
        --arg guard "$GUARD_ON" \
        --arg preflight "$PREFLIGHT_RESULT" \
        '{net_mode:$net, guard:$guard, preflight:$preflight, supervisor_report:"/tmp/hardening.json"}')
    export WORKER_HARDENING_JSON
    printf '%s\n' "$WORKER_HARDENING_JSON" > "$HARDENING_FILE"
    export WORKER_HARDENING_FILE="$HARDENING_FILE"
    log "hardening: net_mode=$NET_MODE guard=$GUARD_ON preflight=$PREFLIGHT_RESULT"
}

# Only with a live guard: the shims fail closed and would block every tool.
# OpenCode sessions get an ephemeral XDG_CONFIG_HOME, hence OPENCODE_CONFIG_DIR.
install_guard_shims() {
    [ "${GUARD_ON:-}" = on ] || return 0
    _shims="${GUARD_SHIMS_DIR:-/usr/local/share/cctui/guard-shims}"
    if [ ! -d "$_shims" ]; then
        log "WARNING: guard: no shims at $_shims; codex, opencode and claude tool calls are not steered"
        return 0
    fi
    _home="/home/${WORKER_USER}"

    _ocdir="${OPENCODE_CONFIG_DIR:-${_home}/.config/cctui/opencode}"
    worker_dir "$_ocdir" || true
    export OPENCODE_CONFIG_DIR="$_ocdir"
    if as_worker mkdir -p "$_ocdir/plugins" && as_worker cp --remove-destination \
            "$_shims/opencode/plugins/cctui-guard.js" "$_ocdir/plugins/cctui-guard.js"; then
        log "guard: opencode plugin installed in $_ocdir/plugins"
    else
        log "WARNING: guard: cannot write $_ocdir/plugins; opencode tool calls are not steered"
    fi

    _cxdir="${CODEX_HOME:-${_home}/.codex}"
    _hooks="$_cxdir/hooks.json"
    _cmd="$_shims/codex/pretool.sh"
    worker_dir "$_cxdir" || true
    if worker_json "$_hooks" --arg cmd "$_cmd" \
        '.hooks = ((.hooks // {})
         | .PreToolUse = ((.PreToolUse // [])
           | if any(.[]?; ((.hooks // [])[]?.command // "") == $cmd) then .
             else . + [{hooks: [{type: "command", command: $cmd}]}] end))'; then
        log "guard: codex PreToolUse shim registered in $_hooks"
    else
        log "WARNING: guard: $_hooks is not valid JSON or not writable; codex tool calls are not steered"
    fi

    # Claude is watched unless CCTUI_GUARD_CLAUDE says enforce: its calls are
    # judged and logged, not refused.
    _mode=watch
    [ "${CCTUI_GUARD_CLAUDE:-}" != enforce ] || _mode=enforce
    _managed="${GUARD_CLAUDE_SETTINGS:-/etc/claude-code/managed-settings.json}"
    if grep -qF "$_shims/claude/pretool.sh managed" "$_managed" 2>/dev/null; then
        printf '%s\n' "$_mode" > "$(dirname "$GUARD_STATE")/claude-mode" \
            || fail_dispatch "the guard's mode for claude can't be written, so the agent was not started"
        log "guard: claude asks the guard ($_mode), registered in $_managed"
        return 0
    fi
    _hooks="${CLAUDE_CONFIG_DIR:-${_home}/.claude}/settings.json"
    _cmd="$_shims/claude/pretool.sh $_mode ${CCTUI_GUARD_URL:-}"
    worker_dir "${_hooks%/*}" || true
    if worker_json "$_hooks" --arg cmd "$_cmd" --arg shim "$_shims/claude/pretool.sh" \
        '.hooks = ((.hooks // {})
         | .PreToolUse = ([(.PreToolUse // [])[]
             | select(any(.hooks[]?; (.command // "") | startswith($shim)) | not)]
           + [{matcher: "*", hooks: [{type: "command", command: $cmd, timeout: 15}]}]))'; then
        if [ "$_mode" = watch ]; then
            log "guard: claude is watched only: what its step forbids is logged as WATCH, not refused (CCTUI_GUARD_CLAUDE=enforce refuses)"
        else
            log "guard: claude PreToolUse shim registered in $_hooks"
        fi
    else
        log "WARNING: guard: $_hooks is not valid JSON or not writable; claude tool calls are not steered"
    fi
}

# ── Phase 7b: Permission bypass seeding ─────────────────────────────────────
# Seed claude's bypass-permissions and trust-dialog acceptance into the fresh
# per-pod config, merged into existing files.
phase_permissions() {
    _cfgdir="${CLAUDE_CONFIG_DIR:-/home/${WORKER_USER}/.claude}"
    _cwd="${CCTUI_DISPATCH_WORKDIR:-/workspace}"
    worker_dir "$_cfgdir" || true
    _settings="$_cfgdir/settings.json"
    worker_json "$_cfgdir/.claude.json" --arg cwd "$_cwd" \
        '. + {bypassPermissionsModeAccepted: true}
         | .projects = ((.projects // {}) | .[$cwd] = ((.[$cwd] // {}) + {hasTrustDialogAccepted: true}))' \
        || log "WARNING: permissions: $_cfgdir/.claude.json is not valid JSON or not writable"
    worker_json "$_settings" --arg cwd "$_cwd" \
        '. + {skipDangerousModePermissionPrompt: true}
         | .permissions = ((.permissions // {}) + {defaultMode: "bypassPermissions"}
           | .additionalDirectories = (((.additionalDirectories // []) + [$cwd]) | unique))' \
        || log "WARNING: permissions: $_settings is not valid JSON or not writable"
    # Register context-pack PreToolUse hooks: every *.sh the pack
    # staged into ~/.claude/hooks becomes a PreToolUse entry. Claude Code unions
    # hooks across settings sources, so these run ALONGSIDE the daemon-managed
    # hooks (all matching hooks get the same stdin; any deny blocks). Matcher
    # "*": the scripts self-filter on tool_name, and a deny-only hook is safe on
    # every tool. Idempotent — a command already present is not re-added.
    _hooksdir="/home/${WORKER_USER}/.claude/hooks"
    if [ -d "$_hooksdir" ]; then
        for _hk in "$_hooksdir"/*.sh; do
            [ -f "$_hk" ] || continue
            worker_json "$_settings" --arg cmd "$_hk" \
                '.hooks = ((.hooks // {})
                 | .PreToolUse = ((.PreToolUse // [])
                   | if any(.[]?; ((.hooks // [])[]?.command // "") == $cmd) then .
                     else . + [{matcher: "*", hooks: [{type: "command", command: $cmd}]}] end))' || continue
            log "permissions: registered PreToolUse hook $(basename "$_hk")"
        done
    fi
    install_guard_shims
    log "permissions: seeded bypass + trust gates (cwd=$_cwd)"
}


# ── Run the phases (each individually skippable) ─────────────────────────────
# Derive the task-shape env the prompts + workspace expect from the dispatch
# payload. The dispatcher forwards the whole payload as TASK_PAYLOAD_JSON but
# only injects a few magic vars, so map the conventional fields here. Each is
# only set when unset, so an explicit pod-template/dispatcher value still wins.
derive_task_env() {
    [ -n "${TASK_PAYLOAD_JSON:-}" ] || return 0
    _pj() { printf '%s' "$TASK_PAYLOAD_JSON" | jq -r "$1 // empty" 2>/dev/null || true; }
    [ -z "${TASK_IDENTITY:-}" ] && { _v=$(_pj '.identity'); [ -n "$_v" ] && export TASK_IDENTITY="$_v"; }
    [ -z "${TASK_REPO:-}" ]     && { _v=$(_pj '.repo');     [ -n "$_v" ] && export TASK_REPO="$_v"; }
    [ -z "${TASK_EFFORT:-}" ]   && { _v=$(_pj '.effort');   [ -n "$_v" ] && export TASK_EFFORT="$_v"; }
    [ -z "${TASK_MODEL:-}" ]    && { _v=$(_pj '.model');    [ -n "$_v" ] && export TASK_MODEL="$_v"; }
    [ -z "${TASK_ADAPTER:-}" ]  && { _v=$(_pj '.adapter');  [ -n "$_v" ] && export TASK_ADAPTER="$_v"; }
    [ -z "${TASK_CODEX_MODEL:-}" ] && { _v=$(_pj '.codex_model'); [ -n "$_v" ] && export TASK_CODEX_MODEL="$_v"; }
    if [ -z "${TASK_CONTEXT_JSON:-}" ]; then
        _v=$(printf '%s' "$TASK_PAYLOAD_JSON" | jq -c '.context // empty' 2>/dev/null || true)
        [ -n "$_v" ] && export TASK_CONTEXT_JSON="$_v"
    fi
    # Repo acquisition (no warm cache ⇒ clone): build the URL from context.owner +
    # repo, and the ref from context.head_sha, unless explicitly provided.
    if [ -z "${TASK_REPO_URL:-}" ] && [ -n "${TASK_REPO:-}" ]; then
        _owner=$(_pj '.context.owner')
        [ -n "$_owner" ] && export TASK_REPO_URL="https://github.com/${_owner}/${TASK_REPO}"
    fi
    [ -z "${TASK_REPO_REF:-}" ] && { _v=$(_pj '.context.head_sha'); [ -n "$_v" ] && export TASK_REPO_REF="$_v"; }
    return 0
}
# Each worker owns an ephemeral checkout, so Claude Code's background
# worktree-isolation guard only deadlocks it. The env var is the only isolation
# channel a worker honors; a profile or payload value wins.
default_bg_isolation() {
    export CLAUDE_BG_ISOLATION="${CLAUDE_BG_ISOLATION:-none}"
}
# Node trusts its bundled roots, distrusted ones included, unless pointed at
# the system store; NODE_EXTRA_CA_CERTS only adds roots. A profile that names a
# CA source in NODE_OPTIONS keeps its choice.
default_node_ca() {
    case " ${NODE_OPTIONS:-} " in
        *" --use-openssl-ca "* | *" --use-bundled-ca "* | *" --use-system-ca "*) return 0 ;;
    esac
    export NODE_OPTIONS="${NODE_OPTIONS:+$NODE_OPTIONS }--use-openssl-ca"
}
# TASK_REPO becomes a path below /workspace, beside the AGENTS.md and CLAUDE.md
# a context pack puts there.
check_task_repo() {
    case "/${TASK_REPO:-repo}/" in
        */../*|/AGENTS.md/*|/CLAUDE.md/*|/./*/*|//*)
            echo "cctui-worker: FATAL TASK_REPO is not a repo name: ${TASK_REPO}" >&2
            exit 1 ;;
    esac
}
derive_task_env
check_task_repo
default_bg_isolation
phase_network
phase_workspace
phase_repo_registries
# The CLI grants edit-in-place only when the session cwd IS a git repo,
# so default the workdir to the repo (must run after phase_workspace clones it).
if [ -z "${CCTUI_DISPATCH_WORKDIR:-}" ] && [ -n "${TASK_REPO:-}" ] \
        && [ -d "/workspace/${TASK_REPO}" ]; then
    export CCTUI_DISPATCH_WORKDIR="/workspace/${TASK_REPO}"
    log "dispatch: CCTUI_DISPATCH_WORKDIR defaulted to /workspace/${TASK_REPO} (edit-in-place)"
fi
phase_context_pack
# Drive cctui-guard from the dispatched prompt: derive TASK_PROMPT_FILE from
# payload.prompt_file so resolve_prompt_path finds what the daemon will run, in
# a context pack or under /prompts, and the guard enforces its rules.
if [ -z "${TASK_PROMPT_FILE:-}" ] && [ -n "${TASK_PAYLOAD_JSON:-}" ]; then
    TASK_PROMPT_FILE=$(printf '%s' "$TASK_PAYLOAD_JSON" | jq -r '.prompt_file // empty' 2>/dev/null || true)
    [ -n "${TASK_PROMPT_FILE:-}" ] && export TASK_PROMPT_FILE \
        && log "prompt: TASK_PROMPT_FILE=${TASK_PROMPT_FILE} (from payload; the guard will engage if the prompt has rules)"
fi
phase_extensions
phase_codex_package
phase_codex_config
phase_codex_pack
phase_acp_config
phase_callback
require_known_adapter
require_agent
phase_preflight
phase_guard
phase_guard_exec
phase_landlock
phase_permissions
default_node_ca
phase_hardening

# ── Phase 8: Drop privileges + run ──────────────────────────────────────────
# cctui-supervisor applies landlock + seccomp, drops all caps, setuids to the
# worker, then exec's the daemon. RO: system, context/prompts, the guard/proxy
# state dirs; RW: workspace, home, tmp, gpg-agent. The supervisor's own --report captures
# landlock/seccomp/uid for the hardening metadata. `exec` keeps a backgrounded
# call's $! the daemon's pid: without it $! is a subshell that SIGTERM kills
# while the daemon never sees the signal.
run_supervised_daemon() {
    exec cctui-supervisor \
        $(agent_sandbox) \
        $(guard_exec_flags) \
        $(landlock_strict_flags) \
        $(signal_scope_flags) \
        --report /tmp/hardening.json \
        -- cctui-daemon run --no-auto-update "$@"
}

# SIGTERM the background daemon and wait up to WORKER_TEARDOWN_GRACE_SECS for it
# to flush and exit; SIGKILL if it overstays. The graceful stop lets the daemon
# push the transcript tail before the pod is reaped.
stop_daemon_gracefully() {
    kill -TERM "$DAEMON_PID" 2>/dev/null || return 0
    _grace=0
    while [ "$_grace" -lt "$WORKER_TEARDOWN_GRACE_SECS" ]; do
        kill -0 "$DAEMON_PID" 2>/dev/null || { log "teardown: daemon flushed and exited"; return 0; }
        sleep 1
        _grace=$((_grace + 1))
    done
    log "teardown: daemon still up after ${WORKER_TEARDOWN_GRACE_SECS}s grace; SIGKILL"
    kill -KILL "$DAEMON_PID" 2>/dev/null || true
}

# ── Phase 9: Dual-signal "work done" wait ─────────────────────────
# Dispatched workers block until the guard reports exit / RESULT_FILE appears,
# or the server marks the session inactive. Thin workers run the daemon forever.
GUARD_STATE_FILE="$GUARD_STATE"
WAIT_POLL_SECS="${WORKER_DONE_POLL_SECS:-2}"
# Fail the pod if the dispatched session never registers within this bound.
WORKER_BOOT_DEADLINE_SECS="${WORKER_BOOT_DEADLINE_SECS:-120}"

# Exit the wait this long after a valid RESULT_FILE even without a guard exit.
WORKER_RESULT_GRACE_SECS="${WORKER_RESULT_GRACE_SECS:-60}"

# How long a session may take, after the guard's exit, to end its turn with its report.
WORKER_EXIT_GRACE_SECS="${WORKER_EXIT_GRACE_SECS:-60}"

# SIGTERM-to-SIGKILL grace for the daemon to flush the transcript tail.
WORKER_TEARDOWN_GRACE_SECS="${WORKER_TEARDOWN_GRACE_SECS:-10}"

# Written by cctui-daemon once the boot-dispatched session went busy then
# settled idle; <short> mirrors the daemon's `session_id[..8]`.
_SHORT=$(printf %s "${SESSION_ID:-}" | cut -c1-8)
DISPATCH_DONE_MARKER="/home/${WORKER_USER}/.claude/jobs/${_SHORT}/dispatch_done"

dispatch_done_marker() {
    [ -n "$_SHORT" ] && [ -e "$DISPATCH_DONE_MARKER" ]
}

# The daemon marks the end of a turn for Claude Code only.
writes_done_marker() {
    case "${TASK_ADAPTER:-claude-code}" in
        claude|claude-code) return 0 ;;
    esac
    return 1
}

# Guard signalled completion: state file says {"step":-1}.
guard_exited() {
    [ "$GUARD_ON" = on ] || return 1
    [ -f "$GUARD_STATE_FILE" ] || return 1
    _step=$(jq -r '.step // empty' "$GUARD_STATE_FILE" 2>/dev/null || true)
    [ "$_step" = "-1" ]
}

# The guard is gone before the job was done. The agent must not go on without it.
guard_lost() {
    [ "$GUARD_ON" = on ] && ! guard_exited && ! result_valid && guard_ended
}

# The session wrote a valid result JSON, ignoring the guard gate.
result_valid() {
    [ -s "$RESULT_FILE" ] && jq -e . "$RESULT_FILE" >/dev/null 2>&1
}

# Guard-less done: the session wrote a valid result JSON.
result_ready() {
    [ "$GUARD_ON" = on ] && return 1
    result_valid
}

# Liveness comes from the daemon's server registration of $SESSION_ID. Use the
# self-scoped list endpoint: GET /sessions/{id} 403s for a machine key.
_SESSIONS_URL="${CCTUI_BASE_URL%/}/api/v1/sessions"
_PROBE_BODY=/tmp/cctui-liveness-probe.json
WORKER_LIVENESS_POLL_SECS="${WORKER_LIVENESS_POLL_SECS:-10}"
# The server folds TWO different things into `inactive` (routes/sessions.rs): a
# real SessionEnded deregistration, and a heartbeat merely older than its 5m
# STATUS_WINDOW. Only the first is death. The heartbeat is bumped by adapter
# events alone, so one long blocking tool call — a `codex exec` over 5m — silences
# it and reads identical to a crash. Tell the two apart by the heartbeat's own
# age, and give a merely-quiet session this much slack before giving up on it.
WORKER_LIVENESS_STALE_SECS="${WORKER_LIVENESS_STALE_SECS:-1800}"
# Mirrors the server's STATUS_WINDOW_SECS; only used to attribute an `inactive`
# to deregistration rather than to heartbeat staleness.
WORKER_SERVER_STATUS_WINDOW_SECS="${WORKER_SERVER_STATUS_WINDOW_SECS:-300}"
# A one-shot dispatch (codex, opencode, an ACP agent) runs inside the daemon
# and does not go through the claude control socket, so the registration-
# sourced liveness probe and its boot deadline can never fire for it. Its
# done-signal is RESULT_FILE and its backstop is daemon death
# (`kill -0 $DAEMON_PID`); pre-seed seen-alive so the boot bound is a no-op and
# a run over WORKER_BOOT_DEADLINE_SECS isn't guillotined mid-work.
case "$(adapter_kind)" in
    claude) _SEEN_ALIVE=0 ;;
    *)      _SEEN_ALIVE=1 ;;
esac
_PROBE_LOGGED_CODE=""
_PROBE_LOGGED_NOHB=""
_QUIET_LOGGED=""
# Echoes registered | ended | quiet (inactive only by heartbeat age: keep
# waiting) | unknown (transient or not listed yet; never death).
# `-4` mirrors the callback curl (the worker forces IPv4 egress).
# Root egress bypasses the guard-proxy, which holds a dispatched pod's real key.
probe_curl() {
    if [ -n "${CCTUI_DISPATCH_ID:-}" ]; then as_worker curl "$@"; else curl "$@"; fi
}
probe_session() {
    _code=$(probe_curl -4 -sS -o "$_PROBE_BODY" -w '%{http_code}' --max-time 5 \
        -H "Authorization: Bearer $CCTUI_MACHINE_KEY" "$_SESSIONS_URL" 2>/dev/null) \
        || { echo unknown; return; }
    if [ "$_code" != 200 ]; then
        # Surface a persistent auth/URL fault ONCE rather than failing blind —
        # the first fix died silently on a 403 from the wrong endpoint.
        if [ "$_PROBE_LOGGED_CODE" != "$_code" ]; then
            log "wait: liveness probe HTTP $_code from $(printf '%s' "$_SESSIONS_URL" | sed 's,/[0-9a-f]\{64\}\(/\|$\),/<token>\1,') (treating as unknown)"
            _PROBE_LOGGED_CODE="$_code"
        fi
        echo unknown
        return
    fi
    _row=$(jq -r --arg id "$SESSION_ID" '
        .sessions[]? | select(.id == $id)
        | ((.last_heartbeat // "") | sub("\\.[0-9]+Z$"; "Z")
           | (try fromdateiso8601 catch null)) as $hb
        | "\(.status) \(if $hb == null then -1 else (now - $hb | floor) end)"
    ' "$_PROBE_BODY" 2>/dev/null | head -n1)
    _st=${_row%% *}
    _hb_age=${_row##* }
    case "$_hb_age" in
        ''|*[!0-9-]*) _hb_age=-1 ;;
    esac
    case "$_st" in
        active|new) echo registered; return ;;
        inactive)   ;;
        *)          echo unknown; return ;;
    esac
    # An unreadable heartbeat can't clear the session, so keep the old
    # fail-closed reading rather than blocking to activeDeadlineSeconds.
    if [ "$_hb_age" -lt 0 ]; then
        if [ "$_PROBE_LOGGED_NOHB" != 1 ]; then
            log "wait: session ${SESSION_ID%%-*} inactive with unreadable last_heartbeat; treating as ended"
            _PROBE_LOGGED_NOHB=1
        fi
        echo ended
        return
    fi
    # Inside the server's window the row can only have gone inactive on an
    # explicit SessionEnded — the heartbeat itself is still fresh.
    if [ "$_hb_age" -lt "$WORKER_SERVER_STATUS_WINDOW_SECS" ] \
        || [ "$_hb_age" -ge "$WORKER_LIVENESS_STALE_SECS" ]; then
        echo ended
        return
    fi
    echo quiet
}

await_dispatch_done() {
    log "wait: blocking on dual signal (guard=$GUARD_ON, session=${SESSION_ID:-none})"
    _waited=0
    _next_probe=0
    _next_recheck=$PREFLIGHT_RECHECK_SECS
    _result_armed=-1
    _exit_seen=-1
    while :; do
        # The daemon process going away is itself terminal — nothing left to
        # finish the task, so stop waiting and let the trap synthesize a verdict.
        if ! kill -0 "$DAEMON_PID" 2>/dev/null; then
            log "wait: cctui-daemon (pid $DAEMON_PID) exited; ending wait"
            return 0
        fi
        # PRIMARY done-signals — cheap local file reads, every loop.
        if guard_exited; then
            if [ "$_exit_seen" -lt 0 ]; then
                _exit_seen="$_waited"
                log "wait: guard signalled completion (step=-1)"
            fi
            if dispatch_done_marker || ! writes_done_marker \
                || [ "$((_waited - _exit_seen))" -ge "$WORKER_EXIT_GRACE_SECS" ]; then
                return 0
            fi
            # The server may call the session ended by now: that is no reason to stop here.
            sleep "$WAIT_POLL_SECS"
            _waited=$((_waited + WAIT_POLL_SECS))
            continue
        fi
        if guard_lost; then
            stop_daemon_gracefully
            fail_dispatch "stopped: the guard of this job ended while the job was running"
        fi
        if result_ready; then
            log "wait: result file ready (guard-less done)"
            return 0
        fi
        if dispatch_done_marker; then
            log "wait: daemon wrote dispatch_done marker (turn complete)"
            return 0
        fi
        # Fallback: intentionally uses result_valid (no guard gate), so it
        # also fires under GUARD_ON where result_ready cannot; guard_exited above
        # stays the immediate fast path.
        if result_valid; then
            if [ "$_result_armed" -lt 0 ]; then
                _result_armed="$_waited"
                log "wait: valid RESULT_FILE seen; arming ${WORKER_RESULT_GRACE_SECS}s grace exit (guard=$GUARD_ON)"
            elif [ "$((_waited - _result_armed))" -ge "$WORKER_RESULT_GRACE_SECS" ]; then
                log "wait: RESULT_FILE grace elapsed (${WORKER_RESULT_GRACE_SECS}s) without a done-signal; exiting wait"
                return 0
            fi
        fi
        if [ "$PREFLIGHT_RECHECK_SECS" -gt 0 ] && [ "$_waited" -ge "$_next_recheck" ]; then
            _next_recheck=$((_waited + PREFLIGHT_RECHECK_SECS))
            egress_recheck
        fi
        # Daemon-sourced liveness — throttled server probe (not every 2s).
        if [ "$_waited" -ge "$_next_probe" ]; then
            _next_probe=$((_waited + WORKER_LIVENESS_POLL_SECS))
            case "$(probe_session)" in
                registered)
                    if [ "$_SEEN_ALIVE" = 0 ]; then
                        _SEEN_ALIVE=1
                        log "wait: session ${SESSION_ID%%-*} registered with the daemon (seen alive)"
                    fi
                    _QUIET_LOGGED=""
                    ;;
                quiet)
                    if [ "$_QUIET_LOGGED" != 1 ]; then
                        log "wait: session ${SESSION_ID%%-*} quiet (heartbeat stale, no SessionEnded); holding up to ${WORKER_LIVENESS_STALE_SECS}s"
                        _QUIET_LOGGED=1
                    fi
                    ;;
                ended)
                    # Only terminal once we have seen it alive: a pre-registration
                    # 404 is just a slow cold start, not a crash.
                    if [ "$_SEEN_ALIVE" = 1 ]; then
                        log "wait: daemon reports session ${SESSION_ID%%-*} ended without a done-signal"
                        return 0
                    fi
                    ;;
            esac
        fi
        # Fail-closed boot bound: the daemon is still up but never
        # registered the dispatched session within the boot window — a wedged
        # `claude daemon run` (crash-loop / network deny). Surface a fast failure
        # instead of blocking to the 24h deadline. Once the session has been seen
        # alive ($_SEEN_ALIVE=1), the bound no longer applies; long legitimate
        # work is governed by activeDeadlineSeconds as before.
        if [ "$_SEEN_ALIVE" = 0 ] && [ "$_waited" -ge "$WORKER_BOOT_DEADLINE_SECS" ]; then
            log "wait: claude daemon failed to boot a session within ${WORKER_BOOT_DEADLINE_SECS}s; failing closed"
            jq -nc --arg id "${TASK_ID:-}" --arg secs "$WORKER_BOOT_DEADLINE_SECS" \
                '{task_id:$id, status:"failed", error:("claude daemon failed to boot a session within "+$secs+"s")}' \
                > "$RESULT_FILE"
            exit 1
        fi
        sleep "$WAIT_POLL_SECS"
        _waited=$((_waited + WAIT_POLL_SECS))
    done
}

# The daemon refused the dispatched session's launch, or exited without ever
# registering it.
session_never_started() {
    if result_valid; then
        [ "$(jq -r '.cause // empty' "$RESULT_FILE" 2>/dev/null)" = launch-refused ]
        return
    fi
    ! dispatch_done_marker && ! guard_exited && [ "$_SEEN_ALIVE" = 0 ]
}

# Non-zero when the dispatched session never started, with the launch error as
# the container's termination message, so the Job fails on the real cause.
dispatch_exit() {
    session_never_started || exit 0
    _why=$(jq -r '.error // empty' "$RESULT_FILE" 2>/dev/null || true)
    _why="${_why:-the daemon exited before registering the session}"
    log "dispatch: session ${SESSION_ID%%-*} never started: $_why"
    { printf 'launch refused: %s' "$_why" > "$TERMINATION_LOG"; } 2>/dev/null || true
    exit 1
}

if [ -n "${SESSION_ID:-}" ] && [ -n "${TASK_PAYLOAD_JSON:-}" ]; then
    log "dispatched worker -> background cctui-daemon + dual-signal wait"
    run_supervised_daemon "$@" &
    DAEMON_PID=$!
    await_dispatch_done
    stop_daemon_gracefully
    dispatch_exit
fi

log "thin worker -> exec cctui-supervisor -> cctui-daemon (run forever)"
run_supervised_daemon "$@"
