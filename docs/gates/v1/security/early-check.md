# Early security check of the 1.0 code (2026-12-22)

The owner asked for this check on 2026-12-22 (`docs/owner-decisions.md` §2.128). Eight read-only reviewers, one for each surface in `docs/security/v1/`, read what changed since that surface's last review, at `main` 4834f2b7. A second reviewer tried to disprove each serious finding. It doesn't replace G-v1-security, the review of the release candidate, which starts from this list.

**Every finding here is held:** its detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). SD-22 to SD-30 were found while the first ones were being fixed. Polish findings that aren't held go to the backlog.

| Id | Severity | Status | Surface | Slice |
|---|---|---|---|---|
| SD-01 | blocking | fixed on main, held | sign-in and the web page | X-sec-SD-01, X-sec-SD-01-b |
| SD-24 | blocking | fixed on main, held | the cluster | X-sec-SD-24 |
| SD-02 | important | fixed on main, held | content filter | X-sec-SD-02 |
| SD-03 | important | fixed on main, held | content filter | X-sec-SD-03 |
| SD-04 | important | fixed on main, held | content filter | X-sec-SD-04 |
| SD-05 | important | fixed on main, held | content filter | X-sec-SD-02 |
| SD-06 | important | fixed on main, held | store restores | X-sec-SD-06 |
| SD-07 | important | fixed on main, held | store restores | X-sec-SD-06 |
| SD-08 | important | fixed on main, held | store restores | X-sec-SD-06 |
| SD-09 | important | fixed on main, held | configuration and logging | X-sec-SD-09 |
| SD-10 | important | fixed on main, held | logging | X-sec-SD-09 |
| SD-11 | important | fixed on main, held | updates on Windows | X-sec-SD-11 |
| SD-12 | important | fixed on main, held | sources | X-sec-SD-12 |
| SD-13 | important | fixed on main, held | sources and privacy | X-sec-SD-13 |
| SD-14 | important | fixed on main, held | the companion manager | X-sec-SD-14 |
| SD-15 | important | fixed on main, held | store restores | X-sec-SD-15 |
| SD-16 | important | fixed on main, held | updates | X-sec-SD-09 |
| SD-17 | important | fixed on main, held | companions | X-sec-SD-09 |
| SD-18 | important | fixed on main, held | repository tooling, not the product | X-sec-SD-18-20 |
| SD-19 | important | fixed on main, held | repository tooling, not the product | X-sec-SD-18-20 |
| SD-20 | important | fixed on main, held | repository tooling, not the product | X-sec-SD-18-20 |
| SD-21 | important | fixed on main, held | the cluster | X-sec-SD-21 |
| SD-22 | important | fixed on main, held | sign-in | X-sec-SD-22 |
| SD-23 | important | fixed on main, held | updates on Linux and Docker | X-sec-SD-23 |
| SD-25 | important | fixed on main, held | updates | X-sec-SD-25 |
| SD-26 | important | fixed on main, held | notifications | X-sec-SD-26 |
| SD-27 | important | fixed on main, held | sources | X-sec-SD-27 |
| SD-28 | important | fixed on main, held | the companion manager | X-sec-SD-28 |
| SD-29 | important | fixed on main, held | repository tooling, not the product | X-sec-SD-18-20 |
| SD-30 | polish | fixed on main, held | repository tooling, not the product | |

Statuses are those of `docs/security/v1/README.md` §7. The runner updates them in its records pull requests.
