# X-windows-tz decisions (#1596)

Windows ran the digest hour and the update install window in UTC. jiff was built with only `tzdb-zoneinfo`, and Windows has no zoneinfo, so `update::window::local_zone()` couldn't look up the PC's zone and fell back to UTC. The runner approved step 0 on 2026-12-20.

## The fix
- **jiff gets `tzdb-bundle-platform`**, not `tzdb-bundle-always`. The features are `["std", "tz-system", "tzdb-zoneinfo", "tzdb-bundle-platform"]`.
  - On Windows, `tz-system` already asks Windows for its zone (`GetDynamicTimeZoneInformation`) and maps it to an IANA name. The bundled database now lets that name be looked up.
  - jiff lists `jiff-tzdb-platform` only for `cfg(any(windows, target_family = "wasm"))`. So Linux, macOS and the Docker image build exactly as before, and read the system's zoneinfo.
    - `cargo tree -p lodestar -e normal --target x86_64-unknown-linux-gnu` has no `jiff-tzdb`.
    - `web/licenses/rust.json` lists both new crates for `x86_64-pc-windows-msvc` only.
- **`local_zone()` keeps its contract** `(TimeZone, String, bool)`; only its doc comment changes.
- **On Windows, the zone database is the one bundled with the build** (jiff-tzdb 0.1.10). It changes when that crate is updated, not with Windows Update (runner, keep).

## Cost
- **Windows binary: +246,272 B (about 240 KiB).** That's the stripped `x86_64-pc-windows-gnu` release build of a probe that calls `TimeZone::try_system()`: 1,398,272 B before, 1,644,544 B after. Nearly all of it is the bundled data: `concatenated-zoneinfo.dat`, 207,040 B, plus the zone-name table.
- **Linux and the image: no change.**

## Supply chain
- `jiff-tzdb` 0.1.10, published 2026-11-14, and `jiff-tzdb-platform` 0.1.3, published 2025-03-23. Both are Unlicense OR MIT, from jiff's repository.
- jiff 0.2.38 requires `0.1`, so the 1.0.0 releases don't resolve.
- `web/licenses/rust.json` was regenerated (`.github/scripts/licenses.py`), and `--check` passes. `fuzz/Cargo.lock` has no jiff.

## Test
- `update::window::tests::windows_resolves_named_zones_and_the_pcs_own` is `#[cfg(windows)]`.
  - `TimeZone::get("Europe/Berlin")` resolves, with +01:00 in January.
  - `local_zone()` reports the zone as found, with its IANA name.
  - When the PC isn't on UTC, the name isn't the fallback's "UTC". A runner set to UTC checks the lookup only.
- It runs in CI's `test (windows-latest, …)` matrix, which runs `cargo test --workspace` (sharded) on Windows whenever Rust changes. CI needed no change.

## Text
- **The in-app help** for **Digest hour** (en and zh, `settings_insights_digest_hour_help`, granted by the runner) now reads "The hour it is sent (0–23), in the server's time zone. In a container, that's UTC unless TZ is set." The old help's "UTC unless TZ is set" was wrong on Windows.
- **Size (runner, §2.26, 2026-12-20):** `Settings connection messages (on demand)` goes from 4,583 B to **4,672 B**: the measured 4,608 B plus 64 B, rounded up to a multiple of 64. Main measured 4,582 B, and the new help adds 26 B. The runner chose this shorter of two measured wordings; the longer one, naming Windows, measured 4,637 B.
- **The guide:**
  - chapter 4 (the settings table and the install-window bullet), section 5.4 and its takeaway, appendix B (`updates.window`, `insights.digest_hour`) and the glossary's "Install window";
  - Windows uses the PC's time zone, newer than v0.5.1, and v0.5.1 is UTC on Windows.
- **Packaging:**
  - the `TZ` description in `packaging/unraid/lodestar.xml` and `lodestar-gluetun.xml` now reads "Time zone for the update install window and, newer than v0.5.1, the digest hour. Log times stay UTC." (runner review);
  - the worker template says "Not used by a worker today. Log times stay UTC.": a worker runs neither the digest nor the update engine (`cli/worker.rs` doesn't use `update::` or `local_zone`), so `TZ` changes nothing there (fresh review);
  - the `docker-compose.yml` comment and `packaging/docker/README.md` say the same.
  - `packaging/docker/compose.worker.yml` has no `TZ` comment, so it's unchanged.
- **`docs/setup.facts.md`:** its three template `TZ` rows are updated to the new descriptions, so the guide's facts table matches the templates.
