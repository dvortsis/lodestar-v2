# X-cr-balanced-rate decisions

**Balanced asks up to 250 questions a second instead of 200, has 128 lookup slots instead of 80, and sampling steps back while the lookups are busy** (runner, 2026-12-27, under `docs/owner-decisions.md` §2.26, flagged to the owner; it changes numbers the owner set).

## Why
- **G-cr-qual-2 missed its mean:** 82.03 a minute against 100, over 24 hours with Balanced and the 1.0 switches. Every hour asked exactly 200.0 questions a second, 77.3 of 80 slots were busy, and 1.07 of 1.12 million finds in 6 hours left the queue unasked. The limit was Balanced itself, not discovery, CPU (0.2 cores) or fetching (106 of 400 at once).
- **A third of the questions looked for more finds** (64 to 70 a second), of which there were already far too many.

## What changes
| | Before | Now |
|---|---:|---:|
| Questions a second | 200 | 250 |
| Lookup slots, with `dht.preset_slots` | 80 | 128 |
| Sampling's share of the rate, with `dht.preset_slots`, while at least 9 in 10 slots run | 50 % | 15 % |

- **When lookups leave room, sampling has its 50 % again** on the next tick. A node with nothing to look up always samples at 50 %. Going back and forth around the threshold never gives it less than 15 %.
- **With `dht.preset_slots` off only the rate changes,** and what follows from it. The 32 slots are full at any intensity, so they can't tell a busy node from an idle one.
- **The rule holds at Low and Aggressive too.** In the simulator it gives Low 3 % more stored torrents with 6 % fewer questions, and Aggressive 1 % more with 8 % fewer.
- **What follows from the rate:** replies 400 → 500 a second (12.5 → 15.6 for each address block); passive harvest 200 → 250; new hashes from samples 50 → 62.5 (burst 3,000 → 3,750); checks of queriers 10 → 12.5; scrape lookups 1 → 1.25. The cap of 1,024 open questions stays: 128 slots × 3 × 2 families are exactly three quarters of it.
- **What follows from the slots:** imported torrents hold 16 instead of 10 (an eighth), up to 32 instead of 20. So "about three weeks for each million" is now about two. The slots' state is at most 4.75 MiB, by CR-1c's bound.
- **Workers** use the same presets, so Balanced is 250 for each. Nothing else changes there: a worker's budget lowers the preset, never a number.
- **The tools' copies** (`analyze_cr.py`, `collect.py`) have the new numbers. Older runs keep the verdict of the tools they ran with; judging one again needs those.

## The screen
CR-SIM, the 1.0 switches, 8 seeds, means (`balanced_rate_screen`). `live-lookup`, 30 minutes, where lookups can't keep up:

| | Rate, slots, rule | Sent a second | Sampling | Stored a minute | Against V1 | Stored for 1,000 questions | Known nodes spilled |
|---|---|---:|---:|---:|---:|---:|---:|
| V0, before | 200, 80, no | 197 | 99 | 46.6 | −38 % | 3.9 | 74,517 |
| V1 | 300, 128, no | 299 | 143 | 75.0 | | 4.2 | 130,564 |
| **V2, chosen** | 250, 128, yes | 196 | 38 | 74.1 | −1.1 % | 6.3 | 18,345 |
| V3 | 225, 112, yes | 172 | 34 | 64.9 | −13.4 % | 6.3 | 14,237 |
| V4 | 200, 128, yes | 188 | 30 | 73.7 | −1.7 % | 6.5 | 10,399 |
| V5 | 225, 128, yes | 192 | 34 | 73.5 | −2.0 % | 6.4 | 14,492 |

- **Stored against V1 elsewhere:** `steady-overload` V2 +0.5 %, V3 −12.1 %, V4 +0.9 %, V5 +0.6 %. `healthy`, where lookups keep up: V2 −2.0 %, V3 −11.4 %, V4 −20.7 %, V5 −11.2 %.
- **What the rule costs, V1 against V2:** nothing measurable in yield (0.185, 0.183), lookups ended on values (2.3 %, 2.5 %) or wait to storage in a backlog (p50 30.5 s, 30.4 s). Finds fall by a sixth and stay about nine times what is looked up.
- **The choice:** the fewest questions that keep at least 110 a minute by the run's own figures and lose no more than 5 % of V1's stored torrents in the simulator.
- **With G-cr-qual-2's figures** (23.9 questions and 0.26 stored a lookup, 15.5 s in a slot, 8 a second for scrapes): V1 about 125 a minute, **V2 about 125** with about 237 questions a second, V5 119, V3 109, V4 106.
- **That assumes 0.26 stored a lookup also holds at 128 slots.** CR-1c saw the yield fall by 13 % from 32 slots to 80. At 0.23, V2 gives about 110. So the run may land between 105 and 125 a minute.
- **The simulator flatters the rule somewhat:** its V0 samples 99 a second, the real run 64 to 70. Its other figures are close: 77.3 slots in both, 23.3 questions a lookup against 23.9. Only another 24 h run decides.

## Home routers
- **An estimate, not a measurement:** a router often keeps an entry for each address asked for 30 seconds or more, whatever our own timeout. At about 237 a second that's about 7,100 entries, against 6,000 before and 9,000 for V1.
- **It reaches existing installs at Balanced with the update,** because the rate isn't behind a switch. The guide says so where it advises `low`.
- **V4 is the fallback if 250 proves too much:** the old 200 with the new slots and the rule, about 106 a minute by the run's figures.
- **For the 1.0 release notes:** "At the Balanced intensity, Lodestar now asks up to 250 questions a second instead of 200. If your home network gets slow, set Intensity to Low."
