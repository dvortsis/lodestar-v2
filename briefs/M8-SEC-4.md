# M8-SEC-4: security review of content safety

Runner brief, 2026-12-04. Opus, read-only review. The method is `docs/security/v1/README.md`, followed exactly. Slot 1.

- **Branch:** `slice/M8-SEC-4` from current main. **PR title:** `M8-SEC-4: Security review: content safety (filter engine, child-safety core, packs, classify, enrichment, weakening)`.
- **Owns:** `docs/security/v1/4-content-safety.md` and `docs/decisions/*-M8-SEC-4.md` only. No code, test or workflow changes (README §2 step 3). Add `runner/slices.yaml` / `runner/dashboard.yaml` edits only for this slice's own ids, if any are needed.
- **Spec:** architecture §20, owner-decisions §1.8, `docs/security/v1/README.md` (§3: any finding in the child-safety core is at least important; §5: content-safety findings stay partly held even after the fix).

## Scope
- **The filter engine** and every path a torrent, file name or enrichment result takes into or around it: ingest from the crawler, sources, importers and workers; search, suggest, counts, facets, exports, outputs, Torznab, alerts and the API.
- **The child-safety core:** that it can't be switched off, weakened or bypassed by settings, config, env, API, CLI, migrations, restore or import; that it fails closed.
- **Packs:** loading, signing or integrity, updates, ordering, and what a malformed or hostile pack can do.
- **Classification and enrichment:** how classify and the enrichment plug-ins feed safety decisions, and what a hostile upstream answer can change.
- **Weakening:** every switch that loosens a filter (Show adult and the rest): who can flip it, how it's confirmed, how it's logged, and whether anything leaks while it's off.
- The README's §1 rule applies: a finding in another surface is still recorded, with the surface it belongs to.

## Known findings
Track Q already holds content-safety findings with fix slices (FILTER-*, APIFEAT-01 and others, by id in `runner/slices.yaml`). Before you rate something, check by message whether the runner already holds it. A finding the runner already holds isn't given a new id; the report names the existing id.

## Step 0
Send the runner (by message) your threat model (README §2 step 4) and the list of entry points you'll read, with the pinned head. Wait for the go.

## Holding findings
- Blocking and important findings are held (README §5). Their detail goes to the runner by `send_message` only. The report carries only the id, the severity, the surface and the status.
- Polish findings go into the report in full.
- No held detail in any file, commit, PR, review or comment. Examples are synthetic. Never write evasion terms, names or patterns beyond what the shipped rules already publish.

## Rules
- Pin the full head at the top of the report. Re-run any test you rely on at that head.
- No CPU load tests 06:00Z–15:00Z. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
