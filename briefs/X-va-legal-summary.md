# X-va-legal-summary: the Legal Notice step shows a summary, with the full text one click away

**Model:** Opus. **Kind:** core. **Branch:** `slice/X-va-legal-summary` from `main`. **PR title:** `X-va-legal-summary: The Legal Notice step shows a summary, with the full text one click away`. For 1.0, not for 0.6.

**Owner, 2026-12-22T04:49Z:** asked "Should the Legal Notice step show a summary, with the full text one click away?", the owner said "Show a summary" (visual audit VA-037; refines `docs/owner-decisions.md` §2.38 and §2.40).

## What the owner was told, so it's fixed
- People still have to accept.
- The checkbox and Continue are always in view, on a phone too.
- The full wording doesn't change.
- **The owner sees the summary's wording before it ships.**

## Where it applies
The setup step, and the step that asks again after an update raised the notice's version. About → Legal keeps the full text; it may show the summary above it only if that costs nothing.

## First job: the wording, no code
Read `docs/legal/legal-notice.md`, `crates/api/src/legal/notice.md`, `docs/legal/README.md`, §2.38, §2.40 and `crates/lodestar/tests/legal_facts.rs`. Then send the runner:
1. **The summary:** at most about 120 words, five or six short points, in plain words for someone who has never read a legal text. Each point names the notice's section it comes from. It says nothing the notice doesn't, leaves out nothing that a reader would be surprised by later, and gives no legal advice.
2. The sentence that says it's a summary and that the full notice is what they accept; the link's words; the checkbox's words (unchanged if possible).
3. A list of the notice's sections that the summary doesn't mention, with one line each on why.

The runner puts it to the owner word for word. **Write no summary into the product until the runner sends the approved wording.**

## Meanwhile (step 0)
Plan the rest: where the summary lives (beside the notice, versioned with it, so a changed notice can't keep an old summary; a test ties them together), how the full text opens (it must work before sign-in, without JavaScript state being lost, by keyboard and screen reader), what the API adds, what is stored on acceptance (the notice's version, as now), Chinese (say how the notice handles it today). Files in `web/src/lib/features/auth/**` are being changed by another session until its pull request merges: plan now, build there after the runner says so. `crates/api/src/legal*` is free.

## Done when
Tests: accepting without opening the full text works and stores the same version; a raised version asks again; the checkbox and Continue are in view at 320 × 568, 390 × 800 and 1366 × 768, at 200% text too; the summary and notice versions can't drift apart. The usual gates pass, a fresh reviewer and `/security-review` find nothing blocking. Follow `.claude/skills/steward/SKILL.md`; the runner merges.
