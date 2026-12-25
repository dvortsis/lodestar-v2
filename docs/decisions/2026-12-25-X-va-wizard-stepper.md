# X-va-wizard-stepper decisions

VA-038 of the visual audit (`docs/reviews/2026-12-22-comprehensive-audit/VISUAL_AUDIT.md`), with VO-16's stepper. The runner placed it for 1.0 on 2026-12-25 (`docs/owner-decisions.md` §2.26).

- **The first-run wizard says where you are in one line,** "Step 4 of 12 · Network check", at every width. Under it is a row of numbered marks. From 640 px the list named all twelve steps with their states, which took five uneven rows.
- **The marks stay:** done, skipped, current and not yet have their own shapes, so a skipped step can still be seen. At normal text size they fit one row from 640 px and take two on a phone.
- **A screen reader hears what it did before:** the list, with each step's number, name and state. The line is hidden from it, because the list says the same.
- **The three steps on the setup page** (Legal Notice, Setup token, Admin password) keep their own short list.
- **Owns:** `web/src/lib/features/wizard/WizardPage.svelte` and its messages and test, `web/e2e/wizard.keyboard.test.ts`, the `welcome` pictures, its plan entries, this file.
