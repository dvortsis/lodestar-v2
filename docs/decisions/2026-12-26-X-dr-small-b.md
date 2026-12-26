# X-dr-small-b decisions

The other half of the 1.0 design review's small findings: Settings, Insights, Help, Welcome, the Chinese wording, and two choices the runner made. The first half is X-dr-small-a.

- **Outputs → Torznab has a switch for adult torrents** (`content.torznab_adult`; runner). The setting worked, but no screen had it. It is off by default, says the same as the exports' switch and asks the same 18+ question; the server and its defaults are unchanged. Settings → Overview links to it.
- **Two settings that do nothing yet are no longer listed on the Overview** (`content.stremio_adult`, `logging.event_log_errors`; runner). The server still keeps them.
- **Notifications → Email recommends neither TLS nor STARTTLS** (runner). Both encrypt, and which one works depends on the mail server, so the help gives the port that goes with each. "TLS (recommended)" stood beside a default of STARTTLS.
- **Selected text has the theme's own colours:** the filled button's pair, which the theme compiler already holds to 4.5:1 in every theme. The browser's own went as low as 3.3:1.
- **One Chinese name per thing** (runner; `docs/ui-glossary.md` §2 has the names). Crawler, Peer, Companion, Alert, Blocklist, Compare and Serve each had two or three, and so had the crawl's intensity. A test keeps the retired ones out.
- **Numbers under 10,000 are grouped in Chinese** ("1,988"), as the locale formats them and as the full counts beside them already were.
- **"couldn't", not "could not"**, everywhere in the interface, with the other contractions.
- **A new version that this installation can't install itself says what to do** (runner), where it said "Waits for you" with no button: update it with the package manager, change the setting that stands in the way, or update it the way it was installed. They are the words that already stood under Install automatically.
- **No English is left in the Chinese catalogue** (runner). 38 texts of Sources were still in English on the Chinese page. A test now fails on a Chinese message with no Chinese in it, apart from names, units and abbreviations on a short list.
- **On touch, a short text link starts where the text beside it does** (`.target:is(.link, .underline)` in `app.css`). Its 44 px target centred the word, so "Help" stood 7 px in from the edge on every page that has it on touch.
- **"Not available yet" is gone where nothing is coming** (runner). Search's filters say "No counts now" while the index is rebuilt. In Block this, the payload signature isn't offered, because the page doesn't have it, and a release group points to a rule with `group:`.
- **After a change that failed, the adult switches show what the server has:** they read the setting again, because the change may have been saved and only its answer lost. When it can't be read, no switch is shown.
- **The guide's sentences follow in M8-DOC-3b-5,** which has those files (sections 4, 5 and 7, and appendix B): the email words, the Torznab switch, and what the status card says. This slice redraws its pictures.
