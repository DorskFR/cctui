# WorkerProfile CRD (`cctui.dev/v1alpha1`)

`WorkerProfile` is the operator-authored description of a worker workload
_shape_. The dispatcher instantiates it into a Job; the injection webhook
augments the resulting pod at admission. Types live in `crates/cctui-orchestrator`
(`WorkerProfile`, `WorkerProfileSpec`) and are importable by the webhook and
dispatcher crates.

## Trust model

The author is **trusted** — the operator owns the cluster and manages profiles
via GitOps/Argo. The schema is for ergonomics and consistency, **not** tenant
isolation, so it is a thin, mostly-passthrough shape close to a
`PodTemplateSpec`. The only adversary is the agent inside the worker container.

A dispatch request may select a profile **only by name**; it never sets any
field of the spec.

## Identifying the worker container

Exactly one container is sandboxed by the webhook. By convention it is the
container named `worker`; a profile overrides the name with `spec.workerContainer`.
The mutating webhook, the validating webhook and the dispatcher all resolve it
via `WorkerProfileSpec::worker_container_name()` (explicit `workerContainer`,
else the `worker` default). The worker container's
shape comes from the first-class fields (`image`, `command`, `args`, `resources`,
`env`); everything in `containers`/`initContainers` is the surrounding app stack
and is left untouched.

## Field ownership

| Field                                                                                                                        | Owner      | Notes                                                                                                                                                                                                                                                                                                                                          |
| ---------------------------------------------------------------------------------------------------------------------------- | ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `image`, `command`, `args`, `resources`, `env`                                                                               | operator   | worker-container shape; `env` is non-secret                                                                                                                                                                                                                                                                                                    |
| `envFrom`, `volumeMounts`                                                                                                    | operator   | worker-container env sources / mounts; non-secret config, mounts name operator-owned `volumes`                                                                                                                                                                                                                                                 |
| `workerContainer`                                                                                                            | operator   | overrides the sandboxed container name (default `worker`)                                                                                                                                                                                                                                                                                      |
| `containers`, `initContainers`, `volumes`, `imagePullSecrets`, `nodeSelector`, `tolerations`, `affinity`, `runtimeClassName` | operator   | passthrough pod shape; webhook does not sandbox these                                                                                                                                                                                                                                                                                          |
| `podAnnotations`                                                                                                             | operator   | stamped onto each instantiated pod's template metadata; the dispatcher's own `cctui.dev/*` session annotations win on key conflict                                                                                                                                                                                                             |
| `pod`                                                                                                                        | operator   | `labels`, `annotations` (stamped onto the Job **and** its pod template) and `priorityClassName`, for clusters whose admission policies require them (see [Pod labels, annotations and priority](#pod-labels-annotations-and-priority))                                                                                                         |
| `serviceAccountName`                                                                                                         | operator   | identity / secret scope mapping; the dispatch request never sets this                                                                                                                                                                                                                                                                          |
| `gpgSigning`                                                                                                                 | operator   | opt-in; webhook wires a gpg-agent socket into the worker container                                                                                                                                                                                                                                                                             |
| `guard`                                                                                                                      | operator   | guard-proxy sidecar `envFrom`/`env` layered over `guard-proxy-env`; widening needs `allowPrivateEgress`; `cloudIdentity` confines a cloud identity webhook's token to the guard-proxy (see worker-contract.md)                                                                                                                                 |
| `posture`                                                                                                                    | operator   | `root` or `nonroot`: the worker container's security posture (see [Posture](#posture)); unset is `root`                                                                                                                                                                                                                                        |
| `preflight`                                                                                                                  | operator   | `mode` (`enforce`/`warn`/`off`) and extra `deny` targets for the worker's pre-flight isolation check, rendered as `CCTUI_PREFLIGHT_*` worker env after the per-run env, so neither the profile's own `env` nor a dispatch can override them (see worker-contract.md)                                                                           |
| `dnsResolver`                                                                                                                | operator   | restricted DNS resolver (IPv4 or pod-search-relative name) rendered as `WORKER_DNS_RESOLVER` on the injected `net-init`; unset uses the orchestrator's `CCTUI_ORCH_DNS_RESOLVER`, else `cctui-worker-dns`. A resolver that does not resolve fails the pod; neither the profile's `env` nor a dispatch can override it (see worker-contract.md) |
| `maxInflight`                                                                                                                | operator   | how many dispatches of this profile run at the same time; more wait as suspended Jobs; unset is no limit                                                                                                                                                                                                                                       |
| `sidecarResources`                                                                                                           | operator   | `netInit` / `guardProxy` container `resources` blocks merged key by key over the injected sidecars' defaults (net-init 10m/16Mi/4Mi request, 100m/64Mi/16Mi limit; guard-proxy 25m/32Mi/32Mi request, 500m/256Mi/128Mi limit, as cpu/memory/ephemeral-storage), so a namespace `LimitRange` default never sizes them                           |
| per-run env (session id, reply URL, task payload, ...)                                                                       | dispatcher | layered onto the worker `env` at Job creation                                                                                                                                                                                                                                                                                                  |
| secretless credential envelope, gpg-agent socket                                                                             | webhook    | injected into **only** the worker container at pod admission                                                                                                                                                                                                                                                                                   |

## Scheduling on dedicated nodes

`spec.tolerations` accepts Kubernetes `Toleration` objects (`key`, `operator`,
`value`, `effect`, `tolerationSeconds`) and passes them to the Job's Pod
template. Pair a dedicated-node `NoSchedule` toleration with `nodeSelector`
to both permit and confine placement. See the
[core deployment checklist](core-kubernetes.md) and its example profile.

Tolerations are operator-owned. Admission rejects missing, changed or extra
entries, except the standard Kubernetes node-health and memory-pressure
admission additions. Job templates receive no such exception: changing a
profile's tolerations triggers the existing queued-Job drift repair. Profiles
without the field keep their existing scheduling behavior.

`spec.affinity` takes a Kubernetes `Affinity` (`nodeAffinity`, `podAffinity`,
`podAntiAffinity`) and is passed to the Pod template verbatim. Admission
requires the pod's affinity to equal the profile's, and a change triggers the
same drift repair.

## Pod labels, annotations and priority

Some clusters' admission policies require labels, annotations or a priority
class on every pod. `spec.pod` provides them:

```yaml
spec:
  pod:
    labels:
      team: platform
    annotations:
      policy.example.dev/owner: platform
    priorityClassName: cctui-workers
```

`labels` and `annotations` land on both the Job and its Pod template;
`priorityClassName` on the Pod template. cctui-managed keys always win, and the
validating webhook denies a pod whose profile tries to set one: labels and
annotations under `cctui.dev/` or `batch.kubernetes.io/`, and the
`job-name` / `controller-uid` labels the Job controller selects on. The
dispatcher refuses to create the Job for such a profile, too.

A pod's `priorityClassName` must equal the profile's. When the profile sets
none, an admitted pod may still carry the cluster's global default class, which
priority admission adds. Changing the class triggers the queued-Job drift
repair. A profile without `spec.pod` renders the Job byte-for-byte as before.
`podAnnotations` remains a template-only annotation map where the dispatcher's
own keys win silently.

## Posture

`spec.posture` picks the worker container's `securityContext`. The webhook
renders it; a profile never sets the worker `securityContext` itself.

|                                       | `root`                                                                                                          | `nonroot`                                              |
| ------------------------------------- | --------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| worker user                           | uid 0 (the supervisor drops the agent to 1000)                                                                  | `runAsUser`/`runAsGroup: 1000`, `runAsNonRoot: true`   |
| worker capabilities                   | `drop: [ALL]` + `SYS_ADMIN`, `CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `FSETID`, `KILL`, `SETUID`, `SETGID`, `SETPCAP` | `drop: [ALL]`, `allowPrivilegeEscalation: false`       |
| seccomp / AppArmor                    | runtime default / `Unconfined`                                                                                  | `RuntimeDefault` / runtime default                     |
| `overlay` emptyDir + `/overlay` mount | yes                                                                                                             | no                                                     |
| `WARM_REPO_DIR`                       | overlayfs warm cache                                                                                            | stripped from the worker env                           |
| guard-proxy sidecar                   | uid/gid 1337, `drop: [ALL]`, no privilege escalation                                                            | same, plus `runAsNonRoot` and `RuntimeDefault` seccomp |
| `net-init`, pod `fsGroup: 1000`       | unchanged                                                                                                       | unchanged                                              |

**Unset is `root`, permanently.** The CRD schema has no default on purpose:
the API server applies structural defaults to stored objects when it reads
them, so a schema default would flip every existing profile. A profile without
the field renders exactly the pod it rendered before `posture` existed.

**New profiles set `posture: nonroot` explicitly.** Start from:

```yaml
apiVersion: cctui.dev/v1alpha1
kind: WorkerProfile
metadata:
  name: example
spec:
  image: registry.example.com/acme/cctui-worker-agents:latest # built FROM cctui-worker
  posture: nonroot
```

Move an existing profile by adding `posture: nonroot` to it; queued Jobs of
that profile are rebuilt like any other template drift. Set `posture: root`
to opt back in.

The dispatcher stamps `cctui.dev/posture: nonroot` on the pod template of a
`nonroot` profile (a `root` Job carries no annotation, and a `podAnnotations`
copy is dropped); the mutating webhook renders from it and denies an unknown
value. The validating webhook denies a pod whose annotation doesn't match its
profile's posture, and a `nonroot` worker whose `securityContext` is weaker
than the table above, or whose pod sets the legacy
`container.apparmor.security.beta.kubernetes.io/<worker>: unconfined`
annotation.

A `nonroot` profile is denied (every pod it instantiates, with the reason)
when it contradicts the posture:

- `env` sets `WARM_REPO_DIR` (the overlayfs warm cache needs `SYS_ADMIN`; bake
  the warm repo into the image instead);
- `volumes` has one named `overlay`, or `volumeMounts` mounts `overlay` or
  `/overlay`;
- a passthrough `containers`/`initContainers` entry is `privileged: true`,
  adds capabilities or sets `runAsUser: 0` (`net-init` stays the pod's only
  privileged container).

The image must support a non-root start (see worker-contract.md, Non-root
start).

## Rule of Two: exposure and human gate

`spec.exposure` declares what the profile's agent is exposed to:
`untrustedInput` (it reads text others wrote: tickets, PR comments, web
pages), `sensitiveData` (private repos, usable credentials, internal
services) and `outward` (push, comments, chat posts, any shared write). An
unattended agent may hold at most two. A profile that declares all three needs
a `spec.humanGate`, or the validating webhook denies its pods. The operator can
turn this off with `CCTUI_ORCH_REQUIRE_HUMAN_GATE=false` on the orchestrator,
which logs a warning at startup. `outwardHeldForApproval` on a profile that declares all three is
denied either way. A profile with no `exposure` is admitted with an "exposure
undeclared" warning.

`spec.humanGate` names a gate rule set: the built-in `noPush` or
`draftPrOnly`, `outwardHeldForApproval`, or a gate the operator's gate rules
define (see [Gate rules](#gate-rules)). A name with no rule set is denied.

```yaml
spec:
  exposure: { untrustedInput: true, sensitiveData: true, outward: true }
  humanGate: draftPrOnly
```

The mutating webhook renders the gate onto the guard-proxy sidecar as
`GUARD_PROXY_HUMAN_GATE` (container env, so it wins over every `envFrom`
source; `spec.guard.env` may not set it). The guard-proxy enforces the gate's
rule set. The built-in sets police GitHub egress (`github.com`,
`www.github.com`, `gist.github.com`, `api.github.com`, `uploads.github.com`):

| gate                     | refused                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `noPush`                 | `git push` (receive-pack discovery and upload); API writes to refs (`git/refs`), contents, merges (`merges`, `merge-upstream`, `pulls/{n}/merge`), `pulls/{n}/update-branch`, branch renames, releases, repository settings/deletion/transfer; the GraphQL mutations that move a ref or merge (`createRef`, `updateRef(s)`, `deleteRef`, `createCommitOnBranch`, `mergeBranch`, `mergePullRequest`, `enablePullRequestAutoMerge`, `enqueuePullRequest`, `revertPullRequest`, `updatePullRequestBranch`, `updateRepository`, `archiveRepository`); every API write and mutation outside the allow-list below |
| `draftPrOnly`            | a push or API write to a protected branch, or to a ref that is not a branch (tags included); a pull request created without `draft: true` (REST body, or GraphQL `createPullRequest(input: $v)` whose `$v.draft` is `true`; an inline input is refused); `markPullRequestReadyForReview`; every merge; branch renames, releases, repository settings writes; the same ref-moving GraphQL mutations as `noPush` except `updatePullRequestBranch`; every API write and mutation outside the allow-list below                                                                                                  |
| `outwardHeldForApproval` | nothing yet: there is no approval flow to hold an outward write for. Admission denies it on a profile that declares all three exposures; on any other profile it is a no-op.                                                                                                                                                                                                                                                                                                                                                                                                                                |

Under `noPush` and `draftPrOnly`, reads pass, an `uploads.github.com` write is
refused, and an `api.github.com` write (any method but `GET`, `HEAD`,
`OPTIONS`) is refused unless it is one of:

| allowed write | REST (under `repos/{o}/{r}` or `repositories/{id}`)                                                                                             | GraphQL mutation                                                                                                                                                                                                                                                                                                                              |
| ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| issues        | `POST issues`, `PATCH issues/{n}`, labels and assignees on `issues/{n}`                                                                         | `createIssue`, `updateIssue`, `closeIssue`, `reopenIssue`, `addLabelsToLabelable`, `removeLabelsFromLabelable`, `addAssigneesToAssignable`, `removeAssigneesFromAssignable`                                                                                                                                                                   |
| comments      | `POST issues/{n}/comments`, `PATCH`/`DELETE issues/comments/{id}`                                                                               | `addComment`, `updateIssueComment`, `deleteIssueComment`                                                                                                                                                                                                                                                                                      |
| reviews       | `pulls/{n}/reviews[/{id}[/events]]`, `pulls/{n}/comments[/{id}/replies]`, `PATCH`/`DELETE pulls/comments/{id}`, `pulls/{n}/requested_reviewers` | `addPullRequestReview`, `submitPullRequestReview`, `updatePullRequestReview`, `deletePullRequestReview`, `addPullRequestReviewComment`, `updatePullRequestReviewComment`, `deletePullRequestReviewComment`, `addPullRequestReviewThread`, `addPullRequestReviewThreadReply`, `resolveReviewThread`, `unresolveReviewThread`, `requestReviews` |
| reactions     | `POST`/`DELETE` `reactions` on an issue, an issue comment or a review comment                                                                   | `addReaction`, `removeReaction`                                                                                                                                                                                                                                                                                                               |
| pull requests | `POST pulls` (a draft under `draftPrOnly`), `PATCH pulls/{n}` whose body sets only `title`/`body`                                               | `createPullRequest` (a draft under `draftPrOnly`), `updatePullRequest` whose `input` variable sets only `pullRequestId`, `title`, `body`, `clientMutationId`, `convertPullRequestToDraft`, `markPullRequestReadyForReview` (`noPush` only)                                                                                                    |
| branch writes | `draftPrOnly` only: `git/refs`, `contents`, `merges`, `merge-upstream` to an unprotected branch, `pulls/{n}/update-branch`                      | `updatePullRequestBranch` (`draftPrOnly` only)                                                                                                                                                                                                                                                                                                |
| git objects   | `POST git/blobs`, `git/trees`, `git/commits`, `git/tags`                                                                                        |                                                                                                                                                                                                                                                                                                                                               |

Everything else is refused, among them Actions workflow dispatch and re-runs,
`dispatches`, secrets, deploy keys, webhooks, collaborators, environments,
branch protection, rulesets, commit statuses and check runs, a pull request
`base` change, and every write outside a repository (`/user`, `/orgs`,
`/gists`). A GraphQL document is classified by the top-level fields of each
`mutation` operation; one that selects them through a fragment is refused.
Under `noPush`, pull requests can still be opened from branches that already
exist.

Protected branches are `main`, `master`, `trunk` and the repository's real
default branch, whatever its name: the guard asks the request's own host for it
once per repository, with the credential it injects there. If it can't be found
out, only a push that creates a new branch passes. A GraphQL mutation doesn't
name its repository, so there the list alone counts. Add more branches with
`GUARD_PROXY_PROTECTED_BRANCHES` (comma-separated) in `spec.guard.env`, or with
`protectedBranches` in a rule set.

The guard reviews a request only on a host it intercepts, so under an enforced
gate every host its rule set polices that the agent uses must be in the inject
config; one that is not is refused at connect time. Under every gate, whatever
its rules, every intercepted request must carry exactly one `Host` header naming the host
it connected to (TLS SNI or `CONNECT` authority; port and case ignored), so a
request cannot be reviewed as one GitHub host and routed to another. Plain HTTP to those
hosts is refused too. A refused request gets `403` with a JSON `message` naming
the gate. A request the guard cannot read is refused: a body over 1 MiB that
the decision needs (large `contents` writes), an encoded body, a
method-override header, bad percent-encoding or dot segments in the path, a
push command list it cannot parse (push certificates included).

A gate that names no rule set, or a gate rules file that does not parse,
refuses every outbound connection except the pod's own cctui server channel.

### Gate rules

Rule sets are operator config, read by the guard-proxy from
`/etc/guard-proxy/gates.json` (`GUARD_PROXY_GATE_RULES`): add a `gates.json`
key to the `guard-proxy-inject` ConfigMap next to `inject.json`. Without the
file the guard knows only the built-in sets. Mount the same file into the
orchestrator and point `CCTUI_ORCH_GATE_RULES` at it, so admission knows which
gate names exist.

```json
{
  "gates": {
    "draftPrOnly": {
      "extends": "draftPrOnly",
      "hosts": {
        "uploads.github.com": {
          "rest": [{ "method": "POST", "path": "/user-attachments/assets" }]
        }
      }
    }
  }
}
```

This is `deploy/examples/guard-gates/gates.json`: `draftPrOnly` plus image
attachments (the endpoint GitHub's comment editor uploads screenshots to),
with release-asset uploads still refused. Rolling it out is a ConfigMap change.

A rule set without `extends` replaces any set of that name; `extends` starts
from another set and adds to it (naming the set's own name starts from the
built-in one). A set holds:

| field                    | meaning                                                                                                                                                               |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `protectedBranches`      | branch names every branch check refuses, added to the base's                                                                                                          |
| `hosts.<host>.kind`      | `api` (REST rules plus GraphQL at `/graphql`), `rest` (REST rules only) or `git` (smart HTTP: only pushes are reviewed); required for a host the base does not police |
| `hosts.<host>.push`      | `git` hosts: `refuse` (default) or `unprotectedBranches`                                                                                                              |
| `hosts.<host>.rest`      | allowed writes: `method` (one, a list, or `*`), `path` and an optional `check`                                                                                        |
| `hosts.<host>.mutations` | allowed GraphQL mutations: a name, or `{ "name", "check" }`                                                                                                           |

A `path` is matched segment by segment, case-insensitively, after
percent-decoding: `*` is one segment, a trailing `**` any number, a leading
`{repo}` is `repos/{owner}/{repo}` or `repositories/{id}`. A `check` is
`{"onlyKeys": [...]}` (the JSON body, or a mutation's `input` variable, sets no
other key), `{"isTrue": "draft"}`, `{"branchField": "branch"}` (that field names
an unprotected branch; absent is the default branch, refused),
`{"refField": "ref"}` (`refs/heads/` of an unprotected branch) or
`"branchInPath"` (the trailing `**` names an unprotected branch). A write is
allowed when any rule matching it allows it; reads always pass. Hosts outside
every rule set are not reviewed. Rules cannot lift the request invariants
above.

Not covered: SSH remotes (no name to match; they stay off the allow-list),
GitHub Enterprise hosts, and git hosts other than GitHub.

## Guard placement

`spec.guard.placement` picks where the guard-proxy runs. Unset is `sidecar`,
and renders every pod exactly as before the field existed.

|                                | `sidecar` (default)                                  | `pod`                                                                                    |
| ------------------------------ | ---------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| guard-proxy                    | native sidecar in the worker pod, `transparent` mode | its own pod `<job>-g<4 hex>` + Service, `forward` mode behind a per-dispatch proxy token |
| `net-init` (root, `NET_ADMIN`) | yes                                                  | no                                                                                       |
| worker `securityContext`       | per `spec.posture`                                   | restricted uid 1000 (`posture: nonroot` required)                                        |
| egress enforcement             | iptables REDIRECT in the pod's netns                 | static NetworkPolicies + the proxy env (`WORKER_NET_MODE=external-pod`)                  |
| gpg signing                    | forwarded agent socket                               | not forwarded: commits are unsigned                                                      |
| extra dispatcher RBAC          | none                                                 | `pods` create/delete, `services` create/delete                                           |

```yaml
spec:
  posture: nonroot
  guard:
    placement: pod
```

A `pod` placement with `posture: root` (or unset) is refused at dispatch and at
admission. The guard pod is built from the same container the sidecar gets
(`guard-proxy-env`, `spec.guard.env`/`envFrom`/`cloudIdentity`,
`spec.humanGate`, `spec.sidecarResources.guardProxy`), runs as the profile's
`serviceAccountName`, and takes its scheduling from the profile's
`nodeSelector`, `tolerations`, `imagePullSecrets` and priority class. Its image
is the dispatcher's `CCTUI_ORCH_SIDECAR_IMAGE`, else
`ghcr.io/dorskfr/cctui-worker:<dispatcher version>`. A queued Job gets its
guard when it resumes; editing the placement of a profile with queued Jobs
rebuilds them for the new placement. The NetworkPolicies, the RBAC Role and a
canary profile are under `deploy/examples/guard-pod/`; see
[Guard pod mode](./worker-contract.md#guard-pod-mode-external-pod).

## Regenerating the CRD YAML

`deploy/workerprofile-crd.yaml` is generated — do not hand-edit:

```sh
cargo run -p cctui-orchestrator --bin crdgen > deploy/workerprofile-crd.yaml
```

Each GitHub release attaches it as `workerprofile-crd.yaml`:

```sh
gh release download vX.Y.Z --repo DorskFR/cctui --pattern workerprofile-crd.yaml
kubectl apply -f workerprofile-crd.yaml
```
