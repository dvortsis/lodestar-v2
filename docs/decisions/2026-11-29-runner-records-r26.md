# runner-records-r26 decisions (#1202)

This file records:

- the slice entries and plan changes since r25 (#1196);
- the fix slices for the store and host review's held findings (M8-SEC-8, #1201);
- the ownership the runner granted to slices that have merged or are in flight;
- the runner's calls since r25.

The rulings are the runner's under §2.19 and §2.26. A ruling that only grants owns or records a slice isn't flagged. The owner can veto any flagged call (queue item 58).

Held findings are named here by id, severity and surface only (`docs/security/v1/README.md` §5). Their detail goes to the owner and to each fix session by message, and no file on any branch holds it.

## New slice entries

**The held fixes from M8-SEC-8** (#1201, S8-28 to S8-42). Each one is on the 1.0 path: R-v1-cut and G-v1-security both wait for it.

| Slice          | Findings                                          | After                                                              |
| -------------- | ------------------------------------------------- | ------------------------------------------------------------------ |
| X-sec-S8-32    | S8-32 (blocking, Windows host)                    | nothing; launched in the runner's slot 2                           |
| X-sec-S8-28    | S8-28 (blocking, store)                           | X-sec-S8-32, which shares `crates/lodestar/src/update/**`          |
| X-sec-S8-29-31 | S8-29, S8-30, S8-31 (blocking, store)             | X-filter03-fix, which shares `crates/store/src/**`                 |
| X-sec-S8-33-38 | S8-33 to S8-36, S8-38 (important, store and host) | X-sec-S8-29-31, which shares the CLI                               |
| X-sec-S8-37    | S8-37 (important, store)                          | the owner's decision (queue item 55)                               |
| X-sec-S8-39    | S8-39 (important, content safety)                 | the owner's decision, and X-filter03-fix-b (Track Q owns)          |
| X-sec-S8-40    | S8-40 (important, packaging)                      | nothing                                                            |
| X-sec-S8-41    | S8-41 (important, packaging)                      | the owner's decision, and X-sec-S8-40, which shares `docs/user/**` |
| X-sec-S8-42    | S8-42 (important, CI)                             | X-ci-fuzz-pack, which shares `.github/workflows/**`                |

- **The owner's decision** is condition `owner-s8-decisions`: M8-SEC-8 marked S8-37, S8-39 and S8-41 "open: the owner decides", so they wait on the owner.
- **The FILTER-03 fix in two parts:**
  - X-filter03-fix-b is X-filter03-fix's second part (see flag 2).
  - X-filter03-leftovers holds the items part A named out of its own scope. Part of it waits on an owner answer (queue item 56).
  - X-apifeat01-fix now waits for X-filter03-fix-b too: the Track Q filter fixes run one at a time.
- **Follow-ups:**
  - X-win-temp-log-owner: polish item S8-43, the follow-up `docs/decisions/2026-11-07-X-win-refusal-ux.md` specified. It comes after X-sec-S8-33-38.
  - X-vpn-bind-win-proof: a behavioural Windows test that a pinned crawl socket sends by its interface only, with no new `unsafe`. The getsockopt read-back stays with queue item 48.
- **Placement:** the new ids go in the review-fixes workstream after X-filter03-fix, and the held ids in the roadmap's Track Q step. X-vpn-bind-win-proof goes after X-vpn-companions.

**Superseded or set aside:**

- **The `unsafe` guard follow-up** that #1199's review proposed isn't entered. The runner tracks it.
- **X-torrent-fixture-baseline** may be moot. The runner checks the next nightly fixture screen before launching it.
- **Two follow-ups are recorded, not entered:**
  - a Windows example in the VPN binding's help text (X-vpn-bind-win);
  - X-help's comment on its size limit.

## Ownership the runner granted (recorded on the slices' entries, merged or in flight)

- **X-vpn-bind-win (#1199):** `fuzz/Cargo.lock`, for the lock line its dependency edge adds.
- **X-wk12-rail-full (#1200):** the rail-check hunk of `crates/store/src/import.rs`. Its own self-review found the path (its decisions file).
- **X-filter03-fix:** `crates/store/tests/**`.

## Runner refinements since r25 (§2.19): flags for the owner

1. **X-filter03-fix started before X-flake-adult-visibility (#1194) merged.** Its brief said it starts after.
   - Its component-level owns overlap #1194's. It merges `main` once #1194 lands.
   - Starting early takes it off the 1.0 cut's longest chain sooner.
2. **X-filter03-fix split at step 0 into two parts** (the runner's call).
   - Part A stays in X-filter03-fix. Part B is X-filter03-fix-b.
3. **Two of X-filter03-fix's step-0 rulings are held.** Their detail and the runner's measurements go to the owner directly.
4. **The order of the new security fixes.**
   - Held fixes run only in the runner's two slots, because only the runner's sessions get their detail. The one exception is the owner-started reviewer session, which builds X-update01-store01-fix (§2.71). That slice shares `crates/lodestar/src/update/**` with X-sec-S8-28 and X-sec-S8-32, so it never runs beside either. X-sec-S8-32 took slot 2 ahead of M8-SEC-3, M8-SEC-5 and M8-SEC-7, as it's a blocking finding.
   - **In slot 6:** X-filter03-fix, then X-filter03-fix-b or X-sec-S8-29-31.
   - **The runner's estimate:** with the existing Track Q chain, the held fixes are 23 slices. 12 earlier ones are still open: 10 in Track Q, plus X-sec-S8-16 and X-sec-S8-18. To those come the FILTER-03 fix's 2 new parts and the 9 above. Most of them run in a row. Queue item 57 asks the owner for a third slot from Duet while they last.
   - **X-sec-S8-32's step 0:**
     - Its owns and X-sec-S8-28's are `crates/lodestar/src/update/**`. X-sec-S8-33-38 never runs beside either one.
     - Its fix waits on an owner decision (queue item 59). The runner gives the owner the detail directly.
     - Until the owner answers, the session builds locally and pushes nothing. Any owns the fix needs beyond these are granted after that answer.
5. **X-vpn-bind-win (#1199): the socket's family comes from its address.**
   - The socket probe added after #1199's review (`IPV6_V6ONLY`) succeeds on an IPv4 socket on Windows, so three Windows tests failed.
   - The pin now takes the family from `addr.is_ipv6()`. It refuses an IPv4-mapped IPv6 address before the setsockopt, and a Windows test pins that a socket of the other family gets no usable pin.
6. **M8-SEC-8's finding ids start at S8-28.** They continue the S8 series that earlier reviews and the runner's audits used (up to S8-27), so no two findings share an id.

## Also in the owner queue

- **Item 54:** draft security advisories for S8-28 to S8-42. The runner gives the detail when the owner says "advisories".
- **Item 55:** S8-37, S8-39 and S8-41.
- **Item 56:** a scope question for the FILTER-03 fix, by id only.
- **Item 57:** a third slot for the runner while the held fixes last. The runner recommends yes.
- **Item 58:** these flags.
- **Item 59:** a decision on X-sec-S8-32's fix. The runner gives the owner the detail directly.
- **Still open from r25:** items 48 (the test-only read-back) and 49 (the rehearsal image's revision label).
