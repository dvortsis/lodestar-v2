# X-about-support decisions

The owner asked on 2026-12-25: "Add an 'About' page with the version info, link to the repo, donation widget, etc. Keep the page beautiful and unobtrusive." Settings → About already had everything except support, in one long technical list. The new order and the support line are in `docs/architecture.md` §10.10.13.

- **Ko-fi opens in a new tab** (owner, 2026-12-25, to the runner: "Open Ko-fi in new tab"). The owner had supplied Ko-fi's embed code and chose the link instead:
  - Lodestar's pages load nothing from other sites, and the Content-Security-Policy stays as it is.
  - Lodestar is usually opened over plain http. Someone paying in a form inside such a page couldn't check where it really comes from.
- **Support is a voluntary thank-you** (runner). The sentence promises nothing in return: no features, downloads or priority. It stands in one place, which the settings search finds, with an ordinary button in no accent colour.
- **Only the project's own build shows it** (runner). A fork's build names another repository, so it doesn't ask for money in the owner's name. The address is fixed in the code, not read from the server. The settings search doesn't know the build's repository, so its entry is called "Support this project" (runner), which is true in a fork too; there it leads to About's top.
- **What people come for is first; technical details are last and folded.** Nothing was removed. The file-system warning stays outside the folded parts. The parts are plain `<details>`: Chromium 159's own find in page opens one and scrolls to the match (tried on 2026-12-25 with Ctrl+F on a small page with the same markup).
- **"Report a problem" is among the first links** and opens the report under Diagnostics, where the text can be read before anything is sent.
- **No new place in the navigation** (runner). About stays in the More menu and in Settings, and the settings search finds it by "version", "support", "donate" and "Ko-fi".
- **The version is one step smaller than the page's title** (20 px under 28 px), since X-va-page-frame gave About a visible title and two equal headings competed. It still reads "Lodestar 0.6.1", which the guide tells readers to look for.
