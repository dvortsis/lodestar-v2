"""The operator's channel helper, run inside its Managed Agents sandbox (OP-4).

    thread.py read --pr N --runner ID --bot ID     trusted comments, as JSON
    thread.py post --pr N --file F                  one report or /fleet command

`read` reads the channel PR's comments newest page first (the list runs oldest
first) and keeps only what the reader helper (infra/fleet/reader.py, mounted
beside this file) trusts: unedited, from the runner, the operator App's bot or
the control plane. A comment by the operator's bot counts only in a shape the
bot may post (channel_shape); any other is dropped. A control-plane comment
counts only as a `fleet-result v1` whose run this checks against the Actions
API (verified_runs, X-sec-S5-08-09): fleet.yml's, on main, in this
repository, for one of its events, started by an identity that may send
fleet commands, with its act or refuse job run, and the comment posted while
its own job ran, within each job's count. Any other post by the control plane's
account no longer reaches the operator. The check needs the helper's token to
read Actions: a refused or failed lookup exits non-zero, like any helper
failure. Past MAX_PAGES pages, past MAX_RUNS runs to check, or when a run has
more results than its jobs post (its results are dropped), it prints what it
read, newest included, then exits non-zero (X-operator-hardening).
`post` refuses
anything but an `operator-report v1` or a one-line `/fleet` command; the PR
number is the agent's to pass (the system prompt names the channel PR, and the
tripwire catches a comment anywhere else). GITHUB_TOKEN is the vault's placeholder; the platform
substitutes it at egress, header only.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import urllib.request
from datetime import datetime, timedelta
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / "fleet")]  # beside it in the sandbox, or the repo layout

import reader  # noqa: E402
from reader import channel_shape  # noqa: E402,F401 - one rule for what the bot may post; the tripwire uses it here

REPO = "dvortsis/lodestar-v2"
REPORT = "operator-report v1\n"
MAX_BODY = 16000
MAX_PAGES = 30
CAPPED = 3  # read's exit code past MAX_PAGES: a helper failure, which the prompt escalates
# The control plane's run (X-sec-S5-08-09). FLEET_EVENTS is fleet.yml's `on:`
# (test_thread pins it). fleet.py's reap and dispatch-down results take the
# same check: a run fleet.yml starts for another event, or that another
# identity starts, confirms nothing until this file names it. RESULT_JOBS are
# the jobs whose run a result needs (fleet.yml's `refuse` and `act`; the jobs
# after `act` need it). REPORT_JOBS are the jobs that post results, and the
# most each posts in one run: act a lock-release failure and its result,
# deliver-pia a line per target, one for its firewall rule and an unexpected
# error. RUN_GRACE allows for the gap between a comment's stamp and its job's
# or run's end; MAX_RUNS bounds the API calls one read makes.
FLEET_WORKFLOW = ".github/workflows/fleet.yml"
FLEET_EVENTS = ("issue_comment",)
RESULT_JOBS = ("act", "refuse")
REPORT_JOBS = {"refuse": 1, "act": 2, "pia-fence": 1, "deliver-pia": 4, "pia-release": 1}
FLEET_BRANCH = "main"
RUN_GRACE = timedelta(minutes=2)
MAX_RUNS = 50


def _call(method: str, path: str, body=None):  # pragma: no cover - network
    req = urllib.request.Request("https://api.github.com" + path, method=method,
                                 data=json.dumps(body).encode() if body is not None else None, headers={
                                     "Authorization": f"Bearer {os.environ.get('GITHUB_TOKEN', '')}",
                                     "Accept": "application/vnd.github+json", "User-Agent": "lodestar-operator",
                                     "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return json.loads(r.read() or b"null")
    except Exception:
        raise SystemExit(f"thread: GitHub {method} failed") from None


def _page(call, pr: int, page: int) -> list:
    items = call("GET", f"/repos/{REPO}/issues/{pr}/comments?per_page=100&page={page}")
    items = [] if items is None else items
    if not isinstance(items, list):
        raise SystemExit("thread: a page of comments wasn't a list")
    return items


def read(pr: int, runner: str, bot: str, call=_call) -> tuple[list[dict], str | None]:
    """The trusted comments, oldest first, and why the read was cut short, if
    it was: "pages" past MAX_PAGES, or verified_runs' reason. The newest pages
    are read first: the issue's comment count names the
    last page, the read goes forward from there while pages are full (comments
    that arrived since), then back towards the first."""
    allowed = reader.allowed_ids({"RUNNER_USER_ID": runner, "OPERATOR_BOT_USER_ID": bot})
    issue = call("GET", f"/repos/{REPO}/issues/{pr}")
    count = issue.get("comments") if isinstance(issue, dict) else None
    if isinstance(count, bool) or not isinstance(count, int) or count < 0:
        raise SystemExit("thread: the channel's comment count isn't readable")
    start = max(1, -(-count // 100))
    page, got, full = start, {}, False
    while len(got) < MAX_PAGES:
        got[page] = _page(call, pr, page)
        full = len(got[page]) == 100
        if not full:
            if page > start and not got[page]:
                del got[page]  # an empty page past the count was only a check: it holds nothing to count
            break
        page += 1
    page = min(got) - 1
    while page >= 1 and len(got) < MAX_PAGES:
        got[page] = _page(call, pr, page)
        page -= 1
    kept, cut = keep([c for n in sorted(got) for c in got[n]], allowed, bot, call)
    return kept, ("pages" if full or min(got) > 1 else cut)


def keep(items: list, allowed: frozenset[str], bot: str, call=_call) -> tuple[list[dict], str | None]:
    """reader.trusted (which drops any bot comment of no shape the bot may
    post, and any control-plane comment not in the result shape), less a
    repeat (a comment deleted between page reads shifts the pages) and less a
    control-plane result verified_runs doesn't confirm; and why the check was
    cut short, if it was (verified_runs)."""
    seen, out = set(), []
    for c in reader.trusted(items, allowed, bot):
        if c["id"] in seen:
            continue
        seen.add(c["id"])
        out.append(c)
    actors = frozenset({str(bot)}) if str(bot).isascii() and str(bot).isdigit() else frozenset()
    runs, cut = verified_runs([c for c in out if "run_id" in c], actors, call)
    return [c for c in out if "run_id" not in c or c["id"] in runs], cut


def _stamp(value):
    """A REST timestamp (`2026-11-11T12:01:00Z`) as an aware datetime, or None."""
    if not isinstance(value, str) or not value.endswith("Z"):
        return None
    try:
        return datetime.fromisoformat(value[:-1] + "+00:00")
    except ValueError:
        return None


def run_confirms(run, jobs: list, run_id: str, created: str, job_name: str, actors: frozenset[str]) -> bool:
    """Whether the Actions API's answers for run `run_id` (the run, and its
    jobs) confirm a comment stamped `created` as a result of its job
    `job_name`: fleet.yml's run, on main, in this repository, for one of
    fleet.yml's events, not skipped, started by one of `actors`, with a
    RESULT_JOBS job that ran before the comment; the comment posted after the
    run (this attempt) started and, once it has completed, before it ended;
    and inside the window of its own job, a REPORT_JOBS job that ran."""
    if not isinstance(run, dict) or str(run.get("id")) != run_id:
        return False
    repo = run.get("repository")
    if not isinstance(repo, dict) or repo.get("full_name") != REPO:
        return False
    if (run.get("path"), run.get("head_branch")) != (FLEET_WORKFLOW, FLEET_BRANCH):
        return False
    if run.get("event") not in FLEET_EVENTS or run.get("conclusion") == "skipped":
        return False
    actor = run.get("triggering_actor")
    if not isinstance(actor, dict) or str(actor.get("id")) not in actors:
        return False
    at, started = _stamp(created), _stamp(run.get("run_started_at"))
    if at is None or started is None or at < started:
        return False
    if run.get("status") == "completed":
        ended = _stamp(run.get("updated_at"))
        if ended is None or at > ended + RUN_GRACE:
            return False
    if not any(_job_ran(j, run_id, at, RESULT_JOBS) for j in jobs):
        return False
    return job_name in REPORT_JOBS and any(
        _job_ran(j, run_id, at, (job_name,), until=True) for j in jobs)


def _job_ran(job, run_id: str, at, names, until: bool = False) -> bool:
    """A job of run `run_id`, named in `names`, that ran (running, or
    completed and not skipped) and started at or before `at`; with `until`,
    also one that, once completed, ended no more than RUN_GRACE before `at`."""
    if not isinstance(job, dict) or job.get("name") not in names or str(job.get("run_id")) != run_id:
        return False
    if job.get("status") not in ("in_progress", "completed") or job.get("conclusion") == "skipped":
        return False
    began = _stamp(job.get("started_at"))
    if began is None or began > at:
        return False
    if until and job.get("status") == "completed":
        ended = _stamp(job.get("completed_at"))
        return ended is not None and at <= ended + RUN_GRACE
    return True


def verified_runs(comments: list[dict], actors: frozenset[str], call=_call) -> tuple[set, str | None]:
    """The IDs of the control-plane results their run confirms, and why the
    check was cut short: "runs" past MAX_RUNS runs (the newest results' runs
    are asked for, each once), "excess" when a confirmed run has more results
    from one job than REPORT_JOBS allows (all that run's results are dropped).
    A failed or refused lookup is a helper failure (SystemExit)."""
    wanted = []
    for c in reversed(comments):
        if c["run_id"] not in wanted:
            wanted.append(c["run_id"])
    cut = "runs" if len(wanted) > MAX_RUNS else None
    answers = {}
    for run_id in wanted[:MAX_RUNS]:
        run = call("GET", f"/repos/{REPO}/actions/runs/{run_id}")
        jobs = call("GET", f"/repos/{REPO}/actions/runs/{run_id}/jobs?per_page=100")
        listed = jobs.get("jobs") if isinstance(jobs, dict) else None
        if not isinstance(listed, list):
            raise SystemExit("thread: a run's jobs weren't a list")
        answers[run_id] = (run, listed)
    confirmed: dict[str, list[dict]] = {}
    for c in comments:
        run_id = c["run_id"]
        if run_id in answers and run_confirms(*answers[run_id], run_id, c["created_at"], c["job"], actors):
            confirmed.setdefault(run_id, []).append(c)
    ok = set()
    for run_id, results in confirmed.items():
        counts: dict[str, int] = {}
        for c in results:
            counts[c["job"]] = counts.get(c["job"], 0) + 1
        if any(n > REPORT_JOBS[job] for job, n in counts.items()):
            cut = cut or "excess"
            continue
        ok.update(c["id"] for c in results)
    return ok, cut


def check_post(body: str) -> str:
    body = body.strip()
    if len(body) > MAX_BODY:
        raise SystemExit("thread: too long")
    if channel_shape(body):  # the same rule the reader and the tripwire apply to the bot's comments
        return body
    raise SystemExit("thread: only an operator-report v1 or a one-line /fleet command may be posted")


def main(argv=None, call=_call) -> int:
    p = argparse.ArgumentParser(prog="thread.py")
    sub = p.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("read")
    r.add_argument("--pr", type=int, required=True)
    r.add_argument("--runner", required=True)
    r.add_argument("--bot", required=True)
    w = sub.add_parser("post")
    w.add_argument("--pr", type=int, required=True)
    w.add_argument("--file", required=True)
    a = p.parse_args(argv)
    if a.cmd == "read":
        comments, capped = read(a.pr, a.runner, a.bot, call)
        json.dump(comments, sys.stdout, indent=1)
        sys.stdout.write("\n")
        if capped:
            print({"pages": f"thread: the channel has more than {MAX_PAGES * 100} comments; only the newest were read",
                   "runs": f"thread: more than {MAX_RUNS} fleet runs to check; only the newest were checked",
                   "excess": "thread: a fleet run has more results than its jobs post; its results were dropped",
                   }[capped], file=sys.stderr)
            return CAPPED
    else:
        body = check_post(Path(a.file).read_text(encoding="utf-8"))
        call("POST", f"/repos/{REPO}/issues/{a.pr}/comments", {"body": body})
        print("thread: posted")
    return 0


if __name__ == "__main__":
    sys.exit(main())
