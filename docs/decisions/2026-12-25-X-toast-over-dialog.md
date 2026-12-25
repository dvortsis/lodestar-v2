# X-toast-over-dialog decisions (PR pending)

- **A press on a toast leaves what's open under it open:** a dialog, a sheet, a popover or a menu. Before, it counted as a press outside, and closed the dialog with whatever was entered in it. On `main`, a press on the text closed it with a held mouse, a quick click and a tap alike. A held press or a tap on Dismiss did too, and a quick click on Dismiss didn't.
- **One rule, in the toast** (`web/src/lib/ui/feedback/Toaster.svelte`), and none in the overlays. Bits UI finds outside presses with a listener on the document, so the toast keeps its presses from getting there. That covers every overlay built on Bits UI, new ones too.
- **A press on Dismiss doesn't move focus.** A popover also closes when focus leaves it, so it closed on any press on Dismiss. Focus now stays where it was in the dialog, sheet, popover or menu.
- **The toast's link is still an outside press,** because it leads to another page: what's open closes, as before. Only one toast has a link today: "View", after a search is saved as an alert.
- **The toast's text can still be selected.** So a press on the text takes focus off the field in the dialog, as a press on plain page text does. Tab goes back into a dialog or sheet, and Escape closes whatever is open.
- **Escape is as before:** it closes what's open and leaves the toast.
- **Tests:** `web/e2e/toast-over-overlay.routes.test.ts` holds the mouse for 80 ms and taps, on the text and on Dismiss, over all four, and checks that an outside press and Escape still close them. The eight tests about the toast fail on `main`.
- **`dialogs.routes.test.ts`, "a toast over a modal … closes alone", failed now and then for this fault:** 5 of 200 runs with 12 workers before, none of 200 after.
