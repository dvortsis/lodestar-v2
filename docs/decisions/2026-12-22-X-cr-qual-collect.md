# X-cr-qual-collect decisions

Three weak spots in the round-mode collector could each cost a 24 h run its verdict without saying anything about the crawler. A fresh audit found them while X-cr-qual-sheet was built. The runner ruled on all three on 2026-12-22, and flags the third to the owner under `docs/owner-decisions.md` §2.19.

- **A failed read is tried again.** At each check, a failed read of the machine's own address, of the settings or of Insights is tried up to 3 times, 5 s apart. No new try starts more than 30 s after the reading began. A slow last try can make the next reading some seconds late, far inside the 180 s gap limit. The row records how many tries it took. When all fail, the check has failed, as before. Only round-mode runs do this.
- **The machine's own address is recorded at each check,** as a salted hash beside the exit's (`uplink`, and inside each entry of `egress_retries`). The address itself stays in memory.
- **A change of the machine's own address no longer voids the window,** because the crawl goes through the VPN. The report counts the changes between one look at the exit and the next (`uplink_changes`). Two conditions hold:
  - the exit seen inside the tunnel stays the same;
  - no exit is ever an address the machine is known to have had: the launch's, or one read at any check (`exit_never_the_uplink`). A match is the security finding. The runner first ruled that only the address read at the same check counts, and withdrew it: a VPN exit equal to an old home address practically can't happen, and with two connections that rule could hide a leak.
- **An exit counts as checked only with the machine's address read beside it.** If either read fails at an hour, both are read again: at the next scrape, or in place at the last hour. There, at least one more try is always made, however late the last reading was.
- **An exit that was read is never set aside.** Without the machine's address beside it, it still has to be the one exit of the run and none of the machine's addresses. An address that was read is never set aside either, also in a row that has no exit read beside it.
- **The qualification needs the `uplink` field at every look.** Without it, `verdict.py` says NO VERDICT (`exit_not_checked`). A read that failed is a recorded failure, not a missing field.
- **Older evidence is judged as it was.** The rule applies only to a declared round-mode run whose collector recorded the address beside every exit. Without that record, or with only part of it, a change still voids the window, and an exit equal to an address that was recorded is still the finding. `test_the_same_change_without_the_record_still_voids_an_older_run` takes the record out of a run and shows it, and round 1's golden verdict is unchanged.
- **CR-SPEC rule 6.5** points here.
- **The qualification's verdict and watch follow the same rules** (`docs/soak/tools/cr_qual/`).
