# X-va-switch-on decisions

The second half of VA-082 of the visual audit (`docs/reviews/2026-12-22-comprehensive-audit/VISUAL_AUDIT.md`), which X-va-theme-gates left open. The runner approved it by message (2026-12-25, `docs/owner-decisions.md` §2.26).

- **A switch that is on has a filled track.** It had the same empty track as one that is off, so only the knob's place and its shade told them apart. The audit asks for the fill (VO-17). Off stays as it was.
- **The fill is the text colour, not the primary.** It matches the ticked checkbox and radio, and the primary stays for actions. The knob is the surface colour. Both have at least 4.5:1 in every theme, the track against the page and the knob against the track.
- **Disabled and on, the track stays filled** at 60%, 2.3:1 or more, so a locked switch shows its state.
- **Forced colours take fills away,** so the knob is drawn by its border, which they keep: solid when on, hollow when off, disabled or not.
- **The knob's box has no size of its own,** only its border of 0.5rem. With a size, a dot of the track showed in its middle at larger text. At 200% text the knob is 32 px, 2 px less than when off.
- **One rule in `web/src/lib/theme/tokens.css`,** so every switch follows it. It adds 34 B to the first load; no limit changes.
- **Owns:** the rule in `web/src/lib/theme/tokens.css`, its tests in `web/scripts/themes.test.ts` and `web/e2e/ctl-geometry.routes.test.ts`, one line in `docs/design-tokens.md` §2, the real-server Alerts picture, its plan entries, this file.
