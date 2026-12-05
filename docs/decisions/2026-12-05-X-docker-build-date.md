# X-docker-build-date decisions

- **The Docker image records its build date** (architecture §12.2). The Dockerfile's build stage takes `ARG LODESTAR_BUILD_EPOCH` (no default). The cargo build exports it as `SOURCE_DATE_EPOCH`, which `crates/lodestar/build.rs` embeds, but only when it's non-empty. The build context has no `.git`, so build.rs's `git log` fallback can't run there. Unset keeps today's behaviour: no date, and nothing else changes.
- **One value for every artifact:** `package-gate` outputs `source_date_epoch`, the built commit's time (`git log -1 --format=%ct HEAD`). It must be Unix seconds, else the job fails.
  - The three build-push steps pass it as the `LODESTAR_BUILD_EPOCH` build-arg.
  - The tarball and Windows jobs set it in their environment. That's the value their git fallback already gave, now explicit.
  - The same commit always gives the same date, so builds stay reproducible.
- **Each artifact is checked before anything is published.** A fixed-string byte search for the exact value; it reaches `run:` only through `env:`.
  - Image amd64 (smoke): the binary copied out of `lodestar:smoke`.
  - Image arm64: `build-arm64` now exports the final stage's files (`type=local`) instead of `type=cacheonly`, to read the binary. That writes the final stage's whole filesystem (the distroless base and the binary) to the runner's temp folder.
  - Bare binary and tarball, both arches.
  - Windows: the built exe, the exe in the portable zip, and the exe in the MSI, read through an administrative extraction (`msiexec /a`, which unpacks and installs nothing).
  - `publish` needs smoke and build-arm64, and the draft release needs both package jobs, so a missing date stops publication.
  - **Why the search is sound:** the date is only ever parsed, never used as text. At opt-level 3 the optimiser folds that parse into a number and drops the string; a minimal rustc 1.97 `-O3` repro has no copy left. So `system/info.rs` wraps it in `std::hint::black_box`, which keeps one copy of the text in every binary at no cost. `update/mod.rs` stays as it was: one kept copy is enough.
  - The runner granted that one line and its unit test outside the slice's owned paths.
- **Why not a `SOURCE_DATE_EPOCH` build-arg (runner review of #1318):**
  - **BuildKit treats that name specially.** It stamps the image config, its history and every `WORKDIR` op with the value. `WORKDIR /src/web` comes before `npm ci`, so the web stage would lose its layer cache on every commit.
  - **An `ARG SOURCE_DATE_EPOCH=` with an empty default breaks a plain build.** It sets the variable empty, and the clang behind `zig cc` refuses that ("must be a non-negative decimal integer"), so ring, SQLite, zstd and mimalloc wouldn't compile.
  - A project-named arg avoids both. Image timestamps stay as before: BuildKit's own defaults, and the `org.opencontainers.image.created` label from `docker/metadata-action`.
