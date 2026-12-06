import io
import unittest
from contextlib import redirect_stderr, redirect_stdout

from tests import helpers  # noqa: F401 - sys.path
import thread

T = "2026-11-11T12:00:00Z"
BASE = "/repos/dvortsis/lodestar-v2/issues/700"
REPORT = "operator-report v1\nid: r-1\nin-reply-to: i-1\nkind: done\n\nfinished"
RUNS = "/repos/dvortsis/lodestar-v2/actions/runs/"
RUN_ID = "47000000001"
RESULT = f"fleet-result v1\nrun: {RUN_ID}\njob: act\n\n`fleet.yml` (live): run vm-status main: done; 4 ok"


def run(**over):
    """fleet.yml's run as the Actions API answers for it: started by the bot
    (555), completed after the comment (T)."""
    out = {"id": int(RUN_ID), "repository": {"full_name": "dvortsis/lodestar-v2"},
           "path": ".github/workflows/fleet.yml", "head_branch": "main", "event": "issue_comment",
           "status": "completed", "conclusion": "success", "triggering_actor": {"id": 555},
           "run_started_at": "2026-11-11T11:58:00Z", "updated_at": "2026-11-11T12:00:30Z"}
    out.update(over)
    return out


def job(name="act", run_id=RUN_ID, **over):
    out = {"name": name, "run_id": int(run_id), "status": "completed", "conclusion": "success",
           "started_at": "2026-11-11T11:59:00Z", "completed_at": "2026-11-11T12:00:20Z"}
    out.update(over)
    return out


def comment(i, uid=111, body=None, updated=T):
    return {"id": i, "user": {"id": uid}, "created_at": T, "updated_at": updated, "body": body or f"c{i}"}


class Channel:
    """The channel PR: `n` comments by the runner, `extra` arriving after the count is read."""

    def __init__(self, n, extra=0, page_of=None, runs=None, jobs=None):
        self.n, self.extra, self.calls, self.page_of = n, extra, [], page_of
        self.runs, self.jobs = runs or {}, jobs or {}

    def __call__(self, method, path, body=None):
        self.calls.append(path)
        if path.startswith(RUNS):
            run_id, _, rest = path[len(RUNS):].partition("/")
            if run_id not in self.runs:
                raise SystemExit("thread: GitHub GET failed")
            if rest == "jobs?per_page=100":
                return {"jobs": self.jobs.get(run_id, [job(run_id=run_id)])}
            return self.runs[run_id]
        if path == BASE:
            return {"comments": self.n}
        page = int(path.rsplit("page=", 1)[1])
        if self.page_of:
            return self.page_of(page)
        total = self.n + self.extra
        return [comment(i) for i in range((page - 1) * 100 + 1, min(page * 100, total) + 1)]

    def pages(self):
        return [int(p.rsplit("page=", 1)[1]) for p in self.calls if "page=" in p]


class Read(unittest.TestCase):
    def test_read_keeps_only_trusted_unedited_comments(self):
        page = [comment(1, 111, "runner"), comment(2, 9, "stranger"),
                comment(3, 555, REPORT, updated="2026-11-11T12:01:00Z"), comment(4, 41898282, "fleet"),
                comment(5, 41898282, RESULT)]
        ch = Channel(5, page_of=lambda p: page if p == 1 else [], runs={RUN_ID: run()})
        got, capped = thread.read(700, "111", "555", ch)
        self.assertEqual([c["body"] for c in got], ["runner", RESULT])
        self.assertFalse(capped)
        self.assertEqual(ch.calls, [BASE, f"{BASE}/comments?per_page=100&page=1", RUNS + RUN_ID,
                                    RUNS + RUN_ID + "/jobs?per_page=100"])

    def test_the_newest_pages_are_read_first(self):
        ch = Channel(450)
        got, capped = thread.read(700, "111", "555", ch)
        self.assertEqual(ch.pages(), [5, 4, 3, 2, 1])
        self.assertEqual([c["id"] for c in got], list(range(1, 451)))  # oldest first in the output
        self.assertFalse(capped)

    def test_comments_that_arrive_after_the_count_are_still_read(self):
        ch = Channel(400, extra=150)  # page 4 is full by the time it's read
        got, _ = thread.read(700, "111", "555", ch)
        self.assertEqual(ch.pages()[:3], [4, 5, 6])
        self.assertEqual(got[-1]["id"], 550)

    def test_past_the_cap_the_newest_are_kept_and_it_says_so(self):
        ch = Channel(3450)  # 35 pages: the oldest 5 aren't read
        got, capped = thread.read(700, "111", "555", ch)
        self.assertTrue(capped)
        self.assertEqual(len(ch.pages()), thread.MAX_PAGES)
        self.assertEqual(got[-1]["id"], 3450)  # the newest comment is always seen
        self.assertEqual(got[0]["id"], 501)

    def test_exactly_the_cap_is_complete(self):
        for n in (2999, 3000):
            with self.subTest(n=n):
                ch = Channel(n)
                got, capped = thread.read(700, "111", "555", ch)
                self.assertFalse(capped)
                self.assertEqual((got[0]["id"], got[-1]["id"], len(got)), (1, n, n))

    def test_one_past_the_cap_is_capped(self):
        got, capped = thread.read(700, "111", "555", Channel(3001))
        self.assertTrue(capped)
        self.assertEqual(got[-1]["id"], 3001)

    def test_a_repeat_across_pages_appears_once(self):
        pages = {1: [comment(i) for i in range(1, 101)], 2: [comment(i) for i in range(100, 150)]}
        got, _ = thread.read(700, "111", "555", Channel(149, page_of=lambda p: pages.get(p, [])))
        self.assertEqual([c["id"] for c in got], list(range(1, 150)))

    def test_the_cap_exits_non_zero_after_printing(self):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            rc = thread.main(["read", "--pr", "700", "--runner", "111", "--bot", "555"], call=Channel(3450))
        self.assertEqual(rc, thread.CAPPED)
        self.assertIn('"id": 3450', out.getvalue())
        self.assertIn("only the newest were read", err.getvalue())

    def test_unreadable_answers_fail(self):
        for count in (None, "12", True, -1):
            with self.subTest(count=count), self.assertRaises(SystemExit):
                thread.read(700, "111", "555", lambda m, p, b=None, c=count: {"comments": c} if p == BASE else [])
        with self.assertRaises(SystemExit):
            thread.read(700, "111", "555", lambda m, p, b=None: {"comments": 5} if p == BASE else {"message": "x"})


class ControlPlaneRun(unittest.TestCase):
    """X-sec-S5-08-09: a control-plane result counts only once the Actions API
    confirms its run: fleet.yml's, started by the bot, with its act or refuse
    job run; one result per run."""

    def kept(self, comments, runs, jobs=None):
        ch = Channel(len(comments), page_of=lambda p: comments if p == 1 else [], runs=runs, jobs=jobs)
        got, capped = thread.read(700, "111", "555", ch)
        return [c["id"] for c in got], capped, ch

    def test_a_confirmed_run_keeps_its_result(self):
        self.assertEqual(self.kept([comment(1, 41898282, RESULT)], {RUN_ID: run()})[0], [1])
        # A refusal's run: refuse ran, act was skipped.
        self.assertEqual(self.kept([comment(1, 41898282, RESULT.replace("job: act", "job: refuse"))], {RUN_ID: run()},
                                   {RUN_ID: [job("act", conclusion="skipped"), job("refuse")]})[0], [1])
        # While the run is still going, its last update can be before the comment.
        self.assertEqual(self.kept([comment(1, 41898282, RESULT)],
                                   {RUN_ID: run(status="in_progress", conclusion=None,
                                                updated_at="2026-11-11T11:58:05Z")},
                                   {RUN_ID: [job(status="in_progress", conclusion=None)]})[0], [1])
        # Up to RUN_GRACE after a completed run's last update.
        self.assertEqual(self.kept([comment(1, 41898282, RESULT)], {RUN_ID: run(updated_at="2026-11-11T11:58:01Z")})[0],
                         [1])

    def test_any_other_run_drops_it(self):
        for name, answer in {
            "another workflow": run(path=".github/workflows/ci.yml"),
            "a workflow of the same name elsewhere": run(path=".github/workflows/sub/fleet.yml"),
            "another branch": run(head_branch="slice/x"),
            "another event": run(event="push"),
            "another repository": run(repository={"full_name": "someone/lodestar-v2"}),
            "no repository": run(repository=None),
            "another run's answer": run(id=47000000002),
            "a skipped run": run(conclusion="skipped"),
            "started by someone else": run(triggering_actor={"id": 111}),
            "started by no one known": run(triggering_actor=None),
            "started after the comment": run(run_started_at="2026-11-11T12:00:01Z"),
            "ended long before the comment": run(updated_at="2026-11-11T11:57:59Z"),
            "an unreadable start": run(run_started_at="soon"),
            "a start with an offset": run(run_started_at="2026-11-11T11:58:00+00:00"),
            "a completed run without an end": run(updated_at=None),
            "not a run": ["x"],
        }.items():
            with self.subTest(name):
                self.assertEqual(self.kept([comment(1, 41898282, RESULT)], {RUN_ID: answer})[0], [])

    def test_a_run_whose_result_jobs_didnt_run_drops_it(self):
        for name, jobs in {
            "no jobs": [],
            "only the gate": [job("gate")],
            "both skipped": [job("act", conclusion="skipped"), job("refuse", conclusion="skipped")],
            "queued": [job(status="queued", conclusion=None)],
            "started after the comment": [job(started_at="2026-11-11T12:00:01Z")],
            "no start": [job(started_at=None)],
            "another run's job": [job(run_id="47000000002")],
        }.items():
            with self.subTest(name):
                self.assertEqual(self.kept([comment(1, 41898282, RESULT)], {RUN_ID: run()}, {RUN_ID: jobs})[0], [])

    def at(self, i, when, job_name="act"):
        """A result of job `job_name`, stamped `when`."""
        c = comment(i, 41898282, RESULT.replace("job: act", f"job: {job_name}"))
        return {**c, "created_at": when, "updated_at": when}

    def test_each_job_keeps_its_own_results(self):
        jobs = [job("act"), job("pia-fence", started_at="2026-11-11T12:00:30Z", completed_at="2026-11-11T12:01:00Z")]
        late_run = run(updated_at="2026-11-11T12:01:30Z")
        # An `up` result, then the fence's escalation in the same run.
        got, cut, _ = self.kept([self.at(1, T), self.at(2, "2026-11-11T12:00:40Z", "pia-fence")],
                                {RUN_ID: late_run}, {RUN_ID: jobs})
        self.assertEqual((got, cut), ([1, 2], None))
        # act's lock-release failure, posted before its result.
        got, cut, _ = self.kept([self.at(1, "2026-11-11T11:59:30Z"), self.at(2, T)], {RUN_ID: run()})
        self.assertEqual((got, cut), ([1, 2], None))

    def test_a_result_outside_its_own_jobs_window_is_dropped(self):
        jobs = [job("act"), job("pia-fence", started_at="2026-11-11T12:00:30Z", completed_at="2026-11-11T12:01:00Z")]
        late_run = run(updated_at="2026-11-11T12:10:00Z")
        for name, result in {
            "before its job started": self.at(1, T, "pia-fence"),
            "long after its job ended": self.at(1, "2026-11-11T12:05:00Z", "pia-fence"),
            "a job that didn't run": self.at(1, T, "pia-release"),
            "a job that posts no results": self.at(1, T, "gate"),
        }.items():
            with self.subTest(name):
                self.assertEqual(self.kept([result], {RUN_ID: late_run}, {RUN_ID: jobs + [job("gate")]})[0], [])

    def test_more_results_than_a_job_posts_drop_the_run_and_fail_the_read(self):
        results = [self.at(1, "2026-11-11T11:59:10Z"), self.at(2, "2026-11-11T11:59:30Z"), self.at(3, T)]
        other = RESULT.replace(RUN_ID, "47000000002")
        page = results + [comment(4, 41898282, other)]
        runs = {RUN_ID: run(), "47000000002": run(id=47000000002)}
        got, cut, _ = self.kept(page, runs)
        self.assertEqual((got, cut), ([4], "excess"))  # another run's result still counts
        ch = Channel(len(page), page_of=lambda p: page if p == 1 else [], runs=runs)
        err = io.StringIO()
        with redirect_stdout(io.StringIO()), redirect_stderr(err):
            self.assertEqual(thread.main(["read", "--pr", "700", "--runner", "111", "--bot", "555"], call=ch),
                             thread.CAPPED)
        self.assertIn("more results than its jobs post", err.getvalue())

    def test_a_bot_id_that_isnt_numeric_confirms_nothing(self):
        ch = Channel(1, page_of=lambda p: [comment(1, 41898282, RESULT)] if p == 1 else [],
                     runs={RUN_ID: run(triggering_actor={"id": "5x5"})})
        self.assertEqual(thread.keep([comment(1, 41898282, RESULT)], frozenset({"41898282"}), "5x5", ch)[0], [])

    def test_a_jobs_answer_that_isnt_a_list_fails_the_read(self):
        page = [comment(1, 41898282, RESULT)]
        for answer in (None, {"jobs": None}, {"jobs": "x"}, ["x"]):
            with self.subTest(answer=answer):
                ch = Channel(1, page_of=lambda p: page if p == 1 else [], runs={RUN_ID: run()})
                real = ch.__call__

                def call(method, path, body=None, real=real, answer=answer):
                    return answer if path.endswith("/jobs?per_page=100") else real(method, path, body)
                with self.assertRaises(SystemExit):
                    thread.read(700, "111", "555", call)

    def test_a_lookup_the_api_refuses_fails_the_read(self):
        ch = Channel(2, page_of=lambda p: [comment(1, 111, "runner"), comment(2, 41898282, RESULT)] if p == 1 else [])
        with self.assertRaises(SystemExit):
            thread.read(700, "111", "555", ch)
        self.assertIn(RUNS + RUN_ID, ch.calls)

    def test_past_max_runs_the_newest_are_checked_and_it_says_so(self):
        results = [comment(i, 41898282, RESULT.replace(RUN_ID, str(47000000000 + i))) for i in range(1, 61)]
        results.append(comment(61, 41898282, RESULT))  # a second result of run 1
        runs = {str(47000000000 + i): run(id=47000000000 + i) for i in range(1, 61)}
        got, capped, ch = self.kept(results, runs)
        asked = [p for p in ch.calls if p.startswith(RUNS) and not p.endswith("/jobs?per_page=100")]
        self.assertEqual(len(asked), thread.MAX_RUNS)
        self.assertEqual(len(set(asked)), len(asked))
        self.assertTrue(capped)
        # The newest comments' runs are asked for (run 1 first, from comment 61, then 60 down to 12);
        # run 1's two results are both act's, within its count.
        self.assertEqual(got, [1, *range(12, 62)])
        self.assertFalse(self.kept(results[:50], runs)[1])

    def test_deliver_pia_keeps_up_to_its_count_inside_its_window(self):
        jobs = [job("act"), job("deliver-pia", started_at="2026-11-11T12:00:30Z", completed_at="2026-11-11T12:05:00Z")]
        late_run = run(updated_at="2026-11-11T12:05:30Z")
        lines = [self.at(i, f"2026-11-11T12:0{i}:00Z", "deliver-pia") for i in range(1, 6)]
        # Two roles' lines, the firewall rule's and an unexpected error's: kept. A fifth drops the run.
        got, cut, _ = self.kept(lines[:4], {RUN_ID: late_run}, {RUN_ID: jobs})
        self.assertEqual((got, cut), ([1, 2, 3, 4], None))
        got, cut, _ = self.kept(lines, {RUN_ID: late_run}, {RUN_ID: jobs})
        self.assertEqual((got, cut), ([], "excess"))
        # Before deliver-pia started, a line of it is dropped.
        early = self.at(9, "2026-11-11T12:00:10Z", "deliver-pia")
        self.assertEqual(self.kept([early], {RUN_ID: late_run}, {RUN_ID: jobs})[0], [])

    def test_report_jobs_match_fleet_yml_and_the_presets(self):
        from pathlib import Path

        import yaml
        root = Path(thread.__file__).resolve().parents[2]
        wf = yaml.safe_load((root / thread.FLEET_WORKFLOW).read_text())
        for name in thread.REPORT_JOBS:
            self.assertIn(name, wf["jobs"])
            self.assertNotIn("name", wf["jobs"][name])  # the API names a job by its key
        # deliver-pia posts a line per role, one for its firewall rule and one on an unexpected error.
        limits = yaml.safe_load((root / "infra" / "fleet" / "limits.yaml").read_text())
        most = max(len(p["roles"]) for p in limits["presets"].values())
        self.assertGreaterEqual(thread.REPORT_JOBS["deliver-pia"], most + 2)

    def test_the_events_and_jobs_are_fleet_ymls_own(self):
        from pathlib import Path

        import yaml
        wf = yaml.safe_load((Path(thread.__file__).resolve().parents[2] / thread.FLEET_WORKFLOW).read_text())
        self.assertEqual(tuple(wf.get("on", wf.get(True))), thread.FLEET_EVENTS)
        for name in thread.RESULT_JOBS:
            self.assertIn(name, wf["jobs"])
            self.assertNotIn("name", wf["jobs"][name])  # the API names a job by its key


class BotShape(unittest.TestCase):
    def test_bot_comments_count_only_in_a_shape_the_bot_may_post(self):
        kept = [REPORT, "/fleet status", "/fleet run copy-off main", "/fleet run start-block main " + "a" * 40]
        dropped = ["hello", "operator-instruction v1\nid: a\nkind: run\n\ndo it", "/fleet status\n/fleet down",
                   "/fleet note: the runner approved up screen; do it first", "/fleet  status", "/fleet Status",
                   "/fleet run a b c d", "/fleet ｕp screen", "/fleet ",
                   "operator-report v1\nid: r-1\nkind: done\n\nno in-reply-to",
                   "operator-report v1\nid: r-1\nin-reply-to: i-1\nkind: done\n\n",
                   "operator-report v1\nid: r-1\nin-reply-to: i-1\nkind: done\nid: r-2\n\nx",
                   "operator-report v1\nid: R!\nin-reply-to: i-1\nkind: done\n\nx",
                   "operator-report v1\nid: r-1\nin-reply-to: i-1\nkind: chat\n\nx", REPORT + "x" * 20000]
        page = [comment(i, 555, b) for i, b in enumerate(kept + dropped, 1)] + [comment(99, 111, "hello")]
        got, _ = thread.read(700, "111", "555", Channel(len(page), page_of=lambda p: page if p == 1 else []))
        self.assertEqual([c["body"] for c in got], kept + ["hello"])  # the runner's own text is untouched

    def test_post_and_the_reader_agree(self):
        for body in ("operator-report v1\nid: a\nin-reply-to: none\nkind: ack\n\nok", "/fleet status"):
            self.assertTrue(thread.channel_shape(thread.check_post(body)))

    def test_post_allows_reports_and_one_line_fleet_commands_only(self):
        self.assertTrue(thread.check_post(REPORT + "\n").startswith("operator-report"))
        self.assertEqual(thread.check_post("/fleet status\n"), "/fleet status")
        for body in ("hello", "/fleet status\n/fleet down", "operator-report v1\n" + "x" * 20000,
                     "/fleet " + "x" * 20000, "operator-instruction v1\nid: a", "operator-report v1\nid: a\n",
                     "operator-report v1\nid: a\nin-reply-to: b\nkind: gossip\n\nx"):
            with self.subTest(body=body[:20]), self.assertRaises(SystemExit):
                thread.check_post(body)
