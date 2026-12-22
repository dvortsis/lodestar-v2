# X-release-paths decisions

From the 2026-12-22 audit (F-118) and the reviews of #1622 and #1632. Architecture §11 (deployment) and §12 (updates).

- **A tag publishes nothing unless its Unraid templates pull that release.** `package-gate` runs `packaging/unraid/validate.py --release "$GITHUB_REF_NAME"` on tags, as `docs/decisions/2026-12-21-X-aud-unraid-pin.md` asked. Every image and package job needs `package-gate`, so an unpinned tree stops there. Runs that aren't on a tag skip the step.
- **A pull request that changes a script `release.yml` runs, runs `release.yml`.** `update_manifest.py` joins `sbom_version.py` in both places that decide it: the workflow's `pull_request.paths`, and `package-gate`'s own list of files that need packages. Its tests' file is in both too.
- **`sbom_version.py` gives one error line for input that isn't an SBOM's shape:** JSON that isn't an object, a `metadata` or `metadata.component` that isn't one, nesting past Python's limit, or a value of the wrong type further in. Most of these printed a traceback before. The exit status is still 1, the file is left as it was, and the other files on the command line are still checked.
- **Tests: `.github/scripts/test_sbom_version.py`,** run by `package-gate` whenever packages are built:
  - each bad input gives one line, in `set` and `check`, and leaves the file and its folder alone;
  - every `.github/scripts/*.py` named in `release.yml`'s jobs is in both lists, so a script added later can't be forgotten;
  - the pin step is in `package-gate`, on tags, with exactly that command, and the command refuses this tree while its templates pull `:latest`.
- **Not changed:** `ci_changes.py`'s `UNRAID` filter still runs CI's template job only for `packaging/unraid/`. The check at the tag covers a version bump that forgets the pin.
