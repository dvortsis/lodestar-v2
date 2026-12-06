# X-crfix-companions part 3 decisions

Part 3 of X-crfix-companions: finding CMP-05 from the 2026-11-13 code review. Parts 1 and 2 are `2026-12-04-X-crfix-companions.md` and `-r2.md`. Runner calls are the runner's (2026-12-04Z and 2026-12-05Z).

## CMP-05: Prowlarr's hand-over

- **The gap:** `Wiring::hand_over`, `can_hand_over` and `release` returned early for anything but qBittorrent, and the guided steps answered `handover_later` for Prowlarr. So `Sink::indexer_manager` and `hand_over_prowlarr` had no production caller, and a Prowlarr Lodestar installed was never written into the Prowlarr source. The comments still said Prowlarr waited for `X-prowlarr-settings`, which had merged.

### A Prowlarr Lodestar installs (built)

- **The hand-over:** a native install hands Prowlarr's address and API key to the Prowlarr source, through CMP-8b's `hand_over` and the sink's existing "replace" order: the key first, then the address, with the key removed if the address fails.
  - A regenerate or restart redoes it, as for qBittorrent (`Manager::live` calls `hand_over_now`).
  - The install takes the guided lock for Prowlarr too (`hands_over_to_settings`), so no guided step runs while it decides. A Prowlarr install during a qBittorrent install or a guided step is then `busy`; the lock also guards the `already_added` check.
  - It doesn't turn the source on, and this build can't: the Prowlarr source is an Account source, which the consent gate still refuses (`consent_text_approved`). Guide §8.6 says so, marked planned (runner's review I4).
- **The marker (fresh read I2, I3, I5).** The Prowlarr source is shared with your own settings, unlike qBittorrent's managed client, which is its own Integrations entry. So the address alone can't tell Lodestar's hand-over from your own Prowlarr, for example yours on loopback port 9696. Lodestar records the address it hands over in `companions.prowlarr.source` (`SOURCE_MARKER`, a raw settings row a settings import can't write). The source's address is the companion's only while it equals the marker.
  - The sink writes the marker first, then hands over. The marker counts only once its address is in the source, so a hand-over that fails part-way leaves nothing of yours treated as Lodestar's.
- **Never your own Prowlarr (runner's ruling a; the runner's refinement after the fresh read, 2026-12-05).** While the source has an address that isn't the marker's:
  - an install or update refuses `managed_source_in_use` before anything is downloaded;
  - a restart or regenerate is refused `managed_source_in_use` too: `Wiring::hand_over` asks the sink first (runner's review B2). The sink checks again right before it writes, so an edit in Sources during a download is covered as well (`sink_refused`, logged as `source_is_yours`).
  - **Accepted (runner's review I3):** the sink's check and its write aren't one transaction. A save in Sources in the few milliseconds between them would be overwritten; the long window, an edit during the download, is covered by the re-check.
  - Before the fresh read, only a first install was refused, and an update, restart or regenerate replaced your key. Refusing an update when you've set your own address since is an accepted tightening (runner).
  - An empty source, or the address Lodestar handed it, goes on. A source that isn't registered or can't be read refuses (`sink_refused`, fails closed).
  - **No way out but your own Prowlarr:** the plugin's settings need an address (`check_config`) and `Control` has no reset, so your own address can't be cleared. The refusal says to keep using your own Prowlarr. A config reset is a pipeline follow-up for the runner.
- **A removal takes out only what Lodestar handed over** (runner's ruling b):
  - While the address equals the marker, the companion's key is removed. **Narrowed (runner: accepted):** the address stays, since it can't be cleared (as above). With no key the Account source turns off: it isn't run at the next start and has no credential to send. The marker stays with the address, so a new install takes it again with no refusal (runner).
  - If you set your own address since, nothing of yours is touched and the marker is cleared.
  - With no marker, nothing is Lodestar's.
  - **The marker outlives a removal on purpose**, so a reinstall takes the address it left (runner). It isn't one of the companion's rows: the guided steps' forget (`guided::row_keys`) never meets it, since the guided steps don't hand Prowlarr over, and a release clears it as soon as the source's address is no longer the marked one.
  - A failed key removal or marker write refuses, so the removal stops and the next start releases again; a key left behind is logged by name (`companions.config_failed`, `key_not_removed`).
  - Prowlarr's decisions rest on the marker, so `ApiConfigure`'s signatures are unchanged.
  - **Accepted:** the release's read of the source and its key removal aren't one transaction. An edit in Sources in between could have its key removed; the window is a few milliseconds during a removal you started.
- **The command line** can't write sources (it has no running pipeline). It clears a marker whose address you changed, as the app's release does (runner's review I5). Its `remove` refuses `release_in_app` while the source holds what Lodestar handed it (the marked address and a key), and says to remove it in the app, which takes the key out. Nothing is removed. Your own address, even on the same port without a marker, or a source whose key is already gone, doesn't hold it.
- **Refusals reach the API (fresh read B1).** `refused()` let only qBittorrent's hand-over codes through, so `managed_source_in_use` became an internal error. It's now passed on, with a test.

### Your own Prowlarr (recorded as manual, runner's call)

- You enter your own Prowlarr's address and API key under **Sources → Prowlarr** (guide §8.7 and Chapter 7). The guided steps keep answering `handover_later` for Prowlarr.
- **Why:** no screen calls the guided plan or confirm steps for any companion, and the paste box shows only for `guided_only`, which Prowlarr never is (its Windows build isn't an installer). A guided Prowlarr hand-over would be API-only. The runner places a later slice for the guided plan and confirm UI together.
- The stale comments now say this (`HANDED_OVER`, the guided test, the install lock).

### Words

- `managed_source_in_use` has its own sentence in the API and on the row: the Prowlarr source uses your own Prowlarr, keep using it. `sink_refused` names Integrations or Sources, on the row and in the API, since Prowlarr's hand-over and release give it too.
- Guide §8.6 explains the hand-over, turning the source on, the refusal and the release; §8.8 has rows for the refusal and for `sink_refused`.

## Tests (each checked to fail without its change)

- `the_hand_over_reaches_the_prowlarr_source_unless_its_yours` (runner's review B1, B2): the gate in `hand_over_to`, tested without an install receipt, hands Prowlarr to the source, answers `managed_source_in_use` when the source is yours, `sink_refused` when it can't be read, and needs no sink for a companion that hands nothing over. Mutants M1 (gated back to qBittorrent) and B2 (no check first) fail it.
- `the_sink_writes_the_marker_and_keeps_to_it` and `the_sinks_check_and_release_read_the_marker`, over a real store (runner's review B1): the marker written, a second hand-over to the marked address, your own refused with nothing written, the check for every case, and the release. Mutants M5 (no marker passed), M6 (never yours) and M9 (marker never written) fail them.
- `the_hand_over_never_replaces_your_own_prowlarr`: your own address (marked or not, on the companion's port or not) is refused before anything is written or marked; an empty source and the marked address are handed over after the marker; a marker that can't be written hands nothing over.
- `a_prowlarr_release_takes_out_only_what_it_handed` and `a_failed_prowlarr_release_refuses`, with the recorder.
- `a_release_turns_the_handed_over_source_off_and_spares_yours`, over a real `Control` (runner): your own source stays on with your key; after a hand-over, a release leaves it off with no credentials.
- `prowlarr_is_handed_to_its_source_and_spares_yours`: the refusal for an install and an update, an unreadable source, and the release going to the sink.
- `hand_over_refusals_keep_their_codes` (fresh read B1).
- `the_hand_over_side_needs_the_sink_and_spares_your_entry`: qBittorrent's as before, and a companion that hands nothing over is asked for nothing.
- The CLI's `remove_leaves_a_prowlarr_its_source_uses_to_the_app`: the marked address with a key refuses; your own address on the same port, an address you set since (its marker cleared, I5), and a source with no key don't.
- `a_native_install_and_the_guided_steps_exclude_each_other`: Prowlarr's install now waits for a guided step too; FlareSolverr's doesn't.
- The web test for the row's sentences.
- **Not tested:** a native Prowlarr install end to end. The catalogue awaits its pins, so every native install is refused before the hand-over in the binary's tests; the manager's own tests drive `hand_over` with its fakes.

## Outside the brief's owns (runner: approved)

- `crates/api/src/companions.rs`: the refusal sentences and their test.
- `web/`: the row's sentence (en and zh), its test, and `.size-limit.mjs`.
- `docs/user/08-add-companions.md` and its revisions entry.

## Size budgets (runner §2.26)

| Budget                                       | Before   | Measured | Limit                             |
| -------------------------------------------- | -------- | -------- | --------------------------------- |
| Settings CompanionsScreen (first view)       | 33.50 KB | 33.59 KB | 33.6 KB (raised, runner's call 3) |
| Sources companion chip and setup (on demand) | 29.06 KB | 29.16 KB | 29.25 KB (#1296's, unchanged)     |

The row's sentences for `managed_source_in_use` and `sink_refused` say what to do, rather than the general sentence or one about qBittorrent. #1296 merged first, so its limit for the Sources chip (29.25 KB) is kept, not stacked (runner). After that merge the first view was 33.63 KB, so the two sentences were shortened to fit the 33.6 KB the runner set.
