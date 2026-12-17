# X-sec-cr-release decisions

Fix for INFRA-01, INFRA-02, INFRA-03 and INFRA-04 (important). Surface: release and CI. INFRA-07 is closed on main. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). The runner made the calls below at step 0 (2026-12-17Z).

## What the release workflow does
- **The image is published in four steps, in one job (`publish`):**
  1. it is built from scratch and pushed by digest, with no tag;
  2. the pushed image list must hold exactly one `linux/amd64` and one `linux/arm64` image;
  3. the pushed amd64 image is pulled by digest and checked: it carries the build date, has no fixture backend, starts healthy, serves the UI, completes setup by token, imports a fixture, answers a search and stops with exit code 0;
  4. the digest gets a build provenance attestation (`actions/attest-build-provenance`, pinned by commit SHA; runner). Right after it, the moving tags are decided (below), and only then are the tags added to that same digest (`docker buildx imagetools create`). Each tag must then resolve to that digest.

  The check step prints the container log (last 40 lines, setup token redacted) only when it fails. A failed step leaves the digest untagged. `publish` keeps its environments (`release` for tags, `nightly` for the nightly) and its need on `package-gate` (runner).
- **Moving image tags (runner):**
  - `:latest` goes to a tag only when no published release without a pre-release part is higher.
  - `:MAJOR.MINOR` goes to a tag only when no published release in that line is higher.
  - A pre-release tag gets only `:X.Y.Z-pre`. The nightly gets only `:nightly`.
  - "Published release" means a non-draft GitHub release whose tag is `v` plus strict semver. The versions that the image's `:latest` and `:MAJOR.MINOR` tags carry (their `org.opencontainers.image.version` label) count too, so a version whose release is a draft at that moment counts as well (`update_manifest.py image-tags`).
- **Manifest floor (runner):** a channel's signed update manifest must list the newest published release that channel receives (Stable: releases without a pre-release part; Beta: all; Nightly: no floor).
  - `freshness.yml` re-signs a channel only when it does. A channel that doesn't is not refreshed, and the run fails.
  - `release.yml`'s manifest job signs a channel's new manifest only when it does. Otherwise the job fails and says to re-run the update manifest job of the newest release's tag first.
  - With no published release for a channel, any manifest passes (`update_manifest.py floor`).
- **`runner_guard.py`:**
  - only release.yml's `publish` may hold `attestations: write`, and in release.yml only `publish` may hold `id-token: write`;
  - `publish` must push by digest with no tags, then check both platforms, check the pushed amd64 image, attest, decide the moving tags and tag, in that order, each step reading its digest, amd64 digest or tag list from the step that produced it.
- **Out of scope:** the image templates' `:latest` default (runner), the approval gates, the update client, or the manifest format.

## What runs where
- **Pull requests:** release.yml's smoke and arm64 builds; the tests of `update_manifest.py` (ci.yml) and `runner_guard.py` (runner-guard.yml).
- **Only on a version tag:** the moving-tag choice, the push by digest, the platform check, the check of the pushed image, the attestation and the tagging (the nightly runs the same steps with `:nightly`), and the manifest floor in the manifest job.
- **Only on a freshness run** (weekly, or dispatched from main): the manifest floor in `freshness.yml`. Between the owner publishing a release and its update manifest job succeeding, a freshness run fails for that release's channels; re-running that job clears it.

## Tests
- `.github/scripts/test_update_manifest.py`, class `ReleaseList`: the floor (newest listed, refused when missing, Stable ignores pre-releases, semver precedence, drafts and other tags ignored, a built manifest for either of two releases, a fix on an older line, no releases, Nightly, a malformed body or release list), and `image-tags` (highest, a fix on an older line, the versions the moving tags carry, a pre-release, drafts and other tags, malformed tags).
- `.github/scripts/test_runner_guard.py`:
  - `Permissions.test_attestations_and_id_token_write_only_in_the_publish_job`;
  - `Release.test_publish_tags_only_the_checked_and_attested_digest`: each of the platform check, image check, attestation, moving-tag and tagging steps moved out of order or removed fails; so do moving tags decided ahead of the build, a build with tags or without push-by-digest, a step that can be skipped, and a digest, amd64 digest or tag list taken from another step.
