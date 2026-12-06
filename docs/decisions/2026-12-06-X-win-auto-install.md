# X-win-auto-install decisions (#1344)

Install automatically and Always install security fixes on Windows, for the MSI service and the portable ZIP (owner §2.13, architecture §12.2). The runner approved the plan on 2026-12-05 and ruled on its three open questions.

## What runs, and where
- **The decision rule is the shared one.** `update::policy::plan` already decides, for Unix and Windows alike: the mode (Install automatically, or Check and notify plus a security release under Always install security fixes), the level (a security release skips it), manual steps (never), the index rebuild, the days to wait (a security release skips it), a pause, a current manifest, the upgrade path and the capability. Every automatic install waits for the window. Windows used to pass `not_built_yet` as its capability, so every release was blocked. It now passes its real reasons, or none.
- **`policy::Reason::Platform(code)`** (granted by the runner): a platform's own capability reason, by its API code. Windows passes `install_kind_unknown`, `data_folder_unchecked`, `bin_unavailable`, the portable build's `bin_not_private` and `update_in_progress`, and `rollback_unavailable` (below). The codes are the ones `/updates` already sent as `capability.reason`; only `rollback_unavailable` is new there, and only in `blocked_by`.
- **Where:** the notifier's check loop (`update/windows/check.rs`), as on Unix. It wakes for the next check or the next automatic install, whichever is sooner. When one is due it takes the one-check lock, plans again and installs only if it's still due. The install is Install now's own steps (`may_install`, the download, `msi::hand_over` and the helper's start, or the portable build's install and relaunch). It goes through `may_install` with nothing confirmed, so a release with manual steps is refused there too, whatever the plan said.
- **A failed automatic install** (any cause but the service's stop) isn't tried again before the next check, as on Unix. A check is every 6 hours, or a **Check now**, so it can retry within the same window, but not before a check. A failed or rolled-back version is skipped by the helper and the portable rollback, as before, so a bad version never loops.
- **`installing.when`** is `window` for an automatic install, `now` for Install now.

## No automatic install without a way back (runner's ruling, flagged to the owner under §2.19)
- **The rule:** an MSI installs automatically only when a failed install could be rolled back. That means the helper keeps the running version's MSI, or the signed list has one to fetch. This includes security fixes. The rule follows owner §2.13: an update must never leave you worse off, and is rolled back automatically if it fails. The portable build always has a way back (the old program is renamed back), so the rule doesn't apply to it.
- **Before the install:** the release is blocked as `capability` / `rollback_unavailable`, so it isn't eligible and the schedule never picks it. Install now still offers it with the existing `rollback_unavailable` notice. The notice's text now adds "Lodestar won't install it automatically" (en and zh, granted).
- **During the install:** an unattended MSI install whose running-version MSI download fails stops before the hand-over, with the code `rollback_unavailable`. Install now keeps its best effort and the helper's Warning 901.
- **In the helper (runner's ruling on option B):** the request gains an optional `unattended` field. It's written only by an automatic install, and Install now's request is byte-identical to before. A request without the field is not unattended: Install now's, or one from an earlier build. When `unattended` is set and the helper can keep no MSI of the running version, it refuses with `rollback_unavailable`. That happens before the service stops, so nothing changes and no Warning is written. Install now's request still installs and warns. This closes the gap a wrong "kept" guess leaves, for example after an uninstall and a reinstall of the same version.
- **No loop of refusals:** the history doesn't record refusals, so the service's "kept" guess would stay wrong. The service now also reads the helper's last answer. A `refused` / `rollback_unavailable` answer counts as "not kept", so the next install fetches the running version's MSI. That answer is display-only, because the service's account can write it, but here it can only add a download.

## One at a time, and the helper's requests
- **Checks and installs share the one-check lock,** so they never overlap. Install now during an automatic install answers `busy`, as during any install.
- **No second hand-over until the helper answers** (both paths, runner-approved). Once this process has handed a request over and started the helper, no install hands over again until one of three things happens: `result.json` answers that request's id, 30 minutes pass without an answer (logged as `helper_unanswered`), or the process restarts. This covers both automatic installs and Install now. Before, a check or a second Install now between the helper's start and its stopping the service could hand over again, and `clean()` would empty `updates\` under the helper. The helper stops the service within minutes, so an answer that hasn't come in 30 minutes isn't coming: its task didn't run, or it ended without answering, as some refusals do. A switch to Off or a pause takes the request back but doesn't lift the guard, because the helper may already have taken the request.
- **An automatic install never replaces a request the helper will act on:** one with no answer yet (for example, one handed over before a restart), or one answered `install_blocked`, which the helper retries at its next run. Install now still may, as before. An unanswered request older than a day, by the file's own time, is stale (a helper that ended without answering) and doesn't count, so it can't block automatic installs for good.
- **Shown on the screen:** while either guard holds, each release is blocked as `capability` / `helper_busy`, so the Updates screen shows nothing due rather than a time that won't come.

## The service's stop, and restarts
- **During the downloads:** the automatic install gives them up at once. Nothing is handed over, nothing counts as failed, and it's tried again at a later window. The `.part` file and `running-msi.keep` go at the next install, as before. The log line is `update.install_stopped`.
- **After the hand-over, before the helper starts:** an automatic install takes its request back and starts nothing (`stopping`). Install now's request stays for the helper's next run, unchanged. The same check runs for the portable build after its download, before it touches the program.
- **A helper that won't start** (`schtasks` fails, `helper_unavailable`): an automatic install takes its request back too, so the helper's boot run can't act on it outside the window. It's made again after the next check. Install now's request stays, as before.
- **A switch to Off or a pause after the plan said the install was due** takes its request back (`withdrawn`). The withdrawals count is read before the last look at the plan, under the one-check lock. The portable build checks it after its download, before it touches the program, and stops with `withdrawn` too.
- **`withdrawn` publishes `Failed`,** as Install now's withdrawal already does on `main`. A neutral state would read better for the user's own pause or Off, but it's a new state for the screen and for Install now as well, so it's left for a later slice. The version isn't skipped, and the next check clears the failure.
- **The remaining window:** the service's 2 s `UPDATES_STOP_WAIT` abort can land while the blocking hand-over itself runs. A request can then survive, and the helper's next run (at boot) acts on it once (`handled.json`). That's the same as an Install now handed over just before a reboot, and the request was within the policy when it was made. The helper verifies it as it verifies any request, and refuses it without a way back.
- **A machine restart mid-install:**
  - during the download, nothing durable is left, and the new process installs after its first check;
  - with a request written but the helper not started, the helper's boot run acts on it once;
  - with the helper already running, the existing journal, probation and rollback resume (PK-win-upd-3, unchanged).

## Pauses
- **A pause that can't be saved holds automatic installs in this process** (`held`, DUR-26, as on Unix) until a pause or resume is saved. That includes a pause that fails because `bin` won't open (`bin_unavailable`), so automatic installs don't resume once it opens. It also takes a waiting request back, as a saved pause does. Before, the Windows pause said "nothing installs automatically here, so a failed pause holds nothing".
- **An `updater.json` that can't be read holds them too** (it may hold a pause; it fails closed, as on Unix, `2026-10-30-F-updater.md`) until a pause or resume is saved over it. `/updates` reports both as `policy.held_in_process`, which the screen shows.

## Not built here
- **Install at the next window** (`POST /updates/install` with `when: window`) still answers `not_built_yet` on Windows. It's a follow-up the runner slices.
- **A portable copy that can't relaunch itself** fails an automatic install at the relaunch, as Install now does today (`restart_unavailable`). The old program goes back, and it's tried again after the next check. Not checking that up front keeps Install now's behaviour and the `portable::Sys` trait as they are. It costs one download a day on such a copy.
- **Windows probation** is unchanged: 60 s Running, one attempt, no self-test. It was flagged to the owner in `2026-11-09-PK-win-upd-3.md`.

## User docs
- Section 4.8 and Appendix B no longer say Windows never installs unattended. The recommended setting is **Install automatically** with **Fixes only** and **Always install security fixes** on (owner §2.13; the `user-docs` skill's safe choices; the brief). It was **Check and notify** only because nothing installed automatically. A new part, "Choose what installs by itself", lists the levels, security fixes, the wait and the window. It also lists what never installs by itself: manual steps, and an MSI with no way back.

## Tests
Each test of new behaviour fails without its change, which was checked by reverting each change in turn. `install_now_with_no_way_back_still_installs` and the Install now half of the request-format test are guards that Install now is unchanged, so they pass either way. None sleeps for a fixed time; the clock is the tests' own.
- `update::windows::check` covers:
  - the decision table through the notifier's own plan: mode × level × release level × security × Always install security fixes (on, off and auto) × manual steps (432 rows, asserted), eligibility and whether anything is due;
  - waiting for the window, then the check loop handing over once, unattended, with the running MSI beside it;
  - the wait for a fix, and none for a security fix;
  - a release with manual steps never installing, even when asked;
  - one install at a time, and no hand-over until the helper answers (automatic and Install now);
  - a waiting or blocked request blocking automatic installs, across a restart;
  - the stop during the download, and after the hand-over before the start (Install now unchanged);
  - no way back: blocked, Install now still works;
  - a running-MSI download failure stopping the automatic install;
  - a failure waiting for the next check;
  - the refusal answer making the next install fetch the running MSI;
  - a failed pause (including one with `bin` unavailable), and an unreadable `updater.json`, holding automatic installs (and `held_in_process` reported);
  - a pause after the plan said the install was due taking its request back;
  - a helper that won't start leaving no automatic request (Install now's stays);
  - the guard lifting after 30 minutes unanswered, and a day-old unanswered request no longer blocking;
  - the portable build: a failed download not retried before the next check; the stop, and a withdrawal, after its download leaving the program untouched; and the release's own zip replacing the program with one relaunch.
- `update::windows::helper` covers the unattended refusal with no way back (nothing stops, no Warning, answered once) and with one (installs), and Install now's request with no way back still installing with Warning 901.
- `update::windows::msi` covers Install now's request bytes unchanged, an automatic one marked, and a request without the field read as not unattended.
- `update::policy` covers a platform reason blocking with its own code.
- **Windows CI:** every new test is cross-platform, through the existing fetch, download, helper-start and portable seams, so they all run in the `windows-latest` test job too. No new `cfg(windows)` code. `tests/update_windows.rs` is unchanged: the real binary there is a dev build with no release server, so it can't show an automatic install.
