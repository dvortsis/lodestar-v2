# Runner records r52 decisions

The runner's calls, flagged to the owner under `docs/owner-decisions.md` §2.19. None reverses or loosens an owner decision, weakens a security decision or changes an owner-set number.

## The night hours end (owner, §2.109)
- **Recorded as `docs/owner-decisions.md` §2.109,** with a marker on §2.89. The owner cancelled the 06:00Z–15:00Z window for CPU load tests on 2026-12-13.
- **Runner's reading: §2.89's uplink point stands.** The X-test-vm Aggressive screen still never runs during a measured window on the box, because the test VM shares the owner's internet connection. That rule never depended on the hour.

## Round 1: day 2's repeat
- **The fix held on the host.** With r51's `leak-test.sh` in place, a retest of each arm passed on 2026-12-13 between 06:45Z and 06:56Z: `vpn_interface_held_down` ok, a clean live `dns_blocked_ifdown` attempt, and egress 0.
- **The repeat's steps went to the owner's Root session** as `r1-a1`, day 2, repeat 1, the one repeat §2.107 item 66 allows. They close out day 2's invalid run first and keep it; nothing is stitched.

## The gate counts the owner's repeat
- **Runner's reading of item 66:** the owner's repeat of day 2 comes on top of §6.3's budget of two repeated days. Day 1's two repeats used that budget on 2026-12-09, so any other reading would leave the owner's words with no effect.
- **`analyze_cr.py` adds `OWNER_EXTRA_REPEATS`,** set to one repeat of `r1-a1`'s day 2 in round 1. Without it, day 1's two repeats plus day 2's one would read `retry_budget_exhausted`, although the owner allowed that repeat.
  - The allowance counts only while repeats of that attempt's day 2 make it up. So day 1 repeated three times, day 2 repeated twice on top of day 1's two, or a day 2 repeated in another attempt, still exhausts the budget. Every other round keeps CR-SPEC's two.
  - The frozen spec (`2026-11-27-X-cr-round1-gate.md`, CR-SPEC-round1) still says two. This file records round 1's exception.
  - The verdict reports the allowance used as `owner_extra_repeats`. The golden verdict gains only that key.
  - **Tests** (`test_gate_round.py`): the owner's repeat as the round's third passes; a third repeat of day 1, a fourth repeat in the L3 layout, and an allowance for another round or another attempt all exhaust the budget. With the allowance removed, the first test fails; counted for any attempt's day 2, or for any round, the second does.
- **The run sheet's retry-budget row** names the extra repeat.
- **The host needs the new `analyze_cr.py`** before §8's gate-round. The runner sends the owner's Root session a file swap with hash checks before then.

## A correction to r51's `NET_ADMIN` reason
- r51 said the bracket container's `NET_ADMIN` can't change where a packet goes because the query travels over `lo`. That's true, but it isn't the reason.
  - **The reason:** `NET_ADMIN` lets a process change interfaces, routes and firewall rules. The container's script does only its own take-down, and `dig` sets no socket option that needs a capability. So no packet it sends skips gluetun's firewall or routing.
  - The capture and the counter still judge every send in the phase.
- **The same wording is in a comment in `leak-test.sh`.** It's left as it is until round 1 ends, so the host's copy keeps the hash the Root session checked. The next records PR after the round corrects it.
