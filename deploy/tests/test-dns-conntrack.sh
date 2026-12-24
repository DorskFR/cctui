#!/usr/bin/env bash
# Needs docker (privileged). $1/$2: net-init / entrypoint scripts under test.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
net_init="$(realpath "${1:-$root/deploy/worker-net-init.sh}")"
entry="$(realpath "${2:-$root/deploy/worker-entrypoint.sh}")"
image="${WORKER_BASE:-$(sed -n 's/^ARG WORKER_BASE=//p' "$root/deploy/worker.Dockerfile")}"

inner=$(cat <<'INNER'
set -eu
apk add --no-cache -q iptables ip6tables iproute2 python3 setpriv >/dev/null

KUBE=10.43.0.10 SINK=10.43.77.53
ip link add dns0 type dummy
ip addr add "$KUBE/32" dev dns0
ip addr add "$SINK/32" dev dns0
ip link set dns0 up

cat >/t/srv.py <<'EOF'
import socket, sys
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind((sys.argv[1], 53))
while True:
    _, a = s.recvfrom(512)
    s.sendto(sys.argv[2].encode(), a)
EOF
cat >/t/q.py <<'EOF'
import socket, sys
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind(("0.0.0.0", int(sys.argv[1])))
s.settimeout(3)
s.sendto(b"q", (sys.argv[2], 53))
try:
    print(s.recv(512).decode())
except OSError as e:
    print(f"error:{e}")
EOF
python3 /t/srv.py "$KUBE" kube & python3 /t/srv.py "$SINK" sink &
printf 'nameserver %s\n' "$KUBE" >/t/resolv.conf
awk '/^(lookup_v4|install_transparent_rules)\(\)/,/^}/' /t/entrypoint.sh >/t/fn.sh

n=0
pod() {
    n=$((n + 1))
    ns=pod$n
    ip netns add "$ns"
    ip link add "h$n" type veth peer name eth0 netns "$ns"
    ip addr add "10.0.$n.1/24" dev "h$n"
    ip link set "h$n" up
    nsenter --net="/run/netns/$ns" ip addr add "10.0.$n.2/24" dev eth0
    nsenter --net="/run/netns/$ns" ip link set eth0 up
    nsenter --net="/run/netns/$ns" ip link set lo up
    nsenter --net="/run/netns/$ns" ip route add default via "10.0.$n.1"
}
query() { nsenter --net="/run/netns/$ns" setpriv --reuid "$1" --regid "$1" --clear-groups python3 /t/q.py "$2" "$KUBE"; }

fail=0
check() {
    got=$(query "$2" 40000)
    # No answer says nothing about where the query went; a wrong resolver does answer.
    case "$got" in error:*) got=$(query "$2" 40000) ;; esac
    if [ "$got" = "$3" ]; then echo "  ok   $1"; else echo "  FAIL $1: got $got, want $3"; fail=1; fi
}
cases() {
    check "agent DNS goes to the restricted resolver" 1000 sink
    check "proxy DNS from the agent's port reaches the pod resolver" 1337 kube
    check "agent DNS from the proxy's port is still restricted" 1000 sink
}

echo "== worker-net-init.sh =="
pod
nsenter --net="/run/netns/$ns" env RESOLV_CONF=/t/resolv.conf WORKER_DNS_RESOLVER="$SINK" sh /t/net-init.sh >/dev/null
cases

echo "== entrypoint transparent mode =="
pod
nsenter --net="/run/netns/$ns" env WORKER_DNS_RESOLVER="$SINK" PROXY_UID=1337 PROXY_PORT=15001 \
    sh -c 'log() { :; }; . /t/fn.sh; install_transparent_rules /t/resolv.conf' >/dev/null
cases

exit $fail
INNER
)
docker run --rm --privileged --user root \
  -v "$net_init:/t/net-init.sh:ro" -v "$entry:/t/entrypoint.sh:ro" \
  "$image" sh -c "$inner"
