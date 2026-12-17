# X-crfix-main-red: main's CI back to green

Runner brief, 2026-12-17. Opus, core (cluster protocol parser, untrusted input). Slot 2.

Main's push CI (`CI` on be13fe8f) fails two jobs. PR CI doesn't run either the way main does, so both reached main.

1. **`test (macos-latest, bins)`:** `crates/lodestar/src/config.rs` (~1631) and `crates/lodestar/src/logging/file.rs` (~2417) call `rustix::fs::mknodat`, which rustix doesn't provide on macOS. It's red on main since 2026-12-17T07:05Z.
   - Fix it so the tests build and run where the call exists, and the macOS build compiles. Gate on the target, or use a call rustix offers on macOS.
   - Don't weaken what the tests check on Linux.
   - Run the `bins` shard's build for `aarch64-apple-darwin` locally with `cargo check --tests --target` if the toolchain can, or state why not.
2. **`fuzz (shard 4)`, target `cluster_frame`:** libFuzzer reported out-of-memory, `malloc(8519696)`, under `-malloc_limit_mb=8` (`fuzz/options.tsv`), on a 15-byte input. Base64 `ASa1L/1bYAQ5AQAAvR+G`; bytes `[1, 38, 181, 47, 253, 91, 96, 4, 57, 1, 0, 0, 189, 31, 134]`.
   - The target's own doc says decoding never passes the size caps: `MAX_MESSAGE` and `MAX_WINDOW_LOG` are both 2^20 in `crates/cluster/src/frame.rs`. So an 8 MiB-plus allocation is a defect, not a limit to raise.
   - Find what allocates it, bound it by the caps, and keep `malloc_limit_mb` at 8 unless step 0 shows the caps themselves need more (then ask).
   - Add the input to `fuzz/seeds/cluster_frame/`, plus a unit test in `crates/cluster` that decodes it under the caps.

- **Branch:** `slice/X-crfix-main-red`. **PR title:** `X-crfix-main-red: <title>`.
- **Owns:**
  - `crates/cluster/**`
  - `fuzz/options.tsv` and `fuzz/seeds/cluster_frame/**`
  - in `crates/lodestar`, only the two test sites above and their `#[cfg]` lines (X-sec-S4-lists-api holds the rest of `crates/lodestar/src`)
  - `docs/decisions/*-X-crfix-main-red.md`

  Ask the runner before editing anything else.
- **Step 0:** reproduce both (the fuzz case with `cargo +nightly fuzz run cluster_frame <file> -- -malloc_limit_mb=8`) and name the allocation site. Then reply to the runner with the plan before coding.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, `cargo test -p lodestar-cluster`, and the lodestar tests you touch. No fixed sleeps. If a dependency changes, check `fuzz/Cargo.lock` (CI runs it `--locked`). Run `/security-review` on the cluster change.
- **Process:** follow `.claude/skills/steward/SKILL.md`; send `ready <PR> <full sha>`. The runner merges.
