# X-docker-cache-lock decisions (#1353)

Fixes blocker B-17. Main's scheduled Release run on 71542b3d (2026-12-06T11:48Z) failed in "publish (amd64 + arm64)". The image build is described in `docs/architecture.md` §11.

## The cause
- **What happened:** the image build's two platform stages, `linux/amd64` and `linux/amd64->arm64`, ran `cargo install --locked cargo-zigbuild@0.24.0` at the same moment. Both had `/usr/local/cargo/registry` mounted as one shared cache.
  - Both downloaded `semver v1.0.28` 1 ms apart.
  - One failed opening its `.cargo-ok` marker with "File exists (os error 17)".
  - The stages split at step 2/10 because of `ARG TARGETARCH`.
- **Why they collide:** a BuildKit cache mount defaults to `sharing=shared`, so concurrent steps of one build (here, the two platforms' stages) write the same directory at once. Cargo's own `.package-cache` lock sits at the `$CARGO_HOME` root (`/usr/local/cargo`), outside the mounted folders, so each stage holds its own lock and nothing coordinates them.
- **Why now:** the 2026-12-05 run was green, but neither cargo step ran in its publish.
  - Commit 9bfe7c33 (2026-12-05T21:22Z) changed `publish` in `release.yml` from `cache-from` (the layers the smoke and arm64 jobs had cached) to `no-cache: true`.
  - So every nightly and tag publish now builds both stages cold on a fresh builder, and both reach the same crates within milliseconds.
  - The 12-06 run was the first publish after that change. (The Dockerfile also changed in between, fea6e1fb and 9bab3a68, which add the build date, but not in the cargo steps.)

## The change (runner's ruling: `private`)
- **Every cargo registry and git cache mount gets `sharing=private`:**
  - `/usr/local/cargo/registry` and `/usr/local/cargo/git` on the `cargo install cargo-zigbuild` step;
  - the same two on the `cargo zigbuild` compile.
- **What `private` does:** BuildKit gives a step that finds the mount in use a fresh instance of its own. The two stages never write one registry at the same time, so the race can't happen, and neither stage waits for the other.
- **Not changed:**
  - **The target mount** (`id=lodestar-target-${TARGETARCH}`) is one per architecture already.
  - **`/tmp/zigbuild-target`, `$CARGO_HOME/bin` and rustup** are layer paths, not mounts.
  - **`/root/.npm`, the web stage:** it has no per-target argument, so BuildKit builds it once for both targets. The failing log shows only `[linux/amd64 web 5/7]`.
- **Why not `locked`:** `locked` makes the second stage wait for the first, for the whole of each step. The compile step holds the registry while it runs, so the two platforms' compiles would run one after the other on every publish.
  - On 2026-12-06 a single-architecture cold build took about 11.5 min (the smoke's build 12:10:04–12:21:13Z; the arm64 build 12:09:39–12:21:07Z), so `locked` could add up to about that to every publish (less in practice, since both compiles share the runner's CPUs).
  - `private` costs only a second download of the crates when both stages need the mount at once. In CI the mounts carry nothing between runs either way: each job gets a fresh builder, and publish uses `no-cache`.
  - On a long-lived local builder, `private` can keep more than one copy of the registry. That's disk, not correctness.

## Proof
- **This PR's CI:** it touches `packaging/docker/`, so `release.yml` runs `smoke (linux/amd64)` and `build (linux/arm64)`. Those show the `sharing=private` syntax parses and each single-architecture build still passes. They don't show the race is gone: each builds one platform in its own builder.
- **The fix itself:** only "publish (amd64 + arm64)" builds both platforms in one builder. That's the next Release run on main: a manual dispatch right after merge, or the nightly, whose 03:17Z schedule has been starting hours late.
- **The evidence over time:** with the window open on every cold publish, the old Dockerfile could fail any of them, so a run of green publishes is the evidence that no `os error 17` comes back.
- **Not run here:** a local multi-architecture build. It's a heavy CPU load, and `docs/owner-decisions.md` §2.89 bars CPU load tests between 06:00Z and 15:00Z.
