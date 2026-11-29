"""Tests for check_compose.py. Run: python3 -m unittest discover -s packaging/docker -p 'test_*.py'"""
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import check_compose  # noqa: E402

COMPOSE = """services:
  lodestar:
    volumes:
      - ./data:/data
    ports:
{ports}
      - "6881:6881/udp"
    environment:
      TZ: Etc/UTC
"""


def lines(ports: str) -> list[str]:
    return COMPOSE.format(ports=ports).splitlines()


class Spec(unittest.TestCase):
    def test_a_bare_web_publish_is_refused(self):
        for spec in ("8090:8090", "8090:8090/tcp", "9000:8090", "8091:8091/tcp", "0.0.0.0:8090:8090"):
            self.assertIsNotNone(check_compose.check_spec(spec), spec)

    def test_a_publish_with_an_address_passes(self):
        for spec in (
            "127.0.0.1:8090:8090",
            "192.168.1.20:8090:8090/tcp",
            "${LODESTAR_WEB_IP:-127.0.0.1}:8090:8090/tcp",
            "[::1]:8090:8090",
            "<lan-ip>:8091:8091",
        ):
            self.assertIsNone(check_compose.check_spec(spec), spec)

    def test_other_ports_and_non_ports_are_ignored(self):
        for spec in ("6881:6881/udp", "6881:6881", "./data:/data", "lodestar-data:/data", "data", "9696"):
            self.assertIsNone(check_compose.check_spec(spec), spec)

    def test_forms_that_mean_every_network_are_refused(self):
        for spec in (
            "8090",  # container only: a random host port on every network
            '"8090:8090"',
            "[::]:8090:8090",
            "[::]:8091:8091/tcp",
            "${LODESTAR_WEB_IP}:8090:8090",  # empty when unset
            "${LODESTAR_WEB_IP:-0.0.0.0}:8090:8090",
            "8000-8100:8000-8100",  # a range that covers 8090
        ):
            self.assertIsNotNone(check_compose.check_spec(spec), spec)

    def test_an_unreadable_spec_naming_a_guarded_port_fails_closed(self):
        self.assertIsNotNone(check_compose.check_spec("lan:ip:8090:8090:x"))


class Lines(unittest.TestCase):
    def test_the_safe_compose_passes(self):
        self.assertEqual(check_compose.check_lines(lines('      - "${LODESTAR_WEB_IP:-127.0.0.1}:8090:8090/tcp"')), [])

    def test_a_bare_publish_is_found_with_its_line(self):
        errors = check_compose.check_lines(lines('      - "8090:8090/tcp"'))
        self.assertEqual([n for n, _ in errors], [6])

    def test_an_unquoted_publish_is_found(self):
        self.assertEqual(len(check_compose.check_lines(lines("      - 8090:8090"))), 1)

    def test_a_commented_publish_is_checked(self):
        # Users uncomment these, so they must be safe as written.
        self.assertEqual(len(check_compose.check_lines(lines('      # - "8091:8091/tcp"'))), 1)
        self.assertEqual(check_compose.check_lines(lines('      # - "192.168.1.20:8091:8091/tcp"')), [])

    def test_a_volume_that_looks_like_a_port_is_not_read_as_one(self):
        text = ["services:", "  x:", "    volumes:", '      - "8090:8090"', "    ports: []"]
        self.assertEqual(check_compose.check_lines(text), [])

    def test_a_docker_run_flag_is_checked(self):
        self.assertEqual(len(check_compose.check_lines(["docker run -d -p 8090:8090 \\"])), 1)
        self.assertEqual(len(check_compose.check_lines(["docker run --publish=8091:8091 x"])), 1)
        self.assertEqual(check_compose.check_lines(["docker run -p 127.0.0.1:8090:8090 -p 6881:6881/udp x"]), [])

    def test_quoted_and_joined_run_flags_are_checked(self):
        self.assertEqual(len(check_compose.check_lines(['docker run -p "8090:8090" x'])), 1)
        self.assertEqual(len(check_compose.check_lines(["docker run -p8090:8090 x"])), 1)
        self.assertEqual(check_compose.check_lines(["mkdir -p data && docker run -p '127.0.0.1:8090:8090' x"]), [])

    def test_a_flow_list_is_checked(self):
        self.assertEqual(len(check_compose.check_lines(["    ports: [\"8090:8090\", \"6881:6881/udp\"]"])), 1)
        self.assertEqual(check_compose.check_lines(["    ports: [\"127.0.0.1:8090:8090\"]"]), [])

    def test_long_syntax_needs_host_ip(self):
        bad = ["    ports:", "      - target: 8090", "        published: 8090", "        protocol: tcp", "    volumes: []"]
        self.assertEqual([n for n, _ in check_compose.check_lines(bad)], [2])
        good = ["    ports:", '      - "target": 8090', '        "published": 8090', '        "host_ip": "127.0.0.1"']
        self.assertEqual(check_compose.check_lines(good), [])
        every = ["    ports:", "      - target: 8091", "        host_ip: 0.0.0.0"]
        self.assertEqual(len(check_compose.check_lines(every)), 1)

    def test_long_syntax_for_other_ports_is_ignored(self):
        text = ["    ports:", "      - target: 9696", "        published: 9696"]
        self.assertEqual(check_compose.check_lines(text), [])


class Files(unittest.TestCase):
    def test_docs_code_blocks_are_checked_and_prose_is_not(self):
        md = 'Prose: "8090:8090" in text is fine.\n\n```yaml\nservices:\n  a:\n    ports:\n      - "8090:8090"\n```\n'
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "page.md"
            p.write_text(md, encoding="utf-8")
            errors = check_compose.check_file(p, Path(d))
        self.assertEqual(len(errors), 1)
        self.assertTrue(errors[0].startswith("page.md:7:"), errors)

    def test_the_repository_passes(self):
        root = HERE.parents[1]
        errors = [e for f in [root / "docker-compose.yml"] for e in check_compose.check_file(f, root)]
        self.assertEqual(errors, [])
        self.assertEqual(check_compose.main(root), 0)


if __name__ == "__main__":
    unittest.main()
