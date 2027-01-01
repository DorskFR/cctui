---

title: Kubernetes
description: Run agents as throwaway pods, with a sandbox, limited network access and credentials the agent cannot read.
---

cctui can run a task in a Kubernetes pod of its own. The pod starts, an agent does the task, and the pod ends. You see the session in cctui like any other.

A **dispatcher** is a small service in your cluster. It receives a task from cctui and creates one Kubernetes Job for it. A **WorkerProfile** describes the pod: image, resources and limits. The **guard proxy** is a second container in the pod. All traffic of the agent goes through it.

> [!NOTE]
> This setup is for people who run a cluster. Steps 1 to 5 need a cluster admin: they create a custom resource type, admission webhooks, a namespace and roles. Later, somebody with rights in the namespace can change profiles.

## What you need

- A cctui server that the pods can reach, and that knows its own address (`CCTUI_EXTERNAL_URL`).
- A cctui [account](/accounts/) for the model. A worker has no login of its own.
- [cert-manager](https://cert-manager.io) in the cluster for the webhook certificate, or a certificate you make yourself.
- An image registry the cluster can pull from.
- Nodes with a Linux kernel that has Landlock. Without it the worker does not start.
- `kubectl`, `docker` and `jq` on your computer.

The examples use the namespace `cctui-workers` and version `0.37.0`. Use the version of your server for all images.

## 1. Let the server trust the cluster

A pod proves who it is with a Kubernetes token. The server accepts tokens only from clusters you list. Get the name of your cluster's issuer and its public keys:

```sh
kubectl get --raw /.well-known/openid-configuration | jq -r .issuer
kubectl get --raw /openid/v1/jwks > cluster-jwks.json
```

Mount `cluster-jwks.json` into the server container, set this environment variable on the server, and restart it:

```sh
CCTUI_DISPATCH_TRUSTED_ISSUERS='[{"issuer":"<issuer>","jwks_file":"/etc/cctui/cluster-jwks.json"}]'
```

If the issuer is a public address, as on EKS, leave out `jwks_file`. Export the file again when the cluster changes its signing keys.

## 2. Create the namespace and the resource type

```sh
kubectl create namespace cctui-workers
kubectl label namespace cctui-workers pod-security.kubernetes.io/enforce=privileged
kubectl apply -f https://github.com/DorskFR/cctui/releases/download/v0.37.0/workerprofile-crd.yaml
```

The label is needed because a short setup container in each pod changes the network rules. The stricter Pod Security levels refuse it. Use the namespace for workers only.

## 3. Install the webhooks

`cctui-orchestrator` adds the sandbox to every worker pod and refuses pods that do not match their profile. Workers do not run without it. Save this as `orchestrator.yaml` and run `kubectl apply -f orchestrator.yaml`:

```yaml
apiVersion: v1
kind: Namespace
metadata:
  name: cctui-system
---
apiVersion: v1
kind: ServiceAccount
metadata:
  name: cctui-orchestrator
  namespace: cctui-system
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: cctui-orchestrator
  namespace: cctui-workers
rules:
  - apiGroups: [cctui.dev]
    resources: [workerprofiles]
    verbs: [get]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: cctui-orchestrator
  namespace: cctui-workers
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: Role
  name: cctui-orchestrator
subjects:
  - kind: ServiceAccount
    name: cctui-orchestrator
    namespace: cctui-system
---
apiVersion: cert-manager.io/v1
kind: Issuer
metadata:
  name: cctui-orchestrator
  namespace: cctui-system
spec:
  selfSigned: {}
---
apiVersion: cert-manager.io/v1
kind: Certificate
metadata:
  name: cctui-orchestrator
  namespace: cctui-system
spec:
  secretName: cctui-orchestrator-tls
  dnsNames: [cctui-orchestrator.cctui-system.svc]
  issuerRef:
    name: cctui-orchestrator
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: cctui-orchestrator
  namespace: cctui-system
spec:
  selector:
    matchLabels: { app: cctui-orchestrator }
  template:
    metadata:
      labels: { app: cctui-orchestrator }
    spec:
      serviceAccountName: cctui-orchestrator
      containers:
        - name: orchestrator
          image: ghcr.io/dorskfr/cctui-orchestrator:0.37.0
          env:
            - { name: CCTUI_ORCH_TLS_CERT, value: /tls/tls.crt }
            - { name: CCTUI_ORCH_TLS_KEY, value: /tls/tls.key }
          ports:
            - containerPort: 8443
          readinessProbe:
            httpGet: { path: /readyz, port: 8443, scheme: HTTPS }
          volumeMounts:
            - { name: tls, mountPath: /tls, readOnly: true }
      volumes:
        - name: tls
          secret:
            secretName: cctui-orchestrator-tls
---
apiVersion: v1
kind: Service
metadata:
  name: cctui-orchestrator
  namespace: cctui-system
spec:
  selector: { app: cctui-orchestrator }
  ports:
    - { port: 443, targetPort: 8443 }
---
apiVersion: admissionregistration.k8s.io/v1
kind: MutatingWebhookConfiguration
metadata:
  name: cctui-orchestrator
  annotations:
    cert-manager.io/inject-ca-from: cctui-system/cctui-orchestrator
webhooks:
  - name: mutate.cctui.dev
    admissionReviewVersions: [v1]
    sideEffects: None
    failurePolicy: Fail
    clientConfig:
      service:
        { name: cctui-orchestrator, namespace: cctui-system, path: /mutate }
    namespaceSelector:
      matchLabels: { kubernetes.io/metadata.name: cctui-workers }
    objectSelector:
      matchExpressions:
        - { key: cctui.dev/worker-profile, operator: Exists }
    rules:
      - apiGroups: [""]
        apiVersions: [v1]
        operations: [CREATE]
        resources: [pods]
---
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingWebhookConfiguration
metadata:
  name: cctui-orchestrator
  annotations:
    cert-manager.io/inject-ca-from: cctui-system/cctui-orchestrator
webhooks:
  - name: validate.cctui.dev
    admissionReviewVersions: [v1]
    sideEffects: None
    failurePolicy: Fail
    clientConfig:
      service:
        { name: cctui-orchestrator, namespace: cctui-system, path: /validate }
    namespaceSelector:
      matchLabels: { kubernetes.io/metadata.name: cctui-workers }
    objectSelector:
      matchExpressions:
        - { key: cctui.dev/worker-profile, operator: Exists }
    rules:
      - apiGroups: [""]
        apiVersions: [v1]
        operations: [CREATE]
        resources: [pods]
```

## 4. Prepare the namespace for workers

The guard proxy reads two ConfigMaps. Both must exist, even if they are empty. Save this as `workers.yaml` and apply it:

```yaml
apiVersion: v1
kind: ServiceAccount
metadata:
  name: cctui-worker
  namespace: cctui-workers
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: guard-proxy-env
  namespace: cctui-workers
data: {}
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: guard-proxy-inject
  namespace: cctui-workers
data:
  inject.json: "[]"
---
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: cctui-workers-no-ingress
  namespace: cctui-workers
spec:
  podSelector:
    matchExpressions:
      - { key: cctui.dev/worker-profile, operator: Exists }
  policyTypes: [Ingress]
```

The network policy keeps other pods away from the guard proxy. It works only if your cluster network enforces network policies.

## 5. Install the dispatcher

### Register it in cctui

The **Dispatchers** page is only for administrators. Sign in as an administrator with a user of their own, not with the bootstrap admin token. To make one, give a new user the scope `admin`: see [Create a user](/sign-in/#create-a-user). The dispatcher belongs to that user, and only that user can dispatch to it. Another user needs a **Dispatch policy** that names it. Open **Settings › Dispatchers**, and select **Enroll dispatcher**. Enter the name `kube`, keep the type `kubernetes`, and choose a default account. Copy the key. It is shown once.

### Store its configuration

Save this as `dispatcher.toml`:

```toml
server_url = "https://cctui.example.com"
dispatcher_key = "<key>"
namespace = "cctui-workers"
default_profile = "default"
```

If the pods reach the server under another address, add `worker_cctui_url`. Then create the Secret and delete the file:

```sh
kubectl -n cctui-workers create secret generic cctui-dispatcher --from-file=dispatcher.toml
```

### Run it

Save this as `dispatcher.yaml` and apply it:

```yaml
apiVersion: v1
kind: ServiceAccount
metadata:
  name: cctui-dispatcher
  namespace: cctui-workers
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: cctui-dispatcher
  namespace: cctui-workers
rules:
  - apiGroups: [batch]
    resources: [jobs]
    verbs: [get, list, create, delete, patch]
  - apiGroups: [""]
    resources: [pods]
    verbs: [get, list]
  - apiGroups: [""]
    resources: [pods/log]
    verbs: [get]
  - apiGroups: [cctui.dev]
    resources: [workerprofiles]
    verbs: [get]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: cctui-dispatcher
  namespace: cctui-workers
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: Role
  name: cctui-dispatcher
subjects:
  - kind: ServiceAccount
    name: cctui-dispatcher
    namespace: cctui-workers
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: cctui-dispatcher
  namespace: cctui-workers
spec:
  replicas: 1
  strategy:
    type: Recreate
  selector:
    matchLabels: { app: cctui-dispatcher }
  template:
    metadata:
      labels: { app: cctui-dispatcher }
    spec:
      serviceAccountName: cctui-dispatcher
      containers:
        - name: dispatcher
          image: ghcr.io/dorskfr/cctui-dispatcher-kube:0.37.0
          env:
            - { name: CCTUI_DISPATCHER_CONFIG, value: /config/dispatcher.toml }
          volumeMounts:
            - { name: config, mountPath: /config, readOnly: true }
      volumes:
        - name: config
          secret:
            secretName: cctui-dispatcher
```

The dispatcher shows as **connected** under **Settings › Dispatchers**.

## 6. Build a worker image

The image `ghcr.io/dorskfr/cctui-worker` contains no agent and cannot run a task alone. The repository has an example that adds Claude Code and Codex:

```sh
git clone --branch v0.37.0 https://github.com/DorskFR/cctui
cd cctui
docker build \
  --build-arg BASE_IMAGE=ghcr.io/dorskfr/cctui-worker:0.37.0 \
  -t registry.example.com/acme/cctui-worker:0.37.0 \
  deploy/examples/worker-agents
docker push registry.example.com/acme/cctui-worker:0.37.0
```

`--build-arg WITH_OPENCODE=1` adds opencode. For other agents and your own tools, see the [example](https://github.com/DorskFR/cctui/tree/main/deploy/examples/worker-agents). Keep the entrypoint of the base image.

## 7. Write a WorkerProfile

Find the address of the cluster DNS. The service is often called `kube-dns`:

```sh
kubectl -n kube-system get service kube-dns -o jsonpath='{.spec.clusterIP}'
```

Save this as `profile.yaml` with that address and apply it:

```yaml
apiVersion: cctui.dev/v1alpha1
kind: WorkerProfile
metadata:
  name: default
  namespace: cctui-workers
spec:
  image: registry.example.com/acme/cctui-worker:0.37.0
  posture: nonroot
  serviceAccountName: cctui-worker
  dnsResolver: <cluster DNS address>
  maxInflight: 2
  resources:
    requests: { cpu: "1", memory: 2Gi }
    limits: { memory: 4Gi }
  env:
    - name: WORKER_NET_ALLOW
      value: "github.com:443,api.github.com:443"
```

| Field                                             | Meaning                                                                                |
| ------------------------------------------------- | -------------------------------------------------------------------------------------- |
| `image`                                           | Your worker image                                                                      |
| `posture`                                         | `nonroot` runs the agent container without root rights. Without the field it is `root` |
| `dnsResolver`                                     | DNS server for the pod. Without it, a service named `cctui-worker-dns` must exist      |
| `maxInflight`                                     | How many workers of this profile run at once. More tasks wait in a queue               |
| `env`                                             | Settings that are not secret. `WORKER_NET_ALLOW` lists the hosts the agent may reach   |
| `nodeSelector`, `tolerations`, `imagePullSecrets` | The same as in a pod                                                                   |
| `exposure`, `humanGate`                           | Declare what the agent can reach, and block pushes or allow draft pull requests only   |

> [!WARNING]
> With the normal cluster DNS, an agent can send small amounts of data out through DNS queries. If that matters to you, run a DNS server that answers only for the names you allow.

All fields are described in [worker-profile-crd.md](https://github.com/DorskFR/cctui/blob/main/docs/worker-profile-crd.md).

## 8. Dispatch a task

On the **Sessions** page select **New session**, then **Dispatch**. Choose the dispatcher and the harness, write the prompt, and select **Dispatch**. The web UI always uses the default profile of the dispatcher.

To choose another profile, use the [API](/api/#dispatch-a-task):

```sh
curl -sS https://cctui.example.com/api/v1/sessions/dispatch \
  -H "Authorization: Bearer <key with the dispatch scope>" \
  -H 'Content-Type: application/json' \
  -d '{"dispatcher": "kube", "payload": {"profile": "default", "prompt": "Say hello."}}'
```

Watch the pod with `kubectl -n cctui-workers get jobs,pods`. The session appears when the worker has connected.

## Give a worker credentials

Do not put secrets in `env`. The guard proxy adds a credential to a request on its way out, and the agent sees only a placeholder. This example gives access to GitHub.

Create the secret:

```sh
kubectl -n cctui-workers create secret generic worker-github --from-literal=token=<GitHub token>
kubectl -n cctui-workers create role worker-github --verb=get --resource=secrets --resource-name=worker-github
kubectl -n cctui-workers create rolebinding worker-github --role=worker-github --serviceaccount=cctui-workers:cctui-worker
```

Then change the ConfigMap `guard-proxy-inject`:

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: guard-proxy-inject
  namespace: cctui-workers
data:
  inject.json: |
    [
      { "host": "api.github.com", "secret": "k8s:worker-github#token" },
      { "host": "github.com", "shape": "git", "secret": "k8s:worker-github#token" }
    ]
```

New workers use it. The hosts must also be in `WORKER_NET_ALLOW`. The agent cannot read the token, but it can use it for everything the token allows. Give the token few rights. Vault, OpenBao and AWS Secrets Manager work too, see [worker-contract.md](https://github.com/DorskFR/cctui/blob/main/docs/worker-contract.md).

## What a worker can reach

- The cctui server, the model through the gateway of the server, the hosts in `WORKER_NET_ALLOW`, and the package registries that match the files in the repository.
- Everything else is blocked, also private addresses and the metadata service of cloud providers.

Before the agent starts, the pod tests that these blocks work. If a test fails, the task does not run.

## When a dispatch fails

Open **Activity** in the account menu and set **Kind** to **Dispatch**. **Details** shows the reason, the exit code and the last log lines. **Re-dispatch** sends the task again.

| Message                                | What to do                                                                                 |
| -------------------------------------- | ------------------------------------------------------------------------------------------ |
| `dispatch identity: …`                 | The server does not trust the cluster. Check step 1                                        |
| `no agent CLI installed in this image` | The profile uses the base image. Check step 6                                              |
| `preflight: …`                         | A network block does not work, or the pod cannot reach the server. The text names the test |
| `reading WorkerProfile …`              | The profile does not exist in the namespace                                                |
| `ImagePullBackOff`                     | The cluster cannot pull the image                                                          |
| `no room for …`                        | No node had enough memory, processor time or disk space for four hours. Add room, or lower `resources.requests` |
| `pod pending for …`                    | The pod could not start within five minutes for another reason, for example no node matches the profile |
| Out of memory                          | Raise `resources.limits.memory`                                                            |

If a Job exists but no pod, a webhook refused it. `kubectl -n cctui-workers describe job <name>` shows why.

Stopped jobs are also one entry in the bell. Open it to run them again or to dismiss them. A job that had already pushed or posted says so.

The mark of the guard at the top of a session opens the list of what it refused, or would refuse while it only watches. Tick rows to copy finished lines for `[allowed]`.

## Limits and clean-up

- A worker stops after one hour. Set **Timeout min** for one task, or `CCTUI_WORKER_DEFAULT_TIMEOUT_MINUTES` on the dispatcher for all.
- `CCTUI_WORKER_MAX_INFLIGHT` on the dispatcher limits all workers together. Tasks above it are refused.
- Kubernetes deletes a finished Job after one hour. The transcript stays in cctui.
- Work that the agent did not push or send away is lost with the pod.
- Archiving the session of a running worker stops it.
- An admin can limit what a user may dispatch: **Users & keys**, the user, **Dispatch policy**.

To upgrade, first run `cctui-guard upgrade-check` on each of your context packs. It names the steps that 0.37.0 changes, see the [guide of the guard](https://github.com/DorskFR/cctui/blob/main/crates/cctui-guard/README.md#before-an-update-to-0370). Then update the server, apply the new resource type, and update the orchestrator, the dispatcher and your worker image to the same version.

To remove everything, remove the dispatcher in cctui and delete the parts in the cluster:

```sh
kubectl delete mutatingwebhookconfiguration,validatingwebhookconfiguration cctui-orchestrator
kubectl delete namespace cctui-workers cctui-system
kubectl delete crd workerprofiles.cctui.dev
```
