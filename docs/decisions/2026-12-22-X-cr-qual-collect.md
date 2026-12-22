# X-cr-qual-collect decisions

Three weak spots in the round-mode collector could each cost a 24 h run its verdict without saying anything about the crawler. A fresh audit found them while X-cr-qual-sheet was built. The runner ruled on all three on 2026-12-22, and flags the third to the owner under `docs/owner-decisions.md` §2.19.

- **A failed read is tried again.** At each check, a failed read of the machine's own address, of the settings or of Insights is tried up to 3 times, 5 s apart. No new try starts more than 30 s after the reading began, so the next reading stays on time. The row records how many tries it took. When all fail, the check has failed, as before. Only round-mode runs do this.
- **The machine's own address is recorded at each check,** as a salted hash beside the exit's (`uplink`, and inside each entry of `egress_retries`). The address itself stays in memory.
- **A change of the machine's own address no longer voids the window,** because the crawl goes through the VPN. The report counts the changes between one look at the exit and the next (`uplink_changes`). Two conditions hold:
  - the exit seen inside the tunnel stays the same;
  - every exit is compared with the machine's address read at that same check, never with an old one. An exit equal to it is a leak, always (`exit_never_the_uplink`).
- **An exit counts as checked only with the machine's address read beside it.** If either read fails at an hour, both are read again: at the next scrape, or in place at the last hour.
- **An exit that was read is never set aside.** Without the machine's address beside it, it still has to be the one exit of the run, and it's compared with every address the machine is known to have had, the launch's included.
- **Older evidence is judged as it was.** The rule applies only to a declared round-mode run whose collector recorded the address beside every exit. Without that record, a change still voids the window. `test_the_same_change_without_the_record_still_voids_an_older_run` takes the record out of a run and shows it, and round 1's golden verdict is unchanged.
- **The qualification's verdict and watch follow the same rule** (`docs/soak/tools/cr_qual/`).
