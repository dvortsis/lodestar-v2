#!/usr/bin/env python3
"""Pins the address families lodestar.service allows.

Run: python3 -m unittest discover -s packaging/systemd -p 'test_*.py' -v

The owner set the list (owner-decisions §2.113, item 65): IPv4, IPv6, Unix
sockets and netlink, nothing else. A unit that allows any other family (raw
packet sockets, AF_PACKET, above all), drops one of the four, or switches to a
deny-list form fails here. Standard library only.
"""
import unittest
from pathlib import Path

UNIT = Path(__file__).parent / "lodestar.service"
ALLOWED = frozenset({"AF_INET", "AF_INET6", "AF_UNIX", "AF_NETLINK"})
KEY = "RestrictAddressFamilies"


def continues(line: str) -> bool:
    """systemd continues a line only on an odd number of trailing backslashes."""
    return (len(line) - len(line.rstrip("\\"))) % 2 == 1


def logical_lines(text: str):
    """Yields systemd's logical lines, as its config parser reads them.

    Comment lines (`#`, `;`) are dropped, also inside a continuation, and a
    line ending in an odd number of backslashes joins the next one.
    """
    buf = ""
    for raw in text.splitlines():
        line = raw.strip()
        if line[:1] in ("#", ";"):
            continue
        if not buf and not line:
            continue
        if continues(line):
            buf += line[:-1] + " "
            continue
        yield buf + line
        buf = ""
    if buf:
        yield buf


def families(text: str) -> frozenset:
    """The families the unit allows, by systemd's rules for repeated lines.

    Repeated allow-lists merge. Anything this check can't pin to an exact
    allow-list raises ValueError: a deny list (`~`), an empty assignment
    (which resets the setting, so every family is allowed), `none`, a line
    outside [Service], or no line at all.
    """
    section = None
    allowed = set()
    seen = False
    for line in logical_lines(text):
        if line.startswith("[") and line.endswith("]"):
            section = line[1:-1]
            continue
        key, sep, value = line.partition("=")
        if not sep or key.strip() != KEY:
            continue
        if section != "Service":
            raise ValueError(f"{KEY}= outside [Service] (in [{section}])")
        value = value.strip()
        if not value:
            raise ValueError(f"empty {KEY}= resets it: every family allowed")
        if value.startswith("~"):
            raise ValueError(f"{KEY}= deny list ({value}) allows every other family")
        if value == "none":
            raise ValueError(f"{KEY}=none refuses every family")
        allowed.update(value.split())
        seen = True
    if not seen:
        raise ValueError(f"no {KEY}= in [Service]: every family allowed")
    return frozenset(allowed)


SERVICE = "[Unit]\nDescription=x\n\n[Service]\nExecStart=/bin/true\n{}\n"


class ShippedUnit(unittest.TestCase):
    def test_families_are_exactly_the_owner_list(self):
        got = families(UNIT.read_text(encoding="utf-8"))
        self.assertEqual(
            got,
            ALLOWED,
            f"extra: {sorted(got - ALLOWED)}, missing: {sorted(ALLOWED - got)}",
        )

    def test_packet_sockets_stay_refused(self):
        self.assertNotIn("AF_PACKET", families(UNIT.read_text(encoding="utf-8")))


class Parser(unittest.TestCase):
    def fam(self, body: str) -> frozenset:
        return families(SERVICE.format(body))

    def test_owner_list_passes(self):
        self.assertEqual(self.fam(f"{KEY}=AF_INET AF_INET6 AF_UNIX AF_NETLINK"), ALLOWED)

    def test_extra_family_is_seen(self):
        got = self.fam(f"{KEY}=AF_INET AF_INET6 AF_UNIX AF_NETLINK AF_PACKET")
        self.assertIn("AF_PACKET", got)
        self.assertNotEqual(got, ALLOWED)

    def test_missing_netlink_is_seen(self):
        # main's unit before this change.
        self.assertNotEqual(self.fam(f"{KEY}=AF_INET AF_INET6 AF_UNIX"), ALLOWED)

    def test_second_line_merges(self):
        got = self.fam(f"{KEY}=AF_INET AF_INET6 AF_UNIX AF_NETLINK\n{KEY}=AF_PACKET")
        self.assertIn("AF_PACKET", got)

    def test_continuation_is_joined(self):
        got = self.fam(f"{KEY}=AF_INET AF_INET6 \\\n  AF_UNIX AF_NETLINK AF_PACKET")
        self.assertIn("AF_PACKET", got)

    def test_escaped_backslash_does_not_continue(self):
        # `a\\` ends in an escaped backslash: the next line stands alone.
        got = self.fam(
            "Environment=X=a\\\\\n"
            f"{KEY}=AF_INET AF_INET6 AF_UNIX AF_NETLINK AF_PACKET\n"
            f"{KEY}=AF_INET AF_INET6 AF_UNIX AF_NETLINK"
        )
        self.assertIn("AF_PACKET", got)

    def test_comment_inside_continuation_is_dropped(self):
        got = self.fam(f"{KEY}=AF_INET AF_INET6 \\\n# AF_PACKET\n  AF_UNIX AF_NETLINK")
        self.assertEqual(got, ALLOWED)

    def test_commented_line_is_ignored(self):
        got = self.fam(f"# {KEY}=AF_PACKET\n; {KEY}=AF_BLUETOOTH\n{KEY}=AF_INET AF_INET6 AF_UNIX AF_NETLINK")
        self.assertEqual(got, ALLOWED)

    def test_unpinnable_forms_raise(self):
        for body in (
            f"{KEY}=~AF_PACKET",
            f"{KEY}=AF_INET AF_INET6 AF_UNIX AF_NETLINK\n{KEY}=",
            f"{KEY}=none",
            "NoNewPrivileges=yes",
        ):
            with self.subTest(body=body), self.assertRaises(ValueError):
                self.fam(body)

    def test_outside_service_raises(self):
        with self.assertRaises(ValueError):
            families(f"[Unit]\n{KEY}=AF_INET\n[Service]\n{KEY}=AF_INET AF_INET6 AF_UNIX AF_NETLINK\n")


if __name__ == "__main__":
    unittest.main()
