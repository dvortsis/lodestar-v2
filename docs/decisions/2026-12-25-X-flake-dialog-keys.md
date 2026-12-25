# X-flake-dialog-keys decisions

Only browser tests change, in `web/e2e/dialogs.routes.test.ts`. Both pressed on while the page still moved. In both, the browser drops the input before Lodestar's code sees it.

## Home, pressed while End still scrolls
- **What failed:** "no blank space under the footer, and the keyboard reaches it all", now and then, with four buttons at 390 px and 200% text. It pressed Home as soon as the dialog was within 1 px of its end, while the browser was still moving it.
- **It's the browser's doing.** In a bare page with none of our code, a Home pressed straight after End was lost 150 times of 150, and never once the scroll had stopped. A reader who presses both at once sees the same on any page.
- **It now waits until the scroll has left the top and stood still for five frames** (10 s at most), then checks that it's at the end, then presses Home.
- **Before and after,** 4 workers: 4 failures in 204 runs of the six cases, then none in 204. The two cases that failed, on their own: none in 200.

## A click on a button that still moves
- **What failed:** "a larger default font size keeps every footer button on screen", once on #1711. The click on "Ask a question" counted as done, and the dialog never opened. `openQuestion` clicked as soon as the sheet was there, while it slid in (300 ms).
- **The click never reached the button.** The press landed on it, the sheet moved on, and the release landed beside it. The browser then sends the click to what holds both. Whenever the button did get the click, the dialog opened (360 tries at two speeds, two text sizes and six moments). A reader who presses a button in a moving sheet can lose the click the same way, as with anything that moves.
- **It now waits for the sheet to stop,** as `openDialog` already did.
- **Before and after:** the test didn't fail here by itself (none in 400, up to 20 workers). With the sheet's movement started 20 to 137 ms late, as on a slow machine, the old way failed 1 time in 200, with the same symptom, and the new way none in 200.
