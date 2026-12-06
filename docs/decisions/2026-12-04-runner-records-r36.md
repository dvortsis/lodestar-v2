# runner-records-r36 decisions (#1282)

The runner's records from the merges of 2026-12-04 (UTC) up to #1282. The rulings are the runner's under §2.19; no owner decision, gate or owner-set number changes.

## Done elsewhere

- **X-sec-cr-cmp06 is done by X-vpn-companions (#1271 and #1276).** Its slice entry asked the runner to check at launch. A native companion Lodestar runs now binds to the crawl interface where it can and is held while the interface is down, fails closed where it can't, and the Companions screen says per row whether it follows. X-crfix-companions, which followed it, starts now.

## New slices

- **X-flake-suggest-close (Opus, core).** A Windows lib job timed out in a `crates/search` title-suggest test on #1278, a PR that doesn't touch the crate. The test came with X-bench-scratch-race. No fix PR was open, so the runner queues one (`docs/owner-decisions.md` §2.18). It's a test fix unless the root cause is in the code, in which case the session brings a design to the runner first.

## Order

- **X-sec-S4-09-c follows X-sec-S4-09-b.** Both own `crates/lodestar/src/**`, so they run one at a time (r35's reviewer note).
