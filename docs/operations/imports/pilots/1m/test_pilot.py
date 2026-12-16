"""pilot.py's and overlap.py's pure parts: the report's scrub, the inspect
summary, the refusal label, the namespace check, the hidden-row filter,
`own()` (as root only; skipped otherwise) and the overlap file. No server,
binary or network.
Run from this folder: python3 -m unittest test_pilot"""
import json
import os
import sqlite3
import stat
import tempfile
import unittest

import overlap
import pilot

H1 = "0123456789abcdef0123456789abcdef01234567"
H2 = bytes.fromhex("89abcdef0123456789abcdef0123456789abcdef")


class Scrub(unittest.TestCase):
    def test_a_report_without_names_or_hashes_is_unchanged(self):
        r = {"import": {"read": 1000123, "ended": "paused", "findings": {"name_lossy": 4}},
             "load": {"keyword": {"p95_ms": 4.1}, "errors_500": 0},
             "machine": {"cpu": "Some CPU @ 2.10GHz", "nproc": 4}}
        clean, n = pilot.scrub(r, {"zelkanor", "zelkanor river"})
        self.assertEqual((clean, n), (r, 0))

    def test_hashes_queries_and_tokens_are_withheld(self):
        r = {"a": H1, "b": "hash:" + H1.upper(), "c": ["x", "Zelkanor River"], "d": "zelkanor",
             H1: 1, "e": {"f": "keep"}}
        clean, n = pilot.scrub(r, {"zelkanor", "zelkanor river"})
        text = json.dumps(clean)
        self.assertNotIn(H1, text.lower())
        self.assertNotIn("zelkanor", text.lower())
        self.assertEqual(n, 5)
        self.assertEqual(clean["e"], {"f": "keep"})
        self.assertEqual(clean["c"][0], "x")

    def test_a_tokens_part_of_a_longer_value_isnt_a_match(self):
        # Structural values may contain a token by chance; only an exact
        # value is a query or token the driver could have leaked.
        clean, n = pilot.scrub({"phase": "searchable"}, {"able"})
        self.assertEqual((clean, n), ({"phase": "searchable"}, 0))

    def test_secrets_of_the_query_mix_cover_tokens_and_whole_queries(self):
        qs = [("keyword", "the zelkanor"), ("file", "file:(ext:flac size:>50MB) river"),
              ("field", "size:>1GB")]
        s = pilot.secrets_of(qs)
        for want in ("the zelkanor", "zelkanor", "the", "river",
                     "file:(ext:flac size:>50MB) river"):
            self.assertIn(want, s)
        for structural in ("file", "ext", "flac", "size"):
            self.assertNotIn(structural, s)


class Inspect(unittest.TestCase):
    def test_the_summary_drops_the_digests(self):
        out = {"source": "bitmagnet", "adapter_version": 3, "dataset": "0011223344556677",
               "schema": "8899aabbccddeeff", "capabilities": {"files": True}, "rows": 12403806,
               "rows_counted": False, "bytes_per_torrent": 2048, "bytes_needed": 1,
               "bytes_free": 2, "enough_space": True, "existing_job": None}
        got = pilot.inspect_summary(out)
        self.assertNotIn("dataset", got)
        self.assertNotIn("schema", got)
        self.assertEqual(got["rows"], 12403806)
        self.assertEqual(got["source"], "bitmagnet")

    def test_the_refusal_label_is_the_last_bracketed_word(self):
        err = "lodestar import: /some/path/x.sqlite3 [copy] can't be read [source_unavailable]\n"
        self.assertEqual(pilot.refusal_label(err), "source_unavailable")
        self.assertIsNone(pilot.refusal_label("no label here"))


class Namespace(unittest.TestCase):
    def dev(self, names):
        f = tempfile.NamedTemporaryFile("w", delete=False)
        f.write("Inter-| head\n face |bytes\n")
        for n in names:
            f.write("%6s: 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n" % n)
        f.close()
        self.addCleanup(os.remove, f.name)
        return f.name

    def test_only_lo_counts_as_isolated(self):
        self.assertEqual(pilot.interfaces(self.dev(["lo"])), ["lo"])
        self.assertEqual(pilot.interfaces(self.dev(["lo", "eth0"])), ["eth0", "lo"])


class Overlap(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.out = os.path.join(self.tmp.name, "o.sqlite3")

    def test_it_holds_the_shared_hashes_and_new_ones_mode_600(self):
        shared = [bytes.fromhex(H1), H2]
        t, files = overlap.write(self.out, shared, 30)
        self.assertEqual(t, 32)
        self.assertGreaterEqual(files, 32)
        self.assertEqual(stat.S_IMODE(os.stat(self.out).st_mode), 0o600)
        c = sqlite3.connect(self.out)
        hs = {bytes(r[0]) for r in c.execute("SELECT info_hash FROM torrents")}
        self.assertTrue(set(shared) <= hs)
        self.assertEqual(len(hs), 32)
        self.assertEqual(c.execute("PRAGMA user_version").fetchone()[0], 3)
        self.assertEqual(c.execute("PRAGMA journal_mode").fetchone()[0], "delete")
        c.close()

    def test_new_hashes_are_made_up_and_stable(self):
        self.assertEqual(overlap.new_hashes(3), overlap.new_hashes(3))
        self.assertNotEqual(overlap.new_hashes(1, 1), overlap.new_hashes(1, 2))

    def test_it_refuses_an_existing_file_and_bad_hashes(self):
        open(self.out, "w").close()
        with self.assertRaises(FileExistsError):
            overlap.write(self.out, [H2], 1)
        with self.assertRaises(ValueError):
            overlap.write(self.out + "2", [b"short"], 1)


class Store(unittest.TestCase):
    def test_visible_leaves_out_rows_a_rule_hides(self):
        with tempfile.TemporaryDirectory() as d:
            db = os.path.join(d, "s.db")
            c = sqlite3.connect(db)
            c.execute("CREATE TABLE torrents (info_hash BLOB, flags INTEGER)")
            a, b, gone = bytes(20), b"\x01" * 20, b"\x02" * 20
            c.executemany("INSERT INTO torrents VALUES (?, ?)",
                          [(a, 0), (b, pilot.HIDDEN | (1 << 13))])
            c.commit()
            c.close()
            # A hidden row is left out; a hash not stored at all is kept, so
            # the removal check still counts it as missing.
            self.assertEqual(pilot.visible(db, [a.hex(), b.hex(), gone.hex()]),
                             sorted([a.hex(), gone.hex()]))

    @unittest.skipUnless(hasattr(os, "geteuid") and os.geteuid() == 0, "chown needs root")
    def test_own_gives_everything_but_the_bind_mounts(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "data", "index"))
            os.makedirs(os.path.join(d, "pgsock"))
            open(os.path.join(d, "data", "index", "f"), "w").close()
            open(os.path.join(d, "pgsock", "s"), "w").close()
            pilot.MOUNTS.add(os.path.join(d, "pgsock"))
            self.addCleanup(pilot.MOUNTS.discard, os.path.join(d, "pgsock"))
            pilot.own(d, 4242, 4243)
            for p in ("", "data", "data/index", "data/index/f"):
                st = os.lstat(os.path.join(d, p))
                self.assertEqual((st.st_uid, st.st_gid), (4242, 4243), p)
            for p in ("pgsock", "pgsock/s"):
                self.assertEqual(os.lstat(os.path.join(d, p)).st_uid, 0, p)


class Limits(unittest.TestCase):
    def test_the_driver_stops_within_six_hours(self):
        self.assertEqual(pilot.LIMITS["run"], 6 * 3600)


if __name__ == "__main__":
    unittest.main()
