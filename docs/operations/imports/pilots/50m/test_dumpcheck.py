"""dumpcheck.py: the checks on a small zip built here, each stop rule, and
the extract. Run from this folder: python3 -m unittest test_dumpcheck"""
import json
import os
import shutil
import tempfile
import unittest
import zipfile

import dumpcheck

GOOD = (b"\\restrict abc\n"
        b"SET client_encoding = 'SQL_ASCII';\n"
        b"INSERT INTO public.torrents (info_hash, name) VALUES\n"
        b"\t('\\\\x01', 'a'),\n"
        b"\t('\\\\x02', 'b') ON CONFLICT DO NOTHING;\n"
        b"INSERT INTO public.torrent_files (info_hash, path) VALUES\n"
        b"\t('\\\\x01', 'p') ON CONFLICT DO NOTHING;\n"
        b"INSERT INTO public.torrent_sources (key) VALUES ('dht') ON CONFLICT DO NOTHING;\n"
        b"\\unrestrict abc\n")


class Dump(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d)
        self.mig = os.path.join(self.d, "migrations")
        os.mkdir(self.mig)
        open(os.path.join(self.mig, "00019_queue_fix_duplicate_key.sql"), "w").close()

    def zip(self, body, name="backup.sql"):
        p = os.path.join(self.d, "backup.zip")
        with zipfile.ZipFile(p, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr(name, body)
        return p

    def test_a_good_data_only_dump_with_migrations(self):
        out = dumpcheck.check(self.zip(GOOD), self.mig)
        self.assertEqual(out["format"], "plain SQL")
        self.assertEqual(out["client_encoding"], "SQL_ASCII")
        self.assertTrue(out["data_only"])
        self.assertTrue(out["on_conflict_do_nothing"])  # found on a row line
        self.assertEqual(out["inserts"], {"torrents": 1, "torrent_files": 1, "torrent_sources": 1})
        self.assertEqual(out["commands"], {"restrict": 1, "unrestrict": 1})
        self.assertEqual(out["stops"], [])
        self.assertNotIn(b"'a'".decode(), json.dumps(out))  # no row content

    def test_each_stop(self):
        cases = [
            (b"PGDMP" + GOOD, "not plain SQL"),
            (GOOD.replace(b"SQL_ASCII", b"UTF8"), "client_encoding"),
            (GOOD + b"INSERT INTO public.mystery (x) VALUES (1);\n", "outside Bitmagnet"),
            (GOOD + b"INSERT INTO other.t (x) VALUES (1);\n", "can't name"),
            (GOOD + b"\\! rm -rf x\n", "psql command"),
        ]
        for body, want in cases:
            stops = dumpcheck.check(self.zip(body), self.mig)["stops"]
            self.assertTrue(any(want in s for s in stops), (want, stops))

    def test_no_on_conflict_is_an_action_not_a_stop(self):
        out = dumpcheck.check(self.zip(GOOD.replace(b" ON CONFLICT DO NOTHING", b"")), self.mig)
        self.assertEqual(out["stops"], [])
        self.assertEqual(out["actions"], ["delete_migration_rows"])
        self.assertEqual(dumpcheck.check(self.zip(GOOD), self.mig)["actions"], [])

    def test_data_only_without_migrations_ends_after_the_head(self):
        filler = b"INSERT INTO public.torrents (x) VALUES\n" + (b"\t('" + b"r" * 994 + b"'),\n") * 70_000
        out = dumpcheck.check(self.zip(GOOD + filler + b"\\! later\n"), None)
        self.assertTrue(out["ended_early"])
        self.assertNotIn("other", out["commands"])  # the tail was never read
        self.assertTrue(any("migrations" in s for s in out["stops"]))
        full = dumpcheck.check(self.zip(GOOD + filler + b"\\! later\n"), self.mig)
        self.assertFalse(full["ended_early"])
        self.assertIn("other", full["commands"])

    def test_a_compression_it_cant_read_is_a_clean_stop(self):
        p = self.zip(GOOD)
        with open(p, "r+b") as f:  # set the method (Deflate64 = 9) in both headers
            data = bytearray(f.read())
            for sig, off in ((b"PK\x03\x04", 8), (b"PK\x01\x02", 10)):
                i = data.index(sig)
                data[i + off:i + off + 2] = (9).to_bytes(2, "little")
            f.seek(0)
            f.write(data)
        with self.assertRaisesRegex(SystemExit, "zip method 9"):
            dumpcheck.check(p, self.mig)

    def test_data_only_without_the_migrations_is_a_stop(self):
        stops = dumpcheck.check(self.zip(GOOD), os.path.join(self.d, "none"))["stops"]
        self.assertTrue(any("migrations" in s for s in stops))
        self.assertTrue(any("migrations" in s for s in dumpcheck.check(self.zip(GOOD), None)["stops"]))

    def test_a_dump_with_its_schema_needs_no_migrations(self):
        out = dumpcheck.check(self.zip(b"CREATE TABLE public.torrents (x int);\n" + GOOD), None)
        self.assertFalse(out["data_only"])
        self.assertEqual(out["stops"], [])

    def test_a_zip_without_the_member_is_a_stop(self):
        with self.assertRaisesRegex(SystemExit, "no backup.sql"):
            dumpcheck.check(self.zip(GOOD, "other.sql"), self.mig)

    def test_extract_writes_a_new_readable_copy(self):
        z = self.zip(GOOD)
        dest = os.path.join(self.d, "backup.sql")
        self.assertTrue(dumpcheck.extract(z, dest)["size_matches"])
        with open(dest, "rb") as f:
            self.assertEqual(f.read(), GOOD)
        self.assertEqual(os.stat(dest).st_mode & 0o777, 0o644)
        with self.assertRaises(FileExistsError):
            dumpcheck.extract(z, dest)
        link = os.path.join(self.d, "link")
        os.symlink(os.path.join(self.d, "elsewhere"), link)
        with self.assertRaises(OSError):
            dumpcheck.extract(z, link)
        self.assertFalse(os.path.exists(os.path.join(self.d, "elsewhere")))


if __name__ == "__main__":
    unittest.main()
