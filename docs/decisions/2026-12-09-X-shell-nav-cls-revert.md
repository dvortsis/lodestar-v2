# Revert X-shell-nav-cls (#1378)

The builder (acting as runner) reverts #1378, which held the boot bar's nav at opacity 0 until the UI face loaded.

- **Why:** its new e2e case "the destinations hold still through boot on a 4x slower CPU" failed on another PR's run after the merge (a shift of 5.35e-5 moving the four links after Search, at about 330 to 490 ms). A fix attempt (#1383, closed) made it fail every time with the same value. Every PR's e2e gate would inherit the flake, for a boot shift (about 9e-5) far under the 0.02 budget.
- **What the attempt showed:** the shift is not the font swap the slice assumed. The value is an exact whole-pixel figure (area × distance = 99,840 px³ at 1440 × 900), which fits Search's link changing width by 8 px (its `gap-2` with the current-page indicator span entering or leaving the flex flow), late in boot, around the app's mount. A font swap gives fractional widths. The trigger isn't found: it needs a run in a real browser that logs the span's computed position and Search's width per frame under 4x CPU, around `Shell.svelte`'s move of `#boot-header`.
- **Next:** X-shell-nav-cls goes back to the queue with this evidence. The spec and the boot-script tests return with the real fix.
