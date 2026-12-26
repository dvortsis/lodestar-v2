# X-flake-drawer-slide decisions

- **`animationsEnded` also waits for a transition that is about to start.** The drawer uses Svelte's own transition (`in:`), which begins with a placeholder of no length and starts the slide a moment later. A test that asked in that moment heard that nothing was moving, and measured the drawer half-way. The placeholder is only there until the slide starts, so the wait now counts it as moving.
- **The drawer's tests use that one helper.** Three of them had a copy of the wait, all with the same gap. The other tests' own waits stay: what they wait for are CSS animations, which have no such gap.
- **The three specs that run axe by themselves wait too** (runner), so every accessibility check does.
- **Tests only.** The app doesn't change.
