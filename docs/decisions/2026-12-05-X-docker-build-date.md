# X-docker-build-date decisions

- **The Docker image records its build date** (architecture §12.2). The Dockerfile's build stage takes `ARG SOURCE_DATE_EPOCH`, which `crates/lodestar/build.rs` embeds. The build context has no `.git`, so build.rs's `git log` fallback can't run there. Empty keeps the old behaviour: no date.
- **One value for every artifact:** `package-gate` outputs `source_date_epoch`, the built commit's time (`git log -1 --format=%ct HEAD`). It must be Unix seconds, else the job fails.
  - The three build-push steps pass it as a build-arg.
  - The tarball and Windows jobs set it in their environment. That's the value their git fallback already gave, now explicit.
  - The same commit always gives the same date, so builds stay reproducible.
- **Each artifact is checked before anything is published.** A fixed-string byte search for the exact value; it reaches `run:` only through `env:`.
  - **Why the search is sound:** the date is only ever parsed, never used as text. At opt-level 3 the optimiser folds that parse into a number and drops the string; a minimal rustc 1.97 `-O3` repro has no copy left. So `system/info.rs` wraps it in `std::hint::black_box`, which keeps one copy of the text in every binary at no cost. `update/mod.rs` stays as it was: one kept copy is enough.
  - The runner granted that one line and its unit test outside the slice's owned paths.
  - Image amd64 (smoke): the binary copied out of `lodestar:smoke`.
  - Image arm64: `build-arm64` now exports the final stage's files (`type=local`) instead of `type=cacheonly`, to read the binary. The stage holds only the binary and two empty folders.
  - Bare binary and tarball, both arches.
  - Windows: the built exe, the exe in the portable zip, and the exe in the MSI, read through an administrative extraction (`msiexec /a`, which unpacks and installs nothing).
  - `publish` needs smoke and build-arm64, and the draft release needs both package jobs, so a missing date stops publication.
- **Side effect: BuildKit also uses the `SOURCE_DATE_EPOCH` build-arg for the image config's `created` time and its history timestamps**, which become the commit time instead of the build time. This makes the image more reproducible. The `org.opencontainers.image.created` label from `docker/metadata-action` is unchanged and still shows when it was built.
