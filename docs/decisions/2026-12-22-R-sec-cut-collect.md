# R-sec-cut decisions: when a release soak's clock opens

`docs/soak/tools/linux/collect.py` times a release soak's 24 h window. It opened that window when the DHT sampling suppression had been seen above zero and then read zero, which was the six-hour restart wait of the CR-0 build.

- **A build without that wait never opened the window.** Since CR-0w a start with a safe restart check suppresses sampling for about a second. A scrape a minute reads zero every time, so the clock would have waited for ever.
- **The window now opens when three things hold together:** suppression reads zero, the restart check has reported a reason other than `off`, and the crawler has sent at least one BEP 51 sample.
- **The rule's name says whether a wait was seen first:** `suppression_ended` if suppression was seen above zero, `no_wait` if not. A build that has the six-hour wait still waits it out.
- **A crawler that is stuck, or never samples, never opens the window.** Neither does one whose restart check stays `off`. The run then ends with no baseline, so it can't pass.
- **A build too old to export the restart check or the sample count** opens only after a wait it was seen to finish, as before.
- **The run's evidence says which rule applied.** `result.json` has `opened_by`, or `waiting_for` (`suppression`, `restart_check` or `first_sample`) when it never opened. `events.log` names the rule at the moment it opens.
- **G-v1-soak-linux uses the same path,** so it gets the same rule. The lab runs' own opening rule (`open_eligible`) is unchanged.
