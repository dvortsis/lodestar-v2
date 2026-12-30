"""The comparison with bitmagnet (vs_bitmagnet/): the client's rules on made-up answers, and what
compare.sh refuses. The two together ran against a real bitmagnet, PostgreSQL and Lodestar before
they went to testerbox (docs/decisions/2026-12-26-X-vs-bitmagnet-testerbox.md)."""
import contextlib
import fcntl
import importlib.util
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
import warnings
import zipfile
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent / "vs_bitmagnet"
spec = importlib.util.spec_from_file_location("vs_client", HERE / "cmp.py")  # `cmp` is no name to import by
c = importlib.util.module_from_spec(spec)
spec.loader.exec_module(c)
SCRIPT = (HERE / "compare.sh").read_text(encoding="utf-8")
SHEET = HERE.parents[2] / "operations" / "v1-testerbox" / "bitmagnet.md"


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
        with tempfile.TemporaryDirectory() as d, contextlib.redirect_stdout(io.StringIO()) as said:
            for i, t in enumerate(turns):
                Path(d, f"{i}").write_text(json.dumps(t))
            c.main(["compare", *(f"{d}/{i}" for i in range(len(turns))), "--out", f"{d}/out"])
            self.said = said.getvalue().splitlines()
            return json.loads(Path(d, "out").read_text())

    def test_lodestars_worse_turn_against_bitmagnets_better_one(self):
        out = self.compare([self.turn(1, "lodestar", 5, pss=100), self.turn(2, "bitmagnet", 20, pss=300),
                            self.turn(3, "bitmagnet", 15, pss=400), self.turn(4, "lodestar", 7, pss=120)])
        self.assertEqual(out["sets"]["m1"]["p95_ms"], {"lodestar_worse": 7.0, "bitmagnet_better": 15.0})
        self.assertEqual(out["memory_peak_pss"], {"lodestar_higher": 120, "bitmagnet_lower": 300})

    def test_both_memory_figures_are_told_and_one_line_says_which_gates(self):
        mib = 2**20
        turns = [self.turn(n, system, 5, pss=pss * mib) for n, system, pss in ((1, "lodestar", 900), (2, "bitmagnet", 700), (3, "bitmagnet", 800), (4, "lodestar", 950))]
        for t, held in zip(turns, (400, 600, 650, 410)):
            t["memory"]["peak"]["held"] = held * mib
        for gate, words in (("pss", ("gates", "reported only")), ("held", ("reported only", "gates"))):
            with self.subTest(gate=gate), mock.patch.object(c, "MEMORY_GATE", gate):
                out = self.compare(turns)
                self.assertEqual(out["memory_gate"], gate)
                self.assertEqual(out["memory_peak_pss"], {"lodestar_higher": 950 * mib, "bitmagnet_lower": 700 * mib})
                self.assertEqual(out["memory_peak_held"], {"lodestar_higher": 410 * mib, "bitmagnet_lower": 600 * mib})
                self.assertEqual(self.said[-2:], [
                    f"memory pss (all in use), {words[0]}: lodestar higher 950.0 MiB, bitmagnet lower 700.0 MiB",
                    f"memory held (own and shared only), {words[1]}: lodestar higher 410.0 MiB, bitmagnet lower 600.0 MiB"])
        self.assertEqual(c.MEMORY_GATE, "held")  # the owner's choice, owner-decisions §2.149

    def test_a_turn_tells_both_memory_peaks(self):
        system = mock.Mock()
        system.search.return_value = (0.01, 1, 1, False)
        system.ready.return_value = {}
        with tempfile.TemporaryDirectory() as d, mock.patch.dict(c.SYSTEMS, bitmagnet=lambda: system), \
                mock.patch.object(c.Sampler, "read", lambda _: ({"pss": 300 * 2**20, "held": 200 * 2**20}, 1.0)), \
                contextlib.redirect_stdout(io.StringIO()) as said:
            Path(d, "queries").write_text(json.dumps({"sets": {k: [["mid", "a"], ["mid", "b"]] for k in c.SETS}}))
            c.main(["measure", "--system", "bitmagnet", "--turn", "2", "--queries", f"{d}/queries", "--cgroup", d, "--out", f"{d}/out"])
            peak = json.loads(Path(d, "out").read_text())["memory"]["peak"]
        self.assertEqual(peak, {"pss": 300 * 2**20, "held": 200 * 2**20})
        self.assertTrue(said.getvalue().endswith("errors 0, memory peak pss 300 MiB, held 200 MiB\n"), said.getvalue())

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
        self.assertEqual(len(uses), 10)
        for line in uses:
            self.assertRegex(line, r"^(\[\[ |C=\$\(realpath|listing\(\) \{ \(cd \"\$\(dirname -- \"\$ORIGINAL\"\)\" && find |if \[\[ -f |\"\$\{CLIENT\[@\]\}\" unpack --zip |links=\$\(find |size=\$\(used_kib|cp -a -- |! holds |want=\$\(list )")

    def test_the_two_hashes_cover_what_lodestar_imports(self):
        for column in ("name", "size", "private", "files_status", "files_count", "created_at", "path", "piece_length", "pieces"):
            self.assertRegex(SCRIPT.split("fingerprint() {")[1].split("\n}")[0], rf"\b{column}\b")

    def test_the_client_is_never_given_more_than_its_own_folder_allows(self):
        """Lines printed are the client's or fixed names; everything else goes to errors.log."""
        self.assertIn('exec 2>>"$C/errors.log"', SCRIPT)
        for name in ("queries.json", "known.json", "candidates.tsv", "import.json"):
            self.assertNotIn(f"results/{name}", SCRIPT)


def stub(folder, **bodies):
    folder.mkdir(exist_ok=True)
    for name, body in bodies.items():
        if name == "docker":  # what pg_controldata says of a server that was stopped
            body = f'[[ "$*" != *pg_controldata* ]] || {{ echo "Database cluster state:               shut down"; exit; }}\n{body}'
        (folder / name.replace("_", "-")).write_text(f"#!/bin/bash\n{body}\n")
        (folder / name.replace("_", "-")).chmod(0o755)


class Guards(unittest.TestCase):
    """Each step on real folders. Docker, the owner changes and the machine's own figures are stand-ins."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.d = Path(tmp.name).resolve()
        self.work, self.original, self.tools = self.d / "work", self.d / "original", self.d / "bin"
        self.work.mkdir()
        (self.original / "base").mkdir(parents=True)
        for name, text in (("PG_VERSION", "16\n"), ("pg_hba.conf", "as it was\n"), ("base/1", "x" * 300_000)):
            (self.original / name).write_text(text)
            (self.original / name).chmod(0o440)
        self.config(self.original)
        # `install` without its owner options, which need root.
        stub(self.tools, docker="exit 0", chown="exit 0", nsenter="exit 0", df="printf 'Avail\\n500G\\n'",
             stat="echo cgroup2fs", install='a=()\nwhile (($#)); do case $1 in -o|-g) shift;; *) a+=("$1");; esac; shift; done\n'
             'exec /usr/bin/install "${a[@]}"')

    def config(self, original):
        (self.work / "config").write_text(f"ORIGINAL={original} LI=a BI=b COMMIT=c\n")

    def lines(self, name):
        return self.run_it(name).stdout

    def run_it(self, name):
        return subprocess.run(["bash", str(HERE / "compare.sh"), name, str(self.work)], capture_output=True, text=True, timeout=60,
                              env={"PATH": f"{self.tools}:/usr/bin:/bin:/usr/sbin:/sbin",
                                   **({"CMP_DROP": os.environ["CMP_DROP"]} if "CMP_DROP" in os.environ else {})})

    def step(self, name):
        done = self.run_it(name)
        last = done.stdout.splitlines()[-1]
        self.assertEqual(done.returncode, 0 if last.startswith("ok ") else 1, done.stdout)
        return last

    def tree(self):
        return sorted((str(p), p.lstat().st_mode, p.lstat().st_size, p.lstat().st_mtime_ns) for p in [self.original, *self.original.rglob("*")])

    def clear(self):
        for name in ("done", "postgres", "private", "lodestar", "secret", "results", "original.list", "original.now"):
            subprocess.run(["rm", "-rf", str(self.work / name)], check=True)

    def after(self, *steps):
        for folder in ("done", "private", "results"):
            (self.work / folder).mkdir(exist_ok=True)
        for name in steps:
            (self.work / "done" / name).touch()

    def test_a_copy_and_the_original_as_it_was(self):
        before = self.tree()
        self.assertEqual(self.step("copy"), "ok copy")
        self.assertEqual(self.tree(), before)
        self.assertEqual((self.work / "postgres/base/1").read_text(), "x" * 300_000)
        self.assertEqual(self.step("copy"), "fail fresh")

    def test_an_original_named_by_a_link_is_copied_not_linked(self):
        (self.d / "link").symlink_to(self.original)
        self.config(self.d / "link")
        before = self.tree()
        self.assertEqual(self.step("copy"), "ok copy")
        self.assertFalse((self.work / "postgres").is_symlink())
        (self.work / "postgres/pg_hba.conf").write_text("new\n")
        self.assertEqual(self.tree(), before)
        self.assertEqual((self.original / "pg_hba.conf").read_text(), "as it was\n")

    def test_the_two_folders_never_overlap(self):
        for outer, inner in ((self.original, self.original / "base/work"), (self.d / "w", self.d / "w/original")):
            with self.subTest(inner=inner.name):
                if inner.name == "work":
                    inner.mkdir()
                    self.work = inner
                else:
                    outer.mkdir()
                    self.work, self.original = outer, self.original.rename(inner)
                self.config(self.original)
                self.assertEqual(self.step("copy"), "fail original_apart")
        self.work = self.original
        self.config(self.original)
        self.assertEqual(self.step("copy"), "fail original_apart")

    def test_a_link_in_the_original_or_in_the_copys_place_is_refused(self):
        (self.original / "pg_tblspc").symlink_to(self.d)
        self.assertEqual(self.step("copy"), "fail original_links")
        (self.original / "pg_tblspc").unlink()
        before = self.tree()
        for name in ("done", "lodestar", "private", "results", "secret", "original.list", "postgres"):
            for target in (self.d / "nowhere", self.original):
                (self.work / name).symlink_to(target)
                self.assertEqual(self.step("copy"), "fail fresh", name)
                (self.work / name).unlink()
        self.assertEqual(self.tree(), before)
        (self.work / "postgres").symlink_to(self.original)
        self.after("copy")
        self.assertEqual(self.step("serve"), "fail copy_folder")

    def test_a_copy_of_another_size_or_a_touched_original_is_refused(self):
        real = "/usr/bin/du \"$@\""
        for du, want in (("exit 1", "fail original_size"), ("echo 0", "fail original_size"),
                         (f"[[ ${{!#}} == */postgres ]] && echo 0 || {real}", "fail copy_size"),
                         (f"[[ ${{!#}} == */postgres ]] && echo 100 || {real}", "fail copy_size"),
                         (f"[[ ${{!#}} == */postgres ]] && echo 900 || {real}", "fail copy_size"), (real, "ok copy")):
            with self.subTest(du=du):
                stub(self.tools, du=du)
                self.assertEqual(self.step("copy"), want)
                self.clear()
        stub(self.tools, cp=f'/usr/bin/cp "$@"; touch {self.original}/PG_VERSION')
        self.assertEqual(self.step("copy"), "fail original_same")
        self.clear()
        stub(self.tools, cp='/usr/bin/cp "$@"; chmod u+w "${!#}base/1"; echo more >>"${!#}base/1"')
        self.assertEqual(self.step("copy"), "fail copy_whole")

    def test_what_cant_be_read_is_a_stop(self):
        real = '/usr/bin/find "$@"'
        for tool, body, want in (("find", f"{real}; exit 1", "fail original_apart"), ("du", '/usr/bin/du "$@"; exit 1', "fail original_size"),
                                 ("find", f"{real}; [[ $* != *-type* ]]", "fail original_links"), ("find", f"{real}; [[ $* != *%T@* ]]", "fail listed"),
                                 ("cp", '/usr/bin/cp "$@"; exit 1', "fail copied")):
            with self.subTest(want=want):
                stub(self.tools, **{tool: body})
                self.assertEqual(self.step("copy"), want)
                (self.tools / tool).unlink()
                self.clear()

    def test_the_room_each_step_leaves(self):
        # 1 GiB copied, 1 for its compaction, 25 for Lodestar's library, and 25 always free.
        for free, want in (("51G", "fail room"), ("", "fail room"), ("52G", "ok copy")):
            stub(self.tools, df=f"printf 'Avail\\n{free}\\n'")
            self.assertEqual(self.step("copy"), want, free)
        self.after("bitmagnet", "queries")
        stub(self.tools, docker="echo c", df="printf 'Avail\\n49G\\n'")
        self.assertEqual(self.step("lodestar"), "fail room")

    def test_a_size_that_couldnt_be_read_is_no_size_of_0(self):
        self.after("bitmagnet")
        for answer, want in (("", "fail room_size"), ("error", "fail room_size"), ("476", "fail room"), ("475", "ok compact")):
            stub(self.tools, docker=f"echo {answer}")
            (self.work / "private/before").write_text("475\n")
            self.assertEqual(self.step("compact"), want, answer)

    def test_other_counts_than_expected_are_a_stop(self):
        rows = "torrents 12 1\\nfiles 34 2\\npieces 12 3\\n"
        for expect, want in (("12 34", "ok serve"), ("12 35", "fail counts"), ("", "fail counts")):
            self.clear()
            self.after("copy")
            (self.work / "postgres").mkdir()
            self.config(self.original)
            with open(self.work / "config", "a") as f:
                f.write(f"EXPECT='{expect}'\n")
            stub(self.tools, docker=f"""case "$*" in *hashtextextended*) printf '{rows}';; *-f\\ -*) grep -q bitmagnet_server && echo "bitmagnet_server is ready" || echo "bitmagnet_reader is ready";; esac""")
            self.assertEqual(self.step("serve"), want)

    def test_postgresql_does_nothing_by_itself_from_its_first_start(self):
        """Autovacuum moves the snapshot, and Lodestar's import refuses a source that changes."""
        self.after("copy")
        (self.work / "postgres").mkdir()
        stub(self.tools, docker=f'echo "$*" >>{self.d}/calls')
        self.step("serve")
        made = [l for l in (self.d / "calls").read_text().splitlines() if l.startswith("create --name cmp-postgres ")]
        self.assertEqual([l.split(" postgres:16-alpine ")[1] for l in made], ["-c listen_addresses= -c autovacuum=off"])

    def test_a_container_that_starts_between_two_turns_is_noticed(self):
        self.after("sizes")
        stub(self.tools, sync=f"touch {self.d}/turned", docker=f'''case "$*" in "ps --format"*) [[ ! -e {self.d}/turned ]] || echo other;; *State.Pid*) echo $$;; esac''',
             python3='exit 0', cut="echo /")
        with mock.patch.dict(os.environ, CMP_DROP="/dev/null"):
            said = self.lines("turns")
        self.assertRegex(said, r"\Aok turn1 .*\nfail others_run\n\Z")

    def test_bitmagnets_pages_are_marked_after_the_compaction(self):
        self.after("bitmagnet")
        stub(self.tools, docker=f'[[ "$*" != *VACUUM* ]] || echo "${{@: -1}}" >>{self.d}/vacuums; echo 1')
        (self.work / "private/before").write_text("1\n")
        self.assertEqual(self.step("compact"), "ok compact")
        self.assertEqual((self.d / "vacuums").read_text(), "VACUUM (FULL)\nVACUUM (ANALYZE)\n")

    def test_changed_tables_stop_the_compaction(self):
        self.after("bitmagnet")
        stub(self.tools, docker="echo 1")
        (self.work / "private/before").write_text("2\n")
        self.assertEqual(self.step("compact"), "fail unchanged")

    def test_one_step_at_a_time(self):
        with open(self.work / "lock", "w") as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            self.assertEqual(self.step("copy"), "fail already_running")
        self.assertEqual(self.step("copy"), "ok copy")

    def test_names_in_use_or_a_silent_docker_stop_it(self):
        for docker in ('[[ $1 != ps ]] || echo cmp-postgres', '[[ $1 != volume ]] || echo cmp-socket', "exit 1", "[[ $1 != ps ]] || exit 1"):
            stub(self.tools, docker=docker)
            self.assertEqual(self.step("copy"), "fail names_free", docker)
        stub(self.tools, docker="[[ $1 != ps ]] || echo other-cmp-postgres")
        self.assertEqual(self.step("copy"), "ok copy")

    def test_no_turn_is_repeated_alone(self):
        self.after("sizes")
        (self.work / "results/turn1-lodestar.json").touch()
        self.assertEqual(self.step("turns"), "fail turns_fresh")

    def zipped(self, *more, top="data/", leave_out=()):
        """The original as a zip, with `more` (name or ZipInfo, bytes) in it."""
        path = self.d / "input.zip"
        with warnings.catch_warnings(), zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
            warnings.simplefilter("ignore")  # a name twice is one of the cases
            for p in sorted(self.original.rglob("*")):
                if p.is_file() and str(p.relative_to(self.original)) not in leave_out:
                    z.write(p, top + str(p.relative_to(self.original)))
            z.writestr(top + "global/pg_control", b"c")
            for name, text in more:
                z.writestr(name, text)
        self.config(path)
        return path

    def test_a_zip_is_unpacked_and_stays_as_it_was(self):
        for top in ("", "data/", "some/where/postgres-data/"):
            with self.subTest(top=top):
                path = self.zipped(("readme.txt", b"beside it"), (top + "postmaster.pid", b"1"), (top + "base/5/PG_VERSION", b"16"), top=top)
                before = (path.read_bytes(), path.stat().st_mtime_ns)
                self.assertEqual(self.step("copy"), "ok copy")
                self.assertEqual((path.read_bytes(), path.stat().st_mtime_ns), before)
                copy = self.work / "postgres"
                self.assertEqual((copy / "base/1").read_text(), "x" * 300_000)
                self.assertFalse((copy / "postmaster.pid").exists())
                self.assertTrue((copy / "pg_notify").is_dir() and (copy / "pg_wal/archive_status").is_dir())
                if top:
                    self.assertFalse((copy / "readme.txt").exists())
                path.touch()
                self.assertEqual(self.step("clean-all"), "fail original_same")
                self.clear()

    def test_a_zip_that_isnt_one_data_folder_is_refused(self):
        link = zipfile.ZipInfo("data/pg_wal")
        link.create_system, link.external_attr = 3, 0o120777 << 16
        cases = {"a link": [(link, b"/elsewhere")], "a way out": [("../out", b"x")], "from the root": [("/etc/x", b"x")],
                 "a backslash": [("data\\x", b"x")], "a name twice": [("data/base/1", b"x")], "a name spelled twice": [("data/./base//1", b"x")],
                 "two folders": [("b/PG_VERSION", b"16"), ("b/global/pg_control", b"x")]}
        for why, more in cases.items():
            with self.subTest(why):
                self.zipped(*more)
                self.assertEqual(self.step("copy"), "fail original_size")
                self.assertFalse((self.work / "postgres").exists())
        self.zipped(leave_out=("PG_VERSION",))
        self.assertEqual(self.step("copy"), "fail original_size")
        self.zipped(("data/PG_VERSION", b"15"), leave_out=("PG_VERSION",))
        self.assertEqual(self.step("copy"), "fail original_size")

    def test_a_broken_zip_is_noticed(self):
        path = self.zipped(("data/base/2", b"y"))
        with zipfile.ZipFile(path) as z:
            at = z.getinfo("data/base/2").header_offset
        text = bytearray(path.read_bytes())
        text[text.index(b"data/base/2", at) + len("data/base/2")] ^= 0x10
        path.write_bytes(text)
        self.assertEqual(self.step("copy"), "fail unpacked")

    def test_whether_the_server_was_shut_down_is_told(self):
        for state, want in (("shut down", "1"), ("in production", "0")):
            stub(self.tools, docker="exit 0")
            (self.tools / "docker").write_text((self.tools / "docker").read_text().replace("shut down", state))
            said = self.lines("copy")
            self.assertIn(f"count shut_down_cleanly {want}\n", said)
            self.assertTrue(said.endswith("ok copy\n" if want == "1" else "fail shut_down\n"), said)
            self.assertEqual(self.step("clean-all"), "ok clean-all")  # all that a second try needs
            with open(self.work / "config", "a") as f:
                f.write("UNCLEAN_OK=1\n")
            self.assertEqual(self.step("copy"), "ok copy")
            self.config(self.original)
            self.clear()

    def test_nothing_runs_beside_a_measurement(self):
        self.after("queries", "sizes")
        for step, passes in (("lodestar", "fail folder_empty"), ("turns", "fail cache_dropped")):
            for names, beside, want in (("bitmagnet-restore", "", "fail others_run"), ("cmp-postgres", "", passes),
                                        ("vpn", "", "fail others_run"), ("vpn", "vpn", passes), ("vp", "vpn", "fail others_run")):
                with self.subTest(step=step, names=names, beside=beside):
                    self.config(self.original)
                    with open(self.work / "config", "a") as f:
                        f.write(f"BESIDE='{beside}'\n")
                    (self.work / "lodestar").mkdir(exist_ok=True)
                    (self.work / "lodestar/x").touch()
                    stub(self.tools, docker=f'case "$*" in "ps --format"*) echo {names};; "image inspect"*) echo c;; *State.Running*) echo false;; esac')
                    with mock.patch.dict(os.environ, CMP_DROP="/nowhere/drop"):
                        self.assertEqual(self.step(step), want)

    def test_the_last_step_looks_at_the_original_again(self):
        self.assertEqual(self.step("copy"), "ok copy")
        self.after("turns")
        for change, want in ((lambda: (self.original / "base/new").touch(), "fail original_same"), (lambda: None, "ok known")):
            change()
            (self.work / "private/candidates.tsv").touch()
            self.assertEqual(self.step("known"), want)
            subprocess.run(["cp", "-p", self.work / "original.now", self.work / "original.list"], check=True)

    def test_the_clean_up_keeps_the_results_and_removes_nothing_too_early(self):
        self.assertEqual(self.step("copy"), "ok copy")
        (self.work / "results/disk.txt").write_text("count\n")
        (self.work / "copy.log").touch()
        stub(self.tools, docker="exit 1")
        self.assertEqual(self.step("clean-all"), "fail docker")
        self.assertTrue((self.work / "postgres/base/1").exists())
        stub(self.tools, docker='[[ "$*" != "ps -a"* ]] || echo cmp-import')
        # A name that stays is told, once everything else is gone.
        os.utime(self.original / "base/1", (1, 1))
        self.assertEqual(self.step("clean-all"), "fail original_same")
        self.assertTrue((self.work / "postgres/base/1").exists())
        subprocess.run(["cp", "-p", self.work / "original.now", self.work / "original.list"], check=True)
        self.assertEqual(self.step("clean-all"), "fail cleaned")
        stub(self.tools, docker="exit 0")
        self.assertEqual(self.step("clean-all"), "ok clean-all")
        self.assertEqual({p.name for p in self.work.iterdir()}, {"config", "copy.log", "errors.log", "lock", "results"})
        self.assertEqual((self.work / "results/disk.txt").read_text(), "count\n")
        self.assertTrue((self.original / "base/1").exists())


class Sheet(unittest.TestCase):
    """The commands the sheet has pasted into testerbox's console, with a stand-in for systemd."""

    def test_the_pause_survives_a_second_paste_and_an_old_stop(self):
        block = next(b for b in re.findall(r"```sh\n(.*?)```", SHEET.read_text(encoding="utf-8"), re.S) if "hold.sh" in b and "cat >" in b)
        with tempfile.TemporaryDirectory() as d:
            work, tools = Path(d, "work"), Path(d, "bin")
            work.mkdir()
            (work / "stopped").write_text("an old stop\n")
            # The two update timers are listed until something stops them.
            stub(tools, sleep="exit 0", docker="exit 0", systemd_run=f'echo "run $*" >>{d}/calls', systemctl=f"""echo "$*" >>{d}/calls
[[ $1 != stop || $* != *apt-daily.timer* ]] || touch {d}/paused
[[ $1 != list-timers || -e {d}/paused ]] || printf 'x x apt-daily.timer y\\nx x apt-daily-upgrade.timer y\\n'
exit 0""")
            env = {"PATH": f"{tools}:/usr/bin:/bin", "C": str(work), "SRC": f"{d}/src"}
            for _ in range(2):
                subprocess.run(["bash", "-c", block], env=env, check=True, capture_output=True, timeout=60)
            self.assertEqual((work / "timers").read_text().split(), ["apt-daily-upgrade.timer", "apt-daily.timer"])
            self.assertFalse((work / "stopped").exists())
            self.assertEqual([p.read_text() for p in work.glob("stopped-*")], ["an old stop\n"])
            subprocess.run(["sh", str(work / "back.sh")], env=env, check=True, timeout=60)
            calls = Path(d, "calls").read_text().splitlines()
            self.assertEqual(calls[-1], "start apt-daily-upgrade.timer apt-daily.timer")
            guard = [l for l in calls if "--unit=cmp-disk" in l]
            self.assertEqual(len(guard), 2)
            for line in guard:
                self.assertRegex(line, r"--on-active=30s --on-unit-active=30s --timer-property=AccuracySec=1s ")

    def test_every_part_gets_its_24_hours_and_starts_only_once_testerbox_is_on_hold(self):
        text = SHEET.read_text(encoding="utf-8")
        self.assertEqual(set(re.findall(r'^sh "\$C/hold\.sh" (\d+)', text, re.M)), {"24"})
        steps = re.findall(r'^(.*)sh "\$C/step\.sh" (\S+)', text, re.M)
        self.assertEqual([name for _, name in steps], ["copy", "queries", "lodestar", "clean-lodestar", "lodestar", "clean-all"])
        for before, name in steps:
            self.assertEqual(before, "" if name.startswith("clean") else 'sh "$C/hold.sh" 24 && ', name)

    def test_what_else_runs_is_looked_at_only_after_the_pause(self):
        step = SHEET.read_text(encoding="utf-8").split("\n## Step 1:")[1].split("\n## ")[0]
        places = [step.index(t) for t in ('\nsh "$C/hold.sh" 24', "\ndocker stop -t 120 bitmagnet-restore ", "\ndocker ps --format '{{.Names}}' ", "| docker build ")]
        self.assertEqual(places, sorted(places))


class BenchLoop(unittest.TestCase):
    """The pause of the comparison's sheet and of the 24-hour run's, run as written. Only the loop's folder is another one."""

    SHEETS = ((SHEET, "C", "hold.sh"), (SHEET.with_name("crawl.md"), "R", "pause.sh"))

    def each(self):
        for sheet, name, pause in self.SHEETS:
            with self.subTest(sheet=sheet.name), tempfile.TemporaryDirectory() as d:
                self.d, self.work, self.loop, self.pause = Path(d), Path(d, "work"), Path(d, "loop"), pause
                self.work.mkdir()
                self.block = next(b for b in re.findall(r"```sh\n(.*?)```", sheet.read_text(encoding="utf-8"), re.S) if pause in b and "cat >" in b)
                self.assertIn("/etc/lodestar-bench/paused", self.block)
                self.block = self.block.replace("/etc/lodestar-bench", str(self.loop))
                self.env = {"PATH": f"{d}/bin:/usr/bin:/bin", name: str(self.work), "SRC": f"{d}/src",
                            **dict.fromkeys(("ENTRY", "IMAGE", "COMMIT", "TOOLS", "NOTICE", "S", "QUALIFIED"), "x")}
                stub(Path(d, "bin"), sleep="exit 0", systemd_run="exit 0", systemctl="exit 0", jq="echo balanced",
                     install='[[ $1 != -d ]] || exit 0\nexec /usr/bin/install "$@"')
                self.docker("")
                yield

    def docker(self, runners, top="Runner.Listener run"):
        """`runners`: what `docker ps` lists for the bench image."""
        stub(self.d / "bin", docker=f"""case "$1" in ps) [[ "$*" != *ancestor=lodestar-bench-runner* ]] || printf '{runners}';; top) {f"echo '{top}'" if top else "exit 1"};;
stop) echo "$2" >>{self.d}/stopped; [[ ! -e {self.loop} || -e {self.loop}/paused ]] || echo early >>{self.d}/stopped;; esac""")

    def stopped(self):
        return (self.d / "stopped").read_text().split() if (self.d / "stopped").exists() else []

    def paste(self):
        done = subprocess.run(["bash", "-c", self.block], env=self.env, capture_output=True, text=True, timeout=60)
        self.assertEqual(done.stderr, "")
        return done.stdout.splitlines()

    def script(self, name, *args):
        return subprocess.run(["sh", str(self.work / name), *args], env=self.env, capture_output=True, text=True, timeout=60)

    def test_it_makes_the_pause_and_takes_its_own_away(self):
        for _ in self.each():
            self.loop.mkdir()
            self.assertIn("on hold", self.paste())
            self.assertEqual((self.loop / "paused").stat().st_mode & 0o777, 0o600)
            self.assertEqual(self.script(self.pause, "24").returncode, 0)  # a later step sets it again
            self.assertTrue((self.loop / "paused").exists())
            self.assertEqual(self.script("back.sh").returncode, 0)
            self.assertFalse((self.loop / "paused").exists())
            (self.loop / "paused").touch()  # someone else's, later
            self.script("back.sh")
            self.assertTrue((self.loop / "paused").exists())

    def test_a_pause_that_was_there_stays(self):
        for _ in self.each():
            self.loop.mkdir()
            (self.loop / "paused").write_text("theirs")
            self.assertIn("on hold", self.paste())
            self.script("back.sh")
            self.assertEqual((self.loop / "paused").read_text(), "theirs")

    def test_without_the_loop_nothing_is_made(self):
        for _ in self.each():
            self.assertIn("on hold", self.paste())
            self.script("back.sh")
            self.assertFalse(self.loop.exists())
            self.assertFalse((self.work / "loop-paused").exists())

    def test_a_runner_without_a_job_is_stopped_once_the_loop_is_paused(self):
        for _ in self.each():
            self.loop.mkdir()
            self.docker("one\\ntwo\\n")
            self.assertIn("on hold", self.paste())
            self.assertEqual(self.stopped(), ["one", "two"])

    def test_a_runner_with_a_job_or_one_that_cant_be_read_is_left_alone(self):
        for top, said in (("Runner.Listener run\nRunner.Worker spawnclient", ["a bench job runs"]), (None, [])):
            for _ in self.each():
                self.loop.mkdir()
                self.docker("one\\n", top)
                lines = self.paste()
                self.assertNotIn("on hold", lines)
                self.assertEqual([l for l in lines if "bench" in l and "paused" not in l], said)
                self.assertNotEqual(self.script(self.pause, "24").returncode, 0)  # so no step starts after `&&`
                self.assertEqual(self.stopped(), [])
                self.script("back.sh")
                self.assertFalse((self.loop / "paused").exists())


if __name__ == "__main__":
    unittest.main()
