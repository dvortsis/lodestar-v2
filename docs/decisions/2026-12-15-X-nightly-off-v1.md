# X-nightly-off-v1 decisions (#1493)

1.0 offers no Nightly update channel (`docs/owner-decisions.md` §2.113, item 3). No nightly signing key exists, and none is made for 1.0. Stable and Beta remain. This file narrows architecture §12.2's channel list for 1.0.

## Where `nightly` is refused
- **The settings API refuses it by name.** A `PATCH`, a preview and an import of `updates.channel = "nightly"` fail with `invalid_setting` on `channel`. The message is "Nightly isn't offered in this version: choose stable or beta". The field's schema enum is `stable`, `beta`.
- **`config.toml` and `LODESTAR_UPDATES_CHANNEL` don't fail the start on it** (runner, step 0, answer A).
  - `nightly` reads as Beta, at every start. One warn line says so: `settings.update_channel_moved`, with `source` set to `file` or `env`.
  - Failing the start would stop installs that were already on Nightly. Any other unknown word still fails the start, as before.

## A saved `nightly` is rewritten, not mapped on read
- **A value saved in the app is rewritten to `beta` at start,** once.
  - The rewrite runs in one transaction with the section's revision bumped, before the sections load. It is logged with `source = db`.
  - It is rewritten because a stale `nightly` row, if only mapped on read, would come back to life in a later version that offers Nightly again. The install would then move to a channel without anyone choosing it.
- **The file and the environment are mapped on read,** because Lodestar doesn't rewrite either.
- **The Updates screen shows `channel_moved`** ("Now following Beta") while the moved value is the one followed and the channel is Beta.
  - It comes from the update engine's `/updates` notices, on Linux and Windows alike.
  - Choosing Stable ends it at once. A saved value was already rewritten, so its notice ends at the next start. A file or environment `nightly` keeps the notice at every start until it is changed there, and the notice says so.
  - A value that shadows the moved one means nothing moved, so no notice shows: a saved channel over the file's `nightly`, or the environment's over a saved one.

## The updater never reaches the nightly key
- **`lodestar_update::check` refuses `Channel::Nightly` first,** with the new `channel_not_offered`, before it parses the envelope or looks up a key. That code raises the existing `channel_unavailable` notice.
- **`lodestar_update::overlay` never tries a nightly-role key,** and refuses a manifest that names Nightly. A nightly overlay can't start in 1.0.
- **`Channel::OFFERED` (`[Stable, Beta]`)** is the single list both use.
- **Kept for 1.1:**
  - `Channel::Nightly`, `Role::Nightly`, the nightly key slot (`keys.rs`, `NIGHTLY: None`) and its chain rules.
  - The crate's tests keep them covered through internal entry points (`check_any`, `overlay_any`), unreachable from outside the crate.
  - `/system`'s build channel (`stable`, `beta`, `nightly`, `dev`) is unchanged, because it says where a binary came from.
- **The engine's key check names the release key only.** No settings value can name Nightly any more, and `Channel::update()` never returns it.

## The guide
- **Appendix B's channel row lists `stable` and `beta`,** and says what happens to an older `nightly` value.
- **The `nightly` image tag and nightly workflow builds** (chapters 2, 3 and 4) are where a build came from, not an update channel, so they stay (runner, step 0, answer C). None of them says a nightly image updates itself in the app.

## Size budget (runner, §2.26)
- **The "Settings logging event names, system (on demand)" limit goes from 7.11 kB to 7.15 kB.** The new event's name and help, in English and Chinese, measure 7.14 kB gzipped with `npm run size:ci`. Before the strings were shortened they were 68 B over, and after it 28 B over. The runner decided the raise under §2.26 and granted `web/.size-limit.mjs` for that entry only.
