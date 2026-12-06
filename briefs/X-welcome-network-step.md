# X-welcome-network-step (runner brief, 2026-12-06)

**Slice:** X-welcome-network-step. Opus (web, layout stability).
**Branch:** `slice/X-welcome-network-step` from current `main`, after #1355 merges.
**PR title (exact):** `X-welcome-network-step: The setup wizard's Network step keeps its buttons still whatever the check answers`
**Owns:** `web/src/lib/features/wizard/NetworkStep.svelte` and its styles and tests, `web/src/lib/features/wizard/WizardPage.svelte` (layout only), `web/e2e/boot-shell.routes.test.ts` (Network-step cases only), the Welcome entry in `web/.size-limit.mjs` if it moves, and `docs/decisions/*-X-welcome-network-step.md`.

## Source
Found by X-flake-welcome-cls (#1355) and its review, and recorded under blocker B-16:
- A non-reachable answer moves the Network step's Continue by 136–168 px (CLS 0.012–0.021). This predates #1355.
- At 390 px, the `reachable: true` answer moves the Back/Continue row 534→554 px (CLS 0.0022 under CPU 6× with jitter).
- CI's mock answers `reachable: true`, so the guard at 1280 doesn't see the rest. Real users do.

## Do
1. **Attribute first:** measure each answer (reachable, each non-reachable reason, error, slow) at 1280, 768 and 390 px, and print the shifting nodes.
2. **Fix the cause:** the step's result area must not push the buttons. Reserve the result's space while checking, or put the result where growth moves nothing below it. Use tokens only and steps on the §10.2 spacing ramp. Keep it accessible: the result is still announced, and focus doesn't jump. Prefer the smallest change. The earlier rule was to reserve only if it costs at most one line of blank space; otherwise propose another layout at step 0.
3. **Guard:** add e2e cases per answer at 390 and 1280, using a mocked network check (not CI's default example), at the 0.001 threshold. They must fail on main's NetworkStep (mutation-check them). No fixed sleeps.
4. **Size:** a §2.26 call if the Welcome route grows by more than about 100 B. First view unchanged.

## Step 0
Send the runner your measurements and the layout you propose before building.

## Size
Under 400 lines.
