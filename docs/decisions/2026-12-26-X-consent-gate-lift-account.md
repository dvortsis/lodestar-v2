# X-consent-gate-lift-account decisions

Prowlarr and Jackett can be turned on. They are the only Account source this build has. The torrent cache, the only External one, still can't.

- **The owner approved version 7 of the Legal Notice on 2026-12-26,** with one changed point in its summary. The approved words are the ones in `crates/api/src/legal/notice.md` and `summary.md`; `crates/api/src/legal.rs` holds their fingerprints. Everyone confirms the notice once more after updating. It's one version for everything 1.0 changes, so nobody is asked twice.
- **What version 7 adds or corrects:**
  - Account sources: the sentence the owner approved on 2026-11-13 (`2026-11-13-runner-owner-queue.md`, item 22).
  - Workers and companions: what they do on the network, what a worker keeps on its own computer, and that a companion the system can't fence off could read Lodestar's data.
  - Torznab and exports have an adult setting of their own.
  - What Lodestar asks trackers and the DHT about first, and the connections the list left out: download clients, companions' downloads, and **Check now**.
- **The summary's point on your data** now reads "Lodestar stores it on your server and any workers you add, and sends nothing to its makers." The other five are unchanged.
- **Turning the source on takes an address, its API key and the admin password,** every time it's turned on. Without a saved address it's refused with a plain reason, because the dialog names the address the key is sent to (runner).
- **The dialog shows the saved address** (runner). Until now it said that no address was listed, whatever was saved. An API answer's `endpoints` holds it for this source.
- **The dialog sends the address it showed.** If the source has another one by then, saved in another tab or by a companion Lodestar installed, nothing is stored or turned on (`409 addresses_changed`), and the dialog asks to be opened again. `endpoints` is new in both requests. Turning an Account source on needs it (runner): without it the request is refused, and nothing is stored.
- **Without a saved address the dialog can't be confirmed** (runner). It says so and leads to the source's settings, instead of taking a key and then refusing.
- **After details were saved, no message says that nothing was changed,** in either language.
- **An address changed together with turning it on is refused whole** when the saved key was for the address before: the old address and its key stay.
- **The owner approved the Account dialog's corrected words on 2026-12-27.** The old ones promised more than Lodestar does: what Prowlarr's or Jackett's public indexers list is treated as public. The line about Account sources on the same screen is corrected with it ("results from private indexers stay on this server"), and both say the same in Chinese.
  - Before: "Results found only through your account stay on this server: Lodestar never shares them through Torznab, Stremio, exports or public peer finding, because private trackers usually forbid it. If a public source reports the same torrent, it's treated as public."
  - After: "Results from private indexers stay on this server: Lodestar never shares them through Torznab, Stremio, exports or public peer finding, because private trackers usually forbid it. Results from public indexers are treated as public, and so is a private one that a public source also reports."
- **It runs from the next start,** as every source does.
- **The release line's copy** of the notice has a first line of its own, naming v1.0.0 (approved with the rest), so its fingerprint there differs.

## Tests
- `crates/lodestar/tests/consent_gate.rs`: the real program with a stand-in manager. Refused without an address, a key or the password; then on, restarted, asking only the saved address, with what a private indexer lists kept private; off at once when the key is removed. The torrent cache is still refused.
- `crates/pipeline/tests/control.rs`, `crates/lodestar/src/ops/tests.rs`: the conditions one at a time, and the changed address.
- `crates/lodestar/tests/legal_facts.rs`: the notice's new sentences against the code.
