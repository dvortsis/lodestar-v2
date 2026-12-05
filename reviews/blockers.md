# Blocker review: find, root-cause and fix what slows development (owner request, 2026-12-05)

The owner asked to "add a process to review and assess any blockers or issues to development,
root cause, identify, and implement solutions" (2026-12-05T20:0xZ, in the runner session).

The throughput review (`reviews/throughput.md`) measures speed and keeps the plan on the critical
path. This review is its companion. It hunts down each thing that stops or slows the work, finds
why it happened, and removes the cause, so it doesn't come back.

## When
- **Every 6 h**, from the scheduled task "Lodestar blocker review", into the runner session. It
  runs at :33 past 03, 09, 15 and 21 UTC, about three hours off the throughput review.
- **At once**, on any wake, when the runner sees a P1 signal (below): main red, a check that can't
  start, a merge conflict on a PR it owns, or a slot stuck on a refusal. It doesn't wait for the
  schedule.
- **Daily**, on the first run after 18:00Z: look back over the register for patterns (part 4).

## 1. Find: the sweep (`tools/blockers.py 8 state.json reviews/blockers-register.md`)
The tool prints one line per signal. Signals already in the register as `known`, `fixing` or
`parked` print as KNOWN, so each run spends its time on new ones.

| Level | Signal | Meaning |
|---|---|---|
| P1 | `main-red` | The latest run of a workflow on main failed |
| P1 | `systemic-ci` (startup_failure) | A workflow can't start on three or more branches |
| P1 | `conflict` | An open PR has a merge conflict |
| P2 | `systemic-ci` | The same workflow fails on three or more branches: not one PR's bug |
| P2 | `flake` | Two or more re-run attempts of a workflow in the window |
| P2 | `ci-queue` | CI queue delay p90 over 10 min |
| P2 | `stale-pr` | An open PR idle over 24 h |
| P2 | `idle-slot`, `long-slot` | Fewer slots active than `phase_total`; a slot on one task over 12 h |
| P3 | `slow-pr`, `stale-state` | A PR open over 24 h; slots not updated in 6 h |

The tool can't see some blockers, so each run also checks these by hand:
- **Sessions:** slot sessions whose last turn failed, that are waiting on the runner, or that
  reported a refusal (a denied tool, network or permission) in their messages.
- **Reviews:** the same class of finding in two or more PRs this week (briefs or standards too
  vague).
- **Plan:** ready slices that can't launch, and why. Examples: held detail not on file, owns that
  overlap, an external condition, an owner answer.
- **Environment:** disk, network denials, missing tools, rate limits.

## 2. Assess and root-cause
For each new signal:
1. **Confirm it with primary data.** Read the run log, the PR or the session's events; don't trust
   a summary. Classify it: product bug, test or flake, CI or infra, environment, process (brief,
   rule, handoff), plan (dependency or ordering), or external (GitHub, the owner, a host).
2. **Find the root cause.** Ask "why" until the answer is something the project controls, or is
   plainly external. "Flake" and "GitHub was slow" aren't root causes. Name the mechanism and the
   evidence, and what made it possible (no test, no check, an unclear rule).
3. **Gauge impact.** Say what it blocks: which slices, which gate, how many hours or PRs. Check
   whether it's on the critical path (`tools/critical_path.py`).

## 3. Identify and implement the fix
1. **Pick the smallest fix that removes the cause, not the symptom.** For a recurring problem, also
   add the guard that catches it next time: a test, a check in `truth.py` or this sweep, a line in
   a brief template or `runner/standards.md`.
2. **Route it by who can act:**
   - **The runner, now:** state, briefs, tools, rulings, re-sequencing, a records PR.
   - **A slice:** add an X-* slice and put it first in the queue if it blocks others. A fix for
     someone else's flake goes once, following CLAUDE.md "Multi-session work".
   - **The session that owns the PR:** by message, with numbered steps.
   - **The owner:** only for what only they can do (a GitHub setting, a decision reserved to them,
     a host). One message, with the cause, the exact step, a recommendation, and what's covered
     meanwhile.
3. **Stopgap.** If the real fix waits on someone, put a stopgap in place that keeps the quality bar
   (never skip a test or lower a review). Write down when it comes off.
4. **Verify.** A fix is done when the signal is gone on the next sweep, or the next run of the
   failing thing passes. Mark it `fixed` in the register with the evidence.
5. **Never:** lower a gate, skip or quarantine a test, loosen an owner decision or a security rule,
   or work around a permission. Those go to the owner with a recommendation.

## 4. Learn (daily)
- Group the week's register entries by class and cause. Two entries with the same cause means the
  guard didn't work: fix the guard.
- Take the top one or two causes by hours lost, fix them for good, and say so in the throughput
  summary.
- Close `fixed` entries older than 7 days. Move them to the log line.

## 5. Record
- **Register: `reviews/blockers-register.md`.** One row per blocker: id (`B-<n>`), signal key,
  found (UTC), class, impact, root cause, fix and route, and status (`new`, `fixing`, `known`,
  `parked`, `fixed`).
  - Runner-state is public. Held security detail is named by id, severity and surface only
    (`docs/security/v1/README.md` §5). No hosts, addresses, run, job or comment ids, or owner chat
    text.
  - `parked` means deliberately left: a PR the runner was told to leave alone, or a fix the owner
    decided to defer. It needs a reason.
- **Log: one line per run in `reviews/blockers.log`:** counts of new, fixing and fixed, and the
  biggest blocker.
- **Records:** process changes and new X-* slices go in the runner's next records PR (decisions
  file and dashboard). Anything the owner must do goes in `runner/dashboard.yaml` `owner_queue`.
- **Owner message:** only for something they must do, or a P1 that lasts past one review (owner:
  "No need to update me about lodestar unless you need something").
