# X-va-legal-summary decisions

- **The Legal Notice step shows a summary, with the full text one click away** (owner, 2026-12-22T04:49Z: "Show a summary"; visual audit VA-037; `docs/owner-decisions.md` §2.126, which refines §2.38 and §2.40). The notice itself doesn't change, so `NOTICE_VERSION` stays 6 and nobody is asked again because of this change. What's confirmed and stored is still the notice's version.
- **These words were approved by the owner on 2026-12-22** (to the runner: "Approve the wording"). **Any later change to them goes back to the owner.**
  - The sentence before the points: "This is a short summary. The full Legal Notice is what counts, and what you confirm you have read."
  - The button: "Read the full Legal Notice". The checkbox, unchanged: "I have read the Legal Notice".
  - The points, as `crates/api/src/legal/summary.md` holds them:

    > - **What it does.** Lodestar collects descriptions of torrents from public networks, not the files inside them.
    > - **Your address is visible.** Others on these networks can see your public IP address, or your VPN's. In some places that can lead to complaints from your internet provider or legal trouble.
    > - **Results are unchecked.** They may be unlawful, offensive, fake or harmful. Filters help but make mistakes. Adult material is hidden by default, and Lodestar isn't meant for minors.
    > - **You are responsible.** You answer for how you use it, who you let in and obeying your local law. If others can reach your copy, complaints come to you.
    > - **Your data.** Lodestar stores it on your server and sends nothing to its makers.
    > - **No warranty.** Lodestar comes "as is". As far as the law allows, its makers aren't liable for damages.

  - The owner was told that the summary leaves out the notice's licence, reporting, changes and closing sections (1, 9, 10 and 11).
  - The step says "confirm", not "accept", because the notice says "You don't have to accept anything to run it" (its section 1).
- **The summary is in English only, like the notice** (runner; the owner was told). The sentence, link and checkbox around it are in both languages.
- **The summary can't outlive the notice it describes.** `crates/api/src/legal.rs` holds the approved version and the fingerprints of both texts, and a test fails when any of them changes. Its message says to read the summary against the notice and get the owner's approval, not to update the values. The sections each point comes from are listed beside it, in the tests, and aren't shown to the reader.
- **`GET /legal/notice` gains `summary`.** One answer carries the version, the summary and the full text, so a page can't show a summary beside a different notice.
- **Both places use the same step** (runner): setup, and the page that asks again after the notice changed. That page had only a button, "I have read it, continue". It has setup's checkbox and "Continue" now, and its lead says "confirm" where it said "accept".
- **The full text opens in place,** under the summary, in the same scrolling box as before. It arrives with the summary, so opening it loads nothing, and the tick stays. Settings → About shows the full text only, as before.
- **The checkbox, its error and Continue are always in view,** in a bar at the bottom of the window. It's fixed there, because the step itself starts under the logo and headings. The page starts at the top on this step instead of being centred, so nothing moves when the summary arrives or the full text opens. What takes focus stops above the bar (WCAG 2.4.11).
  - Its height, of the window's: 101 of 568 px at 320 wide (18%), and 157 (28%) with the text at 200%. In a window under 480 px tall the checkbox and Continue share a row: 57 of 390 px on a phone held sideways, and 97 (25%) with the text at 200%.
  - It never takes more than half the window. With an alert in a very short one, it scrolls.
- **Words added around the approved ones:** "Hide the full Legal Notice" on the open button, "Summary of the Legal Notice" for screen readers only, and the lead "Read the Legal Notice, then confirm to continue." where the notice is asked about again. Settings' question before that page says "Confirm the Legal Notice to save" where it said "Accept".
- **"Read the full Legal Notice" is a button,** since it opens the text in place instead of going to another page.
- **When the notice changed meanwhile,** the page that asks again starts the step over, as setup does: focus goes to the new text, and a screen reader hears that it changed.
- **Only a whole notice is shown:** a version, a summary and a text. Any other answer reads "Couldn't load the Legal Notice" with "Try again", and the checkbox stays disabled.
- **The page's head is small on this step** (runner), so the sentence and the start of the first point show above the bar when the step opens: a 64 px logo and the lead in small text, and a 32 px logo with tighter gaps in a window under 480 px tall. Exceptions, where the headings and the sentence alone fill the room:
  - 320 × 256 (1280 × 1024 at 400% zoom);
  - text at 200%: setup at every tested size except 1366 × 1100, and the page that asks again at 320 × 568 and 844 × 390.
- **The user guide** (chapter 2 and its picture) follows once #1644 has merged.
