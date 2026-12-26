#!/usr/bin/env python3
"""Pins the address families lodestar.service allows, and where in its data
folder programs may run.

Run: python3 -m unittest discover -s packaging/systemd -p 'test_*.py' -v

The owner set the list (owner-decisions §2.113, item 65): IPv4, IPv6, Unix
sockets and netlink, nothing else. A unit that allows any other family (raw
packet sockets, AF_PACKET, above all), drops one of the four, or switches to a
deny-list form fails here.

In the state directories nothing runs but what is in `companions` and `bin`.
A unit that lets more run, or drops either half, fails here too. So does a
nested StateDirectory= (`lodestar/companions`): with DynamicUser=, systemd 249
and older then refuses to start the service. Standard library only.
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


def values(text: str, key: str) -> list:
    """What the [Service] lines for `key` add up to, in order.

    Repeated lines add up, and an empty one resets them, as systemd reads
    path lists. A line for `key` in another section raises ValueError.
    """
    section = None
    out = []
    for line in logical_lines(text):
        if line.startswith("[") and line.endswith("]"):
            section = line[1:-1]
            continue
        name, sep, value = line.partition("=")
        if not sep or name.strip() != key:
            continue
        if section != "Service":
            raise ValueError(f"{key}= outside [Service] (in [{section}])")
        out = out + value.split() if value.strip() else []
    return out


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

    def test_programs_run_only_where_companions_and_updates_are(self):
        unit = UNIT.read_text(encoding="utf-8")
        state = ["/var/lib/" + d for d in values(unit, "StateDirectory")]
        self.assertFalse(
            [d for d in values(unit, "StateDirectory") if "/" in d],
            "a nested name stops the service on systemd 245 and 249 (238/STATE_DIRECTORY)",
        )
        self.assertEqual(state, ["/var/lib/lodestar", "/var/lib/lodestar-witness"])
        # `-`: a folder that isn't there doesn't stop the service.
        self.assertEqual(values(unit, "NoExecPaths"), ["-" + d for d in state])
        run = ["/var/lib/lodestar/companions", "/var/lib/lodestar/bin"]
        self.assertEqual(values(unit, "ExecPaths"), ["-" + d for d in run])
        # They exist before the service's own process gets its mounts.
        self.assertEqual(
            values(unit, "ExecStartPre"), ["-/bin/mkdir", "-p", *run]
        )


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

    def test_path_lists_add_up_and_reset(self):
        def paths(body):
            return values(SERVICE.format(body), "ExecPaths")

        self.assertEqual(paths("ExecPaths=/a\nExecPaths=/b /c"), ["/a", "/b", "/c"])
        self.assertEqual(paths("ExecPaths=/a\nExecPaths=\nExecPaths=/b"), ["/b"])
        self.assertEqual(paths("# ExecPaths=/a\nNoExecPaths=/b"), [])
        with self.assertRaises(ValueError):
            values("[Unit]\nExecPaths=/a\n", "ExecPaths")


if __name__ == "__main__":
    unittest.main()
