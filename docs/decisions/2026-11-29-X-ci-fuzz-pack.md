# X-ci-fuzz-pack decisions

Draft, pending the runner's step-0 answer on the PR.

- **The fuzz targets run in at most 6 packed jobs, not one job each.** A PR that touches the store or filter started 35 to 58 one-target jobs, each spending about 3 minutes on checkout, toolchain and build for 1 minute of fuzzing. They filled the account's runners, so every other job on every PR queued behind them (runner's throughput review, 2026-11-29T00:20Z). Coverage is unchanged: every selected target still runs for exactly 60 s, with the same seeds and corpus handling.
