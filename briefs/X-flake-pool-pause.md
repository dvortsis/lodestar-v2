# X-flake-pool-pause (runner brief, 2026-11-29; for a Duet-owned slot)

- **Slice:** X-flake-pool-pause. Opus, core (concurrency, the sources pool's actor).
- **Branch:** `slice/X-flake-pool-pause` from current `main`.
- **PR title (exact):** `X-flake-pool-pause: The pause test waits for the pause to land before dropping its held answers`
- **Drive the PR with** `.claude/skills/steward/SKILL.md`. **Ready signal:** a PR comment whose first line is `ready <full sha>`. Only the runner merges.

## The flake
- `crates/sources/src/pool.rs`, `pool::pause_cancel::a_finder_dropping_accepted_work_on_pause_costs_no_attempt_or_back_off`, failed on macOS on main (2026-11-28T19:11Z) with "timed out waiting: both cancelled" at the `until` near line 4581. It is fixed once, at the root (CLAUDE.md).

## The runner's reading (confirm it before you build)
1. `handle.set_paused(true).await` only queues `SetPaused`. The test then drops the two held answer senders at once.
2. The actor's `select!` is `biased`, and its `replies.tick()` arm comes before `cmds.recv()`. If a tick is due, `poll_replies` runs first and requeues both cancelled keys (`requeue_cancelled`).
3. The next loop's `dispatch()` then sends them out again while the pool is still unpaused. Lookups go back to 2, and only after that is `SetPaused` applied.
4. The test never answers the new requests, so `lookups == 0` never holds.

## Decide, and say which at step 0
- **(a) Test-only:** after `set_paused(true)`, wait until the pause has landed before dropping `held`, for example with a `handle.snapshot().await` round trip. That's FIFO on the same command channel. Check this really orders after `SetPaused`.
- **(b) Production:** if a requeue can redispatch work while a pause sits unread in the command channel, decide whether that's a real defect. The crawler's pause would then send a few lookups after the user paused.
  - If it is, fix it in the actor (for example, drain pending commands before `dispatch`, or check the pause in the requeue path), and keep (a) as well.
  - Any production change gets the runner's ruling first.

## Rules
- Keep every assertion, and never skip a test. No fixed sleeps: condition waits with deadlines of at least 10 s.
- Show it before and after: the test in a loop of at least 200 runs under CPU load (8 hogs), with failures before and after. Outside 06:00Z–15:00Z only (night rule).
- **Owns:** `crates/sources/src/pool.rs` (the test module; the actor only after a ruling), and `docs/decisions/*-X-flake-pool-pause.md`.
- **Step 0 first** (PR comment `runner question:`, or through the Duet chat): your confirmed root cause and choice (a) or (a)+(b). Then wait for the runner's go.
