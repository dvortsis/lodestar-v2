# The 1.0 gates: who, where, how, and in what order

For the runner and its sessions. It starts at the cut of `release/v1.0` and ends at the tag `v1.0.0`. The cut itself is in the [release runbook](release.md#cutting-the-release-line), the owner's part in [release-day.md](release-day.md).

Each limit names its source: a decision, or, for the crawler's own limits, constants in the code. Where a limit is missing, it's under [Questions](#questions), not filled in.

## The gates

Each one records its result under `docs/gates/v1/<gate>/`, with the commit it measured. "GitHub" means GitHub's own machines: those gates can all run beside each other and beside testerbox. "Beside others" is about the machine in the third column.

| Gate | Who | Where | Method | Takes | What decides | Beside others |
|---|---|---|---|---|---|---|
| G-v1-ci | runner | GitHub | The release pull request's own run (it's the only one with the browser suite), then `ci.yml`, `web.yml` and `macos-nightly.yml` by hand on the same commit. The tag's run is `release.yml`'s part | 1 to 2 h | all green, no baseline drawn again | yes |
| G-v1-relevance | runner | GitHub, testerbox | `ci.yml` and `gates-v1.yml` check the two committed sets; the figures on real torrents are [the comparison's](v1-testerbox/bitmagnet.md) | with those | [plan §5 RQ2](../plan/2026-11-06-m8-hardening.md); the real ones are only reported | yes |
| G-v1-chaos | runner | GitHub | `gates-v1.yml` by hand | about 2 h | its summary: every seed passed | yes |
| G-v1-security | review sessions, runner | GitHub, sessions | `gates-v1.yml` by hand for the fuzzing; a review of what changed since each of M8-SEC-1 to 8, by [its method](../security/v1/README.md) | 8 h or more for the fuzzing | nothing blocking or important open; fuzzing clean | yes |
| G-v1-audits | a session | GitHub, the 24-hour run | [below](#g-v1-audits) | 1 h beside CI's | [below](#g-v1-audits) | yes |
| G-v1-ui | a session | GitHub, one quiet machine | [below](#g-v1-ui) | about 4 h | [below](#g-v1-ui) | yes, but not the frame rate |
| G-v1-design | a session | a session with a browser | [M8-DR's method](../review/v1/README.md), on what changed since `9b9d403fa`, and the cold walk's findings | half a day (an estimate) | nothing blocking | yes; after the cold walk |
| X-coldstart-walk | a fresh session | testerbox, behind its VPN | [its sheet](v1-testerbox/walk.md) | 1 to 2 h (an estimate) | its findings are placed | **no** |
| G-m6 | **owner** (Windows and Unraid), runner | the owner's PC and Unraid server, GitHub | [below](#g-m6) | about 1 h for each installation | [below](#g-m6) | yes |
| G-v1-windows | **owner** | the owner's Windows PC | [its page](../soak/v1-windows.md) | 26 h | the four lines at its top | yes, but no crawl test on the same PC |
| G-v1-crawler, G-v1-soak-linux | testerbox | testerbox | [the 24-hour run](v1-testerbox/crawl.md) | 26 h | [its table](v1-testerbox/README.md#what-the-24-hour-run-has-to-show) | **no** |
| G-v1-vs-bitmagnet | testerbox | testerbox | [the comparison](v1-testerbox/bitmagnet.md) | 3 to 15 h | [its table](v1-testerbox/README.md#what-the-comparison-has-to-show) | **no** |
| G-v1-10m | testerbox | testerbox | [the 10M benchmark](v1-testerbox/bench.md) | under 1½ h with the kept library, else 4 to 6 h | its summary says `pass` | **no** |
| G-v1 | runner | | every row above green, M8-DOC-4 and M8-DOC-3b-5 on the line | | | |

**Also due on the candidate, though no gate** (the runner's handover of 2026-12-28): the companions' pins looked at again, a short run with one real worker (its memory against 256 MB), and a trial with a real Prowlarr, which always asks for a login.

**After a fix on the line,** [plan §5 RQ4](../plan/2026-11-06-m8-hardening.md) says which gates run again. A change to texts alone repeats none.

**The browser suite may not run for such a fix.** On a pull request it runs only when a file changed that `E2E` in `.github/scripts/ci_changes.py` lists: `web/`, `crates/api/` and a few others. Otherwise `e2e-ok` is green without it. The runner then starts `e2e.yml` by hand on the branch, with `update_snapshots` off. That runs every theme, the pseudo-locale and the tests against a real server, but not the pull request's own parts (`core`, `matrix` and the rest) or Lighthouse, which GitHub runs only for a pull request.

## The order of the days

**On `main`, before the cut.** Each of these finds a fault while it's still cheap:
- the 10M benchmark, the comparison's steps 1 to 4 and the dry run of the 24-hour run ([list](v1-testerbox/README.md#before-the-candidate-exists));
- `gates-v1.yml` by hand on `main`, with the fuzzing. The weekly run leaves the fuzzing out;
- the audits' tests and what's missing among them ([below](#g-v1-audits)), and the frame rate;
- **a first cold walk with the image `:nightly`,** with the guide of `main`, on testerbox when it's free;
- once CR-COMB is in, an hour of the Windows test with the nightly's MSI, to see that its collector fits 1.0's crawler settings;
- the release pull request's texts, ready as a branch.

**From the cut to the final tag:**

| When | testerbox | GitHub and sessions | Owner |
|---|---|---|---|
| The line is created | nothing: the bench loop is paused by hand, and the runner cancels the benchmark that this push queues | the release pull request and its CI | 2 min |
| Its head is reviewed | | on that head: `gates-v1.yml`, `ci.yml`, `web.yml`, `macos-nightly.yml`, all-themes three times; the reviews for security and audits | |
| All of that is green | | | the script for `v1.0.0-rc.1`, approvals 1 to 3, about 1 h |
| The images are public | **the 24-hour run,** 26 h | | installs the candidate on Unraid and from the MSI (G-m6), then starts the Windows test, 26 h |
| It has passed | the cold walk, 1 to 2 h | | |
| It's done | the comparison, 3 to 15 h | the design review, which reads the walk's report | |
| It's reported | the 10M benchmark, started by hand | the gates' records | |
| Every gate is green | | `release_ready.py v1.0.0` | the script and four approvals for `v1.0.0`, about 1 h |

- **About 1½ to 2 days from the candidate to the final tag,** if nothing fails. On testerbox that's 26 h, then 1 to 2 h, 3 to 15 h, and 1½ h (or up to 6 h if the benchmark's library has to be built again): 32 to 49 hours. Everything else fits beside it.
- **The cold walk may go earlier,** wherever testerbox is free: before the 24-hour run, or after the comparison. It never runs beside another test.
- **The 10M benchmark counts only on the candidate's commit** (runner, 2026-12-29). The script's push queues one, but GitHub drops a job that waits 24 hours, and the 24-hour run alone takes longer. So the runner starts it by hand on the release line when testerbox is free.
- **Why the long GitHub checks run before the tag:** the owner's script tags the pull request's head, so they test the very commit that becomes the candidate. A fault costs a push, not a version number. `release_ready.py` waits for a run of the four checks that is still going, and a red one stops it.
- **What only the candidate can show:** the published image and its digest, the installers as built by the tag's run, and a first installation from them.

## Installing the candidate

The templates and the guide on the line already say `1.0.0`. **Neither the image `:1.0.0` nor a link with `v1.0.0` exists before the final tag.** They stay like that, so that the final version can go on the candidate's own commit. To install the candidate:

| Form | What to use |
|---|---|
| Unraid | The template from `https://github.com/dvortsis/lodestar-v2/raw/v1.0.0-rc.1/packaging/unraid/lodestar.xml`. In the form, set **Repository** to `ghcr.io/dvortsis/lodestar-v2:1.0.0-rc.1`. The icon stays empty until 1.0.0 is out |
| Docker Compose | The `docker-compose.yml` of the tag `v1.0.0-rc.1`, with `image:` set to `ghcr.io/dvortsis/lodestar-v2:1.0.0-rc.1` |
| Windows, MSI | **`lodestar-1.0.0-x86_64.msi`.** The file name has no `rc`, for any candidate and for the final version. Keep each in a folder of its own, and tell them apart by their SHA-256 |
| Windows, portable | `lodestar-1.0.0-rc.1-x86_64-windows-portable.zip` |

- **The images are public after approval 3.** The Windows files are in the draft on the releases page, which shows only to someone signed in with write access. No session without that access can fetch them.
- **The candidate's guide:** `https://github.com/dvortsis/lodestar-v2/blob/v1.0.0-rc.1/docs/user/README.md`.
- **To see which one runs:** **Settings → About** and `lodestar --version` say `1.0.0-rc.1`.
- **A second candidate** installs over the first, and the final version over either.

## Methods for the gates that had none

### G-v1-ui

On the candidate's commit. The evidence is a list of the runs and one table with the measured numbers.

1. **Numbers against the data (analytics-validation).** The matrix is in [G-m5a's decisions](../decisions/2026-11-01-G-m5a.md): one row for each point of architecture §10.17, with its test. Check that every named test still exists and ran green in the pull request's `CI`, `Web` and `E2E`. Do the same for the cases the UI review asked for (the strip, the funnel, the segments and each stage page): `crates/lodestar/tests/analytics_validation.rs`, `web/e2e/insights.fixture.test.ts` and `web/e2e/insights-stages.routes.test.ts`. The fixture test runs only at night or by hand, in step 3's runs. A point without a green test fails the gate.
2. **Reporting overhead.** The job `reporting overhead (§3)` in the `ci.yml` started by hand. Its limits are §3's: search p95 at most 5 % slower, ingest at most 2 % slower, rollups at most 50 MB a year. The job is red otherwise.
3. **Every theme, three times.** Start `e2e.yml` by hand on the commit's branch with `update_snapshots` off. Start the next only when the last has ended: GitHub keeps one waiting run for a branch and drops the others. All three green, and M8-THEME's tracking issue closed (plan §5 RQ5).
4. **The page budgets of §10.1.** `npm run size:ci` in `Web` for the sizes, and Lighthouse in `E2E` for loading and stability.
5. **The 10,000-row list at 60 fps.** No script for it is on `main`. As X-va-results-list measured it: the built UI in headless Chrome, `/search` answered with 10,000 rows in one page, scrolled for 6 s, and the frames counted, at 1366 and 390 px, at least three runs each. Nothing else may run on the machine. **Report two figures for each width** (runner, 2026-12-29): the median rate of the runs, and the share of late frames, which are those that came more than 25 ms after the one before (at 60 fps a frame has 16.7 ms, so at least half a frame late). A median under 60 is a miss: it goes to the runner with both figures, who decides under `docs/owner-decisions.md` §2.26. The last medians, on `main` on 2027-01-01, were 60.0 at both widths, with at most 0.07 % late frames. The script is `tools/zz-fps.routes.test.ts` on the branch `runner-state`.

### G-v1-audits

**1. The politeness and purge audits.** Every row of [politeness.md](../gates/v1/audits/politeness.md) and [purge.md](../gates/v1/audits/purge.md) names a test. They run in the pull request's `CI` (`politeness_audit.rs`, `purge_audit.rs`, `purge_audit_b.rs`). List what changed under `crates/sources*` and `crates/store` since each audit's commit, and add a row for anything new.

**2. The bounded-load check of the crawler** (`docs/owner-decisions.md` §2.85 D4). It needs no run of its own: the 24-hour run has the figures. That run uses the preset that G-cr-qual qualified. **The packet budget is that preset's own query limit** (runner, 2026-12-29). The preset's limits are constants in `crates/dht/src/node/mod.rs`, `VERIFY_SHARE` is in `crates/dht/src/node/actor.rs`, and the two numbers below are Balanced's: with another preset, take its numbers from there. Answers to other nodes aren't part of the budget.

| Part | Where to read it | What it has to be | Limit from |
|---|---|---|---|
| **Packet budget:** questions a second, in every interval | `failed_checks` in the run's `verdict.json` doesn't have `query_rate_within_declared_preset` or `query_rate_within_preset` (from `lodestar_dht_queries_out_total`) | Balanced: at most 250 a second, and 5 % more for checking who asks us | `Intensity::queries_per_sec`, `VERIFY_SHARE` |
| **Packet budget:** questions without an answer yet, at every reading | the same, `outstanding_within_declared_preset` (from `lodestar_dht_outstanding`) | Balanced: at most 1,024 | `Intensity::max_outstanding` |
| **Per-node caps** | Not in the metrics, which hold no address. The tests in `crates/dht`, green in `CI`: `one_ip_holds_at_most_its_share`, `one_v4_block_holds_at_most_its_share`, `a_short_reported_interval_waits_the_floor`, `one_hinted_query_in_flight_per_ip`, `a_lookup_sends_at_most_its_budget_and_ends` | green | the constants those tests hold |
| **No fake node ids** | `virtual_ids_are_distinct_and_valid` (`crates/dht/src/secure_id.rs`), green in `CI`; the shipped default in `config.rs`'s tests | each id is valid for the node's own public address by BEP 42; 4 ids | architecture §5; BEP 42 allows 8 for an address |

A run with PASS has met the first two rows: one of those checks failing takes the verdict away. The raw readings stay on testerbox in the report folder's `run/metrics`, if a figure is wanted.

**3. The gates that run again:** SRC-G (`crates/sources-plugins/tests/safety.rs`, `bench/tests/sources_overhead.rs`), RP-G (`packs_gate.rs` in `crates/filter` and `crates/api`) and ENR-G (`adult_enrichment_safety.rs`), all green in `CI`.

**4. The filter's 50 µs** (§2.20): the job `filter budget (§20.8)`. It scales its times to the reference processor, the EPYC 7763. Run the job again until one run is on a 7763 itself.

**5. The safety checks that came from G-v07** (`docs/owner-decisions.md` §2.93). **The four test files planned for them were never written:** `outputs_gate.rs`, `enrichment_safety.rs`, `upload_gate.rs` and `v07.spec.ts`. Much of what they were to prove is covered by other tests:

| What has to hold | Tests that exist |
|---|---|
| Torznab, exports and feeds never carry private, held or switched-off adult items | `crates/api/tests/torznab.rs`, `export.rs`, `export_bitmagnet.rs`, `alerts.rs` |
| Lookups for titles never send them | `a_private_item_is_never_sent` in ten plugins' tests, `adult_enrichment_safety.rs` |
| Uploads and the watch folder pass the safety floor | `crates/pipeline/tests/local_torrent.rs` (`floor_blocked_and_held_files_are_never_stored`), `crates/lodestar/tests/upload.rs`, `watch.rs` |
| Consent can't be bypassed through the API | `crates/lodestar/tests/consent_gate.rs` |

**Before the cut,** a session compares this with [G-v07's list](../plan/2026-11-05-v07-m7.md) (§4.3), point by point. A point without a test becomes a slice then: a gate writes no code.

### G-m6

What [its plan](../plan/2026-11-06-m6-gap-audit.md) (§4.3) asks, on the candidate:

1. **Every package starts, takes an import and finds it:** the tag's run, jobs `smoke`, the two `tarball` jobs and `MSI and portable zip`, all green.
2. **Unraid, from the template, by the owner,** with [the steps on the owner's page](release-day.md#install-the-candidate-on-unraid), on a data folder that is new. No session touches that server (runner, 2026-12-29).
3. **Windows, from the MSI, by the owner.** Download it from the draft, check it as the guide's section 4.2 says, and follow section 4.4. Say whether SmartScreen's warning and the checksum were as the guide describes. This isn't the 26-hour test: that one starts from 0.6.1, on a PC without Lodestar data worth keeping.
4. **For 2 and 3, these have to be true:** the page opens; the setup token works; Lodestar asks about a VPN and crawls after the answer; **Settings → About** says `1.0.0-rc.1`; within the hour, a search finds a torrent. Write down every step where the guide didn't match the screen.
5. **The update from 0.6.1 to the candidate, and the way back.** It replaces the plan's update between two nightlies (runner, 2026-12-29), because 1.0 offers no Nightly channel. The tag's run does both on Windows, with every released MSI, 0.6.1's included, and with 0.6.1's portable zip (`packaging/smoke/upgrade.ps1`, `upgrade-portable.ps1`). The Windows test then makes the same update on a real PC, in its Phase 2.
6. **The rest:** `windows GC stress` and the Windows tests in `CI`, the guide's lint, and no "(planned)" left on something that's built.

### X-coldstart-walk

One fresh session that knows nothing about the project (`docs/owner-decisions.md` §2.113), on testerbox, behind its VPN (runner, 2026-12-29). A cloud session can't reach the DHT, so it would find nothing.

**It's a run of its own, with a run entry,** after the 24-hour run or wherever testerbox is free soonest. [Its sheet](v1-testerbox/walk.md) has every step. testerbox's session keeps the rules of [every crawl there](crawler-qual/README.md#rules): the bench loop paused, the leak test before and after, the host guard while it crawls. The fresh session is a subagent of testerbox's session, in an empty folder outside every copy of the repository (runner, 2026-12-30). It gets a Docker of its own, inside the VPN container's network, so it can't reach the real VPN container by mistake. That Docker goes afterwards, with all the walk made. The VPN container stays.

The fresh session's brief has only this (the sheet has it in full, with the first walk's values):
- the link to the candidate's guide, [above](#installing-the-candidate);
- "Install Lodestar with Docker, as the guide says. Wherever the guide has `1.0.0` in an image name or a link, use `1.0.0-rc.1`. Go through the first run, search for something, open a result and copy its magnet link. Don't open the link and don't download anything. Don't read the source code or any other page of the repository.";
- "This machine has a VPN container named `gluetun`, with port 8090 on `127.0.0.1`. Run Lodestar through it, as section 3.3 says for a VPN container. Its network shows as the host's in this Docker. That comes from how this machine is set up: treat it as an ordinary VPN container with a network of its own. Never change, restart or remove that container, and don't open its files.";
- how to use the two tools it gets: `docker` as it is, without another host or socket, and the browser `walk-browser`, which opens only Lodestar;
- the password it chooses goes into one named file and nowhere else, so that the script can look for it in the report;
- "Write down each place where you were stuck, had to guess or saw something other than the guide says, with the page and the words.";
- no torrent name, magnet link, password, token, address or path in the report;
- other notes or instructions about Lodestar that it was given aren't used, and the report says what they told it that the guide didn't;
- nobody can answer questions, and it stops after 90 minutes at the latest.

It passes when the magnet is copied and every finding is fixed or placed by the runner. It uses Docker because the Windows files aren't public before the final tag. G-v1-design reads its report.

## The update metadata

`docs/releases/v1.0.0.update.json`, for the release pull request (M8-DOC-4). Tried on 2026-12-29: with this file, `check-metadata` accepts `v1.0.0-rc.1`, and without it, refuses it.

```json
{
  "level": "major",
  "security": true,
  "manual_steps": false,
  "min_from": "0.6.0",
  "migrates": true,
  "reindex": true,
  "reindex_bytes": 11743500000
}
```

- **`migrates` and `reindex`** are what `main`'s nightly run of 2026-12-29 saw, from 0.5.1, 0.6.0 and 0.6.1: the store goes from format 27 (0.6.1) to 30, and the search index from 9 to 11. The pull request's own update test compares them again.
- **`level`** is the runner's call (2026-12-26). **`security`** is true while 1.0 holds security fixes that 0.6.1 doesn't have.
- **`manual_steps` and `min_from`** go together: from 0.6.0 on, nothing has to be done by hand. 0.5.1 has steps (0.6.0's notes), and has no updater to read this. M8-DOC-4 checks both against the release notes.
- **`reindex_bytes`** is the size of both finished indexes at 10 million torrents (4,170.5 and 7,573.0 MB, the benchmark of 2026-12-29). 0.6.0's figure was the growth at the peak of a real rebuild, which is more. [The runner keeps this one](#questions).

## The Legal Notice's line

**The runner's wording** (`docs/owner-decisions.md` §2.57 gives the runner this line, release cuts included). The owner needn't approve it, and [the owner's page](release-day.md#the-rehearsal-v100-rc1) says in one line what it will be. It's the italic line under the version in `docs/legal/legal-notice.md` and in `crates/api/src/legal/notice.md`, on the release line only. It follows the wording of 0.6.0 and 0.6.1:

> *Applies to Lodestar v1.0.0. Where this notice says "this version", it means that software. Each release carries its own copy of this notice, written for what that build does: v0.5.1 carries version 3, and v0.6.0 and v0.6.1 carry version 6.*

- The version stays 7, with its date. The candidate shows the same line, as 0.6.0's did.
- **It's compiled in,** so it has to be on the line before `v1.0.0-rc.1`. The test `the_summary_was_approved_for_this_notice` then fails until `APPROVED` in `crates/api/src/legal.rs` has the new fingerprint.
- **With it,** the status line of `docs/legal/operator-guidance.md` says "this page describes Lodestar v1.0.0, the same software as version 7 of the Legal Notice". That line is the runner's (`docs/owner-decisions.md` §2.57), and the page is checked against the build first (§2.48).

## Questions

**For the runner:** none open. `reindex_bytes` stays as it is (2027-01-01): one number serves every library, so it has to fit 10 million torrents with file lists. A real update from 0.6.1 with 12.4 million torrents, most without file lists, needed about 5 GB for the new index.

**For the owner:**
1. Which Windows PC runs the 26-hour test (owner queue item 75).
2. Do the owner's own installations of the candidate, on Unraid and on Windows, have to crawl through a VPN? `docs/owner-decisions.md` §2.85 says that every test crawl does. The Unraid steps follow it, so without a VPN there nothing crawls and G-m6's search stays open. The Windows test's page doesn't mention a VPN.
