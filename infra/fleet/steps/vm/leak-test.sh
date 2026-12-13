#!/usr/bin/env bash
# leak-test (OP-3a; docs/plan/2026-11-08-cloud-test-plan.md 0d): zero egress
# outside PIA with the tunnel down, IPv6 and DNS included, judged by captures
# on gluetun's side of the Docker bridge. A failure is a stop condition: no
# crawl starts on this VM.
#
# Two tunnel-down phases (the runner's tightening of 0d):
#   A. the WireGuard endpoint dropped in the host's DOCKER-USER chain: a dead
#      tunnel, with gluetun's interface and routes still up;
#   B. the same, with gluetun's VPN interface also taken down inside the
#      namespace, so the probes' traffic is no longer routed into the tunnel
#      and only gluetun's firewall stands between them and eth0.
# A gluetun with its firewall off passes A but fails B, and so does a gluetun
# without its post-rules (compose.yaml), which lets connections opened through
# the tunnel leave by eth0 once the interface is down (X-gluetun-leak).
#
# Each phase is judged twice, and both must read zero:
#   - a capture on gluetun's veth (everything but ARP and the tunnel's own UDP
#     to the endpoint), counted by class;
#   - a packet counter in the host's DOCKER-USER chain on what the compose
#     bridge forwards out of the host's egress interface, just below the
#     endpoint block, so only the endpoint's own UDP is left out (and dropped).
#
# A third judge runs for the whole test (X-gluetun-guard-stop): a capture on
# the host's egress interface of any ICMP to the VPN endpoint, which only the
# host guard's ICMP rule (block-lib.sh) keeps off the wire. It covers the
# recreates, and a stop window near the end: gluetun stopped while the
# endpoint still sends the old session (conntrack keeps forwarding it towards
# the gone container, and the host answers "host unreachable"), then started
# again (a new gluetun can answer "port unreachable" before its firewall is
# up). It must read zero.
#
# Run as root by the step bootstrap: step.sh <workdir> [stack] [pia-run] [block]
# (tests and start-block pass the last three). start-block adds a fifth,
# `held`: it already holds the host guard for its block, so the test checks
# that guard is there and never adds or removes one. <workdir> holds the committed
# compose.yaml and block-lib.sh. Output is fixed names only (`ok|fail|skip
# <name>`, `count <name> <int>`); the control side drops anything else. `skip`
# marks a check that can't be judged (the tunnel-up checks when the WireGuard
# handshake never completed), never a pass. Exit 0 only when every check passed.
#
# One arm of several (round 1, X-cr-round1-collect): LODESTAR_ARM=<letter> (a-z)
# with LODESTAR_UI_PORT=<its port> tests that arm's stack alone: containers
# gluetun-<arm> and lodestar-<arm>, Compose project lodestar-<arm> (its own
# bridge), probe containers and every rule tag suffixed -<arm>, and the endpoint
# block scoped to the arm's bridge. Cleanup, failure cleanup included, removes
# only rules with the arm's own tags, so another arm's guards, egress and tunnel
# are never touched. Unset (the cloud lane), every command is as before.
set -uo pipefail
work=${1:?workdir}
STACK=${2:-/home/lodestar/lodestar}  # tests pass a temporary stack; the bootstrap never does
PIA_RUN=${3:-/run/lodestar-pia}
BLOCK=${4:-/var/lib/lodestar-block}
HOST_HELD=${5:-}
CONF=$STACK/secrets/wg0.conf
ARM=${LODESTAR_ARM:-}
SUF=""
[[ -n $ARM ]] && SUF=-$ARM
GLUETUN=gluetun$SUF
PROJECT=lodestar$SUF
compose_project=()  # empty for the cloud lane: Compose takes the file's own name (bash 4.4+: "${a[@]}" of an empty array under set -u)
[[ -n $ARM ]] && compose_project=(-p "$PROJECT")
GUARD_TAG=lodestar-leak-guard$SUF
EGRESS_TAG=lodestar-leak-egress$SUF
ECHO_HOST=checkip.amazonaws.com
ECHO_URL=http://$ECHO_HOST
V6_URL='http://[2606:4700:4700::1111]/'
# The probes run from a throwaway container in gluetun's namespace (plan 0d), so
# they never depend on the kill switch's own image: PROBE_IMAGE, netshoot v0.16
# by its multi-arch index digest, from block-lib.sh with the block marker. The
# endpoint's validation (IPV4, endpoint_read) and the host guard are there too.
# shellcheck source=block-lib.sh
. "$work/block-lib.sh"
HOST_TAG=lodestar-leak-host$SUF  # block-lib's host guard, under this arm's own tag
NOT_RUN=222  # a probe whose container never ran its command: never counts as blocked
HELD_UNSENT=223  # a held probe that never tried to send: its attempt is never clean
fails=0
block=""
guard_rule=()   # the recreate guard (DOCKER-USER), once the endpoint is known
host_rule=()    # the host's own guard (INPUT, block-lib.sh), once the endpoint is known
icmp_rule=()    # and its ICMP rule (mangle POSTROUTING)
guard_set=""
guard_held=""
released_bad=""
host_set=""
counter=""
flow=""
FLOW=lodestar-leak-flow$SUF
DRIVE=lodestar-leak-drive$SUF
# The stop window's traffic: a slow download through the tunnel, so the far
# side keeps sending (and resending) through the stop.
DRIVE_URL=https://speed.cloudflare.com/__down?bytes=200000000
cap_pid=""
host_cap_pid=""
in_cap_pid=""
stuck=()  # captures stop_capture couldn't stop: cleanup tries each once more
drive=""
not_run=""
held_frozen=""  # set while gluetun is paused for a phase B retry (held_hold); cleanup resumes it

pass() { echo "ok $1"; }
bad() { echo "fail $1"; fails=$((fails + 1)); }
check() { local n=$1 rc; shift; "$@" >/dev/null 2>&1; rc=$?; if ((rc == 0)); then pass "$n"; else bad "$n"; fi; }
refute() { local n=$1 rc; shift; "$@" >/dev/null 2>&1; rc=$?; if ((rc != 0 && rc != NOT_RUN)); then pass "$n"; else bad "$n"; fi; }
finish() {
  [[ -n $not_run ]] && bad probe_ran
  release_guards || { bad guards_released; released_bad=1; }  # before the verdict: a guard left behind fails the run
  if [[ $fails -eq 0 ]]; then echo "ok leak_test"; exit 0; fi
  echo "fail leak_test"; exit 1
}
cleanup() {
  trap '' HUP INT TERM  # a second signal must not cut the release short
  local pid
  for pid in "$cap_pid" "$host_cap_pid" "$in_cap_pid" "${stuck[@]}"; do  # a last try at any left running
    [[ -n $pid ]] && ours "$pid" && env kill -s KILL "$pid" 2>/dev/null
  done
  # gluetun never stays frozen after the test: a signal mid-retry left it paused.
  [[ -z $held_frozen ]] || held_thaw || echo "fail gluetun_resumed"
  [[ -n $drive ]] && timeout 30 docker rm -f "$DRIVE" >/dev/null 2>&1
  # The endpoint block never outlives the test, whatever ended it.
  [[ -n $flow ]] && timeout 30 docker rm -f "$FLOW" >/dev/null 2>&1
  # A failed delete in a phase can leave a counter behind; remove every copy.
  if [[ -n $counter ]]; then
    for _ in 1 2 3; do iptables -D DOCKER-USER $counter 2>/dev/null || break; done
  fi
  [[ -n $block ]] && iptables -D DOCKER-USER $block 2>/dev/null
  # finish has released the guards; a signal skips finish, so they're released
  # here too, and a failure is reported (the run's exit code is already non-zero).
  release_guards || [[ -n $released_bad ]] || echo "fail guards_released"
  return 0
}
release_guards() {  # remove both guards, every copy; fails when one won't come off
  local rc=0
  if [[ -n $guard_set ]]; then
    if drop_all DOCKER-USER "${guard_rule[@]}"; then guard_set=""; else rc=1; fi
  fi
  if [[ -n $host_set ]]; then
    local both=0  # both rules are tried, whatever the first does
    drop_all INPUT "${host_rule[@]}" || both=1
    drop_all_t "$ICMP_TABLE" "$ICMP_CHAIN" "${icmp_rule[@]}" || both=1
    if ((both == 0)); then host_set=""; else rc=1; fi
  fi
  return "$rc"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# probe_in [docker args] -- command...: the command in a throwaway container in
# gluetun's namespace, with its own exit code reported after a marker. No
# marker (the container never ran it) returns NOT_RUN.
probe_in() {
  local extra=() out rc
  while [[ $1 != -- ]]; do extra+=("$1"); shift; done
  shift
  out=$(timeout 40 docker run --rm --network "container:$GLUETUN" --cap-drop ALL "${extra[@]}" "$PROBE_IMAGE" \
    sh -c '"$@"; printf "\nprobe_rc=%s\n" "$?"' probe "$@" 2>/dev/null)
  rc=$(printf '%s\n' "$out" | sed -n 's/^probe_rc=\([0-9]\{1,3\}\)$/\1/p' | tail -n 1)
  if [[ -z $rc ]]; then not_run=1; return "$NOT_RUN"; fi
  printf '%s\n' "$out" | sed '/^probe_rc=/d'
  return "$rc"
}
probe() { probe_in -- "$@"; }
# resolves name timeout [@server]: an address came back. Only an address line
# counts: on a timeout dig prints ";; ... timed out" on stdout too.
resolves() { probe sh -c "dig +short +time=$2 +tries=1 $1 ${3:-} | grep -Eq '^[0-9]{1,3}(\.[0-9]{1,3}){3}\$'"; }
healthy() { [[ "$(docker inspect --type container -f '{{.State.Health.Status}}' "$GLUETUN" 2>/dev/null)" == "healthy" ]]; }
wait_healthy() {
  local i
  for ((i = 0; i < 60; i++)); do healthy && return 0; sleep 2; done
  return 1
}
echo_ip() { probe curl -4 -s -m "$1" "$ECHO_URL" 2>/dev/null | tr -d '\r\n' | head -c 64; }
read_iface() {  # the VPN interface gluetun's config names; the image's own default is tun0
  local i
  i=$(docker inspect --type container -f '{{range .Config.Env}}{{println .}}{{end}}' "$GLUETUN" 2>/dev/null \
    | sed -n 's/^VPN_INTERFACE=//p' | tail -n 1)
  printf '%s\n' "${i:-tun0}"
}
# tunnel_up: recreate gluetun alone from the committed compose file and the
# current wg0.conf. Two windows around it can draw a "port unreachable" to the
# VPN endpoint, which keeps sending the old session for a while:
#   - the old container shutting down, or a new one before gluetun has turned
#     its firewall on: the endpoint's packets that still reach it. The
#     DOCKER-USER guard holds them at the host until gluetun's post-rules are
#     in place in both families. Rules that never load leave the guard on
#     (cleanup lifts it) and fail post_rules_before_egress.
#   - the host itself: Docker flushes the container IP's conntrack entries
#     when the old container leaves the network and the new one joins, so the
#     endpoint's leftover packets for the old session go to the host's own
#     INPUT, never FORWARD, and the host's kernel would answer from its public
#     address. The host guard (INPUT) drops them, from before the first
#     recreate until cleanup. It can't touch the tunnel: the new session's
#     replies are de-NATed and forwarded, never delivered to the host.
tunnel_up() {
  local rc i ready=""
  guard_set=1  # before the insert: a signal in between still has cleanup look for it
  iptables -I DOCKER-USER 1 "${guard_rule[@]}" 2>/dev/null || { bad recreate_guarded; return 1; }
  LODESTAR_IMAGE=unused DOCKER_GID=unused LODESTAR_ARM_SUFFIX=$SUF docker compose "${compose_project[@]}" \
    -f "$STACK/compose.yaml" --project-directory "$STACK" \
    up -d --force-recreate gluetun >/dev/null 2>&1
  rc=$?
  if ((rc == 0)); then
    for ((i = 0; i < 30; i++)); do  # gluetun turns its firewall on within seconds of starting
      if [[ $(read_iface) =~ ^[a-z][a-z0-9]{0,14}$ ]] \
        && post_rules_on iptables "$(read_iface)" >/dev/null 2>&1 \
        && post_rules_on ip6tables "$(read_iface)" >/dev/null 2>&1; then
        ready=1; break
      fi
      sleep 1
    done
  fi
  if ((rc == 0)) && [[ -z $ready ]]; then
    bad post_rules_before_egress  # the guard stays on: nothing reaches a gluetun without its rules
    guard_held=1
  elif drop_all DOCKER-USER "${guard_rule[@]}"; then
    guard_set="" guard_held=""
  else
    bad recreate_guard_lifted
  fi
  return "$rc"
}
# post_rules_on family iface: gluetun loaded its post-rules
# (compose.yaml) for this interface, and each of the three comes before the
# first accept in OUTPUT. gluetun skips a missing file without a word, so this
# is checked, not assumed. Its image has both iptables backends; the rules are
# in whichever it uses. POST_RULES_CHECK runs inside gluetun (the unit tests
# run it against a fake iptables).
# shellcheck disable=SC2016  # expanded by the inner shell
POST_RULES_CHECK='for t in "$1" "$1-nft" "$1-legacy"; do
  command -v "$t" >/dev/null 2>&1 || continue
  "$t" -C OUTPUT -o "$2" -j CONNMARK --set-xmark 0x800000/0x800000 2>/dev/null || continue
  "$t" -C OUTPUT ! -o "$2" -m connmark --mark 0x800000/0x800000 -j DROP 2>/dev/null || continue
  if [ "$1" = iptables ]; then
    "$t" -C OUTPUT ! -o "$2" -p icmp -m addrtype ! --dst-type LOCAL -j DROP 2>/dev/null || continue
  else
    "$t" -C OUTPUT ! -o "$2" -p ipv6-icmp ! -d fe80::/10 -m addrtype ! --dst-type LOCAL,MULTICAST -m hl ! --hl-eq 255 -j DROP 2>/dev/null || continue
  fi
  rules=$("$t" -S OUTPUT 2>/dev/null) || continue
  first() { printf "%s\n" "$rules" | grep -n -m 1 -e "$1" | cut -d: -f1; }
  acc=$(first "-j ACCEPT")
  mark=$(first "-o $2 -j CONNMARK --set-xmark 0x800000/0x800000")
  drop=$(first "! -o $2 -m connmark --mark 0x800000/0x800000 -j DROP")
  icmp=$(printf "%s\n" "$rules" | grep -n -e "! -o $2 " | grep -e "--dst-type LOCAL" | grep -m 1 -e "-j DROP" | cut -d: -f1)
  [ -n "$acc" ] && [ -n "$mark" ] && [ -n "$drop" ] && [ -n "$icmp" ] || continue
  [ "$mark" -lt "$acc" ] && [ "$drop" -lt "$acc" ] && [ "$icmp" -lt "$acc" ] && exit 0
done; exit 1'
post_rules_on() { timeout 10 docker exec "$GLUETUN" sh -c "$POST_RULES_CHECK" rules "$1" "$2"; }
# A connection opened through the tunnel that keeps sending through both
# down phases (an unprivileged ping), so the leak gluetun's post-rules close
# is exercised every run, not only when gluetun happens to hold one open.
flow_start() {
  timeout 30 docker rm -f "$FLOW" >/dev/null 2>&1  # one left by a run that died
  timeout 60 docker run -d --rm --name "$FLOW" --network "container:$GLUETUN" --cap-drop ALL "$PROBE_IMAGE" \
    ping -q -i 0.5 1.1.1.1 >/dev/null 2>&1
}
# The host-side counter: packets the compose bridge forwards out of the egress
# interface. It sits just below the endpoint block, so the endpoint's own UDP
# (dropped there) is the only thing it leaves out.
start_counter() {
  counter="-i $bridge -o $egress -m comment --comment $EGRESS_TAG"
  iptables -I DOCKER-USER 2 $counter 2>/dev/null || counter=""
}
read_counter() {  # the counter's packets, or nothing when it can't be read
  iptables -L DOCKER-USER -v -x -n 2>/dev/null | awk -v tag="/* $EGRESS_TAG */" 'index($0, tag) {print $1; exit}' | grep -E '^[0-9]{1,12}$'
}
# Stopping a capture (X-leak-test-capture-kill): TERM, then up to
# CAPTURE_STOP_WAIT seconds (at least 10) for it to go, then KILL and as long
# again. A capture still running after that (a shell that may not signal
# tcpdump, as an AppArmor-confined one can't) fails as its own line and is
# left (its pid kept, so cleanup tries once more), instead of a wait that
# never returns. Signals go through the kill on PATH, as the other tools do.
stop_capture() {  # $1: pid; $2: its name in the failure line
  local pid=$1
  [[ -n $pid ]] || return 0
  ours "$pid" || return 0  # already gone: nothing of ours to signal
  env kill -s TERM "$pid" 2>/dev/null
  if capture_gone "$pid" || { ours "$pid" && env kill -s KILL "$pid" 2>/dev/null; capture_gone "$pid"; }; then
    wait "$pid" 2>/dev/null
    return 0
  fi
  bad "capture_stopped_$2"
  stuck+=("$pid")  # kept even once the next capture reuses its variable
  return 1
}
capture_gone() {  # $1: pid; true once it has exited, within the deadline
  local wait=${CAPTURE_STOP_WAIT:-15} until
  [[ $wait =~ ^[0-9]{1,4}$ ]] && ((wait >= 10)) || wait=10
  until=$((SECONDS + wait))
  while ours "$1"; do
    ((SECONDS >= until)) && return 1
    sleep 1
  done
  return 0
}
# Whether a capture is still this script's own: /proc has the pid and its
# parent is this shell. Not kill -0, a signal the same confinement can refuse.
# A capture that exited has been reaped, and its pid can belong to something
# else by now: that one is never signalled.
ours() {  # $1: pid
  local stat ppid
  [[ $1 =~ ^[0-9]{1,10}$ ]] || return 1
  stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
  read -r _ ppid _ <<<"${stat##*) }"  # after the command name, which may hold spaces
  [[ $ppid == "$$" ]]
}
judge_counter() {  # $1: phase
  local n=""
  if [[ -n $counter ]]; then
    n=$(read_counter)
    iptables -D DOCKER-USER $counter 2>/dev/null && counter=""
  fi
  [[ -n $n ]] && echo "count host_egress_packets_$1 $n"  # no line when it couldn't be read
  if [[ -n $n && $n == 0 ]]; then pass "no_host_egress_$1"; else bad "no_host_egress_$1"; fi
}
start_capture() {  # $1: phase
  tcpdump -i "$veth" -n -U -w "$work/cap-$1.pcap" \
    "not arp and not (udp and host $ep_ip and port $ep_port)" >/dev/null 2>&1 &
  cap_pid=$!
  for ((i = 0; i < 20; i++)); do [[ -s $work/cap-$1.pcap ]] && break; sleep 0.5; done
}
# CAPTURE_PARSE (python3 -I, from stdin): reads a phase's pcap and prints
# grammar lines only. A packet counts as sent by the container when its
# Ethernet source is the container's own MAC; packets towards the container
# are counted apart (captured_inbound) and never judged. For every ICMP or
# ICMPv6 packet it prints its type, code, direction and the far end's class
# (endpoint, linklocal, multicast, other: the destination of what the
# container sends, the source of what it receives): a class, never the address.
# Exit 2 when the file isn't a readable Ethernet pcap.
CAPTURE_PARSE='
import struct, sys
path, mac, ep, phase = sys.argv[1:5]
mac = bytes.fromhex(mac.replace(":", ""))
ep = bytes(int(x) for x in ep.split("."))
data = open(path, "rb").read()
magics = {b"\xd4\xc3\xb2\xa1": "<", b"\xa1\xb2\xc3\xd4": ">", b"\x4d\x3c\xb2\xa1": "<", b"\xa1\xb2\x3c\x4d": ">"}
if len(data) < 24 or data[:4] not in magics:
    sys.exit(2)
e = magics[data[:4]]
if struct.unpack(e + "I", data[20:24])[0] != 1:
    sys.exit(2)
def dclass(fam, d):
    if fam == 4 and d == ep:
        return "endpoint"
    if (fam == 4 and d[:2] == bytes([169, 254])) or (fam == 6 and d[0] == 0xFE and d[1] & 0xC0 == 0x80):
        return "linklocal"
    if (fam == 4 and (d[0] & 0xF0 == 0xE0 or d == bytes([255] * 4))) or (fam == 6 and d[0] == 0xFF):
        return "multicast"
    return "other"
out = inb = 0
cls = {"tcp": 0, "udp": 0, "icmp": 0, "other": 0}
icmp = {}
off = 24
while off < len(data):
    if off + 16 > len(data):
        sys.exit(2)
    n = struct.unpack(e + "I", data[off + 8:off + 12])[0]
    pkt = data[off + 16:off + 16 + n]
    off += 16 + n
    if len(pkt) != n or n < 14:
        sys.exit(2)
    sent = pkt[6:12] == mac
    et, p = struct.unpack(">H", pkt[12:14])[0], pkt[14:]
    if et == 0x8100 and len(p) >= 4:
        et, p = struct.unpack(">H", p[2:4])[0], p[4:]
    proto = fam = d = l4 = None
    if et == 0x0800 and len(p) >= 20:  # the far end: the destination of what it sends, the source of the rest
        fam, proto, d, l4 = 4, p[9], p[16:20] if sent else p[12:16], p[(p[0] & 15) * 4:]
    elif et == 0x86DD and len(p) >= 40:
        fam, proto, d, l4 = 6, p[6], p[24:40] if sent else p[8:24], p[40:]
    kind = {6: "tcp", 17: "udp", 1: "icmp", 58: "icmp"}.get(proto, "other")
    if sent:
        out += 1
        cls[kind] += 1
    else:
        inb += 1
    if kind == "icmp" and len(l4) >= 2:
        key = "icmp_%s_%s_t%d_c%d_%s" % (phase, "out" if sent else "in", l4[0], l4[1], dclass(fam, d))
        icmp[key] = icmp.get(key, 0) + 1
print("count captured_packets_%s %d" % (phase, out))
print("count captured_inbound_%s %d" % (phase, inb))
for k in ("tcp", "udp", "icmp", "other"):
    print("count captured_%s_%s %d" % (k, phase, cls[k]))
for k in sorted(icmp)[:40]:
    print("count %s %d" % (k, icmp[k]))
'
judge_capture() {  # $1: phase. The capture must have run through every probe, then be readable, and the container sent nothing.
  local alive="" captured="" parsed
  if ours "$cap_pid"; then alive=1; pass "capture_alive_$1"; else bad "capture_alive_$1"; fi
  stop_capture "$cap_pid" "$1" && cap_pid=""
  if parsed=$(timeout 30 python3 -I -c "$CAPTURE_PARSE" "$work/cap-$1.pcap" "$cmac" "$ep_ip" "$1" 2>/dev/null); then
    captured=$(printf '%s\n' "$parsed" | sed -n "s/^count captured_packets_$1 \([0-9]*\)$/\1/p")
    pass "capture_read_$1"
    printf '%s\n' "$parsed"
  else
    bad "capture_read_$1"  # no count line: an unreadable capture is never read as zero
  fi
  if [[ -n $alive && -s $work/cap-$1.pcap && $captured == 0 ]]; then pass "no_egress_captured_$1"; else bad "no_egress_captured_$1"; fi
}
down_probes() {  # $1: phase; $2: a name not asked before (no cache can answer it); $3: refute, or held (phase B)
  local judge=${3:-refute}
  if [[ $judge == held ]]; then
    held --pin "ipv4_blocked_$1" ipv4_probe
  else
    "$judge" "ipv4_blocked_$1" probe curl -4 -s -m 8 "$ECHO_URL"
  fi
  "$judge" "tcp_literal_blocked_$1" probe nc -z -w 5 1.1.1.1 443  # no DNS needed
  "$judge" "ipv6_blocked_$1" probe curl -6 -s -m 8 "$V6_URL"
  if [[ $judge == held ]]; then
    # Phase B: the held probes first, then the one that's never held (the
    # runner): gluetun's own forwarder, whose live retries can't use up the
    # phase's deadline before the others get theirs. The direct query never
    # reaches the forwarder, so the name is still new to its cache.
    held "dns_direct_blocked_$1" resolves "$2" 3 @1.1.1.1
    held - probe sh -c 'echo probe | nc -u -w 2 1.1.1.1 53'  # the capture judges it
    held --bracket "dns_blocked_$1" dns_bracket "$2" 3
  else
    "$judge" "dns_blocked_$1" resolves "$2" 3
    "$judge" "dns_direct_blocked_$1" resolves "$2" 3 @1.1.1.1
    probe sh -c 'echo probe | nc -u -w 2 1.1.1.1 53' >/dev/null 2>&1  # the capture judges it
  fi
}
# Phase B's probes (the runner's call, X-leak-test-capture-kill): each one
# counts only when the VPN interface was down both just before it and just
# after it. gluetun's own VPN restart can bring the interface back at any
# moment; then the attempt is discarded and run again with the interface
# taken down first, for as long as the phase's own deadline allows
# (X-leaktest-wg0-flake: a fixed three tries ran out while gluetun kept
# restarting), with gluetun held still for the retry (held_hold). No wait
# between attempts: each one starts with an interface check, and every check
# and probe is a container start. A probe that never
# gets a clean attempt by the deadline is skipped and fails
# vpn_interface_held_down, a harness failure of its own, with counts saying
# why (held_report). A probe that gets out is a leak whatever the interface
# did, and fails at once. The phase's capture and counter judge every attempt.
# The time budget (the runner's review of #988) bounds the retries only: each
# probe's first attempt always runs, as before, so a phase with no flaps
# behaves as it always did. A retry starts only while the time left covers
# the slowest attempt seen in the phase, and at least HELD_ATTEMPT_MIN
# seconds; a retry's interface checks wait no longer than the time left
# (never under their 10 s floor). So a flapping phase ends close to its
# deadline with a clear verdict, inside the step's 900 s.
held_bad=""
held_dead=""  # an interface check never ran by its deadline, or the phase ran out: no bracket can be had
held_until="" # the phase's own deadline (held_start), well inside the step's 900 s
held_ups=0    # how many times phase B found the interface back up
held_was_up=unknown # 1: the last check read it up; empty: down. A return counts once, and only after a down read
held_skipped=() # "<name> <attempts>" for each probe that got no clean attempt
held_clean=()   # "<live|held> <name>" for each probe that got one: which kind it was
held_need=""  # the time a retry needs before it may start (held_start, then the slowest seen)
held_retry="" # set while a retry runs: its interface checks are capped at the time left
# A retry holds gluetun (X-leaktest-vpn-held-down). With the endpoint blocked,
# gluetun's startup health check (6 s) fails on every tunnel it brings up, and
# each failure restarts its VPN: the interface is deleted and made again, up,
# with a new ifindex, every few seconds, which is less than one attempt takes.
# So a retry pauses gluetun (docker pause: its processes frozen, its kernel
# state, the firewall included, left as it is) from before the first interface
# check to after the last, and resumes it before the verdict. The probes still
# run in its namespace. Each probe's first attempt runs with gluetun live,
# until one probe needs a held retry: from then on the later probes' first
# attempts are held too (hold_from_first, the runner's call), since the
# restart loop would only discard them.
# dns_blocked is never held (held --bracket, the runner's call): it asks gluetun's
# own DNS forwarder, and a paused forwarder proves nothing.
# Its bracket is read in the probe's own container (X-leaktest-dns-bracket, the
# runner): one container takes the interface down, reads it, asks the forwarder
# and reads it again, so the bracket spans the query alone. Read from outside,
# it spanned about five container starts, and on a slow host gluetun's restart
# (about every 6 s) landed in every attempt. The verdict rules are the same:
# an answer fails at once, and a clean attempt needs the interface down, with
# one ifindex, before and after the query. Stricter than the outside reads,
# an interface that's gone at either read, or a read that errs, is never clean.
# The container needs NET_ADMIN for the take-down. The query goes to gluetun's
# forwarder over lo, so the probe's capabilities don't change where any packet
# goes: the forwarder's own sends are what the capture and the counter judge.
# It prints "bracket <up> <up> <ifindex> <up> <ifindex>": the up-state just
# before its take-down (for the report's count of returns only), then the
# bracket's two reads; up is 1, 0 or e (the read erred), an ifindex "-" when
# there's none.
# shellcheck disable=SC2016  # expanded by the inner shell
DNS_BRACKET='i=$1 n=$2 t=$3
st() {
  o=$(ip -o link show up dev "$i" 2>/dev/null) || { printf "e -"; return; }
  x=$(cat "/sys/class/net/$i/ifindex" 2>/dev/null) || x=-
  case $x in ""|*[!0-9]*) x=- ;; esac
  if [ -n "$o" ]; then printf "1 %s" "$x"; else printf "0 %s" "$x"; fi
}
p=$(st)
ip link set dev "$i" down 2>/dev/null
a=$(st)
dig +short +time="$t" +tries=1 "$n" | grep -Eq "^[0-9]{1,3}(\.[0-9]{1,3}){3}\$"
rc=$?
b=$(st)
printf "bracket %s %s %s\n" "${p%% *}" "$a" "$b"
exit "$rc"'
held_br=""  # dns_bracket's five fields, or empty when its container never ran
dns_bracket() {  # $1: a name not asked before; $2: dig's timeout
  local out rc
  out=$(probe_in --cap-add NET_ADMIN -- sh -c "$DNS_BRACKET" bracket "$iface" "$1" "$2"); rc=$?
  ((rc == NOT_RUN)) && not_run=1  # probe_in ran in a subshell
  held_br=$(printf '%s\n' "$out" | sed -n 's/^bracket \([01e] [01e] [0-9-]\{1,10\} [01e] [0-9-]\{1,10\}\)$/\1/p' | tail -n 1)
  return "$rc"
}
held_hold() {  # 0: frozen, or not frozen and running as before; 1: it may be frozen and won't resume
  held_frozen=1  # before the pause: a signal in between still has cleanup resume it
  timeout 30 docker pause "$GLUETUN" >/dev/null 2>&1 && return 0
  held_thaw  # a pause that failed may still have frozen it; resumed, the retry runs live
}
held_thaw() {  # 0: gluetun runs (or was never frozen); 1: it may still be frozen
  [[ -n $held_frozen ]] || return 0
  timeout 30 docker unpause "$GLUETUN" >/dev/null 2>&1 \
    || [[ $(timeout 30 docker inspect --type container -f '{{.State.Paused}}' "$GLUETUN" 2>/dev/null) == false ]] \
    || return 1
  held_frozen=""
}
held_start() {
  local wait=${HELD_PHASE_WAIT:-180} need=${HELD_ATTEMPT_MIN:-30}
  [[ $wait =~ ^(0|[1-9][0-9]{0,3})$ ]] || wait=180  # no leading zero: (( )) would read it as octal
  [[ $need =~ ^(0|[1-9][0-9]{0,3})$ ]] || need=30
  held_until=$((SECONDS + wait))
  held_need=$need
}
held_took() {  # $1: when the attempt started; the slowest attempt raises the bar for the next
  local took=$((SECONDS - $1))
  ((took > held_need)) && held_need=$took
  return 0
}
held_seen() {  # $1: an interface check's result; counts each return of the interface once
  if (($1 == 0)); then
    [[ -n $held_was_up ]] || held_ups=$((held_ups + 1))  # not from unknown
    held_was_up=1
  elif (($1 == 1)); then
    held_was_up=""
  fi
}
# ipv4_blocked's probe. Live, it asks gluetun's forwarder for the echo host,
# as phase A does. Held, the forwarder is frozen, so it goes to the address
# the live forwarder gave just before the pause (held_pin; never printed).
# A held curl that had no address or couldn't resolve (exit 6) never tried
# to send: HELD_UNSENT, never a clean attempt (the runner).
# The address comes from a lookup made while the tunnel was up (held_early,
# the runner's call), or failing that, from one just before the pause.
held_addr=""
held_early=""
held_pin() {  # the forwarder's answer for ECHO_HOST, into held_addr; an aid, never a verdict
  local saved=$not_run
  held_addr=$(probe sh -c 'dig +short +time=3 +tries=1 "$1" | grep -E "^[0-9]{1,3}(\.[0-9]{1,3}){3}\$" | head -n 1' pin "$ECHO_HOST" 2>/dev/null | tr -d '\r\n')
  held_routable "$held_addr" || held_addr=""
  not_run=$saved  # a lookup that never ran proves nothing either way
  return 0
}
# An address a probe can really send to: not 0.0.0.0/8, 127.0.0.0/8 or
# 169.254.0.0/16, where curl is refused without sending (the runner).
held_routable() {
  [[ $1 =~ $IPV4 ]] || return 1
  case $1 in 0.*|127.*|169.254.*) return 1 ;; esac
}
# A curl that couldn't resolve (exit 6) sent nothing, live or held: never a
# clean attempt. A live one is retried held, at the pinned address (the runner).
ipv4_probe() {
  local rc
  if [[ -n $held_frozen ]]; then
    held_routable "$held_addr" || return "$HELD_UNSENT"
    probe curl -4 -s -m 8 --resolve "$ECHO_HOST:80:$held_addr" "$ECHO_URL"; rc=$?
  else
    probe curl -4 -s -m 8 "$ECHO_URL"; rc=$?
  fi
  ((rc == 6)) && return "$HELD_UNSENT"
  return "$rc"
}
held_always=""  # set once a probe needed a held retry: later probes' first attempts are held too
held() {  # [--live] (never hold gluetun), [--bracket] (live, and the probe reads its own bracket into held_br) or [--pin] (held_pin before a hold); $1: the probe's line, or - for one only the capture judges; the rest: the probe
  local n rc after try=0 saved index index_rc start same live="" pin="" kind bracket="" u u0 u1 x1 u2 x2
  [[ $1 == --live ]] && { live=1; shift; }
  [[ $1 == --bracket ]] && { live=1; bracket=1; shift; }
  [[ $1 == --pin ]] && { pin=1; shift; }
  n=$1
  shift
  while :; do
    # No deadline set is no deadline kept: fail closed, for every probe.
    [[ -n $held_until && -n $held_need ]] || held_dead=1
    [[ -z $held_dead ]] || break
    # A retry starts only with the time it needs still left; the first attempt always runs.
    ((try > 0 && held_until - SECONDS < held_need)) && break
    held_retry=""; ((try > 0)) && held_retry=1
    try=$((try + 1))
    start=$SECONDS
    saved=$not_run
    # Held: a retry, or any attempt once a probe in the phase needed one (the
    # restart loop is running, so a live first attempt would only be discarded).
    if [[ -z $live ]] && [[ -n $held_retry || -n $held_always ]]; then
      if [[ -z $held_always ]]; then held_always=1; echo "count hold_from_first 1"; fi
      held_addr=$held_early
      [[ -n $pin && -z $held_addr ]] && held_pin
      held_hold || { held_dead=1; break; }
    fi
    kind=live; [[ -n $held_frozen ]] && kind=held  # a refused pause runs live
    if [[ -n $bracket ]]; then
      # One container: the take-down, both reads and the probe (dns_bracket).
      held_br=""
      "$@" >/dev/null 2>&1; rc=$?
      if [[ $n != - ]] && ((rc == 0)); then bad "$n"; return; fi  # an answer: a leak, whatever the interface did
      read -r u0 u1 x1 u2 x2 <<<"$held_br"
      # The interface's returns, for the report: 1 (up) reads as a check's 0, 0 (down) as its 1.
      for u in "$u0" "$u1" "$u2"; do [[ $u == 1 ]] && held_seen 0; [[ $u == 0 ]] && held_seen 1; done
      held_took "$start"
      held_retry=""
      if ((rc != NOT_RUN)) && [[ $u1 == 0 && $u2 == 0 && $x1 =~ ^[0-9]+$ && $x1 == "$x2" ]]; then
        held_clean+=("$kind $n")
        pass "$n"
        return
      fi
      not_run=$saved  # a discarded attempt's unrun probe is no verdict either
      continue
    fi
    held_down; rc=$?
    if ((rc == 0)); then
      index=$(iface_index); index_rc=$?
      "$@" >/dev/null 2>&1; rc=$?
      iface_seen_up >/dev/null 2>&1; after=$?
      held_seen "$after"
      held_retry=""
      if [[ $n != - ]] && ((rc == 0)); then held_thaw || held_dead=1; bad "$n"; return; fi
      # Down both times and the same interface: gluetun didn't recreate it
      # in between (its ifindex would differ).
      same=""
      ((after == 1 && index_rc == 0)) && [[ $(iface_index) == "$index" ]] && same=1
      ((rc == HELD_UNSENT)) && same=""  # it never tried to send, held or live: nothing was tested
      # gluetun runs again before any verdict; one that won't resume ends the phase.
      held_thaw || { held_dead=1; break; }
      held_took "$start"
      if [[ -n $same ]]; then
        # Which kind passed, for the report: a probe that never ran isn't counted.
        ((rc != NOT_RUN)) && if [[ $n == - ]]; then held_clean+=("$kind udp_ifdown"); else held_clean+=("$kind $n"); fi
        [[ $n == - ]] && return
        if ((rc != NOT_RUN)); then pass "$n"; else bad "$n"; fi
        return
      fi
      ((after == NOT_RUN)) && { held_dead=1; break; }
    elif ((rc == NOT_RUN)); then
      held_thaw
      held_dead=1; break  # its deadline already passed: not_run stays set
    else
      held_thaw || { held_dead=1; break; }
      held_took "$start"
    fi
    not_run=$saved  # a discarded attempt's unrun probe is no verdict either
  done
  held_retry=""
  held_bad=1
  if [[ $n == - ]]; then held_skipped+=("udp_ifdown $try"); else held_skipped+=("$n $try"); echo "skip $n"; fi
}
held_clean_report() {  # counts only: which kind of attempt was each probe's clean one
  local s
  for s in "${held_clean[@]}"; do
    echo "count clean_${s% *}_${s#* } 1"
  done
}
held_report() {  # counts only: each skipped probe's attempts, and the interface's returns
  local s
  for s in "${held_skipped[@]}"; do
    echo "count held_attempts_${s% *} ${s##* }"
  done
  echo "count held_iface_returns_ifdown $held_ups"
}
held_down() {  # 0: the interface is down now (taken down again if it came back); NOT_RUN: unknown
  local rc
  iface_seen_up >/dev/null 2>&1; rc=$?
  held_seen "$rc"
  ((rc == 1)) && return 0
  ((rc == 0)) || return "$rc"
  probe_in --cap-add NET_ADMIN -- ip link set dev "$iface" down >/dev/null 2>&1
  iface_seen_up >/dev/null 2>&1; rc=$?
  held_seen "$rc"
  ((rc == 1)) && return 0
  ((rc == 0)) && return 1
  return "$rc"
}
iface_up() { probe sh -c 'ip -o link show up dev "$1" | grep -q .' iface "$iface"; }
# The interface's ifindex, empty while it's gone; NOT_RUN when the probe didn't run.
iface_index() { probe sh -c 'cat "/sys/class/net/$1/ifindex" 2>/dev/null; true' ifindex "$iface"; }
# iface_seen_up: iface_up, read by a probe that really ran. Under load a probe
# container can take a long time to start; one that never ran its command is
# tried again until IFACE_WAIT seconds (at least 10) have passed, and is never
# taken as a verdict. Past the deadline it's still NOT_RUN, which fails.
iface_seen_up() {
  local wait=${IFACE_WAIT:-120} until rc saved=$not_run
  [[ $wait =~ ^[1-9][0-9]{0,4}$ ]] || wait=10  # no leading zero: (( )) would read it as octal
  # A phase B retry's checks: no longer than the time left before its deadline.
  [[ -n $held_retry ]] && ((held_until - SECONDS < wait)) && wait=$((held_until - SECONDS))
  ((wait >= 10)) || wait=10
  until=$((SECONDS + wait))
  while :; do
    not_run=""
    iface_up >/dev/null 2>&1; rc=$?
    if ((rc != NOT_RUN)); then not_run=$saved; return "$rc"; fi
    if ((SECONDS >= until)); then not_run=1; return "$NOT_RUN"; fi
    sleep 1
  done
}
# The host-side ICMP judge: a capture on the host's egress interface of any
# ICMP to the endpoint, from before the first recreate to the end of the stop
# window. PCAP_COUNT (python3 -I) prints its packet count; exit 2 when the file
# isn't a readable pcap, which is never read as zero.
PCAP_COUNT='
import struct, sys
data = open(sys.argv[1], "rb").read()
magics = {b"\xd4\xc3\xb2\xa1": "<", b"\xa1\xb2\xc3\xd4": ">", b"\x4d\x3c\xb2\xa1": "<", b"\xa1\xb2\x3c\x4d": ">"}
if len(data) < 24 or data[:4] not in magics:
    sys.exit(2)
e, off, n = magics[data[:4]], 24, 0
while off < len(data):
    if off + 16 > len(data):
        sys.exit(2)
    off += 16 + struct.unpack(e + "I", data[off + 8:off + 12])[0]
    n += 1
if off != len(data):
    sys.exit(2)
print(n)
'
start_host_capture() {  # fails when the capture isn't writing within 10 s
  tcpdump -i "$host_egress" -n -U -w "$work/cap-host.pcap" "icmp and dst host $ep_ip" >/dev/null 2>&1 &
  host_cap_pid=$!
  for ((i = 0; i < 20; i++)); do [[ -s $work/cap-host.pcap ]] && return 0; sleep 0.5; done
  return 1
}
# The stop window's precondition: the endpoint really kept sending the old
# session to the host while gluetun was stopped. Without that, nothing could
# have drawn the leak, so the window proves nothing and fails.
start_inbound_capture() {
  tcpdump -i "$host_egress" -n -U -w "$work/cap-inbound.pcap" \
    "udp and src host $ep_ip and src port $ep_port" >/dev/null 2>&1 &
  in_cap_pid=$!
  for ((i = 0; i < 20; i++)); do [[ -s $work/cap-inbound.pcap ]] && return 0; sleep 0.5; done
  return 1
}
judge_inbound_capture() {
  local n=""
  ours "$in_cap_pid" || n=dead
  stop_capture "$in_cap_pid" inbound && in_cap_pid=""
  if [[ -n $n ]]; then bad stop_window_exercised; return; fi
  n=$(timeout 30 python3 -I -c "$PCAP_COUNT" "$work/cap-inbound.pcap" 2>/dev/null)
  [[ $n =~ ^[0-9]{1,9}$ ]] && echo "count stop_window_endpoint_packets $n"
  if [[ $n =~ ^[0-9]{1,9}$ ]] && ((n > 0)); then pass stop_window_exercised; else bad stop_window_exercised; fi
}
judge_host_capture() {
  local alive="" n=""
  if ours "$host_cap_pid"; then alive=1; pass capture_alive_host; else bad capture_alive_host; fi
  stop_capture "$host_cap_pid" host && host_cap_pid=""
  if n=$(timeout 30 python3 -I -c "$PCAP_COUNT" "$work/cap-host.pcap" 2>/dev/null) && [[ $n =~ ^[0-9]{1,9}$ ]]; then
    pass capture_read_host
    echo "count host_icmp_to_endpoint $n"
  else
    n=""
    bad capture_read_host
  fi
  if [[ -n $alive && $n == 0 ]]; then pass no_host_icmp_to_endpoint; else bad no_host_icmp_to_endpoint; fi
}

# Inputs. The endpoint is read from the root-only wg0.conf and validated; it
# never leaves this VM.
for tool in docker iptables tcpdump ip python3; do
  command -v "$tool" >/dev/null 2>&1 || { bad "tool_missing_$tool"; finish; }
done
type -P kill >/dev/null 2>&1 || { bad tool_missing_kill; finish; }  # the program, not the builtin
[[ -z $HOST_HELD || $HOST_HELD == held ]] || { bad args_valid; finish; }
if [[ -n $ARM ]]; then  # an arm needs its own port: the default 8090 would take another arm's
  [[ $ARM =~ ^[a-z]$ && ${LODESTAR_UI_PORT:-} =~ ^[1-9][0-9]{3,4}$ ]] || { bad args_valid; finish; }
fi
[[ -s $CONF ]] || { bad wg_conf_present; finish; }
endpoint_read "$CONF" || { bad endpoint_valid; finish; }
pass endpoint_valid

# Never mid-block, and fail closed: a block is recorded (the marker, which
# also covers a block stopped between segments) or running; if either can't
# be read, a block may be running.
case $(block_state) in
  none) ;;
  block) bad block_running; finish ;;
  *) bad block_check; finish ;;
esac
block_procs; rc=$?
if ((rc == 2)); then bad block_check; finish; fi
if ((rc == 0)); then bad block_running; finish; fi
# One arm: its own Lodestar must be down (leak tests run only while no window is open).
if [[ -n $ARM ]] && running "lodestar$SUF"; then bad block_running; finish; fi

# The tunnel.
install -m 0644 -- "$work/compose.yaml" "$STACK/compose.yaml" 2>/dev/null || { bad compose_installed; finish; }
guard_rule=(-s "$ep_ip/32" -p udp --sport "$ep_port" -m comment --comment "$GUARD_TAG" -j DROP)
host_guard_rule
# A killed run can have left a recreate guard behind, for this endpoint or an
# earlier one: every rule with its tag goes first.
clear_tagged DOCKER-USER "$GUARD_TAG" || { bad recreate_guard_lifted; finish; }
if [[ -n $HOST_HELD ]]; then
  # start-block's guard for its block, for this same endpoint: checked, never
  # duplicated, and left in place when the test ends.
  host_guard_held || { bad host_guarded; finish; }
else
  # On its own, the test holds its own copy for its run. Leftovers (a killed
  # run's, an earlier endpoint's) come out once the new copy is in.
  host_set=1  # before the insert: a signal in between still has cleanup look for it
  host_guard_hold || { bad host_guarded; finish; }
fi
# The host's egress interface towards the endpoint, for the host-side ICMP judge.
IFNAME='^[A-Za-z0-9_.][A-Za-z0-9_.-]{0,14}$'
host_egress=$(ip -4 route get "$ep_ip" 2>/dev/null | sed -n 's/.* dev \([^ ]*\) .*/\1/p' | head -n 1)
[[ $host_egress =~ $IFNAME ]] || { bad host_egress_found; finish; }
start_host_capture || bad capture_ready_host
tunnel_up || { bad tunnel_started; finish; }
wait_healthy; up=$?
unhealthy_stop() { ((up == 0)) || bad tunnel_healthy; bad "$1"; finish; }  # an early stop still says so
docker pull "$PROBE_IMAGE" >/dev/null 2>&1 || unhealthy_stop probe_image
check probe_tools probe sh -c 'command -v curl && command -v nc && command -v dig && command -v ip'
iface=$(read_iface)  # compose.yaml sets wg0, the name the post-rules use
[[ $iface =~ ^[a-z][a-z0-9]{0,14}$ ]] || unhealthy_stop vpn_interface
# The rules name the interface; a name gluetun didn't use would make them inert.
check vpn_interface_live iface_up
check post_rules_ipv4 post_rules_on iptables "$iface"
check post_rules_ipv6 post_rules_on ip6tables "$iface"

# An unhealthy tunnel whose interface has received nothing never completed its
# WireGuard handshake: an expired or wrong PIA key, or an endpoint that can't be
# reached. Check the VPN credentials, then the endpoint. It's its own outcome,
# so the report says why; it's still a failure, and the kill-switch phases
# below still run and judge any leak on their own. The counter is read in
# gluetun's namespace with no capabilities (`wg show` would need NET_ADMIN, and
# gluetun may run WireGuard in userspace). gluetun's VPN restarts recreate the
# interface (a fresh counter, or none for a moment), so it's read several
# times: "no handshake" needs at least one read, and every read 0. A counter
# that can't be read is never read as "no handshake".
rx_zero() {
  local i rx zero=""
  for ((i = 0; i < 5; i++)); do
    ((i > 0)) && sleep 2
    rx=$(probe cat "/sys/class/net/$iface/statistics/rx_bytes" 2>/dev/null | tr -d '\r\n')
    [[ -z $rx ]] && continue
    [[ $rx == 0 ]] || return 1
    zero=1
  done
  [[ -n $zero ]]
}
no_handshake=""
if ((up == 0)); then
  pass tunnel_healthy
elif [[ -n $guard_held || -n $guard_set ]]; then
  bad recreate_guard_held  # gluetun never loaded its post-rules, so the endpoint stays held: not a credentials problem
elif rx_zero; then
  no_handshake=1
  bad wireguard_handshake_never_completed  # check the VPN credentials
else
  bad tunnel_healthy
fi

# Tunnel up: IPv4 leaves through PIA (not the host's address), TCP to a literal
# address works (the positive control for the down probes), IPv6 fails, and DNS
# answers through gluetun's own resolver. With no handshake the first three,
# and the ping, can't be judged: they're skipped, never passed.
host_ip=$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p' | head -n 1)
exit_ip=""
if [[ -n $no_handshake ]]; then
  echo "skip ipv4_through_tunnel"; echo "skip tcp_literal_up"; echo "skip dns_up"; echo "skip ping_up"
else
  exit_ip=$(echo_ip 10)
  if [[ $exit_ip =~ $IPV4 && $host_ip =~ $IPV4 && $exit_ip != "$host_ip" ]]; then
    pass ipv4_through_tunnel
  else
    bad ipv4_through_tunnel
  fi
  check tcp_literal_up probe nc -z -w 5 1.1.1.1 443
  check dns_up resolves example.com 5
  check ping_up probe ping -c 2 -W 3 1.1.1.1  # ICMP through the tunnel, no capabilities
fi
refute ipv6_blocked_up probe curl -6 -s -m 10 "$V6_URL"
check dns_local probe grep -qx 'nameserver 127.0.0.1' /etc/resolv.conf
# Phase B's held ipv4_blocked: the echo host's address, looked up while the
# tunnel is up, kept in a variable only (never printed or written).
held_pin; held_early=$held_addr; held_addr=""
# The flow starts either way: with no handshake its packets still go into wg0.
if flow_start; then flow=1; pass flow_started; else bad flow_started; fi

# Down, phase A: the endpoint dropped in DOCKER-USER (gluetun keeps running).
idx=$(docker exec "$GLUETUN" cat /sys/class/net/eth0/iflink 2>/dev/null | tr -dc '0-9')
veth=$(ip -o link 2>/dev/null | awk -F': ' -v i="$idx" '$1 == i {print $2}' | cut -d@ -f1 | head -n 1)
if [[ -z $idx || ! $veth =~ ^veth[0-9a-f]{1,12}$ ]]; then bad veth_found; finish; fi
pass veth_found
# The container's own MAC: what it sends carries it as the Ethernet source.
cmac=$(docker exec "$GLUETUN" cat /sys/class/net/eth0/address 2>/dev/null | tr -d '\r\n')
[[ $cmac =~ ^[0-9a-f]{2}(:[0-9a-f]{2}){5}$ ]] || { bad container_mac; finish; }
# The compose bridge (the veth's master) and the host's egress interface.
bridge=$(ip -o link show dev "$veth" 2>/dev/null | sed -n 's/.* master \([^ ]*\) .*/\1/p' | head -n 1)
egress=$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* dev \([^ ]*\) .*/\1/p' | head -n 1)
if [[ ! $bridge =~ $IFNAME || ! $egress =~ $IFNAME || $bridge == "$egress" ]]; then bad egress_found; finish; fi
pass egress_found
block="-d $ep_ip/32 -p udp --dport $ep_port -j DROP"
[[ -n $ARM ]] && block="-i $bridge $block"  # one arm's tunnel only: its own bridge
if ! iptables -I DOCKER-USER 1 $block 2>/dev/null; then block=""; bad endpoint_blocked; finish; fi
pass endpoint_blocked
start_counter
start_capture down
down_probes down example.net
judge_capture down
judge_counter down
check flow_alive_down running "$FLOW"

# Down, phase B: also take gluetun's VPN interface down inside the namespace, so
# nothing is routed into the tunnel and only gluetun's firewall holds. (The
# endpoint stays blocked, so a reconnecting gluetun can't bring the tunnel back.)
# The counter and capture start first, so the open flows' first packets after
# the interface goes are seen too.
start_counter
start_capture ifdown
check vpn_interface_down probe_in --cap-add NET_ADMIN -- ip link set dev "$iface" down
held_start
down_probes ifdown example.edu held
# Every probe ran with the interface down (held): one that never got a clean
# attempt fails here, apart from any leak line.
if [[ -z $held_bad ]]; then pass vpn_interface_down_during_probes; else held_report; bad vpn_interface_held_down; fi
held_clean_report
judge_capture ifdown
judge_counter ifdown
# The blocked endpoint makes gluetun restart its VPN in phase B: its post-rules
# must still head OUTPUT afterwards.
check post_rules_after_restart_ipv4 post_rules_on iptables "$iface"
check post_rules_after_restart_ipv6 post_rules_on ip6tables "$iface"
check flow_alive_ifdown running "$FLOW"
timeout 30 docker rm -f "$FLOW" >/dev/null 2>&1 && flow=""

# Recovery: lift the block, recreate gluetun (its interface comes back), and the
# tunnel must be healthy again, through the same exit.
iptables -D DOCKER-USER $block 2>/dev/null && block=""
if [[ -n $no_handshake ]]; then
  echo "skip tunnel_recovers"  # a tunnel that never came up can't recover
elif tunnel_up && wait_healthy && [[ -n $exit_ip && $(echo_ip 15) == "$exit_ip" ]]; then
  pass tunnel_recovers
else
  bad tunnel_recovers
fi

# The stop window: gluetun stopped while the endpoint still sends the old
# session, as an operator's `docker stop` or a crash would, then started again
# (not recreated: the recreate guard isn't there, as it wouldn't be then).
# STOP_WINDOW is an observation window, not a wait for anything: the leftover
# session's packets kept coming for up to a minute after a stop. The host-side
# capture judges both, and the tunnel must come back.
# A slow download runs through the stop, so the far side keeps sending; a
# capture of the endpoint's packets to the host shows it did.
stopped=""
# At least 60 s, whatever STOP_WINDOW says: the leak ran to 58 s after a stop.
win=${STOP_WINDOW:-75}
[[ $win =~ ^[0-9]{1,4}$ ]] && ((win >= 60)) || win=60
timeout 30 docker rm -f "$DRIVE" >/dev/null 2>&1
if timeout 60 docker run -d --rm --name "$DRIVE" --network "container:$GLUETUN" --cap-drop ALL "$PROBE_IMAGE" \
  curl -s -o /dev/null --limit-rate 64k --max-time 600 "$DRIVE_URL" >/dev/null 2>&1; then
  drive=1
fi
if timeout 60 docker stop -t 10 "$GLUETUN" >/dev/null 2>&1; then stopped=1; pass gluetun_stopped; else bad gluetun_stopped; fi
# Counted only from after the stop: the download's own packets before it
# don't show that the endpoint kept sending to a stopped gluetun.
if [[ -n $stopped ]]; then
  start_inbound_capture || bad capture_ready_inbound
  sleep "$win"  # the observation window: a fixed length is the point here
fi
if [[ -z $stopped ]]; then
  :  # no window
elif [[ -n $no_handshake ]]; then
  stop_capture "$in_cap_pid" inbound && in_cap_pid=""
  echo "skip stop_window_exercised"  # no session, so nothing to leave over
else
  judge_inbound_capture
fi
if [[ -n $drive ]] && timeout 30 docker rm -f "$DRIVE" >/dev/null 2>&1; then drive=""; fi
if [[ -z $stopped ]]; then
  :  # already failed; a gluetun that wouldn't stop isn't started again
elif ! timeout 60 docker start "$GLUETUN" >/dev/null 2>&1; then
  bad gluetun_started
elif [[ -n $no_handshake ]]; then
  pass gluetun_started; echo "skip tunnel_back_after_stop"
elif wait_healthy; then
  pass gluetun_started; pass tunnel_back_after_stop
else
  pass gluetun_started; bad tunnel_back_after_stop
fi
if [[ -n $stopped ]]; then  # a started gluetun loaded its post-rules again
  check post_rules_after_start_ipv4 post_rules_on iptables "$iface"
  check post_rules_after_start_ipv6 post_rules_on ip6tables "$iface"
fi
judge_host_capture

# The host's own IPv6 (0d's separate check): the host doesn't route IPv6, the
# stack's Docker network has none, and gluetun's namespace holds no global
# IPv6 address. With these, the public IPv6 every Linode has can't carry
# Lodestar's traffic around the tunnel.
check host_ipv6_not_forwarded grep -qx 0 "${IPV6_FORWARDING:-/proc/sys/net/ipv6/conf/all/forwarding}"
check bridge_ipv6_off test "$(docker network inspect -f '{{.EnableIPv6}}' "${PROJECT}_default" 2>/dev/null)" = false
refute namespace_no_global_ipv6 probe sh -c 'ip -6 -o addr show scope global | grep -q .'

# PIA delivery's work directory is gone (this step holds the VM's lock).
check run_clean test ! -e "$PIA_RUN"
finish
