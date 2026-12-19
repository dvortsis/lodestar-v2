# X-sig-variants-index: index each payload signature variant

Search index work: the index holds a torrent's payload signature (`Node::Sig`, `crates/search/src/compile.rs`), and the filter's CS-8a check also uses the by-flags variant (`payload_sig_by_flags`, `crates/classify/src/payload.rs`). This slice puts the by-flags variant in the index too, so a `sig:` lookup and the put-aside on a signature change reach torrents by either variant. The runner sends the background by message. Core search and filter work: Opus.

- **Branch:** `slice/X-sig-variants-index` from the latest `main`. PR title `X-sig-variants-index: <title>`.
- **Model:** Opus. A fresh Opus reviewer before ready.
- **Spec:** #1567's decisions file (X-sig-change-aside), architecture §6 (the index) and §20 (filters), `runner/standards.md`.
- **Owns (the runner confirms at step 0):** the search index's signature field and its writer (`crates/search/**` as needed), the index generation bump and re-index path, the API's signature-change put-aside where it queries the index (`crates/api/src/filters.rs`, the put-aside lines only), their tests, `docs/metrics.md` rows if any, and `docs/decisions/<date>-X-sig-variants-index.md`. Not `crates/store/src/rules.rs`, `snapshots.rs`, `pairs.rs` or `crates/pipeline/**` without a grant.
- **Measure:** the re-index this needs at 1M (and projected at 50M), its index-size growth, and the `sig:` query's latency, against the §3 budgets.
- **Step 0:** reply with the index change, the generation and re-index plan (what a running server does while it re-indexes), the measurements' method, owns, the test plan and the size. Write no code before the ruling.
- Follow `.claude/skills/steward/SKILL.md`. Send `ready-local` before the first push. The runner merges.
