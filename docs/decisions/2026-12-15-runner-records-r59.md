# Runner records r59 decisions (#1502)

Covers #1497, #1498, #1499 and #1501, and the owner's answer on queue item 72.

## Owner decisions recorded
- **§2.115, item 72:** the owner chose B. The crawler fetches its newest finds first.
  - While there's a backlog, the 1.0 target is at least half of new torrents searchable within 2 minutes, with the backlog's size and oldest wait exported.
  - Without a backlog, 95 % within 10 minutes stays.
  - The desk told the owner that the real network is usually in backlog, so B loosens the 10-minute number for most of a run. The owner chose B knowing that.
  - Queue item 72 is closed. G-v1-crawler's target on the dashboard reads both parts.

## Slices
- **X-latency-searchable (#1499):** lands B as a fresh band ahead of the background FIFO, plus a backlog regime that splits the latency series. Its decisions file has the screen. The rulings the runner made during the slice are flagged below.
- **X-cr-latency-regimes (new, after X-latency-searchable):** the round tooling reads rule 4.3 by regime.
  - `analyze_cr.py` judges p95 ≤ 600 s on samples that never met a backlog, and p50 ≤ 120 s on the backlog's samples. It reports the backlog's share of the run, its size and its oldest wait.
  - The collector scrapes the new series and the oldest-wait gauge. That gauge was X-admission-wait-gauge's collector follow-up, folded in here.
  - CR-SPEC's rule 4.3 text says the same.
  - A collection without the backlog series reads as not judged for this rule, never as clear.
  - G-v1-crawler gains it as a dep.
- **X-search-key-cursor (#1497) and X-torznab-key-view (#1498):** merged. X-torznab-key-view also carried the fix for a flake in #1497's `a_keys_cursor_is_opaque`, under a runner grant (CLAUDE.md: a flake gets fixed once).
- **M8-SEC-6 (#1501):** the cluster, worker mode and companion manager review.
  - #1500, its first PR, was closed when the review moved to a branch of its own.
  - Its held findings get fix slices. Each is named by id, severity and surface only (`docs/security/v1/README.md` §5):
    - **X-sec-S6-11:** S6-11, S6-12 and S6-23; launched; it adds its own entry.
    - **X-sec-S6-10:** S6-10, S6-13 and S6-14. It runs one at a time with X-sec-S1-25, which owns the same crates.
    - **X-sec-S6-15:** after X-sec-S6-11.
    - **X-sec-S6-16:** the companion slices, this one and the next two, run one at a time.
    - **X-sec-S6-17:** S6-17 and S6-24.
    - **X-sec-S6-18.**
  - **Gate deps:**
    - R-sec-cut gains X-sec-S6-10, since S6-10 is blocking.
    - G-v1-security gains all five.
    - X-sec-S6-11 (S6-11 is blocking): the runner adds it to both in the records PR after its entry lands.
  - **No confirmed status:** S6-01, S6-04 to S6-07 and S6-09 (the 2026-11-14 pass) have no fix slice the runner can confirm. G-v1-security's delta review confirms each by the cut.
- **Old branch:** the owner is asked to delete `slice/M8-SEC-6`, #1500's branch (branch deletion is the owner's).

## §2.19 flags (refinements of owner decisions; the runner flags them to the owner)
- **X-latency-searchable (#1499), on §2.115:**
  - **The backlog:**
    - it begins when the oldest admission wait reaches 120 s or a waiting key is evicted;
    - it ends only once the oldest wait has stayed under 30 s for 300 s with no eviction, so evicting old waiters can't end it.
  - **Which samples count as the backlog's:** a sample is the backlog's if it met one: discovered in backlog, or a backlog began before it became searchable. "Clear" means it never met a backlog.
  - **Classification timing:** samples are classified as known when counted. That can move the clear p95 either way, bounded at one window of about 120 s per backlog.
  - **The oldest-wait gauge reads the whole wait** of a key in the fresh band.
  - **Requeues and T1 keys:**
    - a refused, unacknowledged or pause-dropped request goes to the band's serving end;
    - retries stay in the FIFO;
    - keys leaving CR-HINT-FIRST's T1 join the band.
  - **What the backlog target can't cover:** a short burst far above capacity can't put half within 120 s under any ordering. On the simulator's high-latency scenario the backlog median is 878–933 s with the band, against 1,032–1,137 s with the FIFO. The simulator reports that scenario without asserting it.
  - **What isn't measured:**
    - under sustained overload, retries and the oldest band keys wait until it ends or the pending cap evicts them; those keys never become searchable, so the latency series doesn't see them;
    - the split reads the coordinator's own pool, so a remote worker's backlog doesn't show in it.
  - **The writer and the gate:** the writer takes the backlog timeline's lock, briefly and without copying, when it counts a record the index already reached or drops one at a full channel. The gate module's rule that the writer never takes a lock for the gate is relaxed to that.
- **X-torznab-key-view (#1498):**
  - Torznab's key view applies to every caller, sessions included, so imports are left out of Torznab while the index walks its `verified` generation.
  - In Torznab, Adult follows `torznab_adult` (#1485's ruling).
- **X-search-key-cursor (#1497):** a key that sends an older cursor version gets `400 bad_cursor` and starts its search again.

## §2.26 calls (performance; the runner's)
- **The fresh band never ages** (`FreshBand { age: Duration::MAX, burst: u32::MAX }`), on an eight-seed screen of ages 300 s, 900 s and none.
  - On steady overload, no aging stored the most: mean 28,955, which is 8.6 % over a 300 s age and 18.6 % over the FIFO.
  - The backlog median stayed at 20–30 s.
  - The finite-age path is kept and tested.
- **CR-ADM's order with the band:** a background requeue is served next, as CR-ADM meant, from the band's serving end.

## Grants recorded
- **#1497:**
  - `crates/api/src/facets.rs`;
  - `crates/search/src/lib.rs` (re-exports).
- **#1498:**
  - `crates/api/src/search.rs` (`base_query`'s Adult);
  - `crates/api/tests/search_keys.rs` (the flake fix only).
- **#1499:**
  - `crates/pipeline/src/gate.rs`, `crates/pipeline/src/lib.rs`, `docs/metrics.md`;
  - `crates/sources/tests/admission.rs` and `hint_first.rs`: `fresh_band: None` in their harnesses only.

## Notes
- **Follow-up candidates, not sliced yet:**
  - a switch for the fresh band of its own (today it's on with coordinated admission);
  - a restored fetch queue that skips the band, since after a restart the band serves it newest cohort first.
- **#1497's first commit body** uses wording the project's held-finding rules avoid. It describes no held finding, so the history stays as it is.
- **Still open for the next plan record:** CR-COMB's path after round 1, meaning which defaults the release candidate is measured with. B is now its latency ordering.
