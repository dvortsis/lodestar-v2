# X-store-write-lock decisions

**Every store function that changes something takes the write lock when its transaction begins.** Found on 2026-12-29 by the review of X-v07-gates: releasing a held item answered 500, "database is locked", in 3 of 15 runs on a busy machine.

## The fault

- SQLite lets one connection write at a time. The others wait for up to 5 seconds, except a transaction that has already read something: it can't wait, and fails at once.
- Four functions read first, in a transaction that began without the lock: `release`, `release_many`, `release_rule_hashes` and `remove_subscription`. If the crawler was writing at that moment, releasing a held item or removing a list failed. The failed step changed nothing, and it could be tried again.
- `begin_write` in `crates/store/src/lib.rs` exists for this, and its comment says that new writers should use it. These four hadn't been moved to it.

## The fix

- **All ten writers that began without the lock now use `begin_write`.** Six of them write first, so they waited already. They change too, so that one rule holds for all.
- **`pair_key::reset` takes the lock at the start too.** It read first, but it couldn't fail this way: its callers have the file to themselves.
- **A test reads the store's sources** and fails when a function begins a transaction in the old way and isn't on its list. The eight on the list only read, or write to the connection's own temporary tables. A comment alone hadn't kept the rule.
- **The other crates' transactions were checked too:** they only read, or their first statement writes.

## Tests

`crates/store/src/write_lock_tests.rs` holds the write lock on another connection, which lets go once the function waits. With the fix undone, the two that wait fail with "database is locked", as in the review, and the one that reads the sources names the functions.
