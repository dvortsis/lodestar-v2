"""Reads a capture and says what each packet is. Standard library only.

The capture is of gluetun's Docker bridge (Ethernet, classic pcap, as
`tcpdump -w` writes it). Only what gluetun's network sends is judged: a
packet whose source is the bridge itself came from the host.
"""
import ipaddress
import struct
from collections import Counter

# The byte order, and the parts of a second its times count in.
MAGIC = {
    b"\xd4\xc3\xb2\xa1": ("<", 10**6), b"\xa1\xb2\xc3\xd4": (">", 10**6),
    b"\x4d\x3c\xb2\xa1": ("<", 10**9), b"\xa1\xb2\x3c\x4d": (">", 10**9),
}
TUNNEL = "the tunnel"
# A kernel's answer to the server that nobody listens on the port the tunnel
# used: type 3, code 3, about a packet from the server's own port.
NOBODY = "'nobody listens' to the VPN server, about the tunnel's port"
# The smoke's Docker network: addresses on it are resolved on it.
NETWORK = ipaddress.IPv6Network("fd5a:51:820::/64")
LOCAL = "address resolution"
# Router and neighbour discovery, and multicast membership: they stay on the
# bridge, as ARP does.
ON_LINK = {130, 131, 132, 133, 134, 135, 136, 143}
OK = {TUNNEL, LOCAL}


class BadCapture(Exception):
    """Not a whole Ethernet capture, so it proves nothing."""


def frames(pcap: bytes):
    """Each packet's time and bytes. One cut short is an error, not the end."""
    if pcap[:4] not in MAGIC or len(pcap) < 24:
        raise BadCapture("no pcap header")
    order, parts = MAGIC[pcap[:4]]
    if struct.unpack(order + "I", pcap[20:24])[0] != 1:
        raise BadCapture("not Ethernet")
    at = 24
    while at < len(pcap):
        if at + 16 > len(pcap):
            raise BadCapture("cut short")
        seconds, part, kept, sent = struct.unpack(order + "IIII", pcap[at : at + 16])
        if at + 16 + kept > len(pcap) or kept != sent:
            raise BadCapture("cut short")
        yield seconds + part / parts, pcap[at + 16 : at + 16 + kept]
        at += 16 + kept


def _ports(payload: bytes) -> tuple[int, int]:
    return struct.unpack("!HH", payload[:4]) if len(payload) >= 4 else (0, 0)


def _wireguard(payload: bytes) -> bool:
    """One of WireGuard's four messages: its type, then three zero bytes."""
    return len(payload) >= 32 and payload[0] in (1, 2, 3, 4) and payload[1:4] == bytes(3)


def _about(icmp: bytes, server: str, port: int) -> int | None:
    """The port here that a port-unreachable message says nobody listens on,
    when it's about a packet from the server's own port."""
    inner = icmp[8:]
    if icmp[:2] != b"\x03\x03" or len(inner) < 20:
        return None
    size = (inner[0] & 15) * 4
    ours = str(ipaddress.IPv4Address(inner[12:16])) == server and inner[9] == 17 and size >= 20 and len(inner) >= size + 4
    source, to = _ports(inner[size:])
    return to if ours and source == port else None


def tunnel_port(frame: bytes) -> int:
    """The port here that a packet of the tunnel came from."""
    return _ports(frame[14 + (frame[14] & 15) * 4 :])[0]


def kind(frame: bytes, server: str, port: int, used: frozenset[int] | set[int] = frozenset()) -> str:
    """What a packet is. Whatever can't be read is named as such, never let
    through as fine. `used`: the ports here the tunnel has used so far."""
    if len(frame) < 14:
        return "unreadable"
    ether, body = struct.unpack("!H", frame[12:14])[0], frame[14:]
    if ether == 0x0806:
        return LOCAL
    if ether == 0x0800:
        size = (body[0] & 15) * 4 if body else 0
        if len(body) < 20 or size < 20 or len(body) < size:
            return "unreadable"
        proto, to, rest = body[9], str(ipaddress.IPv4Address(body[16:20])), body[size:]
        if struct.unpack("!H", body[6:8])[0] & 0x1FFF:
            return f"a later fragment to {to}"  # it has no ports to go by
        if proto == 17 and to == server and _ports(rest)[1] == port and _wireguard(rest[8:]):
            return TUNNEL
        icmp = proto == 1
        if icmp and to == server and _about(rest, server, port) in used:
            return NOBODY
    elif ether == 0x86DD:
        if len(body) < 40:
            return "unreadable"
        proto, to, rest = body[6], str(ipaddress.IPv6Address(body[24:40])), body[40:]
        if proto == 0 and len(rest) >= 8:  # hop-by-hop options, on membership reports
            size = (rest[1] + 1) * 8
            proto, rest = rest[0], rest[size:]
        icmp = proto == 58
        address = ipaddress.IPv6Address(to)
        near = address.is_link_local or address.is_multicast or address in NETWORK
        if icmp and rest and rest[0] in ON_LINK and near:
            return LOCAL
    else:
        return f"an Ethernet type {ether:#06x}"
    if icmp:
        return "an ICMP message to the VPN server" if to == server else f"an ICMP message to {to}"
    name = {6: "TCP", 17: "UDP"}.get(proto)
    if name is None:
        return f"protocol {proto} to {to}"
    return f"{name} to {to} port {_ports(rest)[1]}"


def sent(pcap: bytes, bridge: str, server: str, port: int, starts: list[tuple[str, float]]) -> dict[str, Counter]:
    """How many packets of each kind came from behind the bridge, in each of
    the phases `starts` names with their times, earliest first."""
    own = bytes.fromhex(bridge.replace(":", ""))
    if len(own) != 6:
        raise BadCapture("no address for the bridge")
    out = {name: Counter() for name, _ in starts}
    used: set[int] = set()
    for at, frame in frames(pcap):
        if frame[6:12] != own:
            # One from before the first phase counts in it.
            name = next((n for n, start in reversed(starts) if at >= start), starts[0][0])
            what = kind(frame, server, port, used)
            if what == TUNNEL:
                used.add(tunnel_port(frame))
            out[name][what] += 1
    return out


def names(pcap: bytes, label: str) -> int:
    """How many packets hold `label` as one part of a DNS name, in clear."""
    needle = bytes([len(label)]) + label.lower().encode()
    return sum(needle in frame.lower() for _, frame in frames(pcap))
