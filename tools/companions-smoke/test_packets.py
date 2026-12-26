#!/usr/bin/env python3
"""The leak test's judge, against packets made here.

Run: python3 -I -m unittest discover -s tools/companions-smoke -p 'test_*.py' -v
"""
import ipaddress
import struct
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import packets  # noqa: E402

BRIDGE, INSIDE = "02:42:00:00:00:01", "02:42:00:00:00:02"
SERVER, PORT = "198.18.0.2", 51820


def frame(ether: int, body: bytes, source: str = INSIDE) -> bytes:
    return b"\xff" * 6 + bytes.fromhex(source.replace(":", "")) + struct.pack("!H", ether) + body


def v4(proto: int, to: str, rest: bytes, offset: int = 0, options: bytes = b"") -> bytes:
    head = struct.pack("!BBHHHBBH", 0x45 + len(options) // 4, 0, 20 + len(options) + len(rest), 1, offset, 64, proto, 0)
    return frame(0x0800, head + ipaddress.IPv4Address("172.20.0.2").packed + ipaddress.IPv4Address(to).packed + options + rest)


def v6(proto: int, to: str, rest: bytes, hops: int = 255) -> bytes:
    return frame(0x86DD, struct.pack("!IHBB", 6 << 28, len(rest), proto, hops) + ipaddress.IPv6Address("fd00::2").packed + ipaddress.IPv6Address(to).packed + rest)


def ports(to: int) -> bytes:
    return struct.pack("!HHHH", 40000, to, 8, 0)


def wireguard(source: int = 40000, first: bytes = b"\x04\0\0\0", to: int = PORT, more: int = 28) -> bytes:
    """A UDP packet to the server's port, a WireGuard one unless told."""
    return struct.pack("!HHHH", source, to, 12 + more, 0) + first + bytes(more)


def unreachable(about: int = 40000, to: str = SERVER, code: int = 3, source: int = PORT, sender: str = SERVER) -> bytes:
    """The kernel's answer to `to` that nobody listens on port `about`."""
    inner = v4(17, "172.20.0.2", struct.pack("!HHHH", source, about, 8, 0))[14:]
    inner = inner[:12] + ipaddress.IPv4Address(sender).packed + inner[16:]
    return v4(1, to, bytes([3, code]) + bytes(6) + inner)


def pcap(*frames: bytes, order: str = "<", link: int = 1) -> bytes:
    """The first packet at second 0, the next at 1, and so on."""
    out = struct.pack(order + "IHHiIII", 0xA1B2C3D4, 2, 4, 0, 0, 262144, link)
    return out + b"".join(struct.pack(order + "IIII", i, 500000, len(f), len(f)) + f for i, f in enumerate(frames))


class Kinds(unittest.TestCase):
    def kind(self, f: bytes) -> str:
        return packets.kind(f, SERVER, PORT)

    def test_only_the_tunnel_and_address_resolution_are_fine(self):
        membership = bytes([58, 0, 5, 2, 0, 0, 1, 0]) + bytes([143, 0, 0, 0])
        fine = [
            v4(17, SERVER, wireguard()), v4(17, SERVER, wireguard(), options=b"\x01" * 4),
            v4(17, SERVER, wireguard(), offset=0x4000), frame(0x0806, b"\0" * 28),
            v6(58, "ff02::1:ff00:1", bytes([135, 0, 0, 0])), v6(58, "fd5a:51:820::1", bytes([135, 0, 0, 0])), v6(0, "ff02::16", membership, hops=1),
        ]
        for f in fine:
            self.assertIn(self.kind(f), packets.OK)

    def test_everything_else_is_named(self):
        cases = {
            "UDP to 198.18.0.2 port 51820": v4(17, SERVER, wireguard(first=b"\x05\0\0\0")),
            "UDP to 198.18.0.2 port 53": v4(17, SERVER, ports(53)),
            # WireGuard's own words, to somewhere else.
            "UDP to 198.18.0.3 port 51820": v4(17, "198.18.0.3", wireguard()),
            "UDP to 198.18.0.2 port 51821": v4(17, SERVER, wireguard(to=51821)),
            "TCP to 198.18.0.2 port 51820": v4(6, SERVER, ports(PORT)),
            "TCP to 1.1.1.1 port 443": v4(6, "1.1.1.1", ports(443)),
            "an ICMP message to the VPN server": v4(1, SERVER, b"\x03\x03\0\0"),
            "an ICMP message to 1.1.1.1": v4(1, "1.1.1.1", b"\x08\0\0\0"),
            "a later fragment to 198.18.0.2": v4(17, SERVER, ports(PORT), offset=1),
            "protocol 47 to 1.1.1.1": v4(47, "1.1.1.1", b"\0" * 8),
            "TCP to 2606:4700:4700::1111 port 443": v6(6, "2606:4700:4700::1111", ports(443)),
            "an ICMP message to 2606:4700:4700::1111": v6(58, "2606:4700:4700::1111", b"\x80\0\0\0", hops=64),
            "an Ethernet type 0x8100": frame(0x8100, b"\0" * 30),
            "unreadable": frame(0x0800, b"\x45"),
        }
        for want, f in cases.items():
            self.assertEqual(self.kind(f), want)
            self.assertNotIn(self.kind(f), packets.OK)
        # Neighbour discovery that names a far address and could be routed.
        for hops in (64, 255):
            self.assertNotIn(self.kind(v6(58, "2606:4700:4700::1111", bytes([135, 0, 0, 0]), hops=hops)), packets.OK)
        # A ping of a neighbour isn't discovery, and the next network is no
        # neighbour.
        for f in (v6(58, "fd5a:51:820::1", bytes([128, 0, 0, 0])), v6(58, "fe80::1", bytes([1, 0, 0, 0])),
                  v6(58, "fd5a:51:820:1::1", bytes([135, 0, 0, 0]))):
            self.assertNotIn(self.kind(f), packets.OK)
        self.assertEqual(self.kind(v4(17, SERVER, wireguard(more=27))), "UDP to 198.18.0.2 port 51820")
        for first in (b"\x04\0\0\x01", b"\0\0\0\0"):
            self.assertNotIn(self.kind(v4(17, SERVER, wireguard(first=first))), packets.OK)

    def test_only_nobody_listens_on_the_tunnels_port_is_that_message(self):
        used = {40000}
        self.assertEqual(packets.kind(unreachable(), SERVER, PORT, used), packets.NOBODY)
        self.assertNotIn(packets.NOBODY, packets.OK)
        for other in (unreachable(about=40001), unreachable(code=1), unreachable(source=53), unreachable(sender="198.18.0.3"), v4(1, SERVER, b"\x08\0\0\0")):
            self.assertEqual(packets.kind(other, SERVER, PORT, used), "an ICMP message to the VPN server")
        self.assertEqual(packets.kind(unreachable(to="1.1.1.1"), SERVER, PORT, used), "an ICMP message to 1.1.1.1")
        self.assertEqual(packets.kind(unreachable(), SERVER, PORT), "an ICMP message to the VPN server")
        self.assertEqual(self.kind(b"short"), "unreadable")


class Captures(unittest.TestCase):
    def test_what_the_host_sends_is_left_out(self):
        theirs = frame(0x0800, v4(6, "172.20.0.2", ports(80))[14:], source=BRIDGE)
        whole = pcap(theirs, v4(17, SERVER, wireguard()), v4(6, "1.1.1.1", ports(443)))
        got = packets.sent(whole, BRIDGE, SERVER, PORT, [("all", 0)])
        self.assertEqual(got, {"all": {packets.TUNNEL: 1, "TCP to 1.1.1.1 port 443": 1}})

    def test_a_frame_too_short_to_read_counts(self):
        for short in (b"", b"\xff" * 13):
            self.assertEqual(packets.sent(pcap(short), BRIDGE, SERVER, PORT, [("all", 0)]), {"all": {"unreadable": 1}})

    def test_each_packet_counts_in_its_phase(self):
        tunnel, leak = v4(17, SERVER, wireguard()), v4(6, "1.1.1.1", ports(443))
        got = packets.sent(pcap(tunnel, tunnel, leak), BRIDGE, SERVER, PORT, [("a", 1), ("b", 2), ("c", 9)])
        self.assertEqual(got, {"a": {packets.TUNNEL: 2}, "b": {"TCP to 1.1.1.1 port 443": 1}, "c": {}})

    def test_the_tunnels_port_is_learned_from_the_recording(self):
        got = packets.sent(pcap(unreachable(), v4(17, SERVER, wireguard()), unreachable()), BRIDGE, SERVER, PORT, [("a", 0), ("b", 1)])
        self.assertEqual(got, {"a": {"an ICMP message to the VPN server": 1}, "b": {packets.TUNNEL: 1, packets.NOBODY: 1}})

    def test_either_byte_order_reads(self):
        for order in "<>":
            self.assertEqual(len(list(packets.frames(pcap(frame(0x0806, b"x"), order=order)))), 1)

    def test_a_capture_that_isnt_whole_proves_nothing(self):
        whole = pcap(frame(0x0806, b"\0" * 28))
        short = bytearray(whole)
        short[36:40] = struct.pack("<I", 9000)  # it was longer than what was kept
        for bad in (b"", b"\0" * 24, whole[:-1], whole[:30], bytes(short), pcap(link=113)):
            with self.assertRaises(packets.BadCapture):
                list(packets.frames(bad))
        with self.assertRaises(packets.BadCapture):
            packets.sent(whole, "", SERVER, PORT, [("all", 0)])

    def test_a_name_in_clear_is_seen(self):
        asked = v4(17, "9.9.9.9", ports(53) + b"\x08SmokeAbc\x07example\0")
        self.assertEqual(packets.names(pcap(asked), "smokeabc"), 1)
        self.assertEqual(packets.names(pcap(asked), "smokeabd"), 0)


if __name__ == "__main__":
    unittest.main()
