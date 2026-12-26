"""The comparison with bitmagnet (vs_bitmagnet/): the client's rules on made-up answers, and what
compare.sh refuses. The two together ran against a real bitmagnet, PostgreSQL and Lodestar before
they went to testerbox (docs/decisions/2026-12-26-X-vs-bitmagnet-testerbox.md)."""
import contextlib
import importlib.util
import io
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent / "vs_bitmagnet"
spec = importlib.util.spec_from_file_location("vs_client", HERE / "cmp.py")  # `cmp` is no name to import by
c = importlib.util.module_from_spec(spec)
spec.loader.exec_module(c)
SCRIPT = (HERE / "compare.sh").read_text(encoding="utf-8")


def names(n=7500):
    return [f"word{i % 700:03}x other{i % 1500:04}y rare{i:05}z {i}".encode() for i in range(n)]


class Queries(unittest.TestCase):
    def test_the_same_names_give_the_same_file_whatever_their_order(self):
        a, b = c.make_queries(names(), 5), c.make_queries(names()[::-1], 5)
        self.assertEqual(a, b)
        self.assertNotEqual(a[1], c.make_queries(names(), 6)[1])
        self.assertEqual({k: len(v) for k, v in a[1].items()}, c.SETS)
        every = [q for s in a[1].values() for _, q in s]
        self.assertEqual(len(every), len(set(every)), "a query asked twice would find a warm cache")

    def test_too_few_words_stop_it(self):
        with self.assertRaisesRegex(SystemExit, "too few distinct words"):
            c.make_queries(names(50), 5)

    def test_what_counts_as_a_word(self):
        self.assertEqual(c.tokens("The Big-Cat 2019 ab x264 " + "ab12" * 8), {"big", "cat", "x264"})


class KnownTorrents(unittest.TestCase):
    def test_the_query_a_name_gives(self):
        for name, want in (("Some.Great.Movie.2019.1080p.WEB-DL.x264-GRP", "some great movie 1080p 2019"),
                           ("The Cat and the Hat", "cat hat"), ("Café Orbital 1999 Live", "orbital live 1999"),
                           ("one_two three", "one two three"), ("same same Same other", "same other"),
                           ("Single 2020", None), ("東京 物語", None), ("12345 678", None), ("a 120190 12019 word more", "word more")):
            self.assertEqual(c.query_of(name), want, name)

    def known(self, answers):
        system = mock.Mock()
        system.find.side_effect = answers
        with tempfile.NamedTemporaryFile("w+") as f, mock.patch.dict(c.SYSTEMS, bitmagnet=lambda: system), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            json.dump([[f"{i:040x}", "secret query"] for i in range(len(answers))], f)
            f.flush()
            c.main(["known", "--system", "bitmagnet", "--known", f.name])
        self.assertNotIn("secret", out.getvalue())
        return json.loads(out.getvalue())

    def test_where_each_known_torrent_came(self):
        def at(i, place):
            return ["f" * 40] * place + [f"{i:040x}"]
        got = self.known([at(0, 0), at(1, 1), at(2, 4), at(3, 5), at(4, 9), ["f" * 40], [], c.Failed("timeout")])
        self.assertEqual(got, {"system": "bitmagnet", "asked": 8, "errors": 1, "in_first_1": 1, "in_first_5": 3, "in_first_10": 5})

    def pick(self, lines, shown=lambda h: True):
        system = mock.Mock()
        system.find.side_effect = lambda h: [h] if shown(h) else []
        with tempfile.TemporaryDirectory() as d, mock.patch.object(c, "Lodestar", lambda: system), \
                mock.patch.object(sys, "stdin", mock.Mock(buffer=io.BytesIO("\n".join(lines).encode()))), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            Path(d, "pw").write_text("x")
            c.main(["pick", "--password-file", f"{d}/pw", "--out", f"{d}/out"])
            self.assertEqual(Path(d, "out").stat().st_mode & 0o077, 0)
            return json.loads(out.getvalue()), json.loads(Path(d, "out").read_text())

    def test_the_first_200_that_lodestar_shows(self):
        lines = [f"{i:040x}\tgood name {'' if i % 10 else 'x'}{i}" if i % 5 else f"{i:040x}\t{i}" for i in range(500)]
        said, picked = self.pick(lines, shown=lambda h: int(h, 16) % 7 != 0)
        want = [i for i in range(500) if i % 5 and i % 7][:c.KNOWN]
        self.assertEqual([int(h, 16) for h, _ in picked], want)
        self.assertEqual((said["picked"], said["read"]), (200, want[-1] + 1))
        self.assertEqual(said["read"], said["picked"] + said["not_shown_by_lodestar"] + said["too_few_words"])

    def test_fewer_than_200_or_a_broken_line_stop_it(self):
        with self.assertRaisesRegex(SystemExit, "only 199 of 200"):
            self.pick([f"{i:040x}\tgood name" for i in range(199)])
        with self.assertRaisesRegex(SystemExit, "without an info hash"):
            self.pick(["name only"])


class Verdict(unittest.TestCase):
    def turn(self, n, system, ms, shares=1.0, pss=100):
        def block(cls):
            return {"answered": 100, "with_hits": round(100 * (shares if not isinstance(shares, dict) else shares.get(cls, 1.0))),
                    "median_total": 5, "lat_ms": [ms] * 100}
        phases = {s: {"by_class": {cls: block(cls) for cls in c.CLASSES}} for s in ("m1", "m4")}
        return {"queries_sha256": "a", "system": system, "turn": str(n), "phases": phases, "memory": {"peak": {"pss": pss, "held": pss}}}

    def compare(self, turns):
        with tempfile.TemporaryDirectory() as d, contextlib.redirect_stdout(io.StringIO()):
            for i, t in enumerate(turns):
                Path(d, f"{i}").write_text(json.dumps(t))
            c.main(["compare", *(f"{d}/{i}" for i in range(len(turns))), "--out", f"{d}/out"])
            return json.loads(Path(d, "out").read_text())

    def test_lodestars_worse_turn_against_bitmagnets_better_one(self):
        out = self.compare([self.turn(1, "lodestar", 5, pss=100), self.turn(2, "bitmagnet", 20, pss=300),
                            self.turn(3, "bitmagnet", 15, pss=400), self.turn(4, "lodestar", 7, pss=120)])
        self.assertEqual(out["sets"]["m1"]["p95_ms"], {"lodestar_worse": 7.0, "bitmagnet_better": 15.0})
        self.assertEqual(out["memory_peak_pss"], {"lodestar_higher": 120, "bitmagnet_lower": 300})

    def test_only_classes_both_match_alike_count(self):
        far = {"mid": 0.5, "rare": 0.89, "common": 0.4, "two_words": 0.2}
        out = self.compare([self.turn(1, "lodestar", 5), self.turn(2, "bitmagnet", 20, far)])["sets"]["m1"]
        self.assertEqual((out["comparable_classes"], out["enough_classes"]), (["common_pair"], False))

    def test_an_error_ranks_above_every_time(self):
        slow = self.turn(1, "lodestar", None)
        out = self.compare([slow, self.turn(2, "bitmagnet", 20)])
        self.assertEqual(out["sets"]["m4"]["p95_ms"]["lodestar_worse"], "error")

    def test_turns_that_dont_belong_together_are_refused(self):
        other = {**self.turn(2, "bitmagnet", 20), "queries_sha256": "b"}
        stopped = {**self.turn(2, "bitmagnet", 20), "stopped": "x"}
        for turns, why in (([self.turn(1, "lodestar", 5), other], "different query files"), ([self.turn(1, "lodestar", 5), stopped], "void"),
                           ([self.turn(1, "lodestar", 5)], "one turn of each")):
            with self.assertRaisesRegex(SystemExit, why):
                self.compare(turns)


class Script(unittest.TestCase):
    ORDER = ("copy", "serve", "bitmagnet", "compact", "queries", "lodestar", "sizes", "turns", "known")

    def run_step(self, step, done=(), config="ORIGINAL=/x LI=a BI=b COMMIT=c\n", free="500"):
        with tempfile.TemporaryDirectory() as d:
            work, tools = Path(d, "work"), Path(d, "bin")
            work.mkdir()
            tools.mkdir()
            if config:
                (work / "config").write_text(config)
            for name in done:
                (work / "done").mkdir(exist_ok=True)
                (work / "done" / name).touch()
            for name, body in (("docker", f'echo "$*" >>{d}/docker'), ("df", f"printf 'Avail\\n{free}G\\n'")):
                (tools / name).write_text(f"#!/bin/sh\n{body}\n")
                (tools / name).chmod(0o755)
            done_ = subprocess.run(["bash", str(HERE / "compare.sh"), step, str(work)], capture_output=True, text=True, timeout=60,
                                   env={"PATH": f"{tools}:/usr/bin:/bin:/usr/sbin:/sbin"})
            asked = Path(d, "docker")
            return done_.returncode, done_.stdout, asked.read_text() if asked.exists() else ""

    def test_each_step_waits_for_the_one_before_and_runs_once(self):
        for before, step in zip(self.ORDER, self.ORDER[1:]):
            self.assertEqual(self.run_step(step), (1, f"fail after_{before}\n", ""))
            self.assertEqual(self.run_step(step, done=(before, step)), (1, "fail already_done\n", ""))
        self.assertEqual(self.run_step("copy", done=("copy",))[1], "fail fresh\n")

    def test_what_it_needs_to_start_at_all(self):
        for config in (None, "", "ORIGINAL=/x LI=a BI=b\n"):
            self.assertIn(self.run_step("copy", config=config)[1], ("fail folder\n", "fail config\n"))
        self.assertEqual(self.run_step("nothing")[1], "fail step\n")
        self.assertEqual(self.run_step("copy")[1], "fail original_stopped\n")
        with tempfile.TemporaryDirectory() as d:
            config = f"ORIGINAL={d} LI=a BI=b COMMIT=c\n"
            for name, text in (("PG_VERSION", "15\n"), ("PG_VERSION", "16\n"), ("postmaster.pid", "1\n")):
                Path(d, name).write_text(text)
                stopped = self.run_step("copy", config=config)[1] == "fail original_stopped\n"
                self.assertEqual(stopped, (name, text) != ("PG_VERSION", "16\n"), (name, text))

    def test_nothing_it_starts_has_a_network(self):
        flat = SCRIPT.replace("\\\n", " ")
        starts = re.findall(r"docker (?:run|create) [^\n]*", flat)
        self.assertGreaterEqual(len(starts), 7)
        for line in starts:
            self.assertIn("--network none", line)
        for line in re.findall(r"--name (\S+)", flat):
            self.assertTrue(line.startswith("cmp-"), line)

    def test_the_original_is_only_read(self):
        uses = [l.strip() for l in SCRIPT.splitlines() if "$ORIGINAL" in l]
        self.assertEqual(len(uses), 4)
        for line in uses:
            self.assertRegex(line, r"^(\[\[ |size=\$\(used_gib|cp -a -- )")

    def test_the_client_is_never_given_more_than_its_own_folder_allows(self):
        """Lines printed are the client's or fixed names; everything else goes to errors.log."""
        self.assertIn('exec 2>>"$C/errors.log"', SCRIPT)
        for name in ("queries.json", "known.json", "candidates.tsv", "import.json"):
            self.assertNotIn(f"results/{name}", SCRIPT)


if __name__ == "__main__":
    unittest.main()
