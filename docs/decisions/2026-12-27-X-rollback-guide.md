# X-rollback-guide decisions

- **The guide says what a rollback brings back in one place,** section 4.8's "What a rollback brings back": the library goes back, and the choices made since stay (owner, 2026-12-26; `2026-12-26-X-sec-SD-15.md`). `docs/operations.md` §7 has the same for people who run Lodestar from the command line. Both keep what v0.6.1 does beside it, because the version that does the rollback decides.
- **Section 3.7's steps for going back from v0.6.1 stay as they are,** because v0.6.1 does those.
- **The first crawl's question says that it isn't known whether the answer was saved** when the reply is lost twice for a chosen connection (left over from X-setup-vpn-first).
