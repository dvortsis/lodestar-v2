# X-crfix-companions part 3 decisions

Part 3 of X-crfix-companions: finding CMP-05 from the 2026-11-13 code review. Parts 1 and 2 are `2026-12-04-X-crfix-companions.md` and `-r2.md`. Runner calls are the runner's (2026-12-04Z and 2026-12-05Z).

## CMP-05: Prowlarr's hand-over
- **The gap:** `Wiring::hand_over`, `can_hand_over` and `release` returned early for anything but qBittorrent, and the guided steps answered `handover_later` for Prowlarr. So `Sink::indexer_manager` and `hand_over_prowlarr` had no production caller, and a Prowlarr Lodestar installed was never written into the Prowlarr source. The comments still said Prowlarr waited for `X-prowlarr-settings`, which had merged.

### A Prowlarr Lodestar installs (built)
- **The hand-over:** a native install hands Prowlarr's address and API key to the Prowlarr source, through CMP-8b's `hand_over` and the sink's existing "replace" order: the key first, then the address, with the key removed if the address fails.
  - A regenerate or restart redoes it, as for qBittorrent (`Manager::live` calls `hand_over_now`).
  - The install takes the guided lock for Prowlarr too (`hands_over_to_settings`), so no guided step runs while it decides.
- **A first install refuses `managed_source_in_use`** while the source has an address that isn't the companion's (runner's ruling a). The hand-over would replace your own key and address.
  - An update, an empty source and the companion's own address go on. A source that isn't registered or can't be read refuses (`sink_refused`, fails closed).
  - `can_hand_over` now takes the companion's target, so it compares with the address the hand-over writes (`target_url`, compared as parsed).
- **A removal releases only while the source's address is still the companion's** (runner's ruling b), so an address you set since is kept with your key.
  - **Narrowed (runner: accepted):** only the companion's key is taken out, not the address. The Prowlarr plugin's settings need a `url` (`check_config`), and `Control::update_source` has no way to reset them, so clearing it would need a pipeline change.
  - With no key, the Account source turns off (`Control::update_credentials`): it isn't run at the next start and has no credential to send. The address left is the companion's own loopback one, which a new install takes again with no refusal.
  - `release` now takes the companion's target, `None` for one with no health port (gluetun), whose release then compares nothing and changes nothing.
  - A failed key removal refuses, so the removal stops and the next start releases again, and it's logged by name (`companions.config_failed`, `key_not_removed`).
- **The command line** can't write sources (it has no running pipeline). Its `remove` refuses `release_in_app` while the Prowlarr source still has the companion's address, and says to remove it in the app with Lodestar running. Nothing is removed. Once the source has your own address, the command line removes it.

### Your own Prowlarr (recorded as manual, runner's call)
- You enter your own Prowlarr's address and API key under **Sources → Prowlarr** (guide §8.7 and Chapter 7). The guided steps keep answering `handover_later` for Prowlarr.
- **Why:** no screen calls the guided plan or confirm steps for any companion, and the paste box shows only for `guided_only`, which Prowlarr never is (its Windows build isn't an installer). A guided Prowlarr hand-over would be API-only. The runner places a later slice for the guided plan and confirm UI together.
- The stale comments now say this (`HANDED_OVER`, the guided test, the install lock).

### Words
- `managed_source_in_use` has its own sentence in the API and on the row: clear your own Prowlarr's address in Sources → Prowlarr first. `sink_refused`'s API sentence names Sources too.
- Guide §8.6 explains the hand-over, the refusal and the release, and §8.8 has a row for the refusal.

## Tests (each checked to fail without its change)
- `prowlarr_is_handed_to_its_source_and_spares_yours`: the refusal, an update, an empty source, the companion's own address taken again (runner), an unreadable source, and the release asking only for the companion's address.
- `the_hand_over_side_needs_the_sink_and_spares_your_entry`: qBittorrent's as before, and a companion that hands nothing over is asked for nothing.
- `a_prowlarr_release_takes_out_only_its_own_key` and `a_failed_prowlarr_release_refuses`, with the recorder.
- `a_release_turns_the_handed_over_source_off_and_spares_yours`, over a real `Control` (runner): your own address keeps your source on with your key; after a hand-over, a release leaves it off with no credentials.
- The CLI's `remove_leaves_a_prowlarr_its_source_uses_to_the_app`.
- `a_native_install_and_the_guided_steps_exclude_each_other`: Prowlarr's install now waits for a guided step too; FlareSolverr's doesn't.
- The web test for the row's sentence.
- **Not tested:** a native Prowlarr install end to end. The catalogue awaits its pins, so every native install is refused before the hand-over in the binary's tests; the manager's own tests drive `hand_over` with its fakes.

## Outside the brief's owns (runner: approved)
- `crates/api/src/companions.rs`: the refusal sentences and their test.
- `web/`: the row's sentence (en and zh), its test, and `.size-limit.mjs`.
- `docs/user/08-add-companions.md` and its revisions entry.

## Size budgets (runner §2.26)
| Budget | Before | Measured | Limit |
|---|---|---|---|
| Settings CompanionsScreen (first view) | 33.47 KB | 33.56 KB | 33.6 KB (raised, runner's call 3) |
| Sources companion chip and setup (on demand) | 27.41 KB | 27.51 KB | 27.55 KB (raised) |

The row's sentence for `managed_source_in_use` says what to do, rather than the general sentence. If #1296 merges first, its higher limit for the Sources chip (29.25 KB) is kept, not stacked.
