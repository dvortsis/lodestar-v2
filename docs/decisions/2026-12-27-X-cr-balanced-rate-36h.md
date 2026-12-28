# X-cr-balanced-rate decisions: 36 hours for the memory line

**A crawler qualification run (G-cr-qual) goes on for 12 hours after its 24-hour window, and its memory line is judged on hours 12 to 36** (runner, 2026-12-27, under `docs/owner-decisions.md` §2.26). The limit stays: the upper 95 % bound is at most 2.0 MiB/h. This was decided before the next run, and after G-cr-qual-2's result was known.

## Why more hours, and not another limit
- **Twelve hours can't tell 1.55 from 2.0.** G-cr-qual-2's slope over hours 12 to 24 was 1.55 MiB/h, with an upper bound of 2.0005. Twice the span narrows the interval a lot; a higher limit would only hide what it can't see.
- **Memory follows what's stored, and levels off.** It grew about 0.30 MiB for each 1,000 stored torrents (0.19 to 0.50), mostly pages the allocator keeps after index commits and merges, and it levels off near 200,000 torrents. At 125 a minute, hours 12 to 36 are about 90,000 to 270,000 torrents, so the levelling is inside the window. In hours 12 to 24 (90,000 to 180,000) it isn't.
- **What stays weak:** the interval treats neighbouring readings as independent, and memory's aren't. So it's still a little too narrow, over 24 hours as over 12.

## How it works
- **A tail, not a longer window.** The 24-hour window, its checks, the rates and the latency are the same as before. The collector goes on only when it's asked (`--tail-hours 12`), and `qual.sh` asks only for a `G-cr-qual-<n>` run.
- **Older runs and the release candidate's 24 hours are judged as before,** on hours 12 to 24. The analyzer still computes that fit for every run, unchanged.
- **Memory that can't be read over the whole of hours 12 to 36 is "not measured",** so NO VERDICT: one lost reading is fine, a gap over 180 seconds or a missing memory value isn't. The line is never judged on 24 hours instead.
- **The checks on the settings cover all 36 hours:** no pause, the same preset and switches, no import, and all 12 of the later hour marks there, on time and with the settings read. A failure is NO VERDICT, as in the first 24 hours. So is other work noted on the machine.
- **A crawl that stalls can't show that memory holds** (runner, 2026-12-28): if fewer than 70 torrents a minute, the hourly floor, are stored over hours 24 to 36 as a whole, a slope under the limit counts as "not measured", so NO VERDICT, and the verdict says why. A slope whose bound is over 2.0 stays a miss, so FAIL: the rule may only make a pass milder. The slope and its bound are shown either way. One slow hour is only shown. The rate's own judgment stays on the first 24 hours.
- **A stop in the tail is a stop.** The VPN, exit, gap and leak rules hold for the whole 36 hours. A run they stop gives NO VERDICT, with the 24 hours' figures shown and not judged. A crash of Lodestar in the tail is a FAIL.
- **The backstop** goes from 30 to 42 hours: the same 4 hours over the run's own length.

## A run of another version
**These tools never give a FAIL to a run whose slots or question rate aren't what they know for its preset,** a crash included. It's NO VERDICT, with the words "judge it with the tools of its commit". G-cr-qual-2 is such a run now: 80 slots, where these tools expect 128. The dry run refuses such an image too, before anyone is asked for a login.

## The VPN connection stays
Since `docs/owner-decisions.md` §2.133 the connection on testerbox stays up between runs. So the sheet uses the stack that holds it (`/opt/lodestar-recovery`), as the candidate's does. Step 4 is only the pause and a look at the connection, and the login steps are for a lost one. The clean-up no longer takes the VPN container and its key away, after a reboot the sheet first starts the VPN container again, because its key may still work. The import recovery run's sheet (`docs/operations/imports/pilots/recovery/README.md`) keeps the connection the same way, and one test holds all three sheets to that. The dry run accepts that the VPN container has the run's port already.

## Reported beside it, never judged
- **What was stored a minute in hours 24 to 36,** and in the slowest of them.
- **The slope over hours 12 to 24,** as before. The window changed after a miss, so whoever reads the verdict should see both.
- **The growth for each 1,000 stored torrents,** and the slope left with time alone, over the hours the line is judged on. So the next look needs no extra script. In one steady run, time and stored torrents rise together, so the second figure can be very uncertain, or missing.
