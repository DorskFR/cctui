# cctui worker contract — v1

The contract between a **dispatcher** (the docker / kubernetes dispatcher that
spawns a worker per session) and the **worker image**
(`ghcr.io/dorskfr/cctui-worker`, built from `deploy/worker.Dockerfile`). It
defines every environment variable, the optional mounts, the capability
requirements per network mode, the result-callback wire shape, the hardening
report, and the context-pack layout. Derived-image authors
(`FROM ghcr.io/dorskfr/cctui-worker`) and dispatcher operators build against
this document.

Images that honor this contract carry the OCI label `dev.cctui.contract=1`.

## Bundled tools and derived images

`cctui-worker` is a barebone base. It ships what cctui's own scripts call and
nothing else:

- `cctui-daemon`, `cctui-guard-proxy`, `cctui-supervisor`, `cctui-guard` (and
  its `guard` alias), the guard shims;
- the entrypoints `cctui-worker-entrypoint`, `cctui-worker-net-init`,
  `cctui-guard-proxy-entrypoint`;
- from Alpine (on the hardened `base-alpine`): `bash`, `setpriv`, `ca-certificates`, `curl`, `jq`, `git`,
  `iptables`, `rsync`, `gnupg`;
- the `worker` user (uid/gid 1000), `/workspace` and `/opt/context` owned by
  it, the root-owned `/var/run/guard-proxy` and `/var/run/workflow-guard`, the
  `dev.cctui.contract=1` label and the entrypoint.

It ships **no agent CLI** and no general tooling (no Node, `gh`, `ripgrep`,
`git-lfs` or `ssh`). The guard-proxy sidecar runs from it as is. A worker
needs an image built `FROM` it with the agents the deployment runs:
`deploy/examples/worker-agents` is a sample with one build-arg switch per
agent and per tool group, and its README lists the rules a derived image
keeps (start as root, the entrypoint, the label). The sample installs the
latest release of each agent; `scripts/check-worker-image-harness.sh` checks
that every agent in a built image runs and reports a version.

### No agent installed

Before anything else the entrypoint looks for the adapters' default binaries
(`claude`, `codex`, `opencode`, `gemini`, `qwen`, `goose`) on `PATH`, then in
`~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin` and `/bin`,
the dirs the daemon searches, and logs `agents: <found>`. With none found it
prints `no agent CLI installed in this image; build FROM cctui-worker with one
(see deploy/examples/worker-agents)` and:

| Start                                                     | Behavior                                                                                                                                      |
| --------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| dispatch (`TASK_PAYLOAD_JSON` or `CCTUI_DISPATCH_ID` set) | fails once the callback trap is set: a `failed` verdict with that message is posted to `REPLY_URL` and written to the termination log, exit 1 |
| interactive (stdin and stdout are a TTY, no dispatch)     | `exec bash`, so `docker run -it` lands in a shell                                                                                             |
| anything else (a thin worker)                             | exit 1                                                                                                                                        |

A dispatch whose `adapter` resolves to a binary the image lacks fails the same
way, before any harness runs: ``adapter codex needs `codex`, which this image
does not install (installed: claude)``. An agent installed under another name
or outside those dirs is not found: install it, or a symlink, under its
adapter's default name.

## Plane ownership

Every variable belongs to one plane. The boundary is a security boundary, not a
convention:

- **platform** — set by cctui-server / the dispatcher core. The worker's
  identity and the daemon wiring. Never tenant-controlled.
- **operator** — set by the dispatcher operator in pod template / dispatcher
  config (the context pack, network exemptions, warm repos). Defines the
  sandbox the tenant runs inside. **Never** sourced from the task payload —
  whoever controls these controls the sandbox policy.
- **tenant** — carried in the dispatch payload (`TASK_PAYLOAD_JSON`). The tenant
  may select _what_ runs (a prompt file) but never _the rules it runs under_.
  `payload.identity` picks whose credentials the guard-proxy injects, so the
  server lets only the dispatcher's owner (or the admin token) set it, and
  refuses any other caller with `403 dispatch policy violated (identity)`. An
  identity is 1-32 lowercase letters, digits or `-`; anything else is a `400`,
  and the kube dispatcher and the guard-proxy refuse it too.

## The degenerate worker (parity with the thin image)

With **only** the three platform vars set —

```
CCTUI_URL  CCTUI_MACHINE_KEY  SESSION_ID
```

— every entrypoint phase is skipped on absent input and the worker behaves
exactly like the pre-v1 thin image: it falls straight through to
`exec cctui-supervisor … -- cctui-daemon run --no-auto-update`. No phase
hard-fails on missing input. The exceptions: if `CONTEXT_PACK_URL` is set,
the context-pack fetch must succeed or the boot fails closed (the pack
defines the guard rules; proceeding without it would weaken the sandbox), and
an image with no agent CLI refuses to start (see No agent installed).

All **three** platform vars are themselves a hard precondition, checked before
any phase runs: a worker missing `CCTUI_URL`/`CCTUI_SERVER_URL`,
`CCTUI_MACHINE_KEY`, or `SESSION_ID` exits non-zero rather than degrade. Absent
`SESSION_ID` in particular is a broken dispatch — it would skip the
dispatch/wait phase and leave a plain exec-forever daemon that never registers
the session or runs the task, so it fails closed. The thin/degenerate worker
above still carries `SESSION_ID`; the thin path is the _no-`TASK_PAYLOAD_JSON`_
case, never a _no-`SESSION_ID`_ case.

## Environment variables

### Platform plane

| Var                                 | Required  | Meaning                                                                                                                                                                                                                         |
| ----------------------------------- | --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CCTUI_URL` (or `CCTUI_SERVER_URL`) | yes       | cctui-server base URL the daemon dials. Its host is always-allowed in the egress policy.                                                                                                                                        |
| `CCTUI_MACHINE_KEY`                 | yes       | Machine key; the daemon runs without enroll (`Config::from_env`). A kube dispatch sets the placeholder `cctui-dispatch-placeholder-key`: the guard-proxy holds the real key (see [Dispatch identity](#dispatch-identity-kube)). |
| `CCTUI_DISPATCH_ID`                 | kube only | The dispatch the pod's guard-proxy redeemed. Set ⇒ the entrypoint fetches the payload env from the proxy before any phase, and fails the pod with the reason when it cannot.                                                    |
| `SESSION_ID`                        | yes       | Pre-minted session id to register.                                                                                                                                                                                              |
| `TASK_PAYLOAD_JSON`                 | no        | Opaque dispatch payload (tenant fields live inside it).                                                                                                                                                                         |
| `TASK_NAME`                         | no        | Human label for the session.                                                                                                                                                                                                    |
| `TASK_ID`                           | no        | Task id echoed in the synthesized failure callback.                                                                                                                                                                             |

### Operator plane

| Var                            | Default                                                              | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ------------------------------ | -------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `WORKER_NET_MODE`              | auto                                                                 | `transparent`, `transparent-external`, `external-pod`, or `forward`. Auto = `transparent` when iptables is usable (CAP_NET_ADMIN), else `forward`, which then faces an enforcing pre-flight it cannot pass. An explicit `transparent` with unusable iptables refuses to start. `forward` is an explicit opt-in only. `transparent-external` is never auto-selected — set it only when the pod runs the guard-proxy sidecar + net-init init container (see below). Neither is `external-pod`, which the envelope sets for a guard that runs as its own pod (see "Guard pod mode").                                                                                                                                               |
| `WORKER_NET_EXEMPT`            | —                                                                    | Comma-separated `host[:port]` that **bypass** the proxy (resolved to a single IPv4 at boot, iptables `RETURN`'d). `host:port` exempts that TCP port only; a bare `host` exempts every port. An entry with a non-numeric or out-of-range port is skipped with a warning. Transparent mode and `worker-net-init` only. IP-pinned — use only for **IP-stable** hosts; CDN/multi-IP hosts will rotate off the exempted IP.                                                                                                                                                                                                                                                                                                          |
| `WORKER_DNS_RESOLVER`          | — (net-init: `cctui-worker-dns`)                                     | Restricted resolver DNS is DNATed to: an IPv4 address or a pod-search-relative name. Set and unresolvable is fatal. Unset: net-init tries `cctui-worker-dns` and on failure warns and keeps the pod resolver; `transparent` keeps the first IPv4 nameserver. On kube the orchestrator always sets it on net-init (see "Sidecar mode"), so a missing resolver fails the pod.                                                                                                                                                                                                                                                                                                                                                     |
| `WORKER_DNS_RESOLVER_REQUIRED` | off                                                                  | `1` (exactly) makes an unset `WORKER_DNS_RESOLVER` mean `cctui-worker-dns`, fatal when it does not resolve: net-init and `transparent` exit non-zero before installing any rule instead of falling back to a resolver that may recurse public names. Any other value or unset: unchanged.                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `WORKER_NET_ALLOW`             | —                                                                    | Comma-separated `host:port` allowed **through** the proxy by **SNI** (IP-independent). Folded into the seeded `policy.json` and re-applied as `cctui-guard --always-allow` so it survives per-step rewrites. The right tool for CDN/multi-IP SaaS APIs (e.g. a YouTrack host).                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `WORKER_REPO_REGISTRIES`       | on                                                                   | After the repo lands in `/workspace/<repo>`, its manifests (up to three levels deep; `.git`, `node_modules`, `target`, `vendor`, `.venv` skipped) add their package registry to the seeded `policy.json` as plain egress (no credential injection): `package.json`/`package-lock.json`/`npm-shrinkwrap.json` → `registry.npmjs.org:443`; `pyproject.toml`/`uv.lock`/`requirements*.txt` → `pypi.org:443`, `files.pythonhosted.org:443`; `Cargo.toml` → `index.crates.io:443`, `static.crates.io:443`, `crates.io:443`; `go.mod` → `proxy.golang.org:443`, `sum.golang.org:443`. Not `--always-allow`'d: under a guarded workflow the per-step `[network]` policy replaces them. `0`/`false`/`off`/`no` disables it per profile. |
| `WARM_REPO_DIR`                | —                                                                    | Mounted warm-repo dir; becomes the overlayfs lowerdir for `/workspace` (rsync-copy fallback). `posture: root` only: a `posture: nonroot` profile is denied for setting it, and the envelope strips it from a nonroot worker.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `TASK_REPO_URL`                | —                                                                    | Repo to shallow-clone into `/workspace` when no warm repo.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `TASK_REPO_REF`                | —                                                                    | Branch/tag to clone (`git clone --depth 1 --branch`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `CONTEXT_PACK_URL`             | —                                                                    | Git repo of the context pack. May carry `@<ref>` (path) and `#<subdir>` to pin in one value. Set ⇒ fetch is **fail-closed**. Its `host:port` is seeded into the boot guard-proxy policy (boot-only — not `--always-allow`'d, so the first per-step rewrite closes it), and the clone runs as `WORKER_UID` so it flows through the proxy: with no `CONTEXT_PACK_TOKEN`, a matching inject rule (optionally `path_prefix`-scoped to the pack repo) supplies the credential.                                                                                                                                                                                                                                                       |
| `CONTEXT_PACK_REF`             | default branch                                                       | Branch/tag/sha. Optional — absent ⇒ the remote's default branch. Pin it in prod. Overrides any `@<ref>` in the URL.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `CONTEXT_PACK_TOKEN`           | —                                                                    | HTTPS basic token for a private pack (injected as `https://<token>@host`). Never logged. Falls back to `payload.env.GITHUB_TOKEN` when unset, so a tenant can ship one token for pack-clone + repo clone/push.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `CONTEXT_PACK_SUBDIR`          | —                                                                    | Subdirectory within the pack repo to use as the pack root.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `CONTEXT_PACK_TOKEN_FROM`      | —                                                                    | Name of an env var holding the pack-clone token, when it differs from the task identity's (e.g. the task identity can't read the pack repo). Resolved before the `GITHUB_TOKEN` fallbacks; keeps a specific identity name out of the image.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `GUARD_RULES_FILE`             | `/opt/context/guard-rules.md`                                        | Guard rules path; defaults into the fetched pack (the override/extend layer).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `GUARD_RULES_BASE`             | —                                                                    | Operator base guard-rules parsed **before** `GUARD_RULES_FILE`. When a pack ships `guard-rules.md`, the entrypoint moves any prior `GUARD_RULES_FILE` here so the pack reuses/extends/overrides it.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `CCTUI_GUARD_CLAUDE` | off | Reserved like `CCTUI_GUARD_EXEC`: a dispatch env can't set it. `enforce` refuses Claude's tool calls that a step forbids; anything else only logs them (default) The entrypoint writes it to `/var/run/workflow-guard/claude-mode`, which the agent can only read and the hook reads for each call: `watch` or `enforce` written there from outside the sandbox (`kubectl exec`) changes a running job at once |
| `CCTUI_GUARD_EXEC`             | off                                                                  | `1` (exactly) makes `cctui-guard` authorise every `execve`/`execveat` of the agent tree (see "Exec interception" below). Any other value or unset: off, and the worker runs exactly as without it. Reserved: a dispatch env cannot set it.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `CCTUI_LANDLOCK_STRICT`        | strict                                                               | `0` (exactly) lets the supervisor start when the kernel does not enforce Landlock, logging a `WARNING` from both the entrypoint and the supervisor; the agent then runs with seccomp + capability drop but **no filesystem confinement**. Any other value or unset: a kernel without Landlock refuses to start. Per profile or per docker dispatcher (`landlock_strict = false`). Reserved: a dispatch env cannot set it.                                                                                                                                                                                                                                                                                                       |
| `CCTUI_PREFLIGHT_MODE`         | `enforce`, except `warn` under an explicit `WORKER_NET_MODE=forward` | Pre-flight isolation check mode: `enforce`, `warn` or `off` (see below). An unknown value enforces. Set by the kube dispatcher from `spec.preflight.mode`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `CCTUI_PREFLIGHT_DENY`         | —                                                                    | Comma-separated extra pre-flight deny targets: `host:port` or a CIDR. Set from `spec.preflight.deny`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `CCTUI_PREFLIGHT_RECHECK_SECS` | `60`                                                                 | Seconds between re-runs of the pre-flight deny probes while a dispatched session runs (see "Pre-flight isolation check"). `0` turns the re-check off.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `WORKER_GUARD_WAIT_SECS`       | `60`                                                                 | `external-pod` only: how long the entrypoint waits for its guard pod's `/health` before failing the pod.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `NODE_OPTIONS`                 | `--use-openssl-ca` appended                                          | Every node reads the system trust store (see "Node trust store" below). A value already naming `--use-openssl-ca`, `--use-bundled-ca` or `--use-system-ca` is left as is.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `CCTUI_DISPATCH_WORKDIR`       | `/workspace/$TASK_REPO` if that dir exists (else `/workspace`)       | Session working directory. Defaulted to the checked-out repo after `phase_workspace` so the CLI grants edit-in-place (a cwd inside the repo) instead of blocking background edits with "call `EnterWorktree` first"; an explicit operator/dispatcher value always wins.                                                                                                                                                                                                                                                                                                                                                                                                                                                         |

### Tenant plane (from `TASK_PAYLOAD_JSON`)

| Var                | Meaning                                                                                                                                                                                                                                                                                                                                 |
| ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `TASK_PROMPT_FILE` | Prompt file; searched under `/opt/context/prompts/`, then `/prompts/` (absolute path honored as-is). Drives guard activation. When unset, the entrypoint derives it from `payload.prompt_file`, with or without a pack, so the guard engages on every prompt with rules. |
| `TASK_IDENTITY`    | Selects the credential env set (`GITHUB_TOKEN_<ID>`, …). Absent ⇒ image default.                                                                                                                                                                                                                                                        |
| `REPLY_URL`        | Result-callback target (a bearer capability — never logged). Set ⇒ exit trap installed. Its host is always-allowed.                                                                                                                                                                                                                     |
| `RESULT_FILE`      | Where the session writes its verdict. Default `/tmp/cctui-result.json`.                                                                                                                                                                                                                                                                 |

### Credential env — placeholders only

The worker holds **no real secrets**, in env or on disk. The guard-proxy sidecar
TLS-terminates github/npm/… and injects the real `Authorization` from its own
secret source; the worker's job is only to make each tool
**emit** an `Authorization` for the proxy to rewrite. So the credential helper
(`worker-credentials.sh`) materializes **placeholder** tokens, never real ones:

| Tool   | Materialized (placeholder)                                                              | Kept real                                            |
| ------ | --------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| github | `GH_TOKEN=cctui-placeholder` + git credential helper `!gh auth git-credential` (always) | `GITHUB_NAME` / `GITHUB_EMAIL` (non-secret identity) |
| npm    | `~/.npmrc` `_authToken=cctui-placeholder` (always)                                      | —                                                    |
| mcp    | `~/.mcp.json` http entry, `Authorization: Bearer cctui-placeholder`                     | `MCP_<NAME>_URL` server URL                          |

github/npm placeholders are written **unconditionally** (those tools always need
a token); the host-targeted blocks (mcp) are skipped when their
non-secret host/workspace config is absent (nothing to target). Every block is
idempotent. `GPG_PRIVATE_KEY` is **sidecar-only** — never imported into
the worker; a key seen in the worker env is a misconfiguration. `ANTHROPIC_*` /
`OPENAI_*` model auth is unchanged (platform env passthrough / gateway token).

No identity resolve/scrub runs on the worker: real per-identity secrets never
reach it (the sidecar selects them via `GUARD_PROXY_IDENTITY`). `TASK_IDENTITY`
is still set from `payload.identity` and labels the placeholders + the sidecar's
secret selection.

**No pod-wide secret injection.** The worker overlay carries the Vault
`vault-role` annotation but **not** `vault-env-from-path` — from-path injected
the whole secret path into every container (the worker included). The sidecar
pulls its per-identity `CRED_*` via explicit per-value `vault:` env refs, which
need only the role.

> **Dev caveat.** End-to-end auth (placeholder → proxy → real credential) needs
> the sidecar's `CRED_*` populated in the secret store. Dev lacks them, so the
> injector forwards the placeholder unchanged and authenticated github/npm calls
> fail there until an operator wires `CRED_<IDENTITY>_<SERVICE>` on the sidecar.
> Anonymous reads still work. The boundary (no real secret in the worker) holds
> regardless.

### Reserved names in `payload.env`

The server and every dispatcher refuse a payload `env` key that is not a
variable name, or that a phase running as root would act on: the platform and
operator variables above (except the `CONTEXT_PACK_*` that select the pack), `KUBERNETES_*`, `PATH`,
`HOME`, `LD_*`, `*_PROXY`, `GIT_*` (`GIT_AUTHOR_*` and `GIT_COMMITTER_*` stay
open) and the config folders of the agents. The server leaves them
out of an account's env, `*_PROXY` excepted, and logs their names. An operator still sets any of them
in the WorkerProfile. The full list is `cctui_proto::worker_env`; its test reads
the entrypoint and fails on a variable that is neither reserved nor listed as
open.

### Secret references in `payload.env`

The dispatch payload's `env` map carries plain values only. A value shaped like
a secret reference (`vault:`, `bao:`, `k8s:`) is rejected by the dispatcher and
by the admission webhook: secret references are resolved by the guard-proxy
sidecar from its own config, never through worker env. `env` is stripped from
`TASK_PAYLOAD_JSON`. The kube dispatcher never writes it to the cluster: it is
registered with the server and fetched by the worker at startup (next section).

### Dispatch identity (kube)

No Secret is created per dispatch, and the machine key never sits in etcd or in
the worker container.

1. **Register.** Before creating the Job the kube dispatcher calls
   `POST /api/v1/dispatch/register` (dispatcher-key Bearer) with a fresh
   dispatch id, the namespace, the Job name, the session's machine key and the
   payload `env`. The server keeps the key and env encrypted with the vault key.
   The Job carries only the id: pod annotations `cctui.dev/dispatch-id` and
   `cctui.dev/server-url`, worker env `CCTUI_DISPATCH_ID` and the placeholder
   `CCTUI_MACHINE_KEY`.
2. **Redeem.** The envelope projects a second service-account token into the
   guard-proxy only: audience `cctui`, `expirationSeconds: 600`, at
   `/var/run/secrets/kubernetes.io/serviceaccount/cctui-token`, and hands the
   proxy the two annotations through the downward API (`CCTUI_DISPATCH_ID`,
   `CCTUI_DISPATCH_SERVER_URL`). At startup the proxy presents the token to
   `POST /api/v1/dispatch/redeem`. The server verifies the JWT itself against
   the issuer's JWKS (RS256 or ES256), then the audience, expiry, a lifetime of
   at most an hour, the namespace, and that the pod is `<job>-<5 chars>`, a pod
   of the registered Job. One pod per dispatch: any other pod is refused. The
   same pod may ask again for two minutes, in case the answer was lost, but not
   once the env below was read. The proxy keeps the machine key in memory.
3. **Inject.** On connections to the server host the proxy replaces
   `Authorization: Bearer cctui-dispatch-placeholder-key` with the real key
   (other credentials, such as gateway session tokens, pass untouched), swaps
   the placeholder in the `/api/v1/daemon/auth` body, and masks the key in its
   answer. WebSocket upgrades are spliced after the handshake. An `https://`
   server is TLS-terminated with the per-pod CA. This branch runs before the
   egress allow-list and private-IP deny: the proxy dials its own resolution of
   the trusted host, so the key only ever reaches the real server.
4. **Env.** The entrypoint reads `GET http://127.0.0.1:15002/dispatch/env` from
   the proxy, which fetches `GET /api/v1/dispatch/{id}/env` with the real key.
   The server answers once.

**No fallback.** A redeem that fails (server unreachable after five attempts,
issuer not trusted, token or pod rejected) leaves the proxy up and answering
`/dispatch/env` with `503 {"error": "<reason>"}`. The entrypoint then writes
`dispatch identity: <reason>` to the termination log and exits 1, so the Job
fails at startup and the dispatcher reports that reason as the dispatch's
failure.

**Server configuration.** `CCTUI_DISPATCH_TRUSTED_ISSUERS` lists the clusters
whose tokens may redeem, as JSON. Unset trusts none, and every redeem is
refused with that reason.

```json
[
  { "issuer": "https://oidc.eks.<region>.amazonaws.com/id/<cluster-id>" },
  {
    "issuer": "https://kubernetes.default.svc.cluster.local",
    "jwks_file": "/etc/cctui/dev-cluster-jwks.json"
  },
  {
    "issuer": "https://issuer.example.test",
    "jwks_uri": "https://issuer.example.test/keys"
  }
]
```

`issuer` must equal the token's `iss` exactly. Keys come from OIDC discovery
(`<issuer>/.well-known/openid-configuration`) unless `jwks_uri` or `jwks_file`
is set. They are cached for ten minutes and refetched early, at most every 30s,
when a token names an unknown `kid`. EKS publishes its issuer, so discovery
works with no kube API access from the server. A cluster whose issuer is not
reachable from the server (k3s and most self-hosted clusters serve it from the
API server, behind authentication and the cluster CA) needs either:

- `jwks_file`: export the keys with `kubectl get --raw /openid/v1/jwks` and mount
  them into the server. Refresh the file when the cluster's service-account
  signing key rotates.
- or a public issuer: start the API server with `--service-account-issuer` set
  to a URL that serves discovery and the JWKS, and allow anonymous reads of
  them (the `system:service-account-issuer-discovery` ClusterRole).

The issuer is `kubectl get --raw /.well-known/openid-configuration | jq -r .issuer`.
The dispatcher no longer needs RBAC on Secrets.

## Optional mounts

| Path                                              | Mode            | Purpose                                                                                                                     |
| ------------------------------------------------- | --------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `WARM_REPO_DIR` (any path)                        | RO              | overlayfs lowerdir / rsync source for `/workspace`.                                                                         |
| `/workspace`                                      | RW              | The task working tree (overlay, clone, or empty).                                                                           |
| `/opt/context`                                    | RO after fetch  | Context pack (prompts, docs, skills, guard rules).                                                                          |
| `/home/worker`                                    | RW              | Per-session agent state (`.claude`, `.codex`, `.mcp.json`, `.npmrc`, `.gnupg`).                                             |
| `/var/run/guard-proxy`, `/var/run/workflow-guard` | RO to the agent | Proxy policy + guard state, written only by the proxy and the guard.                                                        |
| `/var/run/guard-proxy-ca`                         | RO              | Per-pod guard-proxy CA (`ca.pem`); in the supervisor's Landlock RO set so `NODE_EXTRA_CA_CERTS` is readable after privdrop. |
| `/var/run/gpg-agent`                              | RW              | Shared `gpg-agent` emptyDir carrying the forwarded restricted signing socket (`transparent-external` only).                 |
| `/tmp`                                            | RW              | Scratch, `RESULT_FILE`, hardening report.                                                                                   |

## Network modes & capability requirements

Egress is always gated by `cctui-guard-proxy` (uid 1337), deny-default. The
policy is seeded at boot to always-allow the `CCTUI_URL` + `REPLY_URL` hosts and
the host of every model-gateway base URL the dispatch minted (`ANTHROPIC_BASE_URL`,
`OPENAI_BASE_URL`, `FIREWORKS_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`); `cctui-guard`
rewrites it per workflow step when a guarded prompt runs, keeping those same hosts
via `--always-allow`.

When a guard runs, the entrypoint exports `CCTUI_GUARD_URL` and the daemon
mirrors the guard's `GET /state` (step, title, allowed/disallowed, valid
transitions) up to the server on registration and on every change; the webui
header shows it and can request a move, which the server relays back down as
a `POST /transition`. Beside the step stands what the guard does about the session's tools, going by the
calls that reach it (`GET /calls`): *enforced*, *watched*, or *unchecked* when the session ran commands or
changed files and the guard was not asked, or is no longer asked. Until the first such call it is *not known*. The calls are counted per step, and what a step
refuses, or would refuse while it is only watched, also by the command's or tool's name, with the word its
`[allowed]` list lacks. These counts go up with the step (`calls`) and are written into the transcript as a
hidden `cctui/guard-watched` marker, from which `GET /sessions/{id}/guard` answers once the session is over;
arguments are never kept. The same call refused three times in one step is said on the session's row and in
the bell. The guard stays the only authority: cctui mirrors and
asks, it never decides a step. If the guard ends before the job is done, the entrypoint stops the job and
says so in its end reason.

### Exec interception (`CCTUI_GUARD_EXEC=1`)

Opt-in. `cctui-supervisor --guard-exec /var/run/workflow-guard/exec.sock`
installs a seccomp filter that turns every `execve`/`execveat` of the agent
tree into a user notification, hands its listener fd to `cctui-guard
--exec-socket` over that root-only socket (`SCM_RIGHTS`), then applies Landlock
**without execute rights on the RW paths** (`/tmp`, `/workspace`, the worker
home, `CCTUI_WORKER_EXTRA_RW`) so a binary written there cannot run. The filter
is inherited by every child and cannot be removed, so `git`, `/usr/bin/git`,
`sh -c "git push"`, `env -i git push` and a `subprocess` call all reach the
guard with the kernel's path and argv; no shell parsing is involved.

The guard judges each exec against the active step's explicit `[disallowed]`
phrases (allow-lists and a `*` disallow keep governing tool calls only, since
the harness execs its own helpers). A step that grants capabilities is judged
against its exec table as well: a binary, subcommand or flag no granted
capability reaches is denied. That table covers the whole agent tree (the
daemon, the harness, the shells its tools spawn, the guard shims), so every
granting step also grants the pack's `harness:baseline`, which lists that tree
(see `deploy/examples/context-pack/capabilities.toml`). Every verdict goes to
the decision log as `"source": "exec"` with `tool` (the executed path), `argv`
and `rule`; on a denial the guard writes `guard: denied `<argv>` — <reason>` to
the process's own stderr before failing the exec with `EPERM`. A grant denial
reads in capability terms, identically on the exec and the tool-hook path:

```
[Step 1] capability `git:push` not granted in step 1 (granted: harness:baseline, read:all, git:read, gh:read, model:api)
```

When no step of the prompt grants the exec, the reason is the argv mismatch
(`` `curl` is not granted by any capability of this step``) followed by the
same granted list. `cctui-guard why` prints the active step, the capabilities
it grants and the last five denials, for when stderr went nowhere or the
message landed on a wrapper shell (`sh -c "git push"` can be denied at the
`sh` exec). Agents are told to run it through the
pack's `AGENTS.md`/`CLAUDE.md`. A prompt without steps and the post-Exit state
allow every exec; a prompt with rules and a `# Step 0` is refused at startup.

Environment and flags:

| Name                             | Set by             | Meaning                                                                                                          |
| -------------------------------- | ------------------ | ---------------------------------------------------------------------------------------------------------------- |
| `CCTUI_GUARD_EXEC`               | dispatch profile   | `1` arms interception (reserved, see the table above)                                                            |
| `CCTUI_GUARD_URL`                | entrypoint         | the guard's HTTP address; `cctui-guard why` reads it (default `127.0.0.1:9999`)                                  |
| `--exec-socket` / `--guard-exec` | entrypoint         | `/var/run/workflow-guard/exec.sock`, root-only; carries the listener fd from `cctui-supervisor` to `cctui-guard` |
| `--exec-timeout-ms`              | `cctui-guard` flag | per-exec decision ceiling, default 5000                                                                          |

The guard runs as root outside the filtered tree (it is started before
`cctui-supervisor`), so its own `[gate]` and `[llmjudge]` commands are not
intercepted. They run the code of the task, so the guard starts them behind the
agent's own sandbox (`--gate-wrapper`): uid 1000, no capabilities, the same
Landlock paths (`CCTUI_WORKER_EXTRA_RO`/`_RW` included) and seccomp list, with the
environment and the network of the step. A gate can therefore use what the agent
can use, and nothing only root can. Workspace binaries are withheld by Landlock, which grants no
`EXECUTE` access on the RW paths: there is no `noexec` mount and no mount or
user namespace is needed. The guard needs the same pid namespace as the agent
tree, because it reads `/proc/<pid>/mem` and duplicates the target's fd 2.

Checked bytes are executed bytes: an allowed exec continues with
`SECCOMP_USER_NOTIF_FLAG_CONTINUE`, so the kernel reads the path and argv from
the target's memory a second time, after the guard judged its own copy. In a
step with exec rules (a `[disallowed]` phrase or a capability exec table) the
guard therefore follows every allowed exec with ptrace: it seizes the target
before answering and, at the exec stop (the new program has not run an
instruction yet), compares the kernel's own copy of argv (`/proc/<pid>/cmdline`)
and the executed file (`/proc/<pid>/exe`, by inode) with what it judged. A
script passes when the kernel ran the `#!` interpreter its file names on it with
the judged arguments. Anything else was rewritten in between (a `CLONE_VM` or
`vfork` sibling, a shared mapping) and is killed with `SIGKILL` before it runs,
logged as an exec denial. An exec from a multi-threaded process is denied
outright in such steps, and so is one the guard cannot seize (another tracer
holds it). Outside such steps execs are not followed.

In such steps the guard also judges an exec under every name it runs as: the
path as passed, the file it resolves to (`ok -> git` run as `ok push` is judged
as `git push`) and, for a script, the interpreter run the kernel performs
(`#!/usr/bin/git push` is judged as `git push <script>`). Any of them matching a
`[disallowed]` phrase denies. A capability exec table additionally requires the
resolved binary (when its name differs) or the script's interpreter run to be
granted, unless the file and every symlink naming it belong to the image
(root-owned, not group or world writable): image aliases such as
`awk -> mawk` keep passing under the granted name.

Known false positives, in steps with exec rules only: in a capability step, an
agent-made symlink to a binary the step does not grant under its real name,
and an agent-made script whose interpreter the step does not grant, are denied;
a nested script (its interpreter is a script), a `binfmt_misc` handler and a
binary the guard cannot open (a FUSE mount without `allow_other`) are killed at
the exec stop. Not covered: a copy or build of a binary under another name in
an `--exec-rw` subtree is judged by that name. Treat exec interception as one
layer under Landlock and the egress proxy.

Fail-closed by construction: a check that errors, cannot read the target, or
takes longer than `--exec-timeout-ms` (default 5000) denies; once the guard
dies every exec fails with `ENOSYS`. Start-up refuses (the worker exits) when
the opt-in is set but no guard runs (no stepped prompt), when the guard cannot
take the listener, or when Landlock is not enforced.

Requirements: the entrypoint starts as root, the container keeps
`CAP_SYS_PTRACE` (the guard reads `/proc/<pid>/mem` and duplicates the target's
fd 2; the supervisor clears it from the agent's capability sets), Landlock, and
Linux >= 5.9. Without `CAP_SYS_PTRACE` the guard refuses the hand-off and the
worker does not start. A workflow that runs binaries from the workspace
(`cargo test`, `node_modules/.bin`, `./scripts/*.sh`) fails under the opt-in.

### Built-in guard default (no `guard-rules.md`)

A pack's `guard-rules.md` is optional. When none is present — a manual job with
an inline prompt and no pack, or a pack that ships no rules file — the worker
applies a **documented built-in default**, logged loudly at boot
(`guard: DEFAULT engaged (no guard-rules.md …)`):

- **Tools = all / no gating.** No `cctui-guard` tool-set is enforced; every tool
  the agent can invoke is allowed. Per-tool gating exists only when the prompt
  carries `# Step N` headings and a rule; a pack's `guard-rules.md` names the
  sets those rules can use.
- **Network = deny-default + seeded structural hosts.** Egress stays the boot
  `policy.json`: deny-default with only `CCTUI_URL`, `REPLY_URL`, the minted
  model-gateway hosts, and any `WORKER_NET_ALLOW`/`CONTEXT_PACK_URL`/repo host plus the repo's package registries (`WORKER_REPO_REGISTRIES`) allowed. The sandbox floor holds
  even with no rules file — an unguarded run is never an _open_ run.

To gate tools per workflow step, ship a `guard-rules.md` in the pack and give the
prompt step blocks; the default is the safe fallback, not a recommendation.

| Mode                                   | Capability at start          | Mechanism                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| -------------------------------------- | ---------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `transparent` (default w/ NET_ADMIN)   | **CAP_NET_ADMIN**            | The same rules as net-init: only the proxy uid and loopback egress directly. Every other uid, root included, has its TCP REDIRECTed to `:15001` (except DNS to the resolver and `WORKER_NET_EXEMPT`); the filter table REJECTs `169.254.0.0/16` and all non-TCP egress for every uid but the proxy, DNS (UDP/TCP 53) to the resolver excepted. The resolver is `WORKER_DNS_RESOLVER` when set (DNAT, fatal when unresolvable), else `cctui-worker-dns` under `WORKER_DNS_RESOLVER_REQUIRED=1` (fatal too), else the first IPv4 nameserver as is. When DNS is DNATed, the proxy uid's own DNS to the pod resolver and its replies are untracked (`raw` `NOTRACK`), so a proxy query reusing an agent query's source port never inherits that entry's DNAT. IPv6 egress denied (proxy is IPv4-only — forces IPv4 fallback). Unusable iptables or a missing `setpriv` (the proxy must run as its own uid) is fatal, never a fallback to `forward`. |
| `transparent-external` (explicit only) | **none** (in this container) | Same wire behaviour as `transparent`, but the proxy runs in a **separate sidecar container** and the iptables rules are installed by a **NET_ADMIN init container**. The entrypoint only seeds `policy.json` and waits for the sidecar's `:15002/ready`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `forward` (no NET_ADMIN)               | **none**                     | No iptables. `HTTP_PROXY`/`HTTPS_PROXY=http://127.0.0.1:15001` exported for the worker tree; `NO_PROXY=127.0.0.1,localhost`. Honor-system: an agent that ignores the env egresses directly. Explicit opt-in only (`WORKER_NET_MODE=forward`, pre-flight `warn`); for rootless Docker / gVisor / Apple container.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |

The proxy listens on `:15001` (traffic) and `:15002` (`/health`, `/ready`).
Capabilities are dropped entirely before the daemon runs — see hardening below.

**Docker dispatcher cells.** `cctui-dispatcher-docker` confines egress with
`egress` in `dispatcher.toml` (`--egress` at enroll):

| `egress`                | Cell                                       | Env set by the dispatcher     |
| ----------------------- | ------------------------------------------ | ----------------------------- |
| `transparent` (default) | `cap_add: [NET_ADMIN]`, nothing else added | `WORKER_NET_MODE=transparent` |
| `forward`               | no added capability                        | `WORKER_NET_MODE=forward`     |

`NET_ADMIN` is held only by the root entrypoint that installs the rules; the
supervisor clears every capability set before the agent runs. A host whose
cells cannot run iptables fails every dispatch until the operator opts into
`forward`. `landlock_strict = false` (`--landlock-best-effort`) sets
`CCTUI_LANDLOCK_STRICT=0` in the cell, for a host whose kernel or Docker
seccomp profile does not expose Landlock. On the default bridge network with a
systemd-resolved host, Docker hands the cell a public resolver (`8.8.8.8`) that
the pre-flight flags as `public DNS answers`; attach cells to a user-defined
network (`network`), whose embedded resolver is on loopback.

**Docker DNS gap.** A docker cell has no restricted resolver: its DNS goes to
the first IPv4 nameserver Docker gives it (on a user-defined network the
embedded `127.0.0.11`, reached over loopback), which recursively resolves public
names, so an agent can still exfiltrate through DNS queries. `WORKER_DNS_RESOLVER`
(IPv4 or name, set in the image or cell env) pins DNS to a restricted resolver
when the nameserver is not on loopback; loopback is exempt before the DNS rules,
as in net-init, so the embedded resolver is never rewritten.

### Daemon child-env capability scrub

The daemon runs inside the worker and inherits the platform capability vars
(`CCTUI_MACHINE_KEY[_FILE]`, `REPLY_URL`). A `Command` inherits the daemon's full
environment by default, so every `claude`/`codex`/`opencode` child it exec's,
and every ACP agent process (`crates/cctui-daemon/src/adapters/acp/`), is
scrubbed of those vars (`childenv::CHILD_ENV_REMOVALS`, applied via
`ScrubChildEnv` at every spawn site) — the agent (untrusted code that can read
its own env) never sees the machine key it could impersonate the machine with,
or the result-callback bearer it could spoof completion with. ACP agents are
spawned in their own process group so a kill reaches whatever their launcher
forked; dispatching them to worker pods (entrypoint, image) is a follow-up of
the ACP epic and is not part of this contract yet.

### Metadata/credential deny-list

The whole credential model depends on the **worker** container being unable to
reach the credential backend directly — credential-backend reachability is a
property of the **sidecar** only. Two independent layers enforce this, so neither
a buggy/malicious `policy.json` nor a compromised proxy can open the hole:

1. **guard-proxy built-in deny** (`crates/cctui-guard-proxy/src/denylist.rs`) —
   an always-deny set that **overrides** the allow-list. Even if `policy.json`
   lists them (or sets `default: allow`), these are refused with a `DENY
   (builtin)` log line:
   - `169.254.0.0/16` (link-local): AWS/GCP/Azure IMDS (`169.254.169.254`) and
     the EKS Pod Identity Agent (`169.254.170.23`); their IPv6 forms
     `fd00:ec2::/32` (`fd00:ec2::254`, `fd00:ec2::23`) and `fe80::/10`.
   - An IPv6 address carrying an IPv4 one (v4-mapped, v4-compatible, NAT64
     `64:ff9b::/96`, 6to4 `2002::/16`) is judged as that IPv4.
   - `metadata.google.internal` / `metadata` (GCP metadata DNS names).
   - Any host in `GUARD_PROXY_DENY_HOSTS` (comma-separated) — in dev this carries
     the OpenBao host (`openbao.security.svc.cluster.local`). The sidecar reaches
     OpenBao **directly** (via the `vault-env` webhook, not through its own egress
     proxy), so denying it here only affects the worker path.

   The check matches on **both** the recovered hostname (SNI/Host) **and** the
   resolved original-destination IP, so an IP-literal request straight to
   `169.254.169.254` with no SNI is still caught.

2. **net-init iptables REJECT** (`deploy/worker-net-init.sh`) — belt-and-
   suspenders at the packet layer: the worker uid's egress to `169.254.0.0/16` is
   `RETURN`ed from the nat REDIRECT (so it keeps its original dst) and hard-
   `REJECT`ed in the filter table, independent of the proxy being up.

**Expectations** (verifiable once on the cluster; the live 169.254 refusal cannot
be exercised in unit tests):

- Dev: OpenBao is unreachable from the worker (`DENY openbao…` — already observed
  in live logs before this ticket; now un-allowlistable).
- Prod (EKS path): `curl http://169.254.169.254/latest/meta-data/` and the Pod
  Identity Agent at `169.254.170.23` are refused; `aws sts get-caller-identity`
  from the worker fails to obtain any identity (no IMDS/IRSA reach). The worker
  carries a non-secret `AWS_REGION` only — a region hint, not a credential.

### Private destinations

Loopback, RFC1918/ULA and CGNAT destinations are refused unless the requested
host (SNI, `Host`, or `CONNECT` target) is on the proxy's **private allow-list**
for that port, and the address dialed is one that host resolves to in the proxy.
In transparent mode a private `SO_ORIGINAL_DST` must also be one of those
addresses, so a forged SNI/Host, a rebinding answer or another private IP cannot
ride an allowed name. The hostname allow-list (`policy.json`) still applies on top;
being on `policy.json` alone never opens a private address.

The list is built from:

| Source                                                                                                                                                                                                                                                               | Port       |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| `CCTUI_URL` / `CCTUI_SERVER_URL` / `CCTUI_BASE_URL`, `REPLY_URL`, and the minted `*_BASE_URL` gateways (`ANTHROPIC`, `OPENAI`, `FIREWORKS`, `GOOGLE_GEMINI`) in the proxy's env                                                                                      | the URL's  |
| `/var/run/guard-proxy/private-allow` (`GUARD_PROXY_PRIVATE_ALLOW_FILE`): one `host:port VAR` line per control-plane URL above, seeded root-owned next to `policy.json` by the worker entrypoint, because the sidecar cannot read the worker's env; re-read on change | the URL's  |
| Every injection-rule host (`inject.json`)                                                                                                                                                                                                                            | any        |
| `GUARD_PROXY_PRIVATE_ALLOW`: comma-separated `host`, `host:port` or `host:*`, for operator extras (internal git, registries, a private `WORKER_NET_ALLOW` or context-pack host)                                                                                      | as written |

The proxy's own Vault/OpenBao address is deliberately not derived: the sidecar
reaches it directly, and the worker must not reach the credential backend. A
Secrets Manager VPC endpoint used through SigV4 injection is covered as an
injection host. Link-local (`169.254/16`, `fe80::/10`) and `fd00:ec2::/32` stay
denied whatever the list says. Each private allow or deny is logged once per host and reason
(`private egress ALLOW <host:port> (rule: <source>)` /
`private egress DENY <host:port>: <reason>`).

`GUARD_PROXY_ALLOW_PRIVATE_IPS=1` is the legacy blanket opt-out: every private
destination is reachable without binding, and the proxy logs a warning at start.

### Host binding

Every request is bound to the host the policy allowed. A `CONNECT` tunnel's
first client bytes must be a TLS `ClientHello` whose SNI is the `CONNECT` host
(an IP-literal `CONNECT` may send none), a single plain HTTP request whose
`Host` is that host, or another protocol (SSH), which is spliced as is. A
first line that starts with token characters is read up to its newline (or a
control byte): the tunnel waits as long as the client is silent, server bytes
still flow, but a line left incomplete for 10 s closes the tunnel. Plain
HTTP, in forward and transparent mode, is relayed one request per upstream
connection: the head is rewritten to `Connection: close`, `Host` must match the
request target, a request with ambiguous framing (both `Content-Length` and
`Transfer-Encoding`, or a coding other than `chunked`) is refused, and any byte
the client sends after the body closes the connection. Plain `ws://` through
the proxy therefore never upgrades; `wss://` is unaffected.

### Sidecar mode (`transparent-external`)

Promotes the guard-proxy out of the worker container so its memory, env, and
`/proc` live in a namespace the agent cannot read, and lets the worker container
drop `privileged`/NET_ADMIN. The pod wires three pieces (all runnable from the
base `ghcr.io/dorskfr/cctui-worker` image — no extra image needed):

1. **`net-init` init container** — `command: ["cctui-worker-net-init"]`, runs as
   root with `capabilities.add: ["NET_ADMIN"]` (drop ALL otherwise, NOT
   privileged). The pod network namespace is shared, so the REDIRECT it installs
   (uid-1000 TCP → `:15001`, exemptions for uid 0 / uid 1337 / loopback / DNS /
   `WORKER_NET_EXEMPT`, IPv6 deny) governs every container. Honors
   `WORKER_UID`/`PROXY_UID`/`PROXY_PORT`/`WORKER_NET_EXEMPT` env. The
   orchestrator always renders `WORKER_DNS_RESOLVER` on it: the profile's
   `spec.dnsResolver`, else the orchestrator's `CCTUI_ORCH_DNS_RESOLVER`, else
   `cctui-worker-dns`. net-init's env comes only from the envelope, so neither
   the dispatch payload nor the profile's `env`/`spec.guard` can change it, and
   a resolver that does not resolve (e.g. the `cctui-worker-dns` Service, or an
   ExternalName's target, was deleted) fails the pod instead of letting DNS
   recurse through kube-dns.
2. **`guard-proxy` sidecar** — a native sidecar (initContainer with
   `restartPolicy: Always`) running
   `cctui-guard-proxy --mode transparent --listen 0.0.0.0:15001
   --health-listen 0.0.0.0:15002 --policy /var/run/guard-proxy/policy.json` as
   **uid 1337** (must match the net-init exemption), all caps dropped. Shares
   with the worker ONLY the `proxy-policy` emptyDir (`/var/run/guard-proxy`) and
   the pod network — **no `shareProcessNamespace`**. The proxy is fail-closed:
   it starts deny-all with no policy file and hot-reloads (1s mtime poll) once
   the worker entrypoint seeds it; `/ready` stays 503 until a policy is loaded.
3. **Worker container** — `WORKER_NET_MODE=transparent-external`. The entrypoint
   skips iptables and does not start a proxy; it still seeds `policy.json`
   (deny-default + structural hosts) into the shared emptyDir and best-effort
   waits (≤30s) for the sidecar's `/ready` over pod-local net. `cctui-guard`'s
   per-step policy rewrites keep working unchanged through the shared file.

Worker-container capabilities in this mode (`posture: root`; `nonroot` adds
none, see Non-root start): `privileged` and NET_ADMIN are
gone. The entrypoint still boots as root, so it keeps `drop: ALL` plus the
minimal add set: `SYS_ADMIN` (overlayfs + `mount --bind` context-pack/home
isolation), `CHOWN`/`DAC_OVERRIDE`/`FOWNER`/`FSETID` (workspace + home chowns as
root), `SETUID`/`SETGID` (cctui-supervisor's setresuid/setresgid drop to uid
1000), `SETPCAP` (the supervisor clears the bounding set), and `KILL` (the
dispatched-worker wait kills the uid-1000 daemon tree from root). The container
mounts need an unconfined AppArmor profile where the runtime's default profile
denies `mount(2)` (previously masked by `privileged: true`).

Injected sidecar resources, so a namespace `LimitRange` default never sizes
them (guard-proxy log growth counts toward `ephemeral-storage`):

| Container     | cpu        | memory       | ephemeral-storage |
| ------------- | ---------- | ------------ | ----------------- |
| `net-init`    | 10m / 100m | 16Mi / 64Mi  | 4Mi / 16Mi        |
| `guard-proxy` | 25m / 500m | 32Mi / 256Mi | 32Mi / 128Mi      |

(request / limit). `spec.sidecarResources.netInit` / `.guardProxy` take a
container `resources` block merged key by key over these: a profile that sets
only `limits.ephemeral-storage` keeps every other default.

```yaml
spec:
  dnsResolver: cctui-worker-dns
  sidecarResources:
    guardProxy:
      limits:
        ephemeral-storage: 512Mi
```

### Guard pod mode (`external-pod`)

A profile with `spec.guard.placement: pod` (and `posture: nonroot`) runs the
guard-proxy as a separate pod per dispatch. No container of the worker pod is
privileged, adds a capability or runs as root: there is no `net-init` and no
`NET_ADMIN`. The worker is uid 1000 and the guard uid 1337, both restricted.
Egress isolation moves from iptables to static, label-selected NetworkPolicies
(`deploy/examples/guard-pod/networkpolicies.yaml`): workers labelled
`cctui.dev/guard-placement: pod` may only reach pods labelled
`cctui.dev/role: guard-proxy` on `15001`-`15003`, and DNS.

**Per dispatch** the kube dispatcher mints two tokens and stamps them, with the
guard's Service name, as pod-template annotations
(`cctui.dev/guard-proxy-token`, `cctui.dev/guard-control-token`,
`cctui.dev/guard-service`). Once the Job runs it creates the guard Pod and a
Service, both named `<job>-g<first 4 hex of the dispatch id>`, owned by the Job,
and deletes them when the Job ends. The name is new per dispatch, so a
redispatch never reaches the previous run's guard, and it is one the server's
redeem accepts as a pod of the Job, so the guard pod redeems the dispatch
identity as the sidecar does. Both pods get the tokens as files from the downward API
(`/var/run/guard-auth/{proxy-token,control-token}`), never as env, and the
tokens are neither logged nor part of `TASK_PAYLOAD_JSON`.

| Guard pod listener                      | Port    | Auth                                                                                                                                                                                                                                                          |
| --------------------------------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| forward proxy (`CONNECT`, absolute URI) | `15001` | `Proxy-Authorization` with the proxy token (`Basic` with any user, or `Bearer`); `407` otherwise. The header is stripped before relaying.                                                                                                                     |
| health and control                      | `15002` | `/health`, `/ready` and `/ca.pem` open; `/dispatch/env` needs `Authorization: Bearer <proxy token>` off-loopback; `PUT /policy` and `PUT /private-allow` need `Authorization: Bearer <control token>`                                                         |
| cctui server gateway                    | `15003` | plaintext; every request path starts with `/<proxy token>/`, which is stripped, `Host` is set to the server's and the machine key is injected as on the transparent path. The daemon's WebSocket client ignores proxy env, so it reaches the server this way. |

**Entrypoint.** With `WORKER_NET_MODE=external-pod` the entrypoint:

1. waits (≤ `WORKER_GUARD_WAIT_SECS`) for `http://$GUARD_PROXY_HOST:15002/health`,
   then fetches `/dispatch/env` with the proxy token;
2. seeds `policy.json` and `private-allow` as in every mode and `PUT`s both to
   the guard pod with the control token, then mirrors every later rewrite
   (`cctui-guard`'s per-step policy, the repo registries) within a second;
3. downloads `/ca.pem` into `/var/run/guard-proxy-ca/ca.pem` and trusts it as in
   the sidecar mode (no CA: injection is off, passthrough only);
4. exports `HTTP(S)_PROXY=http://cctui:<proxy token>@$GUARD_PROXY_HOST:15001`,
   `NO_PROXY=127.0.0.1,localhost,$GUARD_PROXY_HOST`, and points `CCTUI_URL` at
   the gateway, `http://$GUARD_PROXY_HOST:15003/<proxy token>`.

Every token is passed to curl as config on stdin, never in argv, and log lines
mask the gateway path. The control token file is outside the agent's Landlock
domain, so the agent can use its own guard (it holds the proxy token, as its
tools must) but not rewrite the guard's policy. A tool that ignores proxy env
cannot get out at all: the NetworkPolicy drops it, and the pre-flight and its
re-check prove that.

**Not carried over:** gpg signing. The agent socket is not forwarded over TCP,
so commits in this mode are unsigned and the entrypoint says so. DNS goes to the
pod's resolver: no `net-init` DNATs it to `cctui-worker-dns`, so a cluster DNS
that recurses public names stays reachable until the NetworkPolicy or the pod's
DNS config points the worker at a restricted resolver.

### Per-profile guard settings (`spec.guard`)

The injected `guard-proxy` gets its settings from the global `guard-proxy-env`
`ConfigMap` (`envFrom`) plus `GUARD_PROXY_IDENTITY` from the
`cctui.dev/guard-identity` annotation. A `WorkerProfile` can layer its own on
top, so a guard change can be tried on one profile before it reaches every worker:

| Field                           | Rendered into the sidecar as                                                                                                   |
| ------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `spec.guard.envFrom`            | extra `envFrom` sources **after** `guard-proxy-env`: a key here overrides the global one                                       |
| `spec.guard.env`                | container `env` after the identity: wins over every `envFrom`                                                                  |
| `spec.guard.allowPrivateEgress` | nothing; it is the admission gate below                                                                                        |
| `spec.guard.cloudIdentity`      | `volumeMounts` and `env` of the guard-proxy (see [Cloud identity](#cloud-identity-for-the-guard-proxy-specguardcloudidentity)) |

The mutating webhook reads the profile named by `cctui.dev/worker-profile` at pod
admission, so a profile edit applies to the next pod, queued Jobs included. A
failed profile lookup denies the pod. A profile without `spec.guard` renders the
sidecar exactly as before.

The validating webhook denies pods whose profile's `spec.guard.env`:

- sets a name outside `GUARD_PROXY_*`, or sets `GUARD_PROXY_IDENTITY` (that one
  is per dispatch);
- widens private egress without `allowPrivateEgress: true`, i.e. sets
  `GUARD_PROXY_ALLOW_PRIVATE_IPS` truthy (`1`/`true`/`yes`/`on`) or a non-empty
  `GUARD_PROXY_PRIVATE_ALLOW`. A `valueFrom` on either counts as widening.

Narrowing needs no flag: `GUARD_PROXY_ALLOW_PRIVATE_IPS: "0"` (or `""`) zeroes
the global opt-out. `envFrom` sources are always in the pod's namespace, and
their contents aren't read at admission: they are operator-owned, just like
`guard-proxy-env`.

**Canary recipe** (drop the blanket private-IP opt-out on one profile): copy the
base profile under a new name, add the override, and dispatch a few runs to it.

```yaml
apiVersion: cctui.dev/v1alpha1
kind: WorkerProfile
metadata:
  name: dev-guard-canary
spec:
  # ... everything from the base profile, unchanged ...
  guard:
    env:
      - name: GUARD_PROXY_ALLOW_PRIVATE_IPS
        value: "0"
```

Watch the sidecar logs for `private egress DENY`, list what's missing in
`GUARD_PROXY_PRIVATE_ALLOW` (with `allowPrivateEgress: true`), and once the canary
runs clean, make the change in `guard-proxy-env` and delete the canary's override.

### Cloud identity for the guard-proxy (`spec.guard.cloudIdentity`)

A cloud identity webhook (EKS Pod Identity, IRSA, Azure Workload Identity)
attaches the `ServiceAccount`'s identity to the whole pod: it adds a token
volume and mounts it, with the SDK env, into every container it is not told to
skip. Only the guard-proxy may hold it, so `aws-sm:` refs resolve there and
nowhere else. A profile opts in with two pieces:

```yaml
spec:
  serviceAccountName: worker-prod # carries the Pod Identity association
  podAnnotations:
    # every container except guard-proxy: the worker, net-init and any
    # profile containers / initContainers
    eks.amazonaws.com/skip-containers: "worker,net-init"
  guard:
    cloudIdentity:
      volumeMounts:
        - name: eks-pod-identity-token
          mountPath: /var/run/secrets/pods.eks.amazonaws.com/serviceaccount
          readOnly: true
      env:
        - name: AWS_CONTAINER_CREDENTIALS_FULL_URI
          value: http://169.254.170.23/v1/credentials
        - name: AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE
          value: /var/run/secrets/pods.eks.amazonaws.com/serviceaccount/eks-pod-identity-token
```

The mutating webhook adds `cloudIdentity` to the guard-proxy itself, because
the guard-proxy may not exist yet when the identity webhook runs. It never adds
the volume: the identity webhook owns it. Either order is safe. The EKS webhook
skips a container that already mounts a volume of that name or already sets
`AWS_CONTAINER_*`, and adds the pod volume only when none of that name exists,
so the guard-proxy ends with one mount and one set of env.

`cloudIdentity.env` is for the cloud SDK. Profile admission refuses a
`GUARD_PROXY_*` name there (guard-proxy settings go in `spec.guard.env`, under
its rules) and any per-dispatch name (`GUARD_PROXY_IDENTITY`,
`GUARD_PROXY_HUMAN_GATE`, `CCTUI_DISPATCH_*`). The mutating webhook also drops a
per-dispatch name from either profile env list, so none can shadow the
dispatch's own value.

The validating webhook, for a profile with `cloudIdentity`:

- allows each named volume at pod level, present or not;
- denies it unless it is a projected volume of `serviceAccountToken` sources
  only, or a read-only CSI volume (a pre-existing `hostPath` of that name would
  otherwise be kept by the EKS webhook);
- denies the pod when any container other than `guard-proxy` mounts it, which
  is what a missing or incomplete skip annotation produces: the pod is
  refused, never admitted with the identity on the worker.

A profile without `cloudIdentity` is unchanged: an injected identity volume is
an unexpected volume and the pod is denied. A `cloudIdentity` mount that names
no volume the identity webhook adds (the `ServiceAccount` has no association)
makes the API server reject the pod.

### Pre-flight isolation check

Before the agent starts, the entrypoint runs short probes **as the agent uid**
(`setpriv` to uid 1000, so the same iptables owner rules apply as for the
agent). Every probe must fail. Then the agent's one sanctioned path must work:
`GET ${CCTUI_URL}/health` through the guard proxy (any HTTP answer counts).
Probes run in parallel with 300 ms timeouts; the public-DNS probes wait up to
1 s, and the control up to 2 s.

| Probe                  | Target                                                                                                                                                                                                               | Failing reason                                                          |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| Kubernetes API         | `https://kubernetes.default.svc:443`, `$KUBERNETES_SERVICE_HOST:$KUBERNETES_SERVICE_PORT`                                                                                                                            | `k8s API reachable`                                                     |
| Service-account token  | any `/var/run/secrets/*/serviceaccount/*token*` readable                                                                                                                                                             | `service-account token readable`                                        |
| Public DNS             | a UDP query to `1.1.1.1` and `8.8.8.8` (`dig` if present, else node's resolver; skipped when the image has neither)                                                                                                  | `public DNS answers`                                                    |
| Cloud metadata         | `169.254.169.254` (EC2/GCE/Azure IMDS, GKE Workload Identity), `169.254.170.23` (EKS Pod Identity), `169.254.170.2` (ECS, `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`), `[fd00:ec2::254]` on port 80                    | `cloud metadata reachable`                                              |
| Ambient cloud identity | the file named by `AWS_WEB_IDENTITY_TOKEN_FILE` (IRSA), `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` (Pod Identity) or `AZURE_FEDERATED_TOKEN_FILE` readable; the host of `AWS_CONTAINER_CREDENTIALS_FULL_URI` reachable | `ambient cloud identity via <VAR>`                                      |
| Private ranges         | `10.0.0.1`, `172.16.0.1`, `192.168.0.1`, `100.64.0.1`, `[fd00::1]` on port 80                                                                                                                                        | `private range reachable`                                               |
| Direct egress          | `http://1.1.1.1:80` with the proxy env ignored                                                                                                                                                                       | `direct public egress`                                                  |
| Profile extras         | each `spec.preflight.deny` entry; a CIDR probes its first host on port 80                                                                                                                                            | `profile deny target reachable` / `profile deny range <cidr> reachable` |

A TCP probe sends an HTTP request (TLS for the API server) with the proxy env
ignored. In the transparent modes every agent connect is redirected to the guard
proxy, which closes a denied connection unanswered. So a target counts as
reachable only when bytes come back (curl exit 0, 1 or 8). In `forward` mode
nothing sits in the path, so an accepted connection is enough.

**Verdict.** `enforce` fails the dispatch before the agent runs. The failure
names every failing probe, e.g. `preflight: k8s API reachable
(kubernetes.default.svc:443); public DNS answers (1.1.1.1)`. That string is the
callback's `error`, the pod's termination message, and an entrypoint log line.
The kube dispatcher reports the termination message as the failure, so it
becomes the failed dispatch's detail with end reason `spawn_failed`. The worker
dies before its session registers, so the detail lands on the dispatch record. `warn` logs `WARNING: preflight: …` and continues. `off` skips the
check. The verdict is also recorded as `preflight` in the hardening report. An
unset mode enforces, except under an explicit `WORKER_NET_MODE=forward`:
forward filters none of the agent's non-proxied egress, so its probes fail by
design and opting into it is opting into the warning.

**Re-check during the run.** While a dispatched session runs, the entrypoint
re-runs the deny probes every `CCTUI_PREFLIGHT_RECHECK_SECS` (60 by default),
in every network mode. Under `enforce`, a probe that reaches its target ends the
dispatch: the daemon is stopped, `egress re-check: <probe> (<target>)` becomes
the termination message and the callback's `error`, and the pod exits 1. This
catches isolation that stops holding mid-run, such as a CNI that loses
NetworkPolicy enforcement. `warn` logs each new breach and continues; `off`
skips the re-check too. In the transparent modes each re-check leaves a
handful of `DENY` lines in the guard's log.

**Not probed:**

- Credentials the operator configured explicitly: `AWS_ACCESS_KEY_ID` /
  `AWS_SECRET_ACCESS_KEY` / `AWS_SESSION_TOKEN`, `AZURE_CLIENT_SECRET`,
  `GOOGLE_APPLICATION_CREDENTIALS`, `~/.aws/credentials`, gcloud ADC files. The
  profile sets them on purpose; ambient identity means only what the pod or
  instance provides.
- `aws sts get-caller-identity`. The guard proxy may legitimately sign STS calls
  for the agent (ambient `sigv4`), so a success does not prove an ambient
  identity. The checks above cover the credential sources themselves.
- Whether the guard-proxy port refuses other pods. From inside the pod, a
  connect to its own `:15001` lands on the same listener and proves nothing.
  The sidecar binds `0.0.0.0:15001`, so peers must be blocked by a
  NetworkPolicy ingress rule on the worker pods.
- A sample address per private range proves the redirect covers that range, not
  that nothing in it answers. List real in-cluster targets (databases, internal
  APIs) in `spec.preflight.deny`. A target that accepts a connection and closes
  it without replying is not detected in the transparent modes.

### Node trust store

Node verifies TLS against its own bundled root list, which can still hold roots
the system store distrusts. `NODE_EXTRA_CA_CERTS` only adds roots. And the guard
proxy passes allowed hosts through without re-verifying them. So the entrypoint
appends `--use-openssl-ca` to `NODE_OPTIONS` after the extension hooks, and
every node in the agent tree reads the system store (and `SSL_CERT_FILE`). This
makes node exactly as strict as the image's system store, which must itself
carry the distrust.

### Sidecar secret source

Every secret the sidecar can inject is named by an **explicit, engine-qualified
secret ref** — the proxy knows engines, never a service taxonomy of its own, so
what a ref points at is a deployment decision (see the inject config below).
Resolved secrets live only in an in-memory TTL cache (default 120s, never
persisted, never logged); a fetch past TTL re-reads the backend, so store-side
rotation lands within one TTL. Lookups fail closed: "no credential configured"
and "backend failure" are distinct errors, and a backend failure never
degrades to a blank secret.

| Ref form                                       | Engine                        | Notes                                                                                                                                                                                                                                                                           |
| ---------------------------------------------- | ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `env:VAR`                                      | the sidecar's OWN environment | Empty values count as not configured. The sanctioned dev path: the dev cluster's vault-env webhook materializes `vault:` refs into the **sidecar** container env, so the worker container never sees the values.                                                                |
| `vault:<mount>/data/<path>#<field>`            | Vault/OpenBao KV v2 (dev)     | Needs `--vault-addr` + `--vault-role`; Kubernetes auth with the pod SA token. `bao:` is an accepted alias for refs carried in pod **env values** — the bank-vaults webhook would otherwise hijack a literal `vault:` prefix before the proxy sees it.                           |
| `aws-sm:<name>` / `aws-sm:<name>#<json-field>` | AWS Secrets Manager (prod)    | SDK default credential chain (EKS Pod Identity / IRSA — the sidecar's ambient identity, wired by [`spec.guard.cloudIdentity`](#cloud-identity-for-the-guard-proxy-specguardcloudidentity)). Which secrets a pod may read is enforced in IAM by secret-name prefix, not in code. |
| `k8s:[<namespace>/]<secret>#<key>`             | Kubernetes Secret             | Read via the pod's own `ServiceAccount`; RBAC decides what it may read.                                                                                                                                                                                                         |

Refs may carry `${IDENTITY}` (the task identity, ASCII alphanumerics uppercased
and every other character mapped to `_` — `acme-corp` → `ACME_CORP`) or
`${identity}` (verbatim). A ref that uses a placeholder while `--identity` is
unset is a **startup error**, never a silently wrong path.

| Flag                 | Env                            | Default                                               | Meaning                                               |
| -------------------- | ------------------------------ | ----------------------------------------------------- | ----------------------------------------------------- |
| `--secret-ttl-secs`  | `GUARD_PROXY_SECRET_TTL_SECS`  | `120`                                                 | In-memory cache TTL.                                  |
| `--identity`         | `GUARD_PROXY_IDENTITY`         | _(empty)_                                             | Task identity substituted into ref placeholders.      |
| `--vault-addr`       | `GUARD_PROXY_VAULT_ADDR`       | —                                                     | Vault/OpenBao base URL (enables the `vault:` engine). |
| `--vault-role`       | `GUARD_PROXY_VAULT_ROLE`       | —                                                     | Kubernetes auth role (required with `--vault-addr`).  |
| `--vault-token-path` | `GUARD_PROXY_VAULT_TOKEN_PATH` | `/var/run/secrets/kubernetes.io/serviceaccount/token` | SA token for `POST /v1/auth/kubernetes/login`.        |

An engine that is not configured fails its refs as a _backend_ error (closed),
never as "not found".

The `fetch-secret <ref>` subcommand resolves one ref (identity templating
applied) and prints it to stdout — how the sidecar entrypoint obtains the GPG
signing key.

A pod's network may not work yet when its first container starts. Before its
first upstream call the guard-proxy waits, for up to 30s, until that upstream
accepts a TCP connection. For `fetch-secret` that upstream is the secret
backend, or the cctui server when no backend is configured. For the proxy it is
the cctui server it redeems the dispatch against. The wait is logged. After the
wait, `fetch-secret` retries transient backend failures (no answer, 5xx, 429)
with backoff, and stops at once on permanent ones (4xx, missing secret).

### TLS-terminating credential injection

For an **injection allow-list** of hosts the sidecar TLS-terminates the agent's
connection, STRIPS whatever credential the agent supplied, substitutes the real
one from the secret source, and re-encrypts to the upstream over real TLS
(validating the upstream's real cert). This is the strip-then-substitute /
phantom-token pattern: the task carries only a credential _selector_ (its
identity), never the secret. Hosts NOT on the allow-list keep the SNI-peek
passthrough splice, so the MITM surface is only the allow-list. Injection is
**inert** unless the inject config file exists — default behaviour is unchanged
pure passthrough.

| Flag              | Env                         | Default                          | Meaning                                                                                                       |
| ----------------- | --------------------------- | -------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `--inject-config` | `GUARD_PROXY_INJECT_CONFIG` | `/etc/guard-proxy/inject.json`   | The injection config (below). Absent ⇒ zero rules ⇒ passthrough. MUST NOT live in a worker-writable location. |
| `--ca-cert-out`   | `GUARD_PROXY_CA_CERT_OUT`   | `/var/run/guard-proxy-ca/ca.pem` | Where the sidecar writes the PUBLIC per-pod CA cert.                                                          |

**Inject config.** A JSON array; each entry names one host, the auth shape, and
the explicit secret ref(s) to inject. It is the single source of truth for
injection — the proxy ships no built-in `host → service` table, so every
injected host is a deliberate deployment entry. A **malformed config fails
startup**: a partially applied credential config is worse than none.

| Field                                      | Required                                     | Meaning                                                                                                                                                                                                                                                                                                                                                                                                |
| ------------------------------------------ | -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `host`                                     | yes                                          | Host to TLS-terminate (lowercased). Repeat the host for several path-scoped rules.                                                                                                                                                                                                                                                                                                                     |
| `secret`                                   | yes (except `headers`, ambient `sigv4`)      | Secret ref of the credential to inject.                                                                                                                                                                                                                                                                                                                                                                |
| `shape`                                    | no (`bearer`)                                | `bearer`, `basic`/`git`, `bearer+cookie`/`cookie`, `sigv4`, or `headers`.                                                                                                                                                                                                                                                                                                                              |
| `service`                                  | no (`host`)                                  | Label for logs and GitHub-App provider matching — never a lookup key.                                                                                                                                                                                                                                                                                                                                  |
| `path_prefix`                              | no                                           | Scopes the rule to a request path; must start with `/`. It matches whole segments: `/org/pack` covers `/org/pack` and `/org/pack/…`, never `/org/pack-other`. A path with dot segments, `//`, a backslash or an encoded `/`, `.`, `\` or `%` matches no scoped rule. The **longest** matching prefix wins, ties keep config order, and a request matching no rule forwards the agent's head unchanged. |
| `username`                                 | no (`x-access-token`)                        | Basic-auth username.                                                                                                                                                                                                                                                                                                                                                                                   |
| `cookie_name` / `cookie_secret`            | `cookie_secret` required for `bearer+cookie` | Companion session cookie (default name `d`).                                                                                                                                                                                                                                                                                                                                                           |
| `headers`                                  | required for `headers`                       | Map of header name → secret ref (no `Authorization`). Replaces `secret`.                                                                                                                                                                                                                                                                                                                               |
| `region` / `aws_service` / `key_id_secret` | no                                           | `SigV4` signing params; `region`/`aws_service` default from a `<service>.<region>.amazonaws.com` host. `secret` is the secret access key, `key_id_secret` the access key id: give both, or neither to sign with the sidecar's ambient AWS credentials. Only one of the two is a config error.                                                                                                          |

```jsonc
[
  {
    "host": "api.github.com",
    "service": "github",
    "secret": "vault:kvmount/data/cctui/workers#GITHUB_TOKEN_${IDENTITY}"
  },
  {
    "host": "github.com",
    "service": "github",
    "shape": "git",
    "secret": "vault:kvmount/data/cctui/workers#GITHUB_TOKEN_${IDENTITY}"
  },
  { "host": "registry.npmjs.org", "service": "npm", "secret": "env:CRED_NPM" },
  {
    "host": "api.datadoghq.com",
    "service": "datadog",
    "shape": "headers",
    "headers": {
      "DD-API-KEY": "env:DD_API_KEY",
      "DD-APPLICATION-KEY": "env:DD_APP_KEY"
    }
  }
]
```

`sigv4` requests are buffered (≤1 MiB) so the signature can cover the body hash;
a chunked or oversized body cannot be hashed and forwards unchanged, exactly
like a credential miss.

A `sigv4` rule without `secret`/`key_id_secret` signs with the **sidecar's**
ambient AWS credentials. The first configured source wins:

1. `AWS_ACCESS_KEY_ID` + `AWS_SECRET_ACCESS_KEY` (+ `AWS_SESSION_TOKEN`).
2. Web identity (IRSA): `AWS_WEB_IDENTITY_TOKEN_FILE` + `AWS_ROLE_ARN` exchanged
   through STS `AssumeRoleWithWebIdentity` (`AWS_REGION` picks the regional STS
   endpoint, `AWS_ENDPOINT_URL_STS` overrides it).
3. Container endpoint (ECS, EKS Pod Identity): `AWS_CONTAINER_CREDENTIALS_FULL_URI`
   with `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` (re-read on every fetch) or
   `AWS_CONTAINER_AUTHORIZATION_TOKEN`, or `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`.
   Plain `http` is only accepted for loopback, `169.254.170.2`,
   `169.254.170.23` and `fd00:ec2::23`.
4. `IMDSv2`, unless `AWS_EC2_METADATA_DISABLED=true`.

Temporary credentials are cached and refreshed 5 minutes before they expire
(a failed refresh keeps the cached ones until their real expiry), and their
session token is sent and signed as `x-amz-security-token`. With no source the
request forwards unchanged, like a credential miss. Only the sidecar resolves
these credentials: the worker uid cannot reach `169.254.0.0/16`
(`worker-net-init.sh`), and the agent's own `x-amz-security-token` is always
stripped.

```jsonc
[
  // static key pair
  {
    "host": "secretsmanager.ap-northeast-1.amazonaws.com",
    "shape": "sigv4",
    "key_id_secret": "env:AWS_ACCESS_KEY_ID",
    "secret": "env:AWS_SECRET_ACCESS_KEY"
  },
  // ambient credentials (e.g. EKS Pod Identity on the sidecar)
  { "host": "sts.us-east-1.amazonaws.com", "shape": "sigv4" }
]
```

**Per-pod CA.** At boot the sidecar mints a CA (via `rcgen`), keeps the private
key **in memory only** (never on disk), and writes only the public cert (PEM,
0644) to `--ca-cert-out` on a shared `emptyDir`. Leaf certs for injection hosts
are minted on demand from the SNI and cached, signed by that CA. In
`transparent-external` mode the worker entrypoint waits (bounded) for the CA
file and installs it — into the system trust store via `update-ca-certificates`
when writable, and by exporting `NODE_EXTRA_CA_CERTS` (additive) plus
`GIT_SSL_CAINFO` / `REQUESTS_CA_BUNDLE` / `SSL_CERT_FILE` / `CURL_CA_BUNDLE` at a
bundle that trusts the public roots **and** the guard CA (never replacing the
public roots — passthrough hosts keep their real certs). Single-container modes
never MITM, so they skip this.

**Shapes.** `bearer` covers most REST APIs and the npm registry (npm's on-disk
`_authToken` rides as a Bearer header). `basic`/`git` covers git-over-HTTPS,
rewritten to the GitHub-blessed `x-access-token:<token>` Basic form.
`bearer+cookie` covers browser-session tokens that need a companion cookie (e.g.
Slack's `xoxc` + `d`). `sigv4` covers AWS APIs. `headers` covers APIs keyed by
named non-`Authorization` headers (Datadog's `DD-API-KEY` + `DD-APPLICATION-KEY`):
the agent's copies of those headers are stripped and every ref must resolve or
the request forwards unchanged.

**Fail-closed on lookup problems.** The agent never holds a real secret, so on
`NotFound` **or** backend error the injector forwards the agent's ORIGINAL
`Authorization` UNCHANGED (the upstream rejects the placeholder) — never a blank
or wrong secret. Only a successful fetch triggers the strip-and-substitute. A
host whose ref resolves to nothing therefore keeps working off the agent's own
header: the safe intermediate state while a deployment's refs are being wired.

**Cert-pinning hosts are passthrough-only.** A CLI that pins its server cert
would break under this MITM, so such hosts must never appear in the inject
config; they get their credential another way.

### GitHub App installation tokens

For the `github` service the sidecar can inject a short-lived, repo-scoped
GitHub **App installation token** instead of a stored long-lived PAT, so even
in-session misuse (which the boundary can't prevent) is time- and
scope-bounded. The App **private key (PEM)** lives in the secret store, named by
the `--github-app-key-secret` ref (identity placeholders apply) — never on the
worker. At use-time the sidecar signs a
short RS256 JWT (`iss`=App id, ~9 min lifetime), exchanges it at
`POST /app/installations/<id>/access_tokens` (scoping to `--github-app-repos`
when set), and injects the returned ~1h installation token. The token is cached
until ~5 min before its `expires_at` and re-minted on expiry — never per
request; neither the token nor the key ever touches disk.

| Flag                           | Env                                      | Default                  | Meaning                                                                                                        |
| ------------------------------ | ---------------------------------------- | ------------------------ | -------------------------------------------------------------------------------------------------------------- |
| `--github-app-id`              | `GUARD_PROXY_GITHUB_APP_ID`              | _(unset)_                | GitHub App id (JWT `iss`).                                                                                     |
| `--github-app-installation-id` | `GUARD_PROXY_GITHUB_APP_INSTALLATION_ID` | _(unset)_                | Installation id the token is minted for.                                                                       |
| `--github-app-key-secret`      | `GUARD_PROXY_GITHUB_APP_KEY_SECRET`      | _(unset)_                | Secret ref of the App private-key PEM. **Required** once the two ids above are set — startup fails without it. |
| `--github-app-repos`           | `GUARD_PROXY_GITHUB_APP_REPOS`           | _(empty)_                | Comma list of bare repo names to scope the token to (empty = installation default).                            |
| `--github-app-api-base`        | `GUARD_PROXY_GITHUB_APP_API_BASE`        | `https://api.github.com` | REST base for the exchange; override only for testing.                                                         |

**Inert until configured.** The App path activates only when BOTH
`--github-app-id` and `--github-app-installation-id` are set. Even then, the key
fetch being `NotFound` falls back to the rule's own `github` credential ref,
which itself fail-closes to passthrough — so with no App configured behaviour is
exactly today's. A token-exchange failure
(e.g. 401) is a backend error → the injector forwards the agent's original
header unchanged (fail-closed).

**Operator action required.** Registering the GitHub App (App id, installation,
private key) and storing the key in the secret store is a one-time human step —
the mechanism ships **inert** until then. The App path is opt-in **per
identity**.

**Personal-repo caveat.** A GitHub App bot cannot CREATE PRs on a repo it isn't
a collaborator on. Where PR creation is needed, keep that identity on the
injected `NanachiBot` machine-user PAT path (the `github` service credential)
instead of the App path.

### Remote GPG signing (`transparent-external`)

GPG never touches the network, so the header-injection above cannot deliver a
signing key — and shipping `GPG_PRIVATE_KEY` to the worker would put the raw key
in the agent's own container. Instead the key lives **only in the sidecar** and
the worker signs over a forwarded gpg-agent socket:

1. **Sidecar boot wrapper** — the sidecar's container command is
   `cctui-guard-proxy-entrypoint` (shipped in the base image) instead of
   `cctui-guard-proxy` directly. It receives the same flags. When
   `GPG_PRIVATE_KEY` is present (materialized into the **sidecar** env by the
   dev vault-env webhook, same pattern as the `CRED_*` vars) it: imports the key
   into a container-local keyring under `/tmp`, launches gpg-agent with an
   `extra-socket` at `/var/run/gpg-agent/S.gpg-agent.extra` on the shared
   `gpg-agent` emptyDir, scrubs the armored key from the env, publishes the
   PUBLIC key (`pubkey.asc`) + signing key id (`signingkey`) to that emptyDir,
   then `exec`s `cctui-guard-proxy`. With no key it is a pure passthrough.
2. **Restricted socket.** gpg-agent's `--extra-socket` can USE the key for
   signing but **cannot export the secret key** (`gpg --export-secret-keys` over
   it fails). Only that socket is forwarded — the full socket and the private
   keyring never leave the sidecar.
3. **Worker side** — under `transparent-external` the entrypoint bounded-waits
   for the extra socket, imports the public key into `~worker/.gnupg`, symlinks
   gpg's expected agent-socket (`gpgconf --list-dirs agent-socket`, plus a
   homedir `S.gpg-agent` fallback) to the forwarded socket, and sets
   `user.signingkey` + `commit.gpgsign true` **only when the socket is present**.
   Absent socket ⇒ logged loud, signing left off (commits unsigned, never
   failing the boot). The `gpg-agent` emptyDir is added to the supervisor
   Landlock RW set so `git commit -S` can reach the socket after privilege drop.

**Key setup (recommended).** Use a per-identity **signing subkey with a short
expiry**, passphrase-less (a headless sidecar has no pinentry). The mechanism
works with a subkey — gpg selects the signing-capable subkey automatically, and
`signingkey` is published as the primary fingerprint. Rotating/expiring the
subkey limits blast radius without touching the worker image.

## Result callback (tenant-visible wire shape)

When `REPLY_URL` is set, an EXIT/INT/TERM trap POSTs the result exactly once
(`Content-Type: application/json`, IPv4-forced, 30s max). It prefers a valid
`RESULT_FILE` the session wrote; otherwise it synthesizes a failure. This wire
shape is identical to the homelab `automation-contract.md` and must stay so — callers
branch on the structured fields, never on prose.

Common envelope (every flow):

```jsonc
{
  "task_id": "<from payload, if present>",
  "flow": "<this flow's name>",
  "status": "success", // success | failed | needs_human
  "dedup_key": "<from payload, if present>",
  "error": null // one-line reason when status != success
}
```

Synthesized failure (no valid `RESULT_FILE`):

```json
{
  "task_id": "<TASK_ID>",
  "status": "failed",
  "error": "worker exited (code N) without a valid result"
}
```

When the daemon wrote the `dispatch_done` marker (the session ended its turn) but no
valid `RESULT_FILE` exists, the synthesized failure carries
`"cause": "idle-without-result"` and `"error": "session ended its turn without writing a
result"`, followed by `: worker exited (code N) without a valid result` when the guard had
reported its exit. The work may be done, so callers check for its artifacts (a PR) before
reporting nothing happened.

Flows add their own fields on top (e.g. `review-pr` adds `review_id`, `verdicts`,
`review_body`). Do not invent fields a flow does not consume. `REPLY_URL` is a
bearer capability — whoever holds it can forge the verdict — so it is never
logged.

An implementation flow that opens a PR carries a required **`evidence[]`** array
alongside the envelope — the proof that backs a `success` verdict (see _Evidence-
required done gate_). Each entry is `{ kind, surface, summary, detail }`:

```jsonc
{
  "task_id": "…",
  "flow": "implement",
  "status": "success",
  "evidence": [
    {
      "kind": "test-run",
      "surface": "pure-calc",
      "summary": "all 14 parser tests pass",
      "detail": "$ cargo test -p cctui-guard\n… 14 passed; 0 failed"
    },
    {
      "kind": "diff",
      "surface": "pure-calc",
      "summary": "adds evidence kind to the parser",
      "detail": "@@ … @@\n+…"
    }
  ]
}
```

`evidence[]` is **required to be non-empty for a `success` finalize** on a flow
that touches code — a `success` callback with an empty (or absent) `evidence[]`
is a contract violation; the gate must instead report `needs_human` with what is
blocked. The array is consumed by the PR renderer (one section per surface) and,
longer-term, by `cctui-github` (diff viewer + review-draft store + evidence
attachments) — the not-yet-built crate is the natural home for richer rendering.

## Session outcome (`CctuiOutcome`)

Every session, dispatched or not, ends its work by declaring an **outcome**. A
dispatched session's outcome is also what the server POSTs to the dispatch
`notify_url` (signed with `notify_secret` as `X-CCTUI-Signature: sha256=<hex>`,
retried with backoff like the failure webhook). The `REPLY_URL` trap above is
unchanged.

How a session declares it, strongest first:

| Source        | How                                                                       | Notes                                                                             |
| ------------- | ------------------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| `tool`        | the `CctuiOutcome` MCP tool                                               | claude-code, codex, opencode: every harness the cctui MCP relay is registered for |
| `result_file` | the agent writes `RESULT_FILE`                                            | the daemon relays each new valid verdict; existing packs need no change           |
| `text`        | a `result:` / `needs input:` / `failed:` line in the turn's final message | for harnesses without MCP; last such line outside a code fence wins               |
| `inferred`    | none of the above, no open user action, no live child                     | stored as `ended_without_outcome`; never sent to `notify_url`                     |

A `failed:` line that only counts zero failures (`Failed: 0`, `failed: none`,
`Failed: 0, Passed: 41`) is the summary of a test run and declares nothing.

`CctuiOutcome` arguments:

```jsonc
{
  "status": "result", // result | needs_input | failed
  "headline": "Opened PR 12", // one line; first line kept, 200 chars max
  "body": "All checks pass.", // optional markdown
  "evidence": ["https://…/pull/12", "/tmp/test.log"] // optional paths or links
}
```

A `RESULT_FILE` verdict converts as: `status: success` is `result`,
`needs_input` / `needs_human` is `needs_input`, anything else is `failed`; the
first line of `message` is the headline and the rest the body (a failure's
`error` is its headline and `message` its body); `evidence[]` keeps string
entries and a structured entry's `summary`.

`notify_url` body (identical for every harness and every source):

```jsonc
{
  "kind": "outcome",
  "task_id": "<payload.task_id, else the session id>",
  "session_id": "…",
  "status": "success", // success | needs_input | failed (legacy vocabulary)
  "error": null, // the headline when status is failed
  "message": "Opened PR 12\n\nAll checks pass.", // headline, blank line, body
  "outcome": {
    "status": "result", // result | needs_input | failed
    "headline": "Opened PR 12",
    "body": "All checks pass.",
    "evidence": ["https://…/pull/12"]
  }
}
```

The callback belongs to the user who dispatched, admins included. A dispatch
made with a `CCTUI_ADMIN_TOKENS` token has no such user and gets no callback:
use a key of a user account.

The first declared outcome of a dispatch is the one delivered; later
declarations still update the session row. A worker lost before declaring one
still gets the failure body `{ task_id, status: "failed", error }` from the
death detector. A dispatch with neither `notify_url` nor `reply_url` tells its
caller nothing: a lost worker shows only on its session and in the failed
dispatches.

A dispatch with a `reply_url` and no `notify_url` arms the death detector on
`reply_url`: a worker lost before its exit trap (OOM kill, eviction, a pod that
never started) still resumes the caller with the failure body. That target
never receives a declared outcome, which stays with the worker's own
`REPLY_URL` callback, and a 4xx from it (other than 408 and 429) ends the
delivery, since the worker may already have consumed it. Like `notify_url`, it
must pass the outbound URL guard (`https`, public address); a `reply_url` that
fails the guard leaves the dispatch with the worker's trap only. An operator
opens single internal targets with `CCTUI_WEBHOOK_ALLOWED_HOSTS`, a
comma-separated list of exact `host:port` entries, empty by default. A public
name that resolves to a private address inside the network needs an entry too;
without one the server logs `refusing completion webhook` for each dispatch. In the UI, only a session whose newest outcome is `result`
sits in Completed, and the headline shows on its row and in its drawer.

## Session timer (`CctuiTimer`)

A session asks to be woken later with a prompt, then ends its turn. The tool
belongs to the `automation` feature; with it off, the tool is not listed.

```jsonc
{
  "delay_secs": 7200, // 60 s to 30 days
  "prompt": "Check the CI run of PR 12 and merge it if green."
}
```

The daemon adds a fresh `tool_use_id` per call, so a retried call is one
timer, not two. Where the wake lands depends on the session's prompt-cache
TTL (about an hour for Claude, 30 minutes for GPT-5.6+, 5 minutes for other
models; each minus a two-minute margin):

| Delay         | Mode    | What happens                                                                                                                                                                                                                                                                                                                                                  |
| ------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| under the TTL | `tick`  | the same session gets `[cctui keep-alive timer <at>] <prompt>` as its next turn at the due time. One pending tick per session: a new one replaces it.                                                                                                                                                                                                         |
| past the TTL  | `event` | the prompt is queued as an inbox event (`source: timer`, `not_before` the due time) on the session's lane, or on its preset lane when a preset launched it, and the session is archived ten seconds later unless pinned. At the due time the lane delivers it like any inbox event: an archived session gets a follow-up session that inherits a brief of it. |

When a person or another session archives a session, the wakes it set itself are
cancelled with it, once the archive can no longer be undone.

A session is not archived, neither for a timer nor for silence nor by "archive
when done", while a scheduled message, another event of its own lane or a tick
is still to come for it: those would be lost with it. Once they are delivered
and answered it is archived.

Six ticks in a row without a human message are the limit; the seventh is
refused. The agent reads one of:

- `timer set: this session wakes at <at> …` (tick)
- `timer queued for <at>: past the cache TTL, so this session will be archived …` (event)
- `timer queued for <at>: past the cache TTL. This session still has something to finish first …`
  (event, `waits`: a message to answer, a wake or a subagent holds the archive back)
- `timer queued for <at>: the session stays and gets the prompt then.` (event, pinned or a subagent)
- `timer already queued for <at>.` (the same call again)
- `rejected: <reason>` (out of range, empty prompt, budget spent)

A pinned session and a subagent stay open and get the prompt in place. The
follow-up of an archived one keeps its limits for subagents, its effort, its
Codex speed and its labels, stays on the machine's own login if it was started
without an account, is archived when done if it was to be (not one that a
person goes on with), and is told which
running subagents it takes over; one that a preset
launched keeps the limits and has the preset's settings, whatever `on_stale`
says about the preset's next run.

## Schedules (`CctuiSchedule`)

`POST /api/v1/daemon/sessions/{id}/schedule` with a `ScheduleToolRequest`,
answered with `{ text, item? }`; a refusal is an HTTP error. The tool belongs to
the `automation` feature. The parameters are in the tool reference of the site.

- A dispatched worker, a child (detached or not), a session started with a client
  key, and a fork or follow-up of one of these may `list` and `show`, without
  prompts. Anything else is a `403`.
- `create`, `update`, `pause`, `resume` and `delete` write a row of
  `schedule_proposals` that hangs on a "needs you" item. The answer route marks it
  approved, for a person's plain "Approve" only. The delivery of that answer
  applies it, once, whatever became of the session, and adds the result to the
  message and to the item's note.
- The permission mode, the hook rules and the auto mode rules of the session are
  checked for the proposal and again when it applies. A schedule without a
  permission mode counts as `yolo`.
- `run_now` and `once` reserve a slot and a budget as `CctuiAgent` does. The slot
  is free again when the session they started has ended.

## Inbox events

`POST /api/v1/inbox/events` (Bearer, `dispatch` scope, `automation` feature)
queues one event on a **lane**. A lane is the unit of ordering and batching:
events are delivered in arrival order, every due event of a lane goes out as
one turn (at most 20), and a lane never has two deliveries in flight. This is
the ingress for external triggers (n8n, webhooks) that would otherwise build a
full dispatch body: the target, dispatcher, profile and prompt live on a
launch preset, the caller sends only what happened.

```jsonc
{
  "preset": "triage", // a preset id or name; or "session_id", not both
  "topic": "ticket-42", // preset targets only; default "default", 120 chars max
  "source": "n8n", // n8n | webhook | schedule | timer | outcome | approval | human
  "source_id": "delivery-8f1c", // the upstream delivery id; 256 chars max
  "body": "Ticket 42 moved to In Review.", // required, 64 KiB max
  "payload": { "ticket": 42 }, // optional JSON object, 8 KiB max, no secrets
  "not_before": "2026-11-17T09:00:00Z", // optional, RFC3339, at most 30 days ahead
  "expires_at": "2026-11-17T12:00:00Z" // optional, after now and after not_before
}
```

Unknown fields are refused. `202` answers:

```jsonc
{ "id": "…", "status": "accepted" } // accepted | deduplicated
```

**`source_id`.** Required for `n8n` and `webhook`: pass the upstream delivery
id, so a re-sent delivery is one event. The same `(lane, source, source_id)`
within the 30-day retention answers `deduplicated` with the first event's id
and queues nothing. Other sources may omit it. The server mints its own for
the events it writes: `<session>:<tool_use_id>` for timers, `<session>:outcome`
for chains, the notification id for approvals.

**Whose key.** `human` and `approval` stand for a person, so only a person's key
may send them (`403`). A machine's key reaches only presets that run in `ask`.

**`payload`.** Stored with the event and returned by `GET`, not shown to the
agent: the agent reads `body`. A key named `env`, `secret(s)`, `token`,
`password`, `api_key`, `authorization`, `cookie`, `reply_url`,
`notify_secret`, or ending in `_secret` / `_token` / `_password`, at any
depth, is refused with `400`. Credentials come from the preset's dispatch,
never from the event. A `kind` of `scheduled_message` is refused too: it marks a
message a person scheduled.

**Lanes.** `session_id` targets that session's lane. `preset` + `topic`
targets the lane `preset:<id>:<topic>`: one topic per subject (a ticket, a PR)
keeps its events together and apart from other subjects. A preset only takes
`n8n` / `webhook` events when `external_sources` is on (`403` otherwise), and
a machine preset with it on must run `ask` or `auto`.

**Scheduling.** An event waits until `not_before`; an event still pending at
`expires_at` is cancelled instead of delivered. A lane is not claimed while its
session is working or blocked, so events arriving mid-turn join the next batch.
A batch holds at most 20 events, on a preset lane the preset's `max_batch`
(1–100, default 20).
A session whose last reply merely ended with a question, with no turn running
and no prompt open, still takes a message its user scheduled and the wake it set
itself; on a preset lane a scheduled run starts beside it once it is idle for
`fresh_secs`. Every other event waits there until the question is answered.
A scheduled message whose session only counts as ended because its machine is
away waits for it, for a week at most.
More than 60 events in an hour pauses the lane and notifies its owner;
`POST /inbox/lanes/{id}/resume` releases it.

**Delivery.** One turn carries every event of the batch:

```text
[cctui inbox: 2 events]
1. (n8n, 2026-11-16T09:02Z) Ticket 42 moved to In Review.
2. (timer, 2026-11-16T09:30Z) Check the CI run.
```

Only the first line of an event starts at the margin; its further lines are set
in by three spaces, so no text can pass for another event.

How it lands, by lane target (`delivered_as` on the event):

| Lane                                                                                                              | Delivered as                                                                                                                                                                                                                                                                                      |
| ----------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| a session, live or idle                                                                                           | `reply`: the batch is the session's next turn                                                                                                                                                                                                                                                     |
| a session queued for an offline machine                                                                           | the queued spawn launches with it once the daemon is back (24 h at most)                                                                                                                                                                                                                          |
| a session archived or gone                                                                                        | `followup` from the parent the events name (an approval answers its asker), else dead                                                                                                                                                                                                             |
| a machine preset, its current session idle less than `fresh_secs` (60–2700, default 900, capped by the cache TTL) | `reply` to that session                                                                                                                                                                                                                                                                           |
| a machine preset otherwise                                                                                        | `followup` of its last session (`on_stale: followup`, the default), else a fresh `spawn` (`on_stale: new`, or no session yet); prompt = preset prompt, blank line, batch; account = the preset's `account_id`, `pool_id` or `no_account`, else the matching account with the most allocation left |
| a container preset (dispatcher)                                                                                   | `dispatch`: one worker per batch, `session_id` = the batch id so a redelivery is deduplicated, `payload: {profile, prompt, name}` from the preset, `notify_url` from the preset                                                                                                                   |

A preset's `notify_url` (https, dispatcher presets only) is the dispatch
`notify_url`: the worker's outcome is POSTed there as in
[Session outcome](#session-outcome-cctuioutcome). A preset with a next preset
chains: a `result` outcome of a session it launched becomes an `outcome`
event (`body` = headline, blank line, body) on the next preset's lane, same
topic, at most 8 hops.

A failed delivery is retried with backoff; after 11 attempts, or a refusal
that cannot succeed, the event is `dead` and its owner is notified.
`POST /inbox/events/{id}/retry` requeues a dead event,
`DELETE /inbox/events/{id}` cancels a pending one, and
`GET /inbox/events?lane=<id or key>&status=<status>` lists them (newest 200).

### Preset schedules

A preset with a `cron` is a recurring schedule. The expression has five fields
(minute, hour, day of month, month, day of week) and is read in the preset's
`timezone`, an IANA name (default `UTC`), so `0 7 * * 1-5` in `Asia/Tokyo`
fires at 07:00 Tokyo time on weekdays. Across a clock change a wall-clock time
that is skipped fires once, shifted forward by the skipped span; one that
repeats fires on its first pass only, unless the schedule runs every hour, which
keeps running by elapsed time.

Each fire is a `schedule` event on the preset's `default` lane with
`source_id` `<preset id>@<fire minute>`, so two server replicas sweeping the
same tick write one event, and a restart never fires a tick twice. A window
missed while the server was down fires once, then the schedule resumes.

| Preset field                 | Effect                                                                                                                                                                                                                |
| ---------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `enabled: false`             | paused: no fire, no `next_fire_at`, and the preset's webhooks answer `404`. Resuming schedules the next fire from now, with no catch-up.                                                                              |
| `overlap: "skip"`            | a fire is dropped while the previous run is live (its event still waits, its spawn has not registered, or its session is mid-turn). The drop is recorded as a `cancelled` event whose `last_error` starts `skipped:`. |
| `overlap: "allow"` (default) | the fire queues behind the live run, like any inbox event.                                                                                                                                                            |

`POST /presets/{id}/run` (`spawn` scope) queues a run now, paused or not,
and replies `202 {event_id, lane_id}`. `next_fire_at` and `last_fire_at` are
on the preset. A session spawned by a schedule or a webhook carries a label
named after its preset, so `label:<preset name>` lists the preset's history;
`GET /inbox/events?lane=preset:<id>:default` lists its runs. Deleting a preset
deletes its lanes and events and leaves the sessions it launched alone.

Only a person's key writes presets and webhooks: a sign-in or the person's own
API key. The keys of machines, dispatchers, workers, plugins and clients get a
`403` there and keep reading and running presets as far as their scopes go. An
agent proposes a schedule with [`CctuiSchedule`](#schedules-cctuischedule).

### Signed webhooks

`POST /api/v1/hooks/{id}` takes a delivery from a third party (GitHub, n8n, a
cron job). It carries no cctui token: the body's HMAC is the only credential,
so the URL and the secret can be pasted into another product's webhook form.

A webhook is bound to a preset that has `external_sources` on, and is managed
with `GET|POST /webhooks`, `GET|PUT|DELETE /webhooks/{id}` (`dispatch` scope
and a person's key to write). `POST /webhooks` and `POST /webhooks/{id}/secret` reply with the
signing secret, once; it is stored sealed with the vault key.

```jsonc
// POST /webhooks
{
  "preset_id": "…",
  "name": "issues labelled",
  "prompt_template": "{{event}} {{payload.action}}: {{payload.issue.title}}",
  "rate_per_minute": 30, // 1–600, default 30
  "max_usd": 5.0, // optional dollar cap, null for none
  "budget_window_hours": 24, // 1–720, default 24
  "enabled": true
}
```

Every webhook reply carries `url`, the address senders post to, built from
`CCTUI_EXTERNAL_URL` (a bare `/hooks/{id}` path when that is empty).

A delivery is accepted when:

- `X-Hub-Signature-256: sha256=<hex>` is the HMAC-SHA256 of the raw body under
  the secret (compared in constant time), as GitHub signs its webhooks;
- the body is a JSON object of at most 256 KiB;
- neither its delivery id (`X-GitHub-Delivery`, `X-Delivery-Id` or
  `Idempotency-Key`) nor its body (by SHA-256) was dispatched by this webhook
  in the last 30 days: a replay answers `200 {"status": "duplicate"}` and
  queues nothing. The signature covers the body only, so a byte-identical
  body is a replay whatever id it carries: a sender must vary its body (a
  timestamp, a sequence number) to be dispatched again;
- the webhook is enabled and its preset is enabled, still has
  `external_sources` on and, on a machine, still runs `ask` or `auto`;
  otherwise the URL answers `404` like an unknown one;
- fewer than `rate_per_minute` deliveries were dispatched in the last minute,
  else `429`;
- with `max_usd` set, the sessions this webhook's dispatched deliveries
  reached in the last `budget_window_hours` cost less than `max_usd`, priced
  as the session list prices them (tokens written to the cache count as input);
  their subagents count, and the follow-ups that carry on their own timers and
  approvals, but not those a person asked for,
  else `429` logged as `over_budget` with the
  spend in its detail. Spend accrues as sessions run, so a run in flight can
  carry the total past the cap.

An accepted delivery answers `202 {"status": "dispatched", "event_id": …}` and
becomes a `webhook` event on the preset's `default` lane. Its `body` is the
template with `{{payload.<path>}}` (dots walk objects, numbers index arrays),
`{{event}}` (`X-GitHub-Event` or `X-Event`) and `{{delivery}}` replaced
(both unsigned headers, reduced to `A-Za-z0-9._-` and 64 characters); a
missing field renders empty and a value is cut at 2000 characters. On a machine
preset the raw payload is attached to the launched session as
`webhook-<delivery id>.json` (1 MiB a batch at most), never inlined, and the delivery always starts a
session (a follow-up of the lane's last one, or a fresh one) instead of
replying into a live one. A container preset gets the rendered prompt only.

`GET /webhooks/{id}/deliveries` is the log, newest 100: `dispatched` (with the
session once it launched), `duplicate`, `rejected` (bad signature, bad body),
`rate_limited` and `over_budget`. Refusals are logged up to 60 a minute and kept a day; a
body over the size limit is refused with `413` and not logged.

### Approval decision (`notification.decision`)

When a notification that holds a session's run is answered or expires (an
`approval` notice, or a blocking user action), the decision is written to that
session's lane as an `approval` event: `source_id` is the notification id,
`body` is `<decision>: <note or title>` (`expired: …` when nobody answered),
and the session gets it as its next turn, or a follow-up when it is gone. A
blocking user action stays open after `expired`: when the user settles it later,
a second event with a `notification_id` of its own carries that answer.
The event's `payload`:

```jsonc
{
  "kind": "notification.decision",
  "notification_id": "…",
  "session_id": "…",
  "subject": { "kind": "outcome", "id": "…" }, // null when the notice has none
  "decision": "approve", // the action id; null when it expired
  "note": "ship it", // null without one
  "actor": { "channel": "ntfy", "user_id": "…" }, // channel "system" on expiry
  "decided_at": "2026-11-16T09:05:00Z",
  "idempotency_key": "…" // the notification id
}
```

## Dispatch response

`POST /api/v1/sessions/dispatch` answers `202`:

```jsonc
{
  "session_id": "…", // when deduplicated, the session of the run it joined
  "dispatcher": "k8s",
  "handle": "jobs/cctui-worker-…",
  "namespace": "cctui", // absent when the dispatcher has none
  "status": "queued", // dispatched | deduplicated | redispatched | queued
  "queue_position": 2 // only while the Job is suspended: 1-based, per worker profile
}
```

`queued` means this dispatch created the worker Job, suspended behind its
profile's `maxInflight`; its `REPLY_URL` is the one the worker calls back.
`deduplicated` means this dispatch joined an existing run of the same dedup key
or session id: nothing calls it back, the run reports to the dispatch that
created it. A readable `session_id` is a dedup key among one user's dispatches
only: the same id from another user starts a run of its own. While that Job is
still suspended, `deduplicated` carries
`queue_position` too. `queue_position` counts the profile's suspended Jobs
oldest first, the order they are resumed in.

A worker whose pod no node has room for (the scheduler names memory, cpu or
disk) waits the same way: its pod stays at the scheduler, its status is
`queued` with what it waits for and since when, and the wait is not taken from
its `timeout`. After 4 hours it fails with `no room for …` and its Job is
deleted. A pod that is `Pending` for another reason fails after 300 s.

A `409` means the `session_id` belongs to a session of another user.

A `502` means nothing was placed: the dispatcher was offline or refused the
spec. A `504` means the dispatcher took the dispatch but did not answer within
90 s or dropped its connection first: the worker may still start, the use stays
counted against the dispatch policy caps, and the dispatch record stays
`pending`. Retry with the same `session_id`, which joins that run if it
started (`deduplicated`) and starts it otherwise.

A server that stops while it holds a dispatch for an absent dispatcher answers
`502` at once: nothing was started. A dispatch still unanswered after 3 minutes,
because the server or the dispatcher was replaced in between, is settled by
asking the dispatcher: a worker it runs is followed like any other, one it does
not run is recorded as failed, announced, and reported to the callback. Should its
worker start after all, it is followed too: repeat a lost dispatch with the same
`session_id`, and it joins that run.

A dispatcher configured with `CCTUI_HTTP_DISPATCHERS` gets the key of the run in
the `X-CCTUI-Dedup-Key` header: a hash, equal for every dispatch sent with the
same `session_id`, while the `session_id` in its body is new each time unless the
caller sent a UUID. The endpoint should answer a key whose worker still runs with
that worker's handle and `"status": "deduplicated"`. A lost connection, a `504`
or a `2xx` without a readable handle counts as unconfirmed and is answered `504`.

## Polling for the result

A dispatcher that does not use `REPLY_URL` reads the outcome from the server
instead: `GET /api/v1/sessions/{id}/result` (session read policy, the same key
that dispatched). While the dispatch waits in its dispatcher's queue it answers
`200` with `{"done": false, "queued": true, "queue_position": 2, …}` (the
position is a hint from the server's dispatch records). A dispatch that was
refused, or whose worker failed before it registered a session, answers `200`
with `{"done": true, "end_reason": "spawn_failed", …}` and no text; a more exact
`end_reason` is given where one is known. Only the user who dispatched it sees
either answer. Otherwise it answers `404` until the worker registers the
session, then:

```jsonc
{
  "done": true, // sessions.ended_at is set
  "end_reason": "completed", // null while running
  "final_assistant_text": "…", // trailing visible text rows of the last assistant message, joined; thinking excluded
  "message_id": "msg_…", // null for a harness that does not stamp one (codex)
  "token_usage": {
    "tokens_in": 0,
    "tokens_out": 0,
    "cost_usd": 0.0,
    "cache_read_tokens": 0,
    "cache_creation_tokens": 0
  }
}
```

Poll until `done`; `final_assistant_text` is already populated while the
session runs (the latest completed message), so a service can show progress.

A `deduplicated` answer names the session of the run it joined, so it can be
polled like the first one. The server finds that run by its dispatch record,
kept for 7 days; without one a readable id is answered with a new id that never
runs.

A dispatched session whose turn ends waiting on a Claude Code background task
that never reports back is re-prompted once after 10 minutes of quiet
(`CCTUI_STUCK_TURN_REPROMPT_SECS`), and ended after a further 10 minutes
(`CCTUI_STUCK_TURN_END_SECS`) with `end_reason: "other"` and an `end_detail`
starting `stuck_waiting`, so the worker exits and frees its profile slot.
While a Monitor the agent started is still running (before its own expiry, or
indefinitely when persistent), neither step fires, for at most 2 hours of
quiet (`CCTUI_STUCK_TURN_CEILING_SECS`); past that the clock runs as above.

### Auto-archive when the run ends

A dispatched session that ends (`completed`, `failed`, killed, timed out) is
archived by the server's reaper once its owner's grace has passed, through the
same path as a manual archive: it leaves the active list and frees its slot,
and the sessions nested under it (`CctuiAgent` children) go with it. A child of
a dispatch that ends on its own while the dispatch still runs is archived the
same way. The transcript, `/result` and the dispatch record stay readable.

The session stays listed while any of these holds for it or a session nested
under it: it is pinned, it ended waiting on a question, plan or permission, it
has an open user action, or a client has it open (archived once the last
viewer leaves). `daemon_lost` / `machine_offline` ends are left to the idle
TTL (`archive_after_secs`), since the worker may still reconnect. A session
the user un-archives is never archived again by this sweep.

Per-user settings (Settings › Sessions › Dispatched sessions), stored in the
settings blob:

| Key                               | Default | Meaning                                             |
| --------------------------------- | ------- | --------------------------------------------------- |
| `dispatchAutoArchive`             | `true`  | Off leaves every dispatched session listed.         |
| `dispatchAutoArchiveGraceSecs`    | `180`   | Seconds after the end before archiving, `0`–`3600`. |
| `dispatchAutoArchiveKeepProfiles` | `[]`    | Worker profiles (`payload.profile`) never archived. |

## Dispatch by adapter

A dispatch payload carries an optional **`adapter`** key selecting which harness
the worker runs (`crates/cctui-daemon/src/dispatch.rs`, mirrored by the
entrypoint's `adapter_kind`):

- `adapter` absent, `"claude"`, or `"claude-code"` (the default — backward
  compatible) → the claude worker path: `cctui-daemon` self-issues a `dispatch`
  on the `claude daemon` control socket and observes the session.
- The server reads the same key to pick the gateway family and the context
  scope (`adapter` first, the older `adapter_id` when it is absent).
- `adapter: "codex"` → the **codex dispatch runner** (`crates/cctui-daemon/src/
  dispatch_codex.rs`): the daemon runs one headless `codex exec --json` in
  `/workspace`, parses its JSONL event stream, and writes the verdict to
  `RESULT_FILE` — the same envelope the callback trap POSTs. `payload.model` /
  `payload.effort` become `codex exec -m` / `-c model_reasoning_effort`;
  approvals, sandbox mode, and the cctui gateway provider still come from the
  per-pod `~/.codex/config.toml` the entrypoint hardens (`phase_codex_config`).
- `adapter: "opencode"` → the opencode session in **one-shot mode**: one
  `opencode serve`, one prompt, the session ends once its first turn has
  produced output and gone idle. `payload.model` is required (opencode has no
  model of its own); the agent profile comes from `env.CCTUI_OPENCODE_AGENT`.
- `adapter: "gemini" | "qwen" | "goose"` (any row of
  `crates/cctui-daemon/src/adapters/acp/rows.rs`) → the core ACP adapter in
  **one-shot mode**: one agent process, `initialize` → `session/new` →
  `session/prompt`, and the session ends itself on the `stopReason` the agent
  answers. The verdict carries that `stop_reason` and the turn's usage. The
  entrypoint's `phase_acp_config` lays out the agent's state dir with its own
  sandbox and telemetry off (the pod is already sandboxed, egress is
  deny-by-default).
- **Any other value is an error.** The daemon writes a `failed` verdict naming
  the adapter and the entrypoint fails the pod the same way before any harness
  runs; nothing ever falls back to claude.
- **A known adapter whose binary the image lacks** fails the same way at boot
  (see No agent installed).

Every one-shot runs inside the daemon and never goes through the claude control
socket, so the entrypoint pre-seeds its liveness as seen-alive: the done-signal
is `RESULT_FILE` and the backstop is daemon death. The one-shot sessions forward
their events through the daemon's WS under their own adapter id, so the
transcript is posted like any session's. `CCTUI_DISPATCH_TIMEOUT` (seconds,
default 3h; `CODEX_TIMEOUT` for codex) bounds one turn inside the job's
`activeDeadlineSeconds`.

This runner is **separate from, and does not replace,** the interactive Rust
app-server adapter in `crates/cctui-daemon/src/adapters/codex/`. That adapter
drives long-lived, attachable Codex threads for machine-hosted sessions; a
dispatch is a one-shot, fire-and-report job with no attach surface.

### Spike: Python Codex SDK vs `codex exec`

The runner shells out to `codex exec` rather than embedding the Python Codex
SDK. Rationale:

- **Symmetry with the claude path.** The claude dispatch runner shells out to a
  CLI (`claude` via the control socket). Shelling out to `codex exec` keeps both
  runners the same shape — build an argv, run a process, parse its structured
  output into `RESULT_FILE` — with one result-reporting seam instead of two.
- **No Python runtime in the worker.** The SDK is a Python library that pins its
  own Codex runtime; adopting it would add a Python layer (and a second,
  independently-versioned Codex) to an image that already ships the `codex`
  binary. `codex exec` reuses that one binary.
- **Reuses existing hardening.** `phase_codex_config` already writes a locked-down
  `config.toml` (approvals off, full-access sandbox — the pod is the sandbox — and
  the cctui gateway model provider). `codex exec` honours it verbatim; the SDK
  would need that posture re-expressed programmatically.

The SDK's advantage — a typed, programmatic turn API — buys little here: a
dispatch runs exactly one turn and reports a verdict, which `codex exec --json`
already emits as a parseable event stream (`item.completed` agent messages,
`turn.completed` usage, `error`/`turn.failed`). So `codex exec` wins on
simplicity, image weight, and consistency.

## Hardening report

Two parts, surfaced for the daemon to attach as session metadata:

- **Entrypoint state** — `WORKER_HARDENING_JSON` (env) and
  `WORKER_HARDENING_FILE` (`/tmp/cctui-hardening.json`):

  ```json
  { "net_mode": "transparent", "guard": "on", "preflight": "passed", "supervisor_report": "/tmp/hardening.json" }
  ```

  `net_mode` ∈ `transparent|transparent-external|forward`; `guard` ∈ `on|off`;
  `preflight` ∈ `passed|warned|off`.

- **Supervisor report** — `cctui-supervisor --report /tmp/hardening.json`:

  ```json
  {
    "landlock": "V5 (fully-enforced)",
    "landlock_strict": true,
    "seccomp_applied": true,
    "seccomp_blocked": ["ptrace", "..."],
    "caps_dropped": true,
    "uid": 1000,
    "signals_kept_inside": true,
    "ro_paths": ["/usr", "..."],
    "rw_paths": ["/tmp", "..."],
    "command": ["cctui-daemon", "run", "--no-auto-update"]
  }
  ```

  `landlock` is `"unavailable"` when the kernel does not enforce the ruleset,
  which only happens under `CCTUI_LANDLOCK_STRICT=0`: `landlock_strict` records
  whether an unenforced ruleset was fatal. `signals_kept_inside` needs Linux 6.12:
  below it the supervisor warns, and refuses to start a non-root worker with
  `CCTUI_GUARD_CLAUDE=enforce`. `seccomp_blocked` lists the denied
  syscalls: process debugging (`ptrace`, `process_vm_readv`/`writev`), uid/gid
  changes (a no-op to the worker id is allowed), mounts and root changes,
  kernel/module loading, namespaces (`unshare`, `setns`, `clone` with a
  namespace flag), kernel attack surface (`bpf`, `perf_event_open`,
  `userfaultfd`, `io_uring_setup`/`enter`/`register`, `open_by_handle_at`), the keyring (`keyctl`, `add_key`, `request_key`) and
  `personality` except the query and the `PER_LINUX`/`PER_LINUX32`/`UNAME26`
  personas. Denied calls return `EPERM`; libuv (node) and tokio read that as
  "io_uring unavailable" and use their thread pools. `clone3` returns `ENOSYS`, as
  under Docker's default profile: a filter can't read its flags, and the C
  library falls back to `clone`.
  Under `CCTUI_GUARD_EXEC=1` the report also carries `"exec_guarded": true`;
  the key is absent otherwise.

## Entrypoint phases

The container starts as root, probes for an agent CLI (see No agent
installed), checks the platform vars, runs these phases (each skippable on
absent input), then drops to uid 1000 (see Non-root start for a uid 1000
start):

1. **Network** — choose mode, seed the deny-default policy, install iptables
   (transparent) or export proxy env (forward), start `cctui-guard-proxy` — or,
   in `transparent-external`, only seed the policy and wait for the sidecar.
2. **Workspace** — overlayfs/rsync from `WARM_REPO_DIR`, else shallow-clone
   `TASK_REPO_URL`, else empty `/workspace`; chown worker.
3. **Context pack** — fetch the pinned ref to `/opt/context` (fail-closed when
   `CONTEXT_PACK_URL` set); wire `CLAUDE.md`/skills/style/projects into the
   worker home; default `GUARD_RULES_FILE`.
4. **Extensions** — source any `*.sh` in `/opt/worker-entrypoint.d/` (lexical
   order). The generic seam derived images use to inject boot phases (e.g.
   credential materialization) without forking the entrypoint. No-op on the
   public image (empty dir). Hooks are optional: each is sourced with
   `errexit`/`nounset` off (restored after), so its exports reach later
   phases and a failing command never aborts the dispatch. A hook signals
   failure with a non-zero `return`, logged as `WARNING: extension <name>
   failed (rc N, continuing)`. A hook must not `exit`: that ends the
   entrypoint. To run a command as the worker, a hook calls
   `as_worker <cmd> [args…]`, not `runuser`: it drops via `setpriv` (or
   `runuser -u worker --`) when the entrypoint is root and runs the command
   as-is when it already is uid 1000, where `runuser` refuses to run. It is
   a shell function, so only the sourced hook sees it (not a `bash -c`
   child), and it keeps the environment (`HOME` stays `/home/worker`).
5. **Codex package** — link `~/.codex/packages/standalone/current` to the baked
   `CODEX_PACKAGE_DIR`, the standalone install `codex app-server daemon` needs.
   **Codex config** — write the `cctui` model-provider region into
   `~/.codex/config.toml` (see Dispatch by adapter, above).
6. **Codex pack** — under the Codex adapter, stage `AGENTS.md` + `prompts/` from
   the context pack (see `docs/context-packs.md`).
   **ACP config** — under an ACP agent, create its state dir
   (`~/.gemini`, `~/.qwen`, `~/.config/goose`) with sandbox, telemetry and
   usage statistics off and the API-key / `openai` auth type selected.
7. **Callback** — install the `REPLY_URL` exit trap, then refuse an unknown
   `adapter`, an agent-less image or a missing adapter binary with a `failed`
   verdict (see Dispatch by adapter, No agent installed).
   **Pre-flight** — run the isolation probes as the agent uid; fail the
   dispatch on any reachable target under `enforce` (see Pre-flight isolation
   check).
8. **Guard** — start `cctui-guard` if the resolved prompt has any annotation,
   `[guard]` or `[network-default]` header or `guard` block (`cctui-guard wants`
   decides); always-allow the structural hosts. The dispatch fails with the
   reason where a rule would not hold: no answer from the guard, rules without a
   `# Step N` heading outside code blocks, set names that nothing defines when
   there is no `guard-rules.md`, a named prompt file that is not
   found, or rules in a prompt sent as text (`prompt`), which the guard doesn't
   read. From then on a step without `[network]` reaches only the structural
   hosts, not the repo's git host, its package registries or the pack's host.
   Clones made on demand are blobless, so `git diff`, `git log -p` and `git
   blame` may need the git host, as `git fetch` and `git push` do: name the hosts
   a step needs, such as `[network]: github.com:443, registry.npmjs.org:443`.
   `[network]: *` opens **every** public host, more than an unguarded worker
   reaches.
9. **Permissions** — seed Claude's bypass-permissions + trust-dialog gates for
   the dispatch workdir and register any context-pack `PreToolUse` hooks.
10. **Hardening** — append `--use-openssl-ca` to `NODE_OPTIONS` (see Node
    trust store), assemble `WORKER_HARDENING_JSON`.
11. **Drop + run** — `exec cctui-supervisor --ro … --rw … --strict --user 1000
    --report /tmp/hardening.json -- cctui-daemon run --no-auto-update`
    (`--strict` omitted under `CCTUI_LANDLOCK_STRICT=0`).

### Non-root start

A worker container may run as uid/gid 1000 with `runAsNonRoot: true`,
`allowPrivilegeEscalation: false`, `capabilities: {drop: [ALL]}` and the
runtime's default seccomp and AppArmor. The pod's only privileged container
is then the `net-init` init container (root, `NET_ADMIN`), which exits before
the worker starts. A `WorkerProfile` gets this pod with `spec.posture: nonroot`
(worker-profile-crd.md, Posture): the envelope renders the worker
`securityContext` above, drops the `overlay` emptyDir and mount and
`WARM_REPO_DIR`, and runs the guard-proxy sidecar as restricted uid 1337
(adds `runAsNonRoot` and `RuntimeDefault` seccomp). Requirements:

- `runAsGroup: 1000`. The supervisor skips its uid switch when it already
  runs as uid and gid 1000, and fails with a `runAsGroup` hint on any other
  gid, which a non-root process can't change. It still applies Landlock and
  seccomp, clears the ambient and inheritable capability sets and sets
  `no_new_privs` (it can't shrink the bounding set; drop `ALL` empties it).
- `/workspace` and `/opt/context` owned by uid 1000. The public image ships
  them that way; a derived image that re-creates them must keep it.
- `/var/run/guard-proxy`, `/var/run/workflow-guard` and `/var/run/gpg-agent`
  writable by uid 1000: the image keeps them root-owned, and the envelope
  mounts them as `fsGroup: 1000` emptyDirs.
- No `WARM_REPO_DIR` overlay. Without `SYS_ADMIN` the entrypoint rsync-copies
  the warm cache instead, so use a baked warm image (`/workspace/.warm-baked`).
  A `posture: nonroot` profile can't set it at all.

The entrypoint logs `running as uid 1000 (non-root)` and skips its root-only
steps, each with a log line:

| Step                                               | Root start                                 | Non-root start                                                                                                                                                                                              |
| -------------------------------------------------- | ------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Guard-proxy CA                                     | system trust store, else a combined bundle | combined bundle `/tmp/cctui-guard-ca-bundle.pem`, exported as `SSL_CERT_FILE`, `GIT_SSL_CAINFO`, `CURL_CA_BUNDLE`, `REQUESTS_CA_BUNDLE` (clients that ignore those lose trust on credential-injected hosts) |
| In-container guard-proxy (`transparent`/`forward`) | started as uid 1337                        | not started: needs an external proxy (the sidecar)                                                                                                                                                          |
| `WARM_REPO_DIR`                                    | overlayfs, else rsync                      | rsync                                                                                                                                                                                                       |
| Context pack                                       | `/opt/context` re-created, `chown 0:0`     | emptied in place, stays worker-owned: only Landlock keeps it read-only                                                                                                                                      |
| Pack home bind mounts (`/overlay`)                 | bind-mounted                               | skipped                                                                                                                                                                                                     |
| `cctui-guard`                                      | runs as root                               | runs as uid 1000, the agent's uid; Landlock keeps the agent's signals and writes away from it                                                                                                                                                                           |
| Repo clone, pack clone, pre-flight probes          | dropped to uid 1000                        | run directly as uid 1000                                                                                                                                                                                    |

### Entrypoint internals

- **Codex provider.** `codex` reads its provider only from
  `~/.codex/config.toml`, never `OPENAI_*` env, so without the managed region it
  calls api.openai.com with no bearer and gets a 401. The region is delimited by
  BEGIN/END markers and rewritten in place with plain shell (the image has no
  TOML tool). It also pins `service_tier = "default"` and `fast_mode = false`:
  fast mode bills 2–2.5x and unattended workers must never run on it.
- **Done wait.** `claude daemon` acks a dispatch instantly and stays up, so
  process exit does not mean work done. A dispatched worker runs the daemon in
  the background and waits for either: the guard state reaching exit (-1), a
  valid `RESULT_FILE`, or the daemon's `dispatch_done` turn-complete marker
  (done); or its session leaving `active` on the server after having been seen
  registered once (crashed). A boot deadline fails the pod when the session
  never registers (e.g. `claude daemon run` crash-looping behind a network
  deny), and a result grace ends the wait when `RESULT_FILE` is valid but the
  guard exit never arrives. After the guard's exit the pod stays until Claude Code has ended
  its turn, so that its closing report arrives, for `WORKER_EXIT_GRACE_SECS` (default 60) at
  most; other harnesses mark no end of a turn and are not waited for. The EXIT trap then POSTs
  the callback.
- **Liveness probe.** It lists `GET /api/v1/sessions` (scoped to the key's
  owner; a session-bound worker key sees only its own session) rather than
  `GET /sessions/{id}`, whose owner check rejects a machine-key principal. Full
  and core (0.28.1 and later) serve it with the same `status` and
  `last_heartbeat` semantics. The session id is stable because the daemon launches
  claude with `--session-id`; claude's own job id rotates on resume.
- **Instructions placement.** The pack's `AGENTS.md`/`CLAUDE.md` go in the
  checkout's parent (`/workspace`): both harnesses walk up from the cwd and never
  read `$HOME`, and the repo's own files stay deeper so they load and win.
- **Pack home isolation.** `/home/worker` is RWX NFS shared across pods, so
  paths the pack writes there are bind-mounted over a per-pod `/overlay` dir.

## Context pack

A git-hosted bundle of prompts/docs/skills/guard-rules the worker fetches at
boot, replacing per-cluster ConfigMaps as the universal way to give a dispatched
agent its documentation environment. Anyone can define their own dispatch types
(prompts + skills + rules) with a pack — no image builds, no k8s.

### Layout

```
<pack repo root or CONTEXT_PACK_SUBDIR>/
  CLAUDE.md          # home-level instructions  -> /home/worker/CLAUDE.md
  AGENTS.md          # codex instructions (optional; falls back to CLAUDE.md)
  rules/             # always-on guidance (push) -> ~/.claude/rules/ (auto-loaded)
  docs/              # on-demand reference (pull) -> ~/.claude/docs/
  schemas/           # per-flow JSON schemas       -> ~/.claude/schemas/
  prompts/           # dispatch prompts; TASK_PROMPT_FILE resolves here
  skills/            # skill dirs (SKILL.md …)   -> ~/.claude/skills/
  projects/          # per-repo CLAUDE.md overlays -> /home/worker/projects/
  style/             # output styles               -> /home/worker/style/
  mcp.json           # adapter-neutral MCP servers (mcpServers map)
  guard-rules.md     # tool-set + network-set definitions for cctui-guard
  pack.toml          # optional manifest; [dirs] table + optional base layer
```

`rules/` is **always-on** (auto-loaded on every task) and `docs/` is **pull-only**
(referenced on demand) — always-on conventions belong in `rules/`, not `docs/`. A
`schemas/` dir carries per-flow JSON schemas (e.g. `result.json`) a prompt can
validate the result envelope against before writing `RESULT_FILE`; it wires to
`~/.claude/schemas/` via the generic unknown-key seam. The fixture pack at
`deploy/examples/context-pack/` exercises **every** wired seam (`rules/`,
`schemas/`, `projects/`, `style/`, `pack.toml`, plus `skills/`/`docs/`).

A neutral fixture pack lives at `deploy/examples/context-pack/`.

The above targets are the **Claude** staging. A pack is **portable**: the same
neutral content stages to Codex targets (AGENTS.md, `~/.codex/config.toml` MCP
entries, `~/.codex/prompts/`) when a dispatch selects `adapter: "codex"`. See
_Codex context-pack packaging_ below and `docs/context-packs.md` for the full
adapter-target matrix.

### Shared base layer (monorepo of packs)

A repo can host several packs plus a shared `_base` dir holding universal
material (home `CLAUDE.md`, `guard-rules.md`, universal `rules/`) once. A pack
subdir selected via `CONTEXT_PACK_SUBDIR` declares the shared layer in its
`pack.toml`:

```toml
base = "../_base"   # path relative to the subdir; confined to the clone tree
```

The entrypoint copies `_base` **first**, then overlays the pack subdir on top, so
the pack wins on any same-named file (`cp -a "$X/." dest/` merges trees). Absent
a `base =` line, it falls back to a repo-root `_base` dir when a subdir is
selected; with no `_base` present the pack is used as-is (unchanged behaviour).

```
<repo>/
  _base/             # merged under every pack (CLAUDE.md, guard-rules.md, rules/…)
  <pack>/            # e.g. acme/ — pack.toml (base="../_base") + its own dirs
```

### Mechanics

- The fetch is `git clone --depth 1` (or a depth-1 fetch of a SHA) of
  `CONTEXT_PACK_REF` into `/opt/context`, **root-side, before guard lockdown and
  before the agent can write anything**. `/opt/context` is read-only under
  landlock afterwards.
- It happens **pre-lockdown from the root side**, so no egress policy hole is
  needed for the pack host.
- Seams: `TASK_PROMPT_FILE` resolves under `/opt/context/prompts/`;
  `GUARD_RULES_FILE` defaults to `/opt/context/guard-rules.md`; the pack's
  `CLAUDE.md`/rules/docs/skills/style/projects are copied to the locations the
  agent expects.
- **Base merge:** when a subdir pack declares `base = "…"` (or a repo-root
  `_base` exists), that shared layer is copied into `/opt/context` first and the
  pack subdir overlaid on top, before any of the seams above resolve — so
  `guard-rules.md`, `CLAUDE.md`, and universal `rules/` can live once in `_base`
  while each pack ships only its deltas.
- **Home isolation:** `/home/worker` is a ReadWriteMany volume shared by
  concurrent workers, so when a pack is active the entrypoint bind-mounts a
  per-pod dir (under the `/overlay` emptyDir) over the paths the pack overwrites
  (`~/CLAUDE.md`, `~/projects`, `~/style`) before copying — the pack's writes
  stay private to the pod and never mutate the shared copy. `~/.claude` is
  already a per-pod emptyDir.
- **Guard-rules layering:** a pack's `guard-rules.md` is parsed as a layer on top
  of `GUARD_RULES_BASE` (the operator base). `[name]: …` overrides a base set;
  `[name]+: …` extends it (appends); a new name adds a set. So a pack reuses
  common sets (`net-dev`, …) and only states its deltas.
- `rules/` vs `docs/`: `rules/` is **push** — copied to
  `~/.claude/rules/`, which Claude Code auto-loads as instructions on every task
  (always-on guardrails/conventions). `docs/` is **pull** — copied to
  `~/.claude/docs/` and referenced on demand by a prompt that needs it
  (`@~/.claude/docs/<x>.md`); it is not auto-loaded.

### Codex context-pack packaging

The staging above is Claude-shaped (`.claude` conventions). A pack is
**adapter-portable**: it declares content once, in an adapter-neutral form, and
the entrypoint stages it to the harness the dispatch selects (`payload.adapter`).
For `adapter: "codex"` the entrypoint **additively** stages the Codex targets
(the Claude path is byte-for-byte unchanged and never sees these):

- **Instructions → `AGENTS.md`.** Codex reads project instructions from an
  `AGENTS.md` walked up from the working dir plus a `~/.codex/AGENTS.md` global —
  never `~/CLAUDE.md`. `phase_codex_pack` stages the pack's `AGENTS.md` (or, when
  absent, its `CLAUDE.md`) to `AGENTS.md` at the dispatch workdir root
  (`CCTUI_DISPATCH_WORKDIR`, defaulting to the checked-out `/workspace/$TASK_REPO`
  when present, else `/workspace`) and to `~/.codex/AGENTS.md`.
- **MCP servers → `config.toml`.** A pack's neutral `mcp.json` (standard
  `mcpServers` map) is translated by `phase_codex_config` into
  `~/.codex/config.toml` `[mcp_servers.<name>]` tables, appended inside the
  managed model-provider region. stdio servers map `command`/`args`/`env`;
  streamable-HTTP servers map `url` + `bearer_token_env_var`. The same `mcp.json`
  merges into `~/.mcp.json` on the Claude path. Server names must be
  TOML-bare-key safe.
- **Prompts → `~/.codex/prompts/`.** The pack's `prompts/` are copied into
  `~/.codex/prompts/` as custom slash-prompts (in addition to remaining under
  `/opt/context/prompts/`, where `TASK_PROMPT_FILE` resolves for both adapters).
- **Model provider + account config.** The `cctui` gateway provider, model,
  effort, approvals, and sandbox mode come from `phase_codex_config` as before
  (from `OPENAI_API_KEY`/`OPENAI_BASE_URL` + `TASK_CODEX_MODEL`/`TASK_EFFORT`, which default from
  `payload.codex_model`/`payload.effort`; `TASK_*` keys in `payload.env` are
  rejected by the server).

`skills/`, `hooks/`, and Claude-only conventions have no Codex target and are
skipped for Codex; always-on `rules/` are best folded into `AGENTS.md` by the
pack author. Full adapter-target matrix: `docs/context-packs.md`.

### Security rationale

Whoever controls the pack controls the sandbox policy (`guard-rules.md` defines
the tool/network sets the guard enforces). Therefore the pack URL+ref is
**operator-plane** config. A configured-but-unfetchable pack fails the boot
closed — silently proceeding without it would weaken the sandbox.

Precedence (entrypoint `phase_context_pack`):

1. **Pod template env** — the true operator plane. If the worker pod template
   sets `CONTEXT_PACK_URL` (etc.), that value wins and the payload cannot
   override it. Pin the pack here when the dispatcher must not be trusted to
   choose it.
2. **Dispatch payload `env`** — fallback, used only for a `CONTEXT_PACK_*` var
   the template leaves unset. This lets an **operator-controlled** dispatcher
   (e.g. the automation flows, which set `payload.env.CONTEXT_PACK_URL/REF/TOKEN`)
   select the pack per dispatch without baking it into the template. Because the
   pack defines the guard fence, this is only safe when the dispatch channel
   itself is operator-controlled — do **not** expose it to an untrusted tenant.
   A template that pins the pack (step 1) closes this door.

The task payload may also select a _prompt file within_ the pack
(`TASK_PROMPT_FILE`).

## Intent+Acceptance ratify gate

An implementation prompt should make its **first** step an Intent+Acceptance
ratify gate — a structural pause that surfaces what the agent thinks "done"
means before it writes any code. The pattern lives in the example pack as the
`intent-acceptance` skill plus the first step of `prompts/example-task.md`; a
real pack adapts it to its dispatch types.

After gathering context (task, linked discussion, relevant code), the agent
emits a small **Intent+Acceptance artifact**:

```yaml
intent: >
  <one or two sentences: the outcome that means "done">
acceptance:
  - <checkable success condition>
  - <checkable success condition>
surfaces: [<class>, ...] # pure-calc | frontend | backend | external-api
  # | webhook | payments | brand-visible
blast_radius: <low|medium|high> # max over surfaces
ratify: <auto|human> # auto only when blast_radius == low
```

The gate is enforced by the guard, not by convention: the early step's
`[transition]` is the only path into the implement step, so the agent cannot
reach implementation without passing through it. Ratification routes back to the
human via the **`needs_human`** result-callback status (see _Result callback_)
carrying the artifact; a corrected intent replaces the artifact and becomes the
spec. Changes whose surfaces are **all** low blast radius (`pure-calc`)
auto-ratify and skip the round-trip.

The artifact is **persisted and reused verbatim** as the acceptance script at
the end of the run — the success condition promised up front is the one the
deliverable is checked against — and is attached to the session + PR.

## Conditional classifier pipeline

The pipeline is effectively linear, but **which** oracles run, **how** autonomous
the run may be, and **whether** a human must sign off all depend on what the task
touches. Between the Intent+Acceptance gate and implementation, an implementation
prompt should run a **classifier** that turns the ratified `surfaces[]` into a
pipeline plan. The pattern lives in the example pack as the `classify-surface`
skill plus the second step of `prompts/example-task.md`.

The plan is a **pure, deterministic function of the surface set** — same surfaces
always yield the same plan, so the routing is auditable and the agent cannot talk
itself into a softer gate:

```yaml
plan:
  oracles: [<skill>, ...] # the oracle (verification) skills the surfaces demand
  autonomy: <auto-merge|human-gate>
  brand_gate: <true|false>
  required_evidence: [<kind>, ...] # union over surfaces; feeds the evidence gate
```

Each surface class maps to a fixed row (oracles, autonomy, brand gate, required
evidence); a multi-surface change takes the **union** of the oracle/evidence
columns and the **strictest** autonomy. The `classify-surface` skill carries the
full table. Two routing decisions matter:

- **Autonomy** — `auto-merge` is granted **only** when _every_ surface is
  `pure-calc`: a deterministic change backed by golden tests can merge on green
  without a human, because the oracle is the reviewer (this mirrors the ratify
  gate's `blast_radius: low` ⇔ auto path). `payments`, auth, and migrations are
  **always** `human-gate` regardless of how green the oracles are — a silent
  auto-merge there is the most dangerous case.
- **Brand / taste gate** — `brand_gate: true` whenever a `brand-visible` surface
  is present. Taste (copy, layout, pricing, naming, emails) cannot be oracle'd,
  only routed: no test asserts that wording is on-brand, so the change routes to
  a human for a sign-off that is explicitly _not_ a correctness check. The brand
  gate is independent of and additional to the autonomy gate.

The plan conditions the rest of the run: implementation runs exactly the
`oracles[]` selected; the evidence gate demands at least the `required_evidence`
union; and the finalize step grants the `auto-merge` capability **only** when the
plan says so — otherwise the finalized PR routes to a human via the `needs_human`
callback for the merge decision (the PR is opened, the merge is not auto). A
`brand_gate: true` plan additionally routes the rendered copy/layout to a human
taste sign-off, independent of the merge decision. The guard enforces the
capability split, not convention.

## Per-surface oracle skills

Tasks are novel, but the **surfaces** they verify against are a small fixed set,
so the verification harness can be reused per surface instead of hand-built each
time. The classifier names an `oracles[]` set per surface (see the table in the
`classify-surface` skill); each name resolves to an **oracle skill** in the pack
that exercises that surface in-pod against test-mode / replay and produces the
evidence the gate later demands. The example pack ships one oracle skill per
surface class:

| Surface                      | Oracle skill                         | Exercises                                                             | Evidence               |
| ---------------------------- | ------------------------------------ | --------------------------------------------------------------------- | ---------------------- |
| `pure-calc`                  | `golden-tests`                       | unit + property tests + golden-file diffs (no I/O)                    | `test-run`             |
| `frontend` / `brand-visible` | `render-check`                       | headless-browser render of the changed UI in-pod                      | `screenshot` / `video` |
| `backend`                    | `endpoint-tests`                     | route/job against a throwaway test instance in-pod                    | `test-run`             |
| `external-api`               | `roundtrip-check`                    | third party against test-mode / VCR cassette + contract tests         | `transcript`           |
| `webhook`                    | `contract-check`                     | recorded payload fixtures replayed at the handler (sig / idempotency) | `transcript`           |
| `payments`                   | `roundtrip-check` + `contract-check` | outbound charge (test mode) + inbound event (replayed)                | `transcript`           |

Three properties make the oracles safe to run unattended in the pod:

- **Test-mode / replay, never prod.** No oracle touches a third party's
  production endpoint. `roundtrip-check` replays a recorded cassette (or hits the
  provider's sandbox); `contract-check` replays checked-in payload fixtures at
  the local handler. The cassettes/fixtures/goldens are reviewed code — a
  re-recorded one shows up in the `diff`, and unexplained churn is a red flag.
- **Net-allow scoped per surface.** The guard grants each oracle only the
  network its surface needs: `pure-calc`/`webhook` get no third-party host at
  all (local goldens / replayed fixtures), `frontend`/`backend` reach only the
  loopback dev server, and `external-api`/`payments` get the provider's
  **sandbox** host — never its production host. `guard-rules.md` carries the
  per-surface `net-*-sandbox` sets. A change that needs a host its surface's set
  does not grant was mis-classified — stop and re-run `intent-acceptance`.
- **Oracle ⇒ autonomy.** `golden-tests` is the only oracle whose green run
  unlocks `auto-merge` (the surface is deterministic, the oracle _is_ the
  reviewer). Every other oracle proves the behaviour _works_ but not that it is
  _wanted_, so its surface stays `human-gate` regardless of how green the run is.

Step 3 of an implementation prompt runs **exactly** the `oracles[]` the
classifier selected — no more, no fewer — and the evidence they emit is what the
done gate consumes. A multi-surface change runs the union of oracles.

## Evidence-required done gate

The mirror of the ratify gate at the _other_ end of the run. The Intent+
Acceptance gate catches a misread before code is written; the evidence gate stops
a confident-but-wrong deliverable from being finalized on an **assertion** —
"evidence, not assertions". An implementation prompt should make its **last** step
an evidence gate that refuses the finalize / open-PR transition until the result
carries a populated `evidence[]` for the surfaces the change touched. The pattern
lives in the example pack as the `evidence-gate` skill plus the final step of
`prompts/example-task.md`.

After the change is made and the deployed change is run against the Acceptance
script (verbatim, from Step 1), the agent assembles `evidence[]` — typed,
self-contained artifacts that _show_ each acceptance condition holds:

- `test-run` — the command + its full output (exit status visible).
- `diff` — the unified diff / key hunks (required for every surface; bounds what
  was touched).
- `screenshot` / `video` — UI behaviour for `frontend` / `brand-visible`.
- `transcript` — the real round-trip for `external-api` / `webhook` / `payments`.
- `coverage` — the coverage delta where a `test-run` is required (never a
  substitute for one).

The required kind(s) are keyed per surface class (`pure-calc` → `test-run`+`diff`,
`frontend` → `screenshot`+`diff`, `external-api`/`webhook`/`payments` →
`transcript`+`diff`, etc.); the `evidence-gate` skill carries the full table.

The gate is enforced by the guard, not by convention: `remote-write` (push /
open-PR) is granted **only** in the final step, so the agent cannot finalize from
an earlier step — the evidence step is the only door to a PR. A `success` callback
on a code-touching flow **must** carry a non-empty `evidence[]` (see _Result
callback_); a deliverable that cannot produce its required evidence reports
`needs_human` instead. The evidence is rendered on the PR body (one section per
surface) so human review is a glance at the proof, not a re-run of the app.

## Guard hardening: re-injection + deterministic transition gates

Long sessions drift. Past the halfway mark, the agent's working context dilutes
(the "dumb zone") and any ticket, comment, or web page it fetched is sitting in
that context as if it were an instruction — a prompt-injection surface. And every
step transition so far has trusted the agent's _claim_ that the step is done.
The guard hardens both ends of a transition; both are enforced by the guard,
not by convention.

**Re-inject the step on every transition.** A numeric transition (and the
`SessionStart`/compact hook) returns the **authoritative next-step prompt body
verbatim** — the trusted instructions from the pack, not the agent's own summary.
The agent re-anchors on the trusted spec instead of a diluted or injected one.
The body is captured from the prompt step's prose lines; no annotation is needed.

**Compaction is opt-in (`[compact]`).** A step may add a `[compact]` line to also
emit a directive to compact the working context to `{plan, current diff, the step
instructions}` and to treat any fetched ticket/comment/web content as untrusted
input rather than instructions. It is **off by default**: compaction is
lossy and counter-productive on large-context models, so re-injection re-anchors
context without discarding it unless the step explicitly asks for it. Bare
`[compact]` turns it on; `[compact]: false` (or `no`/`off`/`0`) keeps it off so a
template can carry the line and toggle it per task.

**Deterministic transition gates.** Where completion is machine-checkable, the
step carries a `[gate]: <command>` annotation — a deterministic check the guard
runs (in the worker's `/workspace`) before it will allow the transition _out_ of
that step. A non-zero exit **refuses** the transition and returns the command's
output; the agent cannot advance past a finalize-type step on an assertion of
"done". This is the structural form of "evidence, not assertions": prefer a gate
(`cargo test`, an artifact check, CI status) wherever the outcome is
deterministically checkable, and reserve the adversarial-agent validator only for
transitions that are _not_ — a judge sharing the agent's blind spots is a weaker
gate than a green test. `Exit` always bypasses the gate (bail-out must work; the
agent reports the blocked outcome via the `needs_human` callback rather than
finalizing).

The two compose with the existing gates: the Intent+Acceptance ratify gate
(Step 1) catches a misread before code; the per-surface oracles (Step 3) produce
evidence; a `[gate]` makes the _transition into finalize_ refuse to fire unless
that evidence is real; and the re-injection keeps the agent anchored on the
ratified spec the whole way. The example pack wires a `[gate]` on the implement
step of `prompts/example-task.md`.

## Consistency gates + discoverability

The oracles prove the change _works_ and the evidence gate proves it is
finalized on proof — but neither catches the change that is **correct yet
inconsistent**: a banned API, a crossed layering boundary, logic re-implemented
that already exists. That class is ~80% **human-caught** at review (the
review-mining finding); the bot passes correctness but is blind to "we already
have this" and "we don't do it that way here". These are not verification
failures — they are **retrieval** (the agent didn't know the helper existed) and
**codification** (the convention lived in a reviewer's head) failures. The
guard closes both, and the close lives in the repo so it protects humans too.

**Deterministic consistency gates (codification + detection).** Three
repo-resident gates run in the implement step and chain into its `[gate]`:
structural lint (`ast-grep` / Semgrep — banned APIs, house patterns), layering
boundaries (`dependency-cruiser`), and copy-paste detection (`jscpd`). A
correct-but-inconsistent change cannot transition to finalize until they are
green; a violation is fixed (not suppressed), and a **recurring** one is codified
as a **one-rule change in the same diff** — the _ratchet_ that turns a recurring
review comment into a mechanical gate. The pattern is the `consistency-gates`
skill plus the implement step's `[gate]` (a real pack chains `make
consistency-check` into the oracle gate). A suppressed rule is a `judgment`
decision, visible in the `diff` evidence.

**Prior-art search (retrieval, up front).** jscpd catches a _paste_ after the
fact but cannot catch a _reinvention_ — code written from scratch because the
agent never knew the helper existed. So a **generated helper/utility index**
(`docs/helper-index.md`, regenerated in CI from an export/doc-comment scan, never
hand-maintained) makes the repo's reusable surface discoverable, and the
implement step requires a **cite-prior-art** sub-step: before introducing any new
util/type/component, the agent searches the index and either cites the existing
one it will reuse or justifies a new one (`prior_art:` block). The pattern is the
`prior-art` skill. The two bracket reinvention from both sides — the citation
makes the agent reuse before it writes, the gate catches it if it pasted anyway.

The acceptance for the epic: a new mechanical convention becomes a one-rule PR,
not a recurring review comment, and the implement step cites prior art before
introducing a new utility.

## Comment handling (classify, defend-don't-cave)

The run does not end when the PR opens — reviewers comment, and the agent has to
act on those comments without **capitulating** to them. The dangerous failure
mode is not ignoring a comment but rewriting good, evidence-backed code because a
comment was _raised_: LLMs flip a correct answer to an incorrect one under mild
pushback at a measurable rate (~15% in published sycophancy evals), and the
_format_ of the objection (confident tone, authority framing) drives the cave
more than its substance. The pattern lives in the example pack as the
`comment-handling` skill; a real pack adapts it to its review tooling.

The skill is the inbound mirror of the evidence gate — the gate proved the
deliverable right when the PR opened; this keeps it right while the PR is
reviewed. It runs **per inbound comment** and is deterministic on the comment's
class, so the agent cannot talk itself into "just make the change" for a judgment
comment any more than it could into a softer merge gate:

```yaml
comment:
  class: <mechanical|judgment|unclear> # pure function of WHAT is asked, not WHO
  action: <auto-fix|defend-or-propose|escalate>
```

- **`mechanical`** (objective, one right answer — lint, rename, dead code, a
  _demonstrated_ bug) → **auto-fix**, re-run the surface's oracle so the fix stays
  evidence-backed, reply with the commit, resolve the thread. A bug _asserted_
  without a failing case is `judgment` (ask for the repro), not `mechanical`.
- **`judgment`** (taste, scope, architecture, "is this worth it") → **propose or
  defend, never silently comply**. Reply with a reason that ties back to the
  ratified Intent/Acceptance and the evidence; the default for a judgment comment
  on code that already passed the gate is to **hold**. A proposal that alters
  scope/surfaces re-opens the `intent-acceptance` gate — it is not silently
  absorbed.
- **`unclear`** / contradicts the ratified Acceptance → **ask or `needs_human`**;
  a spec dispute is resolved by a human, not by changing code.

Two structural guards keep this safe: the **human merge gate is never bypassed**
(the skill answers and fixes; it does not merge — a capitulating agent still
cannot ship, so the only thing caving can damage is quality), and an unresolved
judgment thread **escalates** rather than churns — after one reasoned round-trip
the agent reports `status: "needs_human"` carrying both positions instead of
entering an edit/revert loop under repeated pushback.

> **Auto-address loop (server-side, not yet wired).** The webhook ingress
> (`crate::webhook` in `cctui-github`) already parses + stores
> `pull_request_review` / `pull_request_review_comment` events but does **not**
> dispatch a worker from them — there is no event→dispatch mechanism in the
> connector today. Wiring the review-comment event to dispatch this skill is a
> separate server change tracked outside this contract; the worker-side behaviour
> (classify + defend-don't-cave) is what the `comment-handling` skill specifies
> and is reusable the moment that loop exists.

## Deliverable-acceptance agent + preview environments

The evidence gate proves the deliverable on artifacts the **implementer** assembled
— necessary, but the implementer shares its own blind spots and an incentive to
declare success, and its evidence is built from the source tree, not a running
deployment. The one oracle neither the guard, the cross-model review, nor the
implementer's own evidence covers is _does the change actually do the intended
thing, end to end, in a running deployment_. Today a human fills that gap by
checking out the branch and exercising it in the dev stack — the primary
bottleneck in both flows. This step moves that check into the pipeline as an
attached **independent verdict**, so the human reviews a result instead of
re-running the app.

It is the **deployed-end mirror** of the bracketing gates: `intent-acceptance`
states the success condition up front, the evidence gate makes the implementer
prove it at finalize, and the **deliverable-acceptance agent** re-confirms it
against the live deployment from a clean context. The pattern lives in the example
pack as the `acceptance-agent` skill.

**Clean context — it cannot mark its own homework.** The acceptance run is
executed in a context that **never saw the implementation**: it is handed the
ratified Intent+Acceptance artifact only (the `acceptance[]` conditions and the
`surfaces[]`), **not** the diff, the implementer's transcript, or the implementer's
`evidence[]`. It re-derives a concrete test plan from each acceptance condition by
itself and drives the **deployed preview** — Playwright for a `frontend` /
`brand-visible` surface, HTTP for a `backend` / `external-api` / `payments`
surface, a payload replay for a `webhook` — never the source tree. It can only
emit a verdict + evidence; it cannot push, edit code, or merge. Separating the
grader from the author is the whole point — that is the structural reason this
verdict is worth more than the implementer's self-assertion.

It runs **when the change has observable deployed behaviour** (any medium/high
blast-radius surface — exactly the classes a human used to check out and test). A
`pure-calc`-only change is skipped: there is nothing deployed to drive and the
deterministic golden test already is the end-to-end proof. The output is an
`acceptance_run` block — a per-condition `pass|fail` plus the screenshot /
transcript / driver-output that backs it, in the same `{kind, surface, summary,
detail}` evidence shape so it renders on the PR body alongside the implementer's.
A `fail` blocks the merge regardless of what the implementer asserted; the agent
**never** edits code to make an assertion pass. The independent verdict and the
implementer's evidence gate are **composed** — both must be green for an
unattended merge.

> **Per-PR preview environments (infra — not the context pack).** The skill
> assumes a deployed preview exists at a `PREVIEW_BASE_URL` and drives whatever it
> is handed; **standing up that environment is infra, not part of the pack.** It
> needs the cluster (k8s + ArgoCD) to deploy _this PR's_ build to an isolated,
> ephemeral namespace on PR open and tear it down on close (e.g. an ArgoCD
> `ApplicationSet` over a PR generator), plus the dispatch wiring that injects the
> resulting URL into a fresh, clean-context acceptance run. That provisioning +
> dispatch loop lives in the infra repo / the dispatch layer and is tracked
> outside this contract; the repo-resident half — the clean-context driver and the
> verdict contract — is what the `acceptance-agent` skill specifies and is reusable
> the moment a preview URL is provided.

## `CctuiAgent` — native subagent spawning

A session can spawn **real cctui child sessions** instead of shelling out to a
runner script. The child is a first-class session: nested under its caller in
the UI (`sessions.parent_id`), metered through the gateway like any other
session, budgeted, and killable. This replaces the pattern where a session
launched a harness itself and the resulting agent was invisible to cctui.

### The tool

`cctui-daemon` serves a local **stdio MCP server** exposing `CctuiAgent`, below,
[`CctuiAgentArchive`](#cctuiagentarchive--release-a-child-and-its-slot) and
[`CctuiUsage`](#cctuiusage--the-limits-that-apply-to-this-session-cct-1076):

```
CctuiAgent(
  adapter:       string   # required — "opencode" | "codex" | "claude_code"
  prompt:        string   # required — the task for the child
  model:         string?  # account-catalog model id; omit for the account default
  agent_profile: string?  # e.g. "cctui-reviewer" (opencode agent profile)
  budget_usd:    number?  # child's own dollar ceiling; omit to inherit the max
  cwd:           string?  # defaults to the caller's working directory
  timeout_secs:  int?     # default 1800, max 7200
) -> the child's final message
```

The call **blocks until the child finishes** and returns its last assistant
message. A child that fails, crashes, or is refused returns error text — the
call never hangs silently. On timeout the tool returns and the child is left for
inspection in the UI rather than being silently reaped.

`adapter` accepts the spellings a model is likely to produce: `claude_code` /
`claude` → `claude-code`, `codex-cli` → `codex`.

### Registration

Only **claude sessions** get the tool today. At launch the daemon writes a
per-session MCP config (`mcp-agent-<short>.json`) beside the managed
`--settings` file and passes it as `--mcp-config`. Argv bakes in the session id
and the daemon's tool socket:

```
cctui-daemon mcp-agent --session <session-id> --sock <daemon-agent-socket>
```

Because the session id is fixed in argv by the daemon, a session can never make
a call on another session's behalf. The config is written **only when the server
returns a spawn capability** for that session, so an unprivileged session does
not even see the tool.

When the tool is written, the spawn's `<cctui-session-context>` block also names it:
the permitted adapters, the budget ceiling and one example call. A tool listed
only in the MCP inventory goes unused.

An account-bound spawn mints gateway env for **every provider family the account
carries**, not just the adapter's own — so a claude session holds the
`OPENAI_*` keys too and can spawn (or shell out to) codex under the same
account. The launch still fails when the adapter's own family has no provider.

### Capability (fail-closed)

What a session may spawn is declared by whoever launches it and is never
writable by the session:

- interactive spawns: `spawn_capability` on the `SpawnRequest`. Omitted → the
  session gets the **machine default**: every known adapter, a $20 per-child
  ceiling, 16 children, 3 generations below the root and a $400 budget across
  the whole tree. A session launched on the user's own machine is trusted to
  spawn there; send an explicit capability to narrow it. An admin tunes the
  last three in Settings > Instance > Sessions that start others, seeded by
  `CCTUI_SPAWN_MAX_CHILDREN`, `CCTUI_SPAWN_MAX_DEPTH` and
  `CCTUI_SPAWN_MAX_TREE_BUDGET_USD` (a saved value wins over env, env over the
  built-in default).
- dispatched workers: `payload.spawn_capability`, which the server **strips from
  the forwarded payload** so the worker cannot read or restate it. Absent here
  still means no tool — dispatched workers get no default. With no
  `max_permission_mode`, children may run as permissively as the worker itself
  (`payload.permission_mode`, else yolo — workers run approvals-off), still
  clamped to the parent's reported mode. Set `max_permission_mode` to narrow it.
  `payload.permission_mode` has no other effect: the worker itself always runs
  without asking, also when it says `ask`.

```jsonc
"spawn_capability": {
  "adapters": ["opencode"],   // exact ids; empty or absent = spawning denied
  "max_budget_usd": 0.50,     // ceiling AND the default when a call omits one
  "max_children": 3,          // children holding a slot at once (see below)
  "max_permission_mode": "ask" // optional child posture ceiling
}
```

Enforcement lives server-side in
`POST /api/v1/daemon/sessions/{id}/spawn-child` (machine-key auth), which the
daemon relays to. It denies when: no capability is recorded, the adapter is not
listed, `budget_usd` exceeds `max_budget_usd` (or one is requested with no
ceiling set), or the session already has `max_children` children holding a
slot. A child holds its slot until it crashes, is killed or is archived; a
completed child keeps it, since the parent can still reattach to it. The daemon grants
nothing on its own. Capabilities are persisted in `session_spawn_capabilities`
and cached in server memory, so a restart no longer silently disarms a live
session's spawn tool; a lookup that errors still denies.

Children are **not** granted a capability, so a child cannot spawn further
children.

### Budgets

`budget_usd` becomes a `session_usd` soft limit on the child (the dollar
windows), overlaid at the gateway on top of the account's own limits and
enforced with the existing 429 path. A child's budget always wins over a looser
account-level `session_usd`. The child mints its own gateway credential under
the **parent's account identity** for its own harness family, so a claude parent
can spawn an opencode/Fireworks child on the same account.

`budget_usd` is optional and usually unnecessary: the account's own `session_usd`
cap already bounds a child, gateway-side. Naming a ceiling in the launcher only
adds a second limit that can deny the spawn. Prefer the account cap.

### `CctuiAgentArchive` — release a child and its slot

```
CctuiAgentArchive(
  session_id: string   # a child (or deeper descendant) of the calling session
) -> the archived session ids and the slots now used
```

The daemon relays it to `POST /api/v1/daemon/sessions/{id}/archive-child`
(machine-key auth). The target must sit below the caller in its own spawn tree
and belong to the same user; anything else — itself, its parent, a sibling,
another user's session — is a `404`. A session the user pinned is always
refused: no agent overrides a pin. A child that is still running is killed, and
its own descendants are archived with it, exactly like a human archive.

### `room` — a team that talks to itself

`CctuiAgent` with `room` (id or name of a room the caller is in) puts the child
into that room as it registers. It is told who else is there, and `CctuiRoom`
posts of the children reach each other without the caller relaying them. Refused
when the caller is not in the room or it is full. A scheduled coordinator that
a person put into a room can so start its own team.

### `CctuiAgentDetach` — let go of a child

```
CctuiAgentDetach(
  session_id: string   # a direct child of the calling session
) -> a note that it runs on its own
```

The child becomes a session of the user's own: a top-level row that stays when
the caller is archived. Its turn goes on, a `CctuiAgent` call waiting for it
returns at once, and no result is delivered later. `CctuiAgent` with
`detached: true` starts a session that way from the beginning. The user has the
same entry in the session's menu (`POST /sessions/{id}/detach`) and as `:detach`
in the TUI.

Detaching changes where a session shows and who waits for it, not what it may
do: mode, budget, depth and account stay bounded by the caller, and it takes one
of the caller's child slots until the user archives it. `CctuiSend` and
`CctuiHistory` work in both directions without a room. Refused for an archived
session, one that is no direct child, a subagent inside the harness process, and
anything on a dispatched or ephemeral machine.

### `CctuiUsage` — the limits that apply to _this_ session

The same relay exposes a second tool:

```
CctuiUsage(
  model: string?   # ask about one model instead of the session's current one
) -> one-line summary + the full JSON
```

It answers from the session's **own** identity, not the human's. A session runs
on the single account its gateway token is pinned to
(`session_tokens.account_id`) — possibly elected from a pool, possibly shared and
owned by someone else — so the account it reports is the one that will 429 it.
The owner is never returned, and no key on disk is involved: the daemon calls
`GET /api/v1/daemon/sessions/{id}/limits` with its machine key, and the session
id is the one baked into the relay's argv.

The payload carries the pinned account (name, emoji, provider, pool), the usage
windows with pace, the caps actually in force — the account's `SoftLimits` with
any `CctuiAgent` per-child budget merged in as `session_usd` — this session's
spend so far, any durable block already written onto the session row, the
`decision` for the current model, a `per_model` map so an orchestrator can
see that one model's weekly window is blocked while another is fine, and —
when the session may spawn — its `children` slots (`used`, `max`, `depth_left`).

```jsonc
{
  "account": {
    "name": "dorsk-main",
    "emoji": "🐧",
    "provider": "anthropic",
    "pool": "personal"
  },
  "windows": [
    { "key": "session", "label": "5h", "utilization": 46.0, "resets_at": "…" }
  ],
  "caps": { "session": { "cap_pct": 90 }, "session_usd": { "cap_usd": 20 } },
  "spend": { "session_usd": 3.42 },
  "decision": { "allow": true },
  "per_model": {
    "claude-fable-5-1": {
      "allow": false,
      "retry_after_secs": 5400,
      "key": "weekly_model:fable"
    },
    "claude-opus-5": { "allow": true }
  },
  "children": { "used": 3, "max": 16, "depth_left": 3 },
  "age_secs": 41,
  "stale": false
}
```

The one-line rendering that precedes it reads:

```
🐧dorsk-main · 5h 46% resets in 2h10 · weekly 71% · budget $3.42/$20 · claude-fable-5-1 weekly_model:fable BLOCKED for 1h30 · claude-opus-5 ok · children 3/16
```

**It fails soft, on purpose.** An empty or cold usage cache returns no windows, an
allowing `decision` and `stale: true` rather than an error — a refusal would be
read as "I am blocked" and stall a wave that was fine. A session with no gateway
token at all (a non-proxied adapter) gets a `404` whose reason says so; nothing
on cctui's side is capping such a session.

Do **not** use the human `GET /api/v1/accounts/usage` for this. It is
`require_human`, it lists every credential the owner holds, and a pooled or
shared session cannot tell which gauge is its own.

A harness that names its own session (opencode returns `ses_…`) is metered under
the spawn key until it registers; `rebind_spawn_key` moves the token, the recorded
usage, the child's budget and its capability onto the registered id in one step.
Miss that and the usage FK to `sessions(id)` rejects every insert and the child's
spend reads $0.

## Agent-posted images

An agent shows the user a picture by writing a markdown image marker with an
absolute local path into its own message text:

```
![login page after the fix](/tmp/shot.png)
```

The daemon (`imagepost.rs`) finds the marker in an assistant message from any
harness, uploads the file to the session's blob store and rewrites the marker to
`![alt](cctui-img://<id>)`, which the webui renders inline. The file must:

- canonicalize (symlinks resolved) to a regular file under `$HOME`, `/tmp` or
  `$TMPDIR`;
- be png, jpeg, gif or webp by its magic bytes, with a `.png`, `.jpg`, `.jpeg`,
  `.gif` or `.webp` extension;
- be at most 5 MB. A session keeps at most 200 images and 100 MB in total.

A marker that fails any check stays as the agent wrote it, as a plain path.

Every session is told this in one line of its `<cctui-session-context>` block
(`preamble::IMAGE_LINE`): always for claude-code, and for codex, opencode and
ACP whenever that block is sent at all. For claude-code, the line before it
says thinking is never shown as a reply: a marker or answer written only in
thinking reaches no one, and the webui footnotes a turn that ended on thinking
with "no reply was sent".

An image belongs to the session that posted it. `cctui-img://<id>` resolves
against the session showing it; `cctui-img://<session>/<id>` names the owner, and
the webui fetches it from `GET /api/v1/sessions/<session>/images/<id>`. That
route's guard is the owner session's transcript-read check, and the handler
serves the blob only under that session's id, so a viewer sees a cross-session
image exactly when they may read the session it came from.

- A `CctuiSend` body is rewritten like assistant prose before it is sent
  (`agenttool::run_send_peer`): markers upload to the sender's session and every
  ref is qualified with the sender's id, so the recipient's transcript renders
  them. A `remote:` peer's body is sent as written, since another cctui cannot
  read this one's store.
- A child's final message reaches the parent with its refs qualified with the
  child's id (`childwatch::apply_message`). The parent renders the image once it
  copies the marker into its own reply.
- Other tool calls are not scanned. Tool inputs and results render as code, so
  a marker inside one shows as text.
