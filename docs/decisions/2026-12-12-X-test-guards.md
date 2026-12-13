# X-test-guards decisions

Follow-ups from the reviews of #1427 (X-vpn-logs-polish) and #1431 (X-flake-overview-teardown). Tests only: no product code changes.

## 1. The worker hint log test fails on the address alone
- **Before:** `crates/lodestar/src/windows/service.rs` `a_workers_config_refusal_logs_the_workers_hint` (from `2026-12-12-X-vpn-logs.md`, tidied in #1427) failed only on a log line holding the whole bind, `192.0.2.5:47613`. A line holding the bare address passed, and `192.0.2.5` is used by other fixtures, so a check on it alone could fail on another test's line.
- **After:** the bind uses `198.51.100.173` (RFC 5737), which no other fixture in the repository uses and which is no prefix of one that does. The check fails on any line holding the address in any form, compared case-insensitively:
  - the dotted quad, which is in the bare address, the address with a port, in brackets and v4-mapped as Rust prints it (`::ffff:198.51.100.173`);
  - the v4-mapped address's last two groups in hex (`c633:64ad`), which covers the compressed and expanded hex forms;
  - the address as one number, in hex (`c63364ad`) and in decimal (`3325256877`).

  The interface marker check is unchanged.
- **Why IPv4:** the refused bind is a socket address in the config, and an IPv4 one keeps every text form findable by one substring. An address from RFC 3849 would need each IPv6 spelling compared separately.

## 2. The Overview icon wait can't pass at once
- **Before:** `web/src/lib/features/settings/overview/OverviewScreen.test.ts` `iconsLoaded` (#1431) waited until every screen with no icon of its own had swapped the gear for its loaded icon. If every screen had an icon of its own, the wait would pass at once, the test would end with the lazy imports still loading, and the teardown flake would return unnoticed.
- **After:** before the wait, one assertion checks that the screens with no icon of their own include both kinds the wait depends on: one whose icon comes from `nav-icons.ts` through the shell's `find-keys` import (neither `icon` nor `iconLoad`), the import the #1431 flake came from, and one with its own `iconLoad`. Checking only that some screen lacks an icon would still pass if every such screen had an `iconLoad`: the wait would then end before `find-keys` loaded.

## Tests
- Both guards were shown to fail with a temporary local change, then reverted:
  - **The leak check:** a log line holding `198.51.100.173` alone, one holding `0:0:0:0:0:FFFF:C633:64AD`, one holding `3325256877` and one holding `c63364ad` each failed the test with "a value reached the log". With #1427's check (whole bind only), the bare address passed.
  - **The icon guard:** with every screen in `screens.ts` given its own icon, the test failed (`expected Set{} to deeply equal Set{ 'find-keys', 'iconLoad' }`); without the guard, the same change passed. With every screen that has no icon given an `iconLoad` of a non-gear icon, it failed (`expected Set{ 'iconLoad' } …`), where a check that only some screen lacks an icon passed.
