# Runner records r55 decisions (#1484)

The runner's calls since r54, flagged to the owner under `docs/owner-decisions.md` §2.19. None reverses or loosens an owner decision, weakens a security decision or changes an owner-set number.

## Slices added to `runner/slices.yaml`
- **X-sec-S7-15b** takes the polish from the review of #1480. The polish is held with S7-15, so the slice is named by id, severity and surface only, with component-level `owns` (`docs/security/v1/README.md` §5).
  - It gates R-v1-cut, as S3-09 and S3-10 ride with S3-02 (runner records r53), so the release meets §2.98's "no open held findings". It doesn't join G-v1-security, which covers blocking and important findings.
  - `runner/dashboard.yaml` places it under the code-review fixes.

## Refinements a user could notice
Each was the runner's call at step 0 or in review, and each is recorded in its slice's own decisions file:
- `2026-12-14-X-sec-S3-03.md`: on Linux, a plugin's or companion's interface route reads down when the interface has no usable address, as the crawl's interface does.
- `2026-12-14-X-sec-S7-15.md`: editing a download client's or Torznab's address clears its saved password or API key unless the same save sends it again. An equivalent spelling of the address keeps it. Notifications keep their binding by scheme, host and port.

## Also recorded, not a §2.19 flag
- `2026-12-14-runner-blank-allowed-hosts.md` (#1483): a blank `LODESTAR_HTTP_ALLOWED_HOSTS` counts as unset, so a container template's empty field doesn't override the settings file.
