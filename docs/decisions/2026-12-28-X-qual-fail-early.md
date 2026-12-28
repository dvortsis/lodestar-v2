# X-qual-fail-early decisions

**A crawl run on testerbox ends as soon as its closed hours show that its rate can't pass** (owner, 2026-12-28: "Take a fail early mentality. Organize tests to catch any issues you can early and not waste time that can be avoided on faulty tests."). It covers the crawler qualification (`G-cr-qual-<n>`, 36 hours) and the release candidate's run (`G-v1-crawl-<n>`, 24 hours), which share the watch. The limits stay: a mean of 100 a minute, no hour under 70. Fixed before G-cr-qual-3 starts.

## The rule
At each hour mark of the 24-hour window, the watch looks at the hours closed so far, and ends the run when:
- **an hour is under 70:** that line is already missed, and no hour is excused; or
- **the mean can't be reached any more:** at least 6 hours are closed, and the hours left would have to average more than 1.25 times the best hour so far. At the close of hour 24 nothing is left to expect, so a mean under 100 is enough, and the 12 hours for memory don't run.

**It decides nothing** from an hour that isn't closed, from the warm-up, from hours 24 to 36, or while any of the analyzer's checks on the hours so far fails: a gap, a failed or late reading, a restart, or a switch that hasn't shown its effect yet. The run then goes on, and the next hour is looked at with all those before it. A look that fails, or that finds nothing it can use, decides nothing either. While a reading fails or the VPN is silent, the rate waits until that is settled.

- **One copy of the figures.** `verdict.py` runs the analyzer on a copy of the evidence whose window ends at the hour mark. So an hour has the same figure during the run as in the final verdict, and the hour rule can't end a run that would pass. A test compares them hour by hour.
- **The analyzer itself is unchanged.** It takes another window length only from a rehearsal, so the copy says it is one, and the report is set right afterwards.
- **The look is a process of its own,** at the lowest priority, so the watch keeps looking at the tunnel every 2 seconds.

## When it would have ended G-cr-qual-2
Its mean was 82.03 and its lowest hour 71.64, so only the rule on the mean applies. Its hourly figures aren't in the repository, so the exact hour depends on its best one. With all other hours equal:

| Best hour, a minute | Ends after hour |
|---:|---:|
| 82 to 84 | 6 |
| 86 | 8 |
| 88 | 9 |
| 90 | 11 |
| 92 | 12 |
| 95 | 13 |

That saves 11 to 18 of its 24 hours, and 23 to 30 of 36. `watch.py hours <its report folder> 24` prints the real ones on testerbox, without changing anything.

## How rare a wrong stop is
- **The hour rule: never.** It's the final verdict's own line.
- **The mean's rule: only if the hours left average more than 1.25 times the best hour before them.** That follows from the arithmetic, and a test checks it on 6,000 made-up runs that pass.
- **Measured** on up to 200,000 made-up runs for each shape, all with a mean of 100 to 115 and no hour under 70:

| Shape | Ended wrongly | Of |
|---|---:|---:|
| Steady, with 5 % or 15 % of noise | 0 | 356,861 |
| Rising from 0.7 to full speed within 6 hours | 0 | 169,511 |
| The same, within 7 to 12 hours | 229 | 179,684 |
| The same, within 13 to 23 hours | 336 | 191,734 |
| Wandering by 5 % an hour | 1,436 | 198,920 |
| Wandering by 10 % an hour | 3,659 | 150,191 |
| One sudden step up, by up to 43 %, at any hour | 10,380 | 200,000 |
| CR-0's own 24 hours, begun at any of them | 0 | 200,000 |

- **The known limit:** six hours at exactly 70 and then 18 at 110 end at 100.0, and are ended at hour 6. A crawl that gets more than a quarter faster after its sixth hour, and stays so, is what this gives up.
- **Why 1.25 and the sixth hour:** in CR-0, the one 24-hour crawl whose hours are in the repository, the hours swung from 9 to 16 a minute. The 18 after the sixth averaged 0.91 of the best of the first six.

## The verdict
- **The end is the ordinary one:** Lodestar stops cleanly, the guard comes off, the second leak test runs, then the verdict. The order of judgement in `2026-12-22-X-cr-qual-sheet.md` is unchanged, so a run that's invalid for another reason is still NO VERDICT, and a failure of Lodestar's own still comes first.
- **It's a FAIL,** and its first line says so: "FAIL, stopped early after hour 6 of 24 because the 24 h mean can't reach 100 a minute any more", or "… because an hour was under 70 a minute".
- **Only the line it was ended for is missed.** The others say "not measured", with the mean so far beside them. After all 24 hours the rate and the latency are judged in full, and only memory is open.
- **`next` follows from the same table.** For Balanced a line wasn't measured, so the runner decides: a part of the window can't say whether the mean would have ended between 85 and 100. For Aggressive the owner chooses, and a candidate needs a fix and a new candidate, as before.
- **The watch's word is never enough.** `verdict.py` works the rule out again from the evidence. If that doesn't show the same reason, it's NO VERDICT. An early stop can't become a PASS.
- **`watch.json` has one more field, `hours`,** for such a stop only: how many closed hours it rests on.

## Rates while the run goes on
`qual.log` gets one line for each closed hour: its rate and the mean so far. This replaces, for these two runs, the rule that no rate is shown while a window is open (`2026-11-02-CR-SPEC.md`, "Host-activity" and "No rates shown while a window is open"). That rule kept people from deciding by what they had seen. Here the rule that decides is fixed beforehand and applied by the tool, and the sheets say that nobody decides anything from the lines by hand. The collector's own status still shows none. **What's left open:** a note about work on the machine can void a run, and whoever writes one could now have seen the rates. The notes carry their time, so it shows.

## The dry run
`qual.sh --check` now ends with `watch.py early`. It takes the rehearsal's own last reading, repeats it as hours at made-up rates, and checks the look, the rule and the verdict's first line: a run at 82 ends at hour 6, one with an hour at 66 ends there, and one that starts slowly and then runs at 110 isn't ended. So a reading that the tools can't take shows there, not six hours into the run. It took 5 seconds on simulated readings.
