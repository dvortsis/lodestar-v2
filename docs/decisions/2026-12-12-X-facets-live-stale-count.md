# X-facets-live-stale-count decisions (#1434)

Follow-up from the review of X-facetshost-resubmit (`docs/decisions/2026-12-12-X-facetshost-resubmit.md`). That slice made the bottom sheet's "Show N results" use a staged query's count only once it settles with no error. With nothing staged the button still read the live store's counts whatever its error, and the live store keeps the last query's counts across queries, so when the first `/facets` for the shown query failed (this refusal, or a 503) the button showed the previous query's total. Architecture §10.4 (the rail), §10.13 (a staged click's feedback), §10.14.

- **The live counts pass the same test as the staged ones.** `FacetsHost` uses the counted store's counts (the staged query's while staging, the live ones otherwise) only once it is loaded with no error. While they load, and after any failure, the button reads "Show … results", the existing wording without a number. Every error counts, as for the staged query, because after any failure the store still holds its last query's counts. This extends the "Show N results" bullet in X-facetshost-resubmit's file to the live counts.
  - **The live region stays silent for the live counts,** as before: it speaks only once a staged query's count settles (§10.13).
  - **What else changes:** while the live counts load (the sheet's first open for a query, or a Show more with nothing staged), the button also reads "Show … results" for that moment instead of the last count. That is the same as the staged case already does, and the count it showed then could be another query's.
  - **The rail is unchanged:** it still shows the live counts under the banner for other errors, and nothing for this refusal.
- **Sizes, runner §2.26 grant (up to +40 B):** 'Facet rail (lazy)' goes from 20,843 B to 20,848 B (+5 B), the size `npm run size:ci` measured. No other limit changes.
- **Decisions headings:** the files of X-results-regex-off-settle, X-facets-regex-off-settle and X-facetshost-resubmit now name their PRs (#1429, #1430, #1432) in their headings, as `docs/decisions/README.md` asks. Nothing else in them changes.

## Tests
- `FacetsHost.test.ts` `shows no count when the shown query’s counts were refused (pattern searches off), not the last query’s` and `… counts failed (a 503), not the last query’s`: after the last query's counts (1,284), the next shown query's counts fail, and the button reads "Show … results" with the live region empty. Both fail on `main`, which shows "Show 1,284 results".
- `FacetsHost.test.ts` `shows the shown query’s count once its counts are in`: the normal case, and a Retry that answers after a failure brings the count back.
