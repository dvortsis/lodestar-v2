# X-flake-notify-dispatch decisions

- **The tests' `claim_alert` claims a delivery and begins it in one write** (`crates/lodestar/src/notify_dispatch.rs`). It made two, and `a_begun_delivery_isnt_sent_again_while_running` calls it while the dispatcher runs. A read of the store between the two found the delivery claimed and not begun, so the dispatcher rightly sent it, and the test failed. Only the test's helper changes.
- **The product isn't affected.** Only a channel's own worker begins that channel's deliveries, each one after reading it.
- **How it was checked:** with the dispatcher's read held inside the gap by temporary pauses, the test failed 40 times in 40 with the old helper, in the order of the failure seen, and never in 40 with the new one. With a dispatcher changed to take begun deliveries, it still fails. The pauses aren't in the change. Without them, under load (24 copies at once), it failed once in 1,600 on `main` and never in 1,600 with the change.
