# Runner records r63 decisions

Covers the owner's decisions from 2026-12-19 to 2026-12-22 (`docs/owner-decisions.md` §2.120 to §2.123) and the plan they change. The slice-by-slice history since r62 and the stale-doc corrections come in r64.

## Owner decisions recorded
- **§2.120:** all six build slots run.
- **§2.121:** Duet merged its own build PRs and took the six slots from 2026-12-20, then handed everything back at 2026-12-22T01:49Z. Only the runner merges again.
- **§2.122:** new slices and reviewers launch by model family, so each gets the newest version.
- **§2.123:** "Go with all four", the answers to the runner's questions from the 2026-12-22 comprehensive audit. The audit's report lands separately; this file names its findings by id only.

## Plan changes (`runner/slices.yaml`)
- **CR-R1 is closed as ended, not judged** (§2.112). Round 1 isn't repeated.
- **The 1.0 crawler defaults are qualified before the cut** (§2.123, item 1).
  - **New: X-cr-qual-sheet** (the run sheet and tooling) and **G-cr-qual** (the 24 h run on testerbox).
  - **CR-COMB** depends on G-cr-qual in place of CR-R1 and the experiment host, and promotes the preset that run qualifies. Its note about a second round, and about merging after the cut, is dropped.
  - **R-v1-cut** waits for CR-COMB, so the release candidate carries the defaults that were qualified.
- **R-v1-cut also gains:**
  - X-consent-gate-lift-account (§2.123, item 3);
  - M8-CHAOS-2b and X-funnel-crash-reconcile (below).
- **G-import-50M doesn't gate 1.0,** whenever it runs (§2.123, item 2). Its notes and G-v1's say so.
- **G-v1-vs-bitmagnet** publishes three measures without gating on them (§2.123, item 4).
- **M8-CHAOS-2 is split** (the runner's step-0 ruling, 2026-12-22). Version skew moves to M8-CHAOS-2b, with one granted change to the frozen harness.
- **New: X-funnel-crash-reconcile.** Reading the code at that step 0 suggests that a coordinator crash loses the counts and lease saves made since the last flush, so the funnel can't reconcile exactly. Until this slice lands, the chaos check asserts the predicted gap. G-v1-chaos depends on it and on M8-CHAOS-2b.
- **R-sec-cut takes the next free slot** (F-103: it has been ready since 2026-12-17 and nobody started it).
  - It starts with a private check of which findings reach v0.5.1.
  - The README and chapter 2 notice is replaced when it ships ("update to X.Y.Z, back up first") and stays until 1.0.
  - It doesn't wait for important held fixes (§2.107).
- **Entries for slices already running or in review:** X-regex-tie-order, X-flake-snapshot-clock, X-files-si-floors (#1628), X-index-bytes (#1633), X-bench-open-vocab and X-ci-ok-allowlist (F-107 and F-108). X-pilot-diag (#1634) already had one.
- **Queued small slices:** X-smoke-no-answer, X-release-paths and X-flake-pacer-clock (F-108).

## Process
- **The unsafe-code check runs before every merge, by anyone** (`runner/README.md` "Who merges"): `main`'s own copy of the script, on the merge tree, with no exceptions until unsafe-policy-guard is a required check.
- **`main` requires four checks:** ci-ok, web-ok, e2e-ok and runner-guard. The README had named only ci-ok.
- **Until X-ci-ok-allowlist merges,** the runner reads every job's own conclusion before a merge (F-107).
- **`CLAUDE.md` and `docs/build-plan.md` §1.1 name models by family** (§2.122).

## §2.19 flags (refinements of owner decisions; the runner flags them to the owner)
- **G-cr-qual's pass lines** (§2.123, item 1):
  - a net mean of at least 100 a minute, no hour under 70, p50 at most 120 s in a backlog, p95 at most 600 s without one, and a memory slope whose upper bound is at most 2.0 MiB/h;
  - at a mean of 85 to 100, Aggressive runs alone for 24 h;
  - if both are under 85, the owner chooses between shipping and holding before the cut.
- **No CPU steal limit on testerbox,** because it's a physical machine. CPU contention is recorded.
- **The torrent cache isn't part of the answer on Prowlarr and Jackett.** The runner's question said "two small pieces of work", but the second, X-consent-gate-lift-external, opens the External class, the torrent cache. It stays off R-v1-cut, and the owner is asked separately.
- **The scorecard's other rows still gate 1.0** (§2.123, item 4): search, storage, memory and latency. Memory gates on the run sheet's resident peak under search load, which doesn't depend on crawl speed. Only memory and CPU per stored torrent at the crawl rate stop gating.

## §2.26 calls (performance and UX; the runner's)
- **X-files-si-floors (#1628): accepted before 1.0.** During the one-time index walk after an upgrade (about 4 h at 47M torrents), file-size clauses use the file index, so they can be slow or answer 503 while it's cold.
  - **Conditions:** its decisions file states the window, and #1619's warm-up covers it.
  - **Withdrawn:** a line in the release notes. The slice found that a v0.5.1 install rebuilds its index and never runs that walk, so only installs already on a build of `main` meet it. The slice is checking this against its upgrade test; if it's wrong, the line comes back.
  - **Revisit** if an upgrade run shows 503s beyond the first cold query.
- **X-index-bytes (#1633):**
  - **One schema bump, to v10,** with no feature change. It merges only after index-stats runs on testerbox's kept 50M store, so that one more saving can join the same bump.
  - **The 560 B line is unchanged.** If the index is still over it, the budget goes to the owner.
  - **Not taken:** changing term frequencies (a ranking change) and name-only text (it reverses a query-cost decision in §16).
- **X-bench-open-vocab's CI step only warns** until a real run calibrates it.

## Dashboard (`runner/dashboard.yaml`)
- The new slices are placed, and the roadmap's crawler steps say what's true now. The new-defaults step leads to the 1.0 cut as well as to the v0.6 gate.
- The import, 1.0 and bitmagnet gates' texts follow §2.123.
- X-sec-cr-cmp06 shows as done: its fix merged in #1276, under another slice's title.
- One note's text was cut off at an unquoted `#`; it's quoted now.
- The owner's notes gain the audit, the four answers and the slots' return. The note saying that Duet builds is removed.
