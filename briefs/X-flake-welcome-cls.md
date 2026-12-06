# X-flake-welcome-cls: the sign-in and setup screens' layout shift on /welcome (blocker B-16)

- **Kind:** web, Opus session. **Branch:** `slice/X-flake-welcome-cls` from fresh `origin/main` (≥ f7e75d90). **PR title:** `X-flake-welcome-cls: Find and fix the layout shift on /welcome`.
- **Owns:** `web/src/routes/welcome/**`, `web/src/lib/features/welcome/**` (or wherever /welcome's screen lives; name it at step 0), `web/e2e/boot-shell.routes.test.ts` (attribution only, see below), `docs/decisions/*-X-flake-welcome-cls.md`. Anything shared (the app shell, fonts, `app.html`, global CSS) needs a step-0 grant.
- **Evidence:** on #1351 (no web changes), `web/e2e/boot-shell.routes.test.ts:200` ("no layout shift on the sign-in and setup screens, where the shell is dropped") measured CLS **0.009** on /welcome against a limit of 0.001. Other runs passed on the same web code, so it's timing-dependent. B-9 (#1341, the shell's status pill) is a different cause: these screens drop the shell.

## The work
1. **Find the cause.** The spec already records layout-shift sources (`state.__shifts` with each node's tag, id, class and rects). Make the failure message print them, then reproduce by stressing timing: CPU throttling through CDP (`Emulation.setCPUThrottlingRate` 4–6×), a slow font or chunk response through route delays, and repeated runs. Name the node that moves and why: a late font swap, a lazily loaded part with no reserved space, the shell being dropped after first paint, or a late auth answer re-rendering the screen.
2. **Fix the cause in the screen**, not the test: reserve the space, render the final layout before first paint, or move the late part out of flow. The guard stays at 0.001.
3. **Prove it:** the spec passes 20 times in a row under the throttling that reproduced the failure, and fails on main's code under the same throttling. Keep the throttled run in the suite only if it adds under about 10 s; otherwise describe it in the PR body.

## Rules
- No fixed sleeps; wait for conditions with deadlines of at least 10 s.
- First-load bytes: run `npm run size:ci`. Any growth on a first-view entry needs the runner's call before you push.
- Tokens only, spacing on the §10.2 ramp.
- **Step 0:** message the runner the cause you found and the fix you plan, with the owns. Wait for `go`.
- Self-review per `.claude/skills/steward/SKILL.md`, then message the runner `ready` with the head sha.
