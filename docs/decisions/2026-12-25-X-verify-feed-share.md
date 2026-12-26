# X-verify-feed-share decisions (PR pending)

Imports whose metadata isn't verified get their info dicts fetched beside the crawl (`2026-12-18-X-import-verify-refetch.md`). The runner's ruling there: an eighth of the lookups always, up to a quarter while no crawl key waits. The pool counted both from its own limit of 256 lookups at once. What's scarce is the DHT's lookup slots: 32, or 80 at Balanced with `dht.preset_slots` on. So the numbers missed their own aim, in both directions. This slice corrects them, and with them that file's figures for the share, the feeder's window and the length of a pass.

## What a live run showed

A server with an imported library on 0.6.1, every `dht.*` switch off, after 6.5 hours:

- The DHT's 32 slots were always full: 33,000 lookups, about 1.4 a second. 83,000 keys were waiting.
- The pool asks for up to 256 lookups, so 6.9 million asks were refused for want of a slot, 6.8 million of them retries.
- 128 wanted keys were in flight all the time, and none had a lookup at either reading. About 40 an hour ended; the design says 1 to 4 a second.
- **Why:** a refused wanted key backed off for two minutes and asked again among about 300 crawl asks a second. The pool saw it as below its floor, but had nothing scarce to give it.

With `dht.coordinated_admission` and `dht.preset_slots` on, the same fault turns round: the floor was 32 of 80 slots, so a library took 40% of a busy crawl for as long as any of its imports was unverified.

## Decisions

- **The share is of the lookups that can run at once:** the smaller of the pool's limit and what one finder runs (`finder_capacity`, which the configuration sets to the DHT's slots, whatever the switches). A lookup takes a slot at every open finder, so one finder bounds them.
  - 32 slots: 4 always, 8 at most. 80 slots: 10 and 20. The feeder's window follows, twice the ceiling: 16 or 40 keys instead of 128.
  - The slots are counted at the start, as the permits are. After a live change to a lower intensity the share stays that of the start until a restart.
- **The floor is the real rate.** A crawl with keys waiting never lends, and a live crawl nearly always has some. The runner chose an eighth, after the figures below; a quarter is one constant (`WANTED_FLOOR` in `crates/sources/src/pool.rs`) and its tests.
- **The walk always gets one place in four** of the feeder's window (`WALK_SHARE`; runner). Imports the crawl sees again took every free place first, and on the live run their queue was full: at the lower rate the walk over the rest might never have moved. Sightings take the other three first, and each takes what the other leaves.
  - **After 1.0:** a sighted import that fails is asked for again after a day at the earliest, however often it has failed. Waiting longer each time (three days, then seven) needs a record of failures. The row has none, and the feeder's own memory of 100,000 ids covers about two days at this rate and ends with the process.
- **With coordinated admission off,** a wanted key still gets its share:
  - Refused by a full DHT, it goes back to the front of its queue. No wanted key asks again until a lookup of the pool's ends and frees a slot; then they ask first, as many as are missing from the floor, and those refused wait again. If none ends within 30 s (others may hold the slots), it asks again.
  - A crawl key that's refused waits in its back-off, not in a queue, so the pool took the crawl for idle and lent up to the ceiling. Now one counts as waiting for 30 s after its refusal.
- **What a second peer finder would need:** a choice of which one a wanted key asks. With coordinated admission off, its one lookup could go to the other finder only. The DHT is the only one today.
- **Unchanged:** one lookup a key, sightings before the walk, the permits, and a run without imports. No new setting, no new metric.

## Measured in the simulator

The calibrated live lookup (`live-lookup`), 80,000 crawl keys waiting from the start, 20 minutes, 8 seeds, means a minute after 3 minutes of warm-up. "On" is the switches both arms of round 1 ran with, 80 slots.

| Switches | Library, floor | Crawl lookups | Import lookups | New torrents | Imports verified | Slots used by imports |
|---|---|---|---|---|---|---|
| On | none | 252.3 | 0 | 45.8 | 0 | 0 of 77.3 |
| On | before | 152.8 | 101.6 | 28.2 | 18.6 | 31.8 |
| On | **an eighth** | 221.4 | 31.2 | 40.2 | 5.5 | 10.0 |
| On | a quarter | 197.2 | 57.2 | 36.1 | 10.4 | 18.2 |
| On, highest intensity | none | 812.4 | 0 | 148.7 | 0 | 0 of 247.5 |
| On, highest intensity | **an eighth** | 715.8 | 102.5 | 131.6 | 18.9 | 32.0 |
| Off | none | 76.5 | 0 | 11.5 | 0 | 0 of 30.8 |
| Off | before | 76.3 | 0 | 10.8 | 0 | 0 |
| Off | **an eighth** | 66.9 | 9.6 | 9.9 | 1.7 | 4.0 |
| Off | a quarter | 60.7 | 16.1 | 8.7 | 2.8 | 6.7 |

- **The cost to the crawl** beside a library:
  - switches on, 12% of its new torrents at an eighth and 21% at a quarter; it was 38%.
  - switches off, 14% at an eighth and 24% at a quarter, for a share it didn't give before. (The 6% of "before" is within what the seeds differ by: no import got a lookup.)
- **A pass over 10 million unverified rows** takes about 7 months at an eighth with the switches on (31 lookups a minute, 19 s each), about 4 at a quarter. Off, about two years. The earlier file said 1 to 4 months. A crawl that isn't busy lends up to the ceiling, and the pass is up to twice as fast.
  - **For the guide** (runner): no promise of a full pass. Torrents seen again on the network come first; the rest follows slowly. Beside a busy crawl a million imported torrents take about three weeks at Balanced and about a week at the highest intensity, switches on, and sometimes much longer. Both figures are the simulator's, not a live run's.
  - **Much longer** where the crawl sees many unverified imports again, since those go first: the walk then gets a quarter of these rates.
- The simulator's imports have swarms as often as its other hashes. A real library's share of live swarms differs, so "imports verified" says little about one; the lookups do.
- `verify_feed_share_screen` prints the rows without a library and at the current floor. "Before" and "a quarter" came from the same screen with the old share, and with the constant changed; the highest intensity with `Scenario::intensity` changed.

## Tests

- `the_walk_moves_on_however_many_are_sighted`.
- `the_floor_and_ceiling_are_whole_slots`: a finder smaller than the pool, and the other way round.
- `a_refused_wanted_key_asks_for_the_next_slot_to_free`: not before one frees, not because a crawl key was refused, and by itself in the end; with and without streaming.
- `wanted_keys_borrow_nothing_while_the_crawl_is_refused`.
- `imports_hold_an_eighth_of_a_saturated_crawl` (simulator): beside 80,000 waiting crawl keys, switches off and on, imports hold an eighth of the slots and the crawl the rest.
