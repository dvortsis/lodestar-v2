# X-flake-route-teardown decisions

- **The shared `page` fixture lets go of its route handlers when a test ends** (`web/e2e/support/test.ts`), instead of a copy in each spec that needs it; the four copies go. The page may still load in the background then, and a handler between `route.fetch()` and its answer failed a test that had passed.
- **It hides no real error.** An error a handler throws while the test runs still fails it. `harness.test.ts` holds both: a handler still at work at the end doesn't fail its test, and one that throws during a test does.
- **`state-screens` fails or holds a chunk by its module** (`support/chunk.ts`), so no handler of its own fetches every script to find one.
