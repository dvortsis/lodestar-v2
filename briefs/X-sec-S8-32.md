# X-sec-S8-32: update fix (S8-32)

Runner brief, 2026-11-29. Opus, core, security-sensitive. A held finding from M8-SEC-8 (blocking, Windows host). The detail comes to the session from the runner by message only (`docs/security/v1/README.md` §5). Nothing in this brief, the PR, commits, code comments, test names or the decisions file describes the flaw or how it could be used; they say only what the code now does.

- **Branch:** `slice/X-sec-S8-32` from current main. **PR title:** `X-sec-S8-32: update fix (S8-32)`.
- **Owns:** `crates/update/**` and `docs/decisions/*-X-sec-S8-32.md`. Anything wider goes to the runner first.
- **`unsafe`:** the workspace forbids it outside the store and network-policy (owner-decisions §2.35, §2.90). A design that needs new `unsafe` goes to the runner at step 0 and then to the owner. Prefer a design that needs none.

## Step 0
Send the runner (by message) the design: what changes, why it closes the finding, the tests (Windows CI included), and the estimate. Wait for the go.

## Rules
- Tests assert the invariant in general terms, with no reproducer.
- Workspace fmt, clippy `-D warnings`, the crate's tests, and the Windows jobs green. Condition waits of at least 10 s, no fixed sleeps. No CPU load tests 06:00Z–15:00Z.
- Follow `.claude/skills/steward/SKILL.md`. `/security-review` and a fresh unanchored reviewer before ready. Message the runner `ready <PR> <full sha>`. The runner merges.
