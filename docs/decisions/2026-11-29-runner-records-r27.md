# runner-records-r27 decisions

This file records:
- the owner's answer to queue item 59, the `crates/winfs` exception (§2.95);
- the ownership the runner granted to X-sec-S8-32 (#1203) after that answer;
- the runner's calls since r26.

The rulings are the runner's under §2.19 and §2.26. Flagged calls are listed for the owner, who can veto them. Held findings are named by id, severity and surface only (`docs/security/v1/README.md` §5).

## The owner's answer
- **Queue item 59: yes** (2026-11-29T05:58Z). `docs/owner-decisions.md` §2.95 records it. The item leaves the owner queue.

## Ownership the runner granted
- **X-sec-S8-32 (#1203):**
  - `crates/winfs/**`, the new crate;
  - the `lodestar-winfs` dependency line in `crates/lodestar/Cargo.toml` and `Cargo.lock`;
  - the crate's line in `web/licenses/rust.json`, which the repo's script generates;
  - its `logging::TARGETS` entry in `crates/lodestar/src/logging/mod.rs`, which a test requires for every crate.

## Plan changes
- **X-sec-S8-42's exact allow-list of `unsafe` sites** includes `crates/winfs`'s two blocks (§2.95) beside the three earlier ones.
- **X-filter03-leftovers' title** gains its surface: "Track Q: FILTER-03 follow-up (child-safety core; detail held)".
- **New slice X-pia-login-case.** X-test-vm's 2026-11-29 report found that `infra/dev-vm/pia-login.sh` accepts server names in lower case only, and PIA's names now have capitals, so no US region passes. The slice accepts them without loosening what a name may hold. It parses PIA's server list, so it's Opus with a `/security-review`. It goes in the test-tooling workstream.
- **X-sec-S8-40 took the runner's slot 2** after X-sec-S8-32 merged.
  - X-sec-S8-28, the other slice that waited on X-sec-S8-32, shares `crates/store/src/**` with X-filter03-fix in slot 6, so it waits for that one.
  - X-sec-S8-40 ranks above M8-SEC-3, M8-SEC-5 and M8-SEC-7 on the chain to the 1.0 tag.

## Runner refinements since r26 (§2.19): flags for the owner
1. **X-sec-S8-32 needs no new minimum Windows version.**
   - The session's first design needed Windows 10 1709 or Server 2019, and the runner first accepted that.
   - The runner's own review then found that the flag behind it added no protection here, and that on older Windows it would make every state write fail across the app, not only in the update helper. The flag was dropped, so nothing new is required.
2. **The comparator cr-ab-comp-2 stays valid, with a caveat.**
   - A problem-finding crawl from the test VM ran on the same home uplink from 2026-11-28T08:36:41Z to 11:02:01Z, inside the comparator's window. The runner's instruction to keep the line quiet reached the VM's session too late.
   - The VM crawl went out through its own VPN exit, so it shared only the uplink. The comparator's worst hour fell outside the overlap, and its gate is an absolute rate.
   - The dashboard's crawler text records the caveat.
3. **A held ruling on X-filter03-fix (#1204).** Its detail goes to the owner directly.

## Still in the owner queue
- **Items 54 to 58** from r26, and **48 to 50**, are unchanged.
