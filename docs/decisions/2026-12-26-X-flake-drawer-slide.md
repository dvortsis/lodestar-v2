# X-flake-drawer-slide decisions

- **`animationsEnded` also waits for a transition that is about to start.** The drawer uses Svelte's own transition (`in:`), which begins with a placeholder of no length and starts the slide a moment later. A test that asked in that moment heard that nothing was moving, and measured the drawer half-way. The placeholder is only there until the slide starts, so the wait now counts it as moving.
- **The drawer's tests use that one helper.** Four files had a copy of the wait, all with the same gap. The other tests' own waits stay: they don't open this drawer, the only place in the app with a transition of Svelte's, and CSS animations have no such gap.
- **The three specs that run axe by themselves wait too** (runner), so every accessibility check does.
- **Tests only.** The app doesn't change.
