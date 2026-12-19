# X-search-tokenizer-prefix decisions

On #1556's CI, `tokenizer::tests::any_text_within_budget_is_tokenized_whole` found a text whose tokens under a work budget weren't a prefix of its whole tokens. The bug was already on main. The runner made it a slice of its own (2026-12-18).

## Cause
- **`normalize` picked its path from the budget's prefix of the text, not from the text.** It cuts the text to what the budget can reach (`left × 4` bytes), then chooses one of three paths: ASCII, the per-char path (when the NFC quick check says Yes and there's no half-width kana), or the composing path.
- **A prefix can pass the quick check while the whole text fails it,** because of a later char. The budgeted call then took the per-char path while the whole text took the composing path.
- **The two paths give a run with combining marks different byte ranges:**
  - the per-char path gives each char only its own bytes, and a dropped mark's bytes go to no char;
  - the composing path gives every char the whole run's range.
  - So a token such as `a` followed by a mark had bytes 0..1 under the budget and 0..4 in full.

## What it affected
- **Token text, positions and kinds can't differ.** Every code point with a non-zero combining class is a combining mark that `fold` drops (checked over all of Unicode), so neither path ever gives a different char.
- **Only a token's byte offsets differ,** and only in the one budgeted caller, `doc::path_fields` (file paths sharing `MAX_PATHS_WORK`). The offsets still land on char boundaries.
- **The index's terms and positions are unchanged,** and queries never take a budget. So there's no tokenizer version bump and no reindex.
- **No panic, and no work past the budget.**

## The fix (runner, approved)
- **The path is now chosen from the whole text:** `is_ascii`, the NFC quick check and the half-width check run on all of it. The budget's prefix is then normalized on that path, so every budget takes the same path as the whole text.
- **The uncounted cost:** those checks read past what the budget pays for, at most the whole text (`MAX_TEXT_BYTES`, 16 KiB, a few microseconds).
  - It happens once per budget. A cut always leaves the budget spent, because every char costs at least 2 units and the prefix cut to `left × 4` bytes holds enough chars to cost at least the budget.
  - A call on a spent budget now returns at once and reads nothing.
- **Unbudgeted output can't change:** a whole-text call already took the whole text's path.

## Tests
- **`budgeted_tokens_match_unbudgeted_within_budget`** gains a constructed case of the same kind: a mark that composes with nothing early on, a decomposed `é` at the end, and enough text that the cut is by bytes. It fails on the old code at a cut budget.
- **CI's seed is committed** in `crates/search/proptest-regressions/tokenizer.txt`.
- **`any_text_within_budget_is_tokenized_whole` passes at 200,000 cases locally** (`PROPTEST_CASES=200000`).
