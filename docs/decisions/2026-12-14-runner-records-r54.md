# Runner records r54 decisions (#1478)

The runner's calls since r53, flagged to the owner under `docs/owner-decisions.md` §2.19. None reverses or loosens an owner decision, weakens a security decision or changes an owner-set number.

## Slices added to `runner/slices.yaml`
- **X-sec-S7-15** fixes S7-15 (important, integrations), a held finding under M8-SEC-7. It is named by id, severity and surface only, with component-level `owns` (`docs/security/v1/README.md` §5).
- **X-apisec01-fix** fixes APISEC-01 (important, API, from the code review; not held): the Search API key scope reaches no route. Either the read-only search routes take the scope, under Torznab's privacy rules, or the scope leaves the UI and API until they do. The runner rules on which at step 0.
- **X-allowed-hosts-ui** comes from the review of #1476. It adds a Docker and Unraid template field for `LODESTAR_HTTP_ALLOWED_HOSTS`, and a guide section saying a reverse proxy forwards the original Host.
- **X-sources-confirm-polish** comes from the review of #1475. It covers one password check per confirmation in the consent dialog, a narrower account-setting lookup, and the guide's password note.
- **X-sec-S7-15, X-apisec01-fix and X-sources-confirm-polish run one at a time,** because all three own `crates/api/**`.
- **`runner/dashboard.yaml`** places all four under the code-review fixes.

## The 1.0 gates
- **R-v1-cut** waits on X-sec-S7-15, X-apisec01-fix and X-allowed-hosts-ui. A user behind a reverse proxy needs the allowed-hosts setting in the templates and the guide before 1.0.
- **G-v1-security** lists X-sec-S7-15 and X-apisec01-fix, both important.

## Held findings
- **S7-15** gets a row in M8-SEC-7's report (`docs/security/v1/7-integrations-privacy.md`) with id, severity, surface and status only. Its advisory joins the owner's queue item 20, whose list the runner gives the owner directly.
- **The held fixes' own decisions files record the runner's step-0 calls** that a user could notice, as §2.19 refinements. They are flagged to the owner here:
  - `2026-12-14-X-sec-S3-01-08.md`: password prompts for account settings and stored credentials, sharing the confirmation limit;
  - `2026-12-14-X-sec-cr-api.md`: the allowed host names and the sign-in limit;
  - `2026-12-14-X-sec-S3-02.md`: the announcer host and status keys, and a plaintext IRC rule on proxy routes.
