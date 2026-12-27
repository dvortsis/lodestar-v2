"""smoke_query.py: what counts as an answer to architecture §17's query."""
import sys
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "cr_qual"))
import smoke_query as s  # noqa: E402


class Api:
    def __init__(self, stats=None, answer=None):
        self.stats = stats or {"index_lag_s": 0, "stored_torrents": 9, "searchable_torrents": 9}
        self.answer, self.asked = answer, []

    def get(self, path):
        self.asked.append(path)
        if path == "/stats":
            return self.stats
        if isinstance(self.answer, Exception):
            raise self.answer
        return self.answer


def hit(files):
    return {"name": "never shown", "matched_files": files}


class Smoke(unittest.TestCase):
    def run_it(self, api, page=True, deadline=10):
        said = []
        with mock.patch.object(s, "page_served", lambda url: page), mock.patch.object(s.time, "sleep", lambda _: None):
            code = s.check(api, "u", deadline, said.append)
        self.assertNotIn("never shown", "\n".join(said))
        return code, "\n".join(said).splitlines()

    def test_hits_that_all_name_their_files_pass(self):
        api = Api(answer={"total": 2, "hits": [hit([0]), hit([3, 4])]})
        self.assertEqual(self.run_it(api), (0, ["ok library_ready", "count torrents 9", "ok page_served", "ok query_answered",
                                                "count hits 2", "ok files_named"]))
        self.assertIn("q=file%3A%28ext%3Amkv+size%3A%3E2GB%29+res%3A2160p+seeders%3A%3E%3D1", api.asked[-1])

    def test_a_hit_without_its_files_fails(self):
        for files in ([], None):
            self.assertEqual(self.run_it(Api(answer={"total": 2, "hits": [hit([0]), hit(files)]}))[0], 1)

    def test_no_hit_proves_nothing(self):
        code, said = self.run_it(Api(answer={"total": 0, "hits": []}))
        self.assertEqual((code, said[-1]), (4, "count hits 0"))

    def test_what_isnt_an_answer_fails(self):
        for answer in (ValueError("api status"), OSError(), {}, {"total": 1, "hits": None}, {"total": 1, "hits": [1]}):
            self.assertEqual(self.run_it(Api(answer=answer))[1][-1], "fail query_answered")
        self.assertEqual(self.run_it(Api(answer={}), page=False)[1][-1], "fail page_served")

    def test_a_library_that_isnt_searchable_in_time_fails(self):
        for stats in ({"index_lag_s": 0, "stored_torrents": 9, "searchable_torrents": 8}, {"index_lag_s": 0},
                      {"index_lag_s": 0, "stored_torrents": 0, "searchable_torrents": 0},
                      {"index_lag_s": 5, "stored_torrents": 9, "searchable_torrents": 9}):
            self.assertEqual(self.run_it(Api(stats=stats), deadline=-1), (1, ["fail library_ready"]))

    def test_the_page_must_be_a_page(self):
        for status, kind, want in ((200, "text/html; charset=utf-8", True), (200, "application/json", False), (503, "text/html", False)):
            with mock.patch.object(s.collect, "api_request", lambda *a: (status, {"content-type": kind}, b"")):
                self.assertEqual(s.page_served("u"), want)
        with mock.patch.object(s.collect, "api_request", mock.Mock(side_effect=OSError())):
            self.assertFalse(s.page_served("u"))


if __name__ == "__main__":
    unittest.main()
