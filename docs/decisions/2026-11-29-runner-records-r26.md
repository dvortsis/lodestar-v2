# runner-records-r26 decisions

This file records:
- the slice entries and plan changes since r25 (#1196);
- the fix slices for the store and host review's held findings (M8-SEC-8, #1201);
- the ownership the runner granted to slices that have since merged;
- the runner's calls since r25.

The rulings are the runner's under §2.19 and §2.26. A ruling that only grants owns or records a slice isn't flagged. The owner can veto any flagged call (queue item 58).

Held findings are named here by id, severity and surface only (`docs/security/v1/README.md` §5). Their detail goes to the owner and to each fix session by message, and no file on any branch holds it.

## New slice entries
**The held fixes from M8-SEC-8** (#1201, S8-28 to S8-42). Each one is on the 1.0 path: R-v1-cut and G-v1-security both wait for it.

| Slice | Findings | After |
|---|---|---|
| X-sec-S8-32 | S8-32 (blocking, Windows host) | nothing; launched in the runner's slot 2 |
| X-sec-S8-28 | S8-28 (blocking, store) | X-sec-S8-32, which shares `crates/lodestar/src/update/**` |
| X-sec-S8-29-31 | S8-29, S8-30, S8-31 (blocking, store) | X-filter03-fix, which shares `crates/store/src/**` |
| X-sec-S8-33-38 | S8-33 to S8-36, S8-38 (important, store and host) | X-sec-S8-29-31, which shares the CLI |
| X-sec-S8-37 | S8-37 (important, store) | the owner's decision (queue item 55) |
| X-sec-S8-39 | S8-39 (important, content safety) | the owner's decision, and X-filter03-lists (Track Q owns) |
| X-sec-S8-40 | S8-40 (important, packaging) | nothing |
| X-sec-S8-41 | S8-41 (important, packaging) | the owner's decision |
| X-sec-S8-42 | S8-42 (important, CI) | X-ci-fuzz-pack, which shares `ci.yml` |

- **The owner's decision** is condition `owner-s8-decisions`: M8-SEC-8 marked S8-37, S8-39 and S8-41 "open: the owner decides". Each touches a number or a default the owner set.
- **The FILTER-03 fix in two parts:**
  - X-filter03-lists is X-filter03-fix's second part (see flag 2).
  - X-filter03-leftovers holds the items part A named out of its own scope. Part of it waits on an owner answer (queue item 56).
  - Two of its first items are now inside X-sec-S8-28 and X-sec-S8-33-38. The leftovers slice keeps the rest.
  - X-apifeat01-fix now waits for X-filter03-lists too: the Track Q filter fixes run one at a time.
- **Follow-ups:**
  - X-win-temp-log-owner: polish item S8-43, the follow-up `docs/decisions/2026-11-07-X-win-refusal-ux.md` specified. It comes after X-sec-S8-33-38.
  - X-vpn-bind-win-proof: a behavioural Windows test that a pinned crawl socket sends by its interface only, with no new `unsafe`. The getsockopt read-back stays with queue item 48.
- **Placement:** the new ids go in the review-fixes workstream after X-filter03-fix, and in the roadmap's Track Q step. X-vpn-bind-win-proof goes after X-vpn-companions.

**Superseded or set aside:**
- **The `unsafe` guard follow-up** that #1199's review proposed isn't entered: X-sec-S8-42 covers it for every crate.
- **X-torrent-fixture-baseline** may be moot. The runner checks the next nightly fixture screen before launching it.
- **Two follow-ups are recorded, not entered:**
  - a Windows example in the VPN binding's help text (X-vpn-bind-win);
  - X-help's comment on its size limit.

## Ownership the runner granted (recorded on the merged entries)
- **X-vpn-bind-win (#1199):** `fuzz/Cargo.lock`, for the lock line its dependency edge adds.
- **X-wk12-rail-full (#1200):** the rail-check hunk of `crates/store/src/import.rs`. Its own self-review found the path (its decisions file).
- **X-filter03-fix:** `crates/store/tests/held_write.rs`, for the contract change its fix makes.

## Runner refinements since r25 (§2.19): flags for the owner
1. **X-filter03-fix started before X-flake-adult-visibility (#1194) merged.** Its brief said it starts after.
   - The two share component-level owns. X-filter03-fix doesn't edit #1194's files until #1194 merges, then merges `main`.
   - Starting early takes it off the 1.0 cut's longest chain sooner.
2. **X-filter03-fix split at step 0.** Its design measured about 3,900 changed lines.
   - Part A stays in X-filter03-fix (about 1,900 lines). Part B is X-filter03-lists.
   - The runner asks for a size alert past about 2,500 lines.
3. **Two of X-filter03-fix's step-0 rulings are held.** One changes when one of its checks runs; the other fixes that check's order at start, with a test that pins it. Their detail goes to the owner directly.
   - **The runner's measurements, synthetic:**
     - the check: about 1 s per million rows on the smaller side;
     - applying 100,000 hashes: 0.22 s and 0.98 s on the two paths;
     - the re-judge on disk: about 139 s per million.
   - The runner also requires both write paths to be checked, and one transaction per addition with an injected-failure test.
4. **The order of the new security fixes.**
   - Held fixes run only in the runner's two slots, because only the runner's sessions get their detail. X-sec-S8-32 took slot 2 ahead of M8-SEC-3, M8-SEC-5 and M8-SEC-7, as it's a blocking finding on a SYSTEM-level path.
   - **In slot 6:** X-filter03-fix, then X-filter03-lists or X-sec-S8-29-31.
   - **The runner's estimate:** with the existing Track Q chain, the held fixes are about 23 slices, most of them in a row. Queue item 57 asks the owner for a third slot from Duet while they last.
   - **X-sec-S8-32's step 0:**
     - The code is in `crates/lodestar/src/update/**`, not `crates/update/**`, so its owns and X-sec-S8-28's are corrected. X-sec-S8-33-38 never runs beside either one.
     - The runner had asked for a fix with no new `unsafe`. The session showed that no such fix closes the whole finding.
     - The runner chose the design that does close it. It needs a small Windows-only `unsafe` exception, which only the owner can grant (§2.35, §2.90), so it's queue item 59.
     - Until the owner answers, the session builds locally and pushes nothing. If the owner says no, it builds the other design, and what that leaves open becomes a held item of its own.
5. **X-vpn-bind-win (#1199): the socket's family comes from its address.**
   - On Windows, the `IPV6_V6ONLY` probe the first version used succeeds on an IPv4 socket, so three Windows tests failed.
   - The pin now takes the family from `addr.is_ipv6()`. It refuses an IPv4-mapped IPv6 address before the setsockopt, and a Windows test pins that a socket of the other family gets no usable pin.
6. **M8-SEC-8's finding ids start at S8-28.** They continue the S8 series that earlier reviews and the runner's audits used (up to S8-27), so no two findings share an id.

## Also in the owner queue
- **Item 54:** draft security advisories for S8-28 to S8-42. The runner gives the detail when the owner says "advisories".
- **Item 55:** S8-37, S8-39 and S8-41.
- **Item 56:** a scope question for the FILTER-03 fix, by id only.
- **Item 57:** a third slot for the runner while the held fixes last. The runner recommends yes.
- **Item 58:** these flags.
- **Item 59:** the `unsafe` exception X-sec-S8-32's fix needs. The runner gives the owner the code and its review directly.
- **Still open from r25:** items 48 (the test-only read-back) and 49 (the rehearsal image's revision label).
