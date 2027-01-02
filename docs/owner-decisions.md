# Owner decisions: the primary rules

These are the instructions and decisions the owner gave or explicitly agreed to. They are the **primary rules** for the whole build, as the owner set on 2026-10-22: everything below them (the approved plan in `docs/architecture.md`, the contract docs, then `ui-design-skills` for gaps) is read under them.

Sources:
- **§1b** comes from the M0–M4 build sessions.
- **§1** comes from the "Modern DHT crawler architecture" design session (2026-10-20 → 2026-10-22). It was extracted from the owner's own messages and answers, with timestamps (UTC). It doesn't include assistant proposals the owner didn't accept. "Accepted proposal" means the owner approved it explicitly ("Yes", "go", "I'm good with that", "Your recommendations on everything", plan approval). The details are in the named section of `docs/architecture.md`.
- **§2** holds later decisions and resolves the open points.

When something here and a lower document disagree, this file wins. Raise the conflict and fix the lower document in the same PR.

## 1. Decisions from the design session (2026-10-20 to 2026-10-22)

Each rule cites the owner message or messages it comes from. Where a decision was later changed, only the final form is given, with what it superseded. "Accepted proposal" means the owner explicitly approved an assistant proposal ("Yes", "go", "I'm good with that", "Your recommendations on everything", plan approval). The details of such a proposal are in the named section of `docs/architecture.md`.

### 1.1 Product scope and goals

1. **Build a modern DHT crawler and torrent-metadata search engine from scratch.** It replaces the owner's bitmagnet + Lodestar stack (`dvortsis/lodestar`), whose "performance and search functionality was sub-optimal". It should have "all the bells and whistles". *(17:12:42)*
2. **Search should be "lightning-fast advanced search"** that lets the owner "pinpoint exactly what I'm looking for, when dealing with ambiguously named torrents, by file type, date, time, number of trackers, etc." *(17:12:42)*
3. **"Grab as much metadata from the torrent as possible."** *(17:12:42)*
4. **Priorities, in the owner's order: "performance, database size, and first-class UX".** *(17:12:42)*
5. **The architecture plan, after two owner-requested review passes, was approved as the baseline.** The owner first asked to "call out any areas of improvement, both UX and performance, blind spots, misses, and areas of concern" and then said "Review your work one last time". The approved plan is now `docs/architecture.md`. *(17:25:42, 17:30:47, approved 17:32:36)*
6. **Lodestar is the central directory for all sources.** *(23:34:22, accepted 23:36:40)*
7. **Insights dashboard: a reporting dashboard "telling the complete story of the process".** This is the accepted Insights proposal *(21:01:47, "Yes, let's do it." 21:03:34; PR #1 merged)*:
   - "Crawler" becomes "Insights".
   - The story runs Discover → Fetch → Understand → Index → Serve.
   - It uses cohort-based funnels.
   - Recent cohorts are labelled "incomplete".
   - It reads only pre-aggregated rollups.
8. **Remote clients pull resources from multiple machines to increase crawler and processing threads.** This is the accepted remote-workers design in §19: one coordinator holds the database, index and UI, and workers run `lodestar worker --join`. *(02:49:08 on 10-21; PR #18 merged)*
9. **Adult is a media category alongside movies, TV shows and the rest.** *(implemented in PR #28, merged)*

### 1.2 Stack and language

1. **Rust single binary:** crawler, SQLite storage, Tantivy search, API and embedded web UI. *(Q1, 17:16:06)*
2. **The frontend is Svelte 5, prioritising the smallest and fastest UI.** *(Q2, 17:37:04; reconfirmed in [5] at 17:56:22)*
   - This superseded the assistant's twice-made recommendation of React 19 + Vite / Tremor.
3. **External metadata enrichment comes as opt-in plugins.** The system is offline by default. *(Q1, 17:16:06)*
4. **bitmagnet import is a one-time importer, as an M2 add-on.** *(Q2, 17:37:04)*
   - This superseded "Start fresh" from Q1 at 17:16:06.

### 1.3 Repo, process, branching and PRs

1. **A new repo, `github.com/dvortsis/lodestar-v2`.** It is **public**, with default branch `main`. The owner created it ("Claude can't create repos on this account"). *(Q1 17:16:06, [13] 19:58:53, [14] 20:01:00)*
   - The assistant's PowerShell had proposed a private repo. The owner created a public one, and did not change it after the assistant warned that the plan and brand pack would be public.
2. **Branching:** one feature branch per milestone or coherent slice, merged to `main` by pull request. PRs stay at roughly ≤ 1,500 changed lines. Docs-only trivial changes may go straight to `main`, as `CLAUDE.md` puts it. *(accepted via "Your recommendations on everything.", 20:05:30)*
3. **Quality gates:** fmt, clippy and tests pass before every push. Every parser gets fuzz and property tests. Benchmarks gate the size and speed budgets once they exist. *(20:05:30)*
4. **PR monitoring:** once a PR is open, Claude watches it, fixes CI failures and answers review comments. *(20:05:30)*
5. **Fresh sessions rather than compaction.** The plan and `CLAUDE.md` carry the decisions. *(20:05:30, answering [17] at 20:04:49)*
6. **Finish the remaining work.** At 03:46:25 the owner issued `/goal  finish whatever is left to do`. The assistant took this as authority to merge #28 and #29 and to carry on with the M4 filter slices.
7. **Workflow for design changes:** design additions went in as docs PRs that the owner approved. Examples:
   - Insights → #1
   - sources → #9 ("I'm good with that. Open the PR", 23:36:40)
   - content filtering → #27

### 1.4 Models and delegation

The owner asked "Which model/ effort level is best for this build?" ([15], 20:03:25) and "Can you automatically select the appropriate model for the job?" ([16], 20:03:58). He then accepted the recommendations with "Your recommendations on everything." ([18], 20:05:30):

*Since 2026-12-22, new slices use the newest version in each family (§2.122); the versions below are history.*

1. **This main session runs Opus 5.5 at high effort for core work.** That covers M0–M2: torrent-data parsing, storage, the DHT crawler, the peer protocol, search and ranking. It also does all reviews.
2. **Sonnet 5.5 helpers** do:
   - UI components and screens (M5);
   - theme JSON and the theme compiler;
   - packaging (M6);
   - CI workflows and docs;
   - test scaffolding that follows an existing pattern.
3. **Haiku 5.5 helpers** do mechanical jobs only: generating the theme files from the spec, renames and formatting.
4. **Never delegated:** protocol and untrusted-input parsers, storage formats and concurrency.
5. **Every helper's output is reviewed and tested in the main session before merge.** Weak output is redone on Opus.
6. **Two helpers that edit the same files never run at the same time.**

### 1.5 UI: design authority, framework, style, fonts, palette, themes, brand

1. **Design authority:** "Use ui-design-skills as the source of truth for anything it applies to. Reassess any pertinent parts of the plan. Plan out the UI if not already done so in detail." *(17:38:41)* The repo is `https://github.com/dvortsis/skills/tree/main/ui-design-skills`. *(17:50:09)*
2. **Framework vs skills:** "Keeping Svelte 5 and prioritizing Smallest and fastest UI. Keep skills' concepts and spirit." *(17:56:22)*
   - The skills apply by concept and spirit where they assume React/Tremor.
   - The owner's explicit choices override the skill defaults.
3. **Style:** "I Confirm adopting minimalist-visual-style". *(19:33:30)*
4. **Fonts:** "Atkinson Hyperlegible Next + Atkinson Hyperlegible Mono as the system fonts". *(19:49:36)*
5. **Palette:** Riverstone is the "default/ official" palette. *(18:18:00)*

   | Mode | background | surface | text | primary | accent |
   |---|---|---|---|---|---|
   | Light | `#F3F6F5` | `#FFFFFF` | `#243C44` | `#527F91` | `#829F8A` |
   | Dark | `#141F25` | `#22313A` | `#E5EEED` | `#85AFC0` | `#A0C3A7` |

   - **Categorical colours:** `#527F91`, `#829F8A`, `#C4A765`, `#BF8173`, `#8C9BA7`, and a plum in place of seafoam `#92A9A0` (next point).
6. **Plum replaces seafoam:** "replace seafoam #92A9A0 with a muted plum such as #9C8AA5". *(19:33:30)*
   - The value in use is **`#9381B6`**, chosen by the assistant for colour-blind distinguishability.
   - The assistant offered to switch to exactly `#9C8AA5`; the owner later confirmed `#9381B6` (§2.2).
7. **Themes:** "a large collection of themes in both light and dark for the user to select". *(18:18:00)* Confirmed later as 24 families × light/dark, including Rosewood (§2.3).
8. **Brand:** "use the attached brand assets in the build, where applicable" (`Lodestar_Final_Assets.zip`). *(19:33:30)*
   - The assets live in `brand/source/` as plain files, not LFS, because the proxy blocks LFS. The assistant reported this at 20:01 and the owner did not object.

### 1.6 Performance budgets

1. **Performance and database size are the top priorities**, together with first-class UX. *(17:12:42)*
2. **Smallest and fastest UI is the top UI priority.** *(17:56:22)*
3. **The approved plan's budgets apply** (§3 of the 17:32:36 plan; the current figures are in `docs/architecture.md` §3 and §10.1):
   - p95 targets on a synthetic 10M-torrent / 300M-file dataset (4 cores, NVMe), enforced as CI benchmark gates:

     | Operation | p95 |
     |---|---|
     | Typeahead | < 15 ms |
     | Keyword search, top 50 | < 30 ms |
     | Facets | < 100 ms |
     | Filter-only browse | < 50 ms |
     | File-level query | < 150 ms |
     | Regex | < 500 ms |
     | New torrent → searchable | < 5 s |
     | Web UI first paint (LAN) | < 1 s, JS < 200 KB gzipped |

   - Size: about 2.3 KB per torrent all-in by default.
   - Steady-state RSS under 1 GB at 10M torrents. *(Since 2026-12-29 it counts Lodestar's own memory only, §2.146.)*
   - A low-resource mode.
4. **The reporting layer must not hurt performance.** *(question at 20:59:35)* The Insights budgets accepted at 21:03:34:
   - search p95 rises by at most 5% and ingest throughput drops by at most 2% with the dashboard open, enforced by benchmarks;
   - dashboard queries take ≤ 50 ms whatever the index size;
   - rollup tables grow by ≤ 50 MB a year;
   - the Insights page loads lazily.
5. **Remote workers** (accepted design, PR #18):
   - the coordinator ingests ≥ 1,000 new verified torrents per second;
   - a worker uses ≤ 256 MB of RAM and sends about ≤ 3 KB per torrent.
6. **Filter engine:** the planned target is under 50 µs per torrent at 10k rules.

### 1.7 Deployment

1. **Lodestar runs in a Docker container, as an Unraid container, or installed on Windows.** *(17:12:42)*
2. **Companions** *(23:34:22; accepted with the assistant's platform adjustment, 23:36:40)*:
   - If a router is needed (for example i2pd), it is installed directly via the app.
   - If a download client is needed, the app downloads it and sets it up automatically.
   - **Accepted adjustment:** fully automatic installs on Windows and bare-metal Linux, from a signed, pinned catalogue, with confirmation per install.
   - **On Docker and Unraid,** installs are guided rather than self-installing: a generated compose service or a pre-filled Unraid template, then automatic detection and configuration.
   - Companion traffic follows the VPN settings.
   - A missing companion only disables the plugins that need it.

### 1.8 Content filtering and safety

1. **The blocklist is easily editable and as smart as possible**, to prevent false positives while effectively blocking the specific material it is intended to block.
2. **The child-safety core is always present,** and its rules are editable so false positives can be corrected.
3. **Locked floor = "Minimal floor": CS-1a/1b and CS-8a only.**
   - These hold only torrents the owner confirmed or deliberately imported, plus their exact reposts.
   - They are always on and can't be switched off, but remain editable, for example to remove a mistaken entry.
4. **Every core rule is on by default;** the user can switch off every one that isn't locked.
   - Pattern-based core rules are individually switchable because heuristic matches carry false-positive risks, including ambiguous wording and legal adult role-play marketing (§20.5.1).
5. **CS-1 is a block against specific torrents the user tagged themselves.** Its sources are:
   - the owner's confirmations in the review queue;
   - "Report as child-abuse material";
   - hash lists the owner deliberately imports.

   No third-party list is built in, and there is no crowdsourcing. There is a manual "report to a hotline" link.
6. **CSX-5 is an editable override list:** CSX-5 entries, patterns and keywords included, override every filter **except the locked floor**.
   - A motivating example for false-positive overrides is **"jailbait", which is a popular legal adult film series**.
7. **Mandatory impact preview before any filtering change** (§20.10).
   - Keyword entries choose between **"Override"** (default) and **"Neutralize term"** strength, with both shown side by side in the preview.
8. **No audit log for filtering changes:** changes are not recorded in an audit log because Lodestar deals with torrents.
   - Instead, there is a plain-language warning about the change's effect, and the user must enter their password to make the changes.
   - Per §20.11: the password is required for every weakening change, every time, with no grace period. Strengthening changes and previews need no password.
9. **No audit log for exceptions either, with effect warning and password.**
   - Exceptions keep no author, reason or history.
   - Tests created from false positives are stored hashed, so no torrent names are kept.
10. **Popular blocklists:** users can easily connect to popular blocklists and have the app keep them updated.
11. **Subscribed blocklists never feed the locked floor.**
    - The sole exception is a vetted child-abuse hash list that the owner explicitly marks as part of the floor, with a warning and the password (§2.7).
12. **Adult is a media category alongside Movies, TV and the rest.**
    - "Show adult content" is off by default and turned on with an 18+ confirmation.
    - Adult sources use the normal consent levels.
    - Detection is cautious, so mainstream titles stay out of Adult.

### 1.9 Sources and plugins

1. **The owner wants non-web discovery sources considered**, per the Gemini list. *(22:52:29)*
   - These were adopted into the §18 roadmap, PR #9, accepted at 23:36:40 and merged:
     - tracker announce and PEX;
     - BEP 48 full scrape;
     - Nostr NIP-35;
     - PreDB/IRC;
     - and others.
2. **"I do want the I2P content, as you can find some rare content there."** *(23:05:20)*
   - The owner also asked for other "similarly less publicly available, even risky" sources. *(23:05:20)*
   - He asked about "high-value sketchy sources" *(23:29:49)* and "live connections that can be crawled" *(23:31:23)*.
   - The resulting additions, accepted with "I'm good with that. Open the PR" *(23:36:40)*:
     - network tiers: I2P (v1.1), eD2k/Kad (v1.2), IPFS (v1.3);
     - the `usenet` tier;
     - live sources.
3. **IPFS DHT,** including seeing the files contained, is an off-by-default IPFS tier. *(23:15:34; "Yes." 23:21:50)*
4. **A full roadmap of sources is ordered "by greatest width and breath of rare files/ user base/ ease of incorporating".** *(23:21:50)*
5. **"Each source should be a plugin and can be activated/ deactivated."** *(23:21:50)*
6. **Per-source crawler priority and number of agents** (the owner asked whether this makes sense, 23:21:50). The accepted form, in PR #9:
   - a priority (Low/Normal/High/Max) plus a concurrency share inside one global budget, with per-source politeness caps;
   - "agents" are counted in each plugin's own unit;
   - optional auto-balance.
7. **Safety rules that came with the accepted sources PR #9:**
   - every source is off by default, metadata only, and passes the child-safety filtering;
   - consent levels apply to risky tiers;
   - private results stay local;
   - "no profiles of people": a peer's address is never stored with what it shares.

### 1.10 Workers

1. **Remote clients on multiple machines increase crawler and processing threads.** *(02:49:08 on 10-21)*
   - The accepted design (§19, PR #18, merged) uses a coordinator plus outbound-connecting workers.
   - Workers take on DHT crawling, metadata fetching and CPU-heavy processing.
   - Leases make sure nothing is fetched or counted twice.
   - Workers join with one-time tokens and get per-worker certificates.
   - The UI gets a Settings → Workers page.

### 1.11 Everything else

1. **Tagline / repo description:** "Every node is a new discovery". This came from the assistant's `gh repo create` description, which the owner pasted back at 19:52:51. It is the tagline in `CLAUDE.md`. The owner never stated it himself.
2. **No-model-identifiers rule:** "Never put model identifiers in commits, PRs or code" comes from the harness/system prompt, recorded in `CLAUDE.md`, **not** from an owner message in this session.
3. **No-LFS rule:** "Don't reintroduce LFS" is an environment constraint the assistant reported at 20:01; the owner accepted it by continuing. It was not an owner instruction.

## 1b. Decisions from the build sessions (M0–M4, 2026-10-20 to 2026-10-22)
Extracted the same way from the owner's messages and answers in the "M0 - M2 startup", "M1 results review", "M3 setup" and "M4 continuation" sessions. Times are UTC.

1. **Merging and review.**
   - "Go ahead and review/ merge. You handle the repo maintenance, review, and development work…" *(M0–M2, 10-20 22:28:05)*
   - "yes, don't wait for me to review in the future." *(M3, 10-21 18:21:24)*

   §2.4 below adds the fresh-Opus-reviewer requirement and governs.
2. **Sub-agents:** use "as many sub-agents as add value without decreasing efficiency" *(asked twice)*.
3. **Opus sub-agents may build core slices** in separate worktrees or sessions. Every result is reviewed in the main session before merge, and Sonnet stays on docs, UI and other pattern work. "Yes, Opus forks + my review" *(M4, 10-22 03:17:13)*.
   - This is the owner-approved exception to "never delegate" (§1.4.4): core work may go to **Opus** sub-agents, never to Sonnet or Haiku.
   - The build runner's Opus slice sessions use it.
4. **PR size:** larger PRs are accepted when splitting them would hurt review. M4 was split as "Two PRs: 1–3, then 4–6", where the option text stated "Each PR is over 1,500 lines" *(M4, 10-22 03:17:13)*. The ≲ 1,500-line guideline stands; an exception needs a stated reason.
5. **Hot columns are safe in-memory arrays** (atomics, snapshotted to disk), not mmap: "Safe RAM arrays" *(M4, 10-21 16:43:07)*. This replaces §7's mmap design, because the workspace forbids `unsafe`.
6. **The HTTP client for tracker scrapes and plugins is reqwest + rustls** *(M4, 10-21 16:43:07)*.
7. **The title_stem plurals tier is a fallback only:** "Yes, let's use it for fallback." *(M3, 10-22 03:43:36)* This replaces always-on stemming.
8. **The M0 sign-off:** "Yes, proceed as you advise" *(M0–M2, 10-20 21:14:59)*.
   - The per-torrent budget split: store ≤ 1.0 KB, search index ≤ 0.5 KB, file-tree blobs ≤ 0.6 KB.
   - Each milestone adds the tables it first writes.
   - Fuzz targets arrive with M1.
9. **Milestone order** as run: "go ahead and start m2" *(10-21 01:58:49)*. The M3 order (parser and classify first, then the worker boundary and file index, then enrichment) was accepted with "go" *(10-22 04:44:12)*.

## 2. Later decisions and resolved points (owner, 2026-10-22, build-runner session)
1. **Design authority.** The design decided in the design session is the primary design strategy; `ui-design-skills` fills the gaps it leaves.
   - The session's own UI rule (§1.5.1, "use ui-design-skills as the source of truth for anything it applies to") was carried out by rewriting the §10 UI plan to apply the skills. That plan is therefore primary, and the skills decide only what it and the owner's choices leave open.
   - Precedence: this file → `docs/architecture.md` → contract docs (`design-tokens.md`, `metrics.md`, `ui-glossary.md`) → `ui-design-skills` for gaps (in its own precedence order) → slice briefs.
2. **Plum `#9381B6`** is confirmed as Riverstone's categorical slot 6. This closes the "such as #9C8AA5" question; seafoam stays retired.
3. **Theme collection: 24 families × light and dark (48 themes),** including **Rosewood** as the 24th family. Riverstone is the default and official palette.
4. **Merging.** The build runner may merge PRs with green CI and no blocking findings from a fresh reviewer. It may use GitHub auto-merge as a fallback, and may create as many branches as needed.
5. **The build runs continuously and in parallel** (`docs/build-plan.md`, `runner/`). The owner leaves to the runner the choice of which features run in parallel. The runner watches and coordinates the M4 sessions.
6. **Usage:** the owner has a high-usage plan and wants throughput. Concurrency is limited by quality (dependencies, file ownership, review), not cost.
7. **The locked floor from config files: add by file, remove only in the app.**
   - Config files (`blocklist.files`, a subscription marked `floor = true`) may only **add** to the locked floor.
   - Anything that would remove or weaken a floor entry is refused at start-up and has to be done in the app, with the effect warning and the password (§1.8.8). That covers deleting a hash from the file, and a floor-marked list's upstream removals, which wait for confirmation there.
8. **Rule packs follow §20.6:** off until chosen, and pre-checked in the first-run wizard. Packs are never on by default for installs that skip the wizard. *Superseded by §2.39 (2026-11-04): packs are on by default and the user opts out.*
9. **Blocklist subscriptions are the user's choice:**
   - **Off by default.**
   - The user chooses whether to add lists, and which ones, in the first-run wizard and in Settings.
   - The app shows a **warning matched to how strict the chosen lists are**, for example a list that would hide a large share of the DHT.
   - The owner didn't address the refresh mechanics (24 h refresh; holding a version that is empty, shrinks by more than half or grows tenfold); they stay as designed in §20.13.
10. **Riverstone stays exactly as chosen.** The §10.18 claim about colour-blind distinctness was wrong and is corrected. The non-colour cues (2 px gaps, fixed order, labels, the "High-legibility data" patterns option) carry the difference.
11. **Users control what is logged** (owner, 2026-10-22, settings session: "Allow user control over what is actually logged").
    - Every log event and every kind of data in a line can be switched by the user. By default there are no torrent specifics (architecture §12.1).
    - Asked whether the items otherwise never logged should be controllable too, the owner chose **"Allow both"**:
      - **Peer activity** (a peer address together with a torrent) and **Filter change details** (which rule, term or exception changed) may be logged;
      - each is **opt-in, off by default, time-limited and shown with a warning**;
      - they're written only to the local log file and live log.
    - This narrows "No profiles of people" (§1.9.7) and the no-audit-log decisions (§1.8.8, §1.8.9) for the log only, while the user has opted in. Outside that, they stand unchanged.
    - **Secrets are never logged.** The names of sealed (quarantined or dropped) items stay unloggable as well; they weren't part of the question, and revealing one keeps §20.11's warning and password.
12. **Lodestar's licence is AGPL-3.0-or-later** (owner, 2026-10-22, settings session). The owner said "This app will stay open source" and asked for the most appropriate licence. The owner chose the recommended **AGPL-3.0** over GPL-3.0, MPL-2.0 and MIT/Apache-2.0.
    - **Why:** Lodestar is a self-hosted network service. The AGPL makes anyone who runs a modified version for others over a network offer them its source, so every fork stays open; plain GPL doesn't cover hosted forks. The same choice is made by comparable self-hosted apps (Immich, Mastodon, Nextcloud, Grafana).
    - **Applied:**
      - `LICENSE` holds the full text;
      - `license = "AGPL-3.0-or-later"` is set in `[workspace.package]` (every crate inherits it), in `fuzz/` and in `web/package.json`;
      - the README has a licence section.
    - **The About screen's "Source code for this version" link** is the offer of source the AGPL requires (architecture §10.10.13).
    - **Brand assets** (the name as a product name, the logos, the mascot, the scenes and the icons) are outside the AGPL: all rights reserved, usable unmodified to refer to Lodestar (`brand/LICENSE.md`).
    - **Dependency allowlist** *(detail added by the settings session to carry out this decision, not the owner's words; architecture §16)*. It's enforced by CI, with B2c's licence generation, and applies to shipped components only:
      - **Allowed:** MIT, MIT-0, Apache-2.0, BSD-2/3-Clause, ISC, Zlib, 0BSD, BSL-1.0, BlueOak-1.0.0, Unicode-3.0, MPL-2.0, CC0-1.0, OFL-1.1 (fonts, shipped as separate files) and the GPL-3.0/AGPL-3.0 family.
      - Packages with no licence field go in a reviewed overrides file. The list is generated per shipped target, so platform-only crates drop out (architecture §10.10.13).
      - **Refused:** GPL-2.0-only, SSPL, non-commercial and proprietary licences.
      - Companions such as qBittorrent run as separate programs and aren't affected.
13. **Easy auto-update, optional at each release level** (owner, 2026-10-22, settings session: "Can we build in easy auto capability and make it optional at various release levels?", meaning auto-update). Architecture §12.2 has the details. This supersedes "Lodestar never updates itself" and the check-only design.
    - **Off until the user chooses it.** Checking contacts GitHub, and the system is offline by default (§1.2.3). The first-run wizard asks.
    - **The choices:**
      - **Check and notify**, or **Install automatically** at one of three levels: **Fixes only** (recommended), **Fixes and features**, or **All releases**;
      - **Always install security fixes**;
      - a channel: **Stable**, **Beta** or **Nightly**.
    - **Never automatic:** releases that need manual steps.
    - **Every update** is signed and verified, waits for an install window, is health-checked afterwards, and is rolled back automatically on failure.
    - **"No telemetry, ever"** still holds: checking sends nothing about the installation.
    - **Signing keys** (created by the owner, 2026-10-22):
      - a **release key** (`02910813433E81E0`), stored as the `RELEASE_SIGNING_KEY` secret of the GitHub `release` environment;
      - an offline, password-protected **recovery key** (`67922DDF005FD310`) that only signs key changes.

      The public keys are in `packaging/keys/`.
14. **User documentation is written for people who can install an app from the Unraid app store but may not know how to set it up** (owner, 2026-10-22, settings session: "add rules to write documentation for moderately-tech-savvy users, rather than users who actually know what they're doing. That means explaining things more, create/ provide diagrams and screenshots when possible").
    - The rules are in the project skill `user-docs` (`.claude/skills/user-docs/SKILL.md`), referenced from `CLAUDE.md` and `runner/standards.md` §4b.
    - **The rules:**
      - explain why before how, and define every term on first use;
      - one action per step, with a check after each change;
      - per-platform sections;
      - warnings, with the undo, before risky steps;
      - "If something went wrong" on every guide;
      - screenshots for every Lodestar screen a guide uses, captured automatically from fixture data;
      - Mermaid diagrams for anything that flows or connects, each with a text equivalent.
    - **The audience, refined the same day:** someone who can install an app from the Unraid app store but may not know how to set it up. They may be unfamiliar with Docker's architecture, with Windows' security features and limits, and with good security and safety practice. *"This user should be guided, in a plain matter-of-fact way, without being too wordy."*
      - Every choice shows its recommended, safe answer.
      - Unsafe options are named plainly, with the alternative.
      - Background stays brief, collapsed or linked.
    - **"Use documentation-skills to guide your documentation process"** (owner, the same day). The owner's new `dvortsis/skills/documentation-skills` collection guides the process:
      - `github-docs` for the guide (its "capable installer" is this audience);
      - `material-composer` for other materials.

      `user-docs` became a thin Lodestar layer on top of them. It sets the folder (`docs/user/`), the facts, the screenshots, Lodestar's safe choices, and their gates.
    - **Precedence,** as with `ui-design-skills`: these decisions, then `user-docs`, then the skills.
    - **Brand:** a `brand/brand.json` profile fixes the fonts the skills would otherwise misdetect.
    - **Scope:** the README, `docs/user/`, `docs/operations.md`, release notes and in-app help. Developer and contract docs are exempt.

15. **Runner concurrency:** up to 16 Opus code slices and 16 helper slices at once (raised from 4 core / 8 helpers, then doubled the same day). Slices still need disjoint owned paths, and every PR still gets a fresh Opus review before merge. The daily launch cap rose by 50%, from 40 to 60 slice launches a day (owner, 2026-10-23: "raise the cap by 50%"); it stays a backstop against runaway loops, not a budget.
16. **Adult-relabel quarantines:** when a user's Is-adult correction or class rule makes the Adult-only child-safety core quarantine a torrent, the sealed name is still purged after 30 days, but the entry then becomes a tombstone (hash and rule only), so the torrent is never fetched again. It can still be released deliberately, with the effect warning and the password.
17. **Deleted data is overwritten:** SQLite's `secure_delete` is on, so deleted rows (sealed quarantine names, deleted torrents) are zeroed rather than left in free pages that a copy of the data folder could recover.
18. **A red check that isn't the PR's doesn't block merge** (owner, 2026-10-22, build-runner session: "Yes, I agree to 1 and 2"). A check that's also red on `main`, or a known flake with a fix PR open, in code the PR doesn't touch, doesn't block a merge. The runner says so on the PR, naming the check, why it isn't the PR's, and the fix PR if there is one. Every other check must pass, and the fresh review still applies.
19. **The runner decides refinements of an owner decision** (same message). The runner may decide anything that refines an owner decision without reversing or loosening it: how a gate is measured, file layouts, defaults the owner didn't set. It records each one in `docs/decisions/` and flags it in its next update to the owner, who can veto it. Anything that reverses or loosens an owner decision, weakens a security or content-safety decision, or changes a number the owner set still goes to the owner first. The same day the owner also allowed changing the filter budget gate (§1.6.6) if something is more efficient for the stack: "You can modify the filter budget/ gate if there is something more efficient to our tech stack." Such a change is recorded and flagged the same way.
20. **The filter budget holds on typical hardware** (owner, 2026-10-23, build-runner session: "Go with whatever makes for the best user experience"). The 50 µs per torrent (§1.6.6) should hold on typical hardware rather than the fastest, so the reference is the EPYC 7763, the most common hosted runner. Until the engine meets it there, #97's calibrated gate uses the fastest runner seen as a stopgap; a follow-up performance slice moves the reference when the engine meets it.
21. **Open questions decided by the runner on the owner's instruction** (owner, 2026-10-23, build-runner session: "Make the decisions, consider best possible UX and performance be the deciding factor"). Like §2.19, each is flagged to the owner, who can veto it. Two of the eight questions were already settled: the Adult-hold question (§2.16) and #66's budget sign-off (superseded by #97 and §2.20).
    - **Every filter rule shape is held to the budget.** NEAR, negation, fuzzy, prefix and `title:` rules count, not only the shapes the cheap check can reject: a realistic mixed rule set is held at 50 µs, each expensive shape's cost at 10% of rules is reported, and every shape stays near-linear on hostile names. If a shape can't meet the budget at 10% of rules without changing what it matches, matching stays exact and the Filters UI warns about the rule set's cost instead.
    - **Migration snapshots follow the purge and expire.** `<db>.pre-vN.db` snapshots get the same expiry purge as the live store, with `secure_delete` on, so a sealed name never outlives §2.16's 30 days there. They're deleted after 90 days, which ends rollback to them, so nothing deleted since (§2.17) outlives 90 days either.
    - **NEAR with multi-word terms:** multi-word terms inside NEAR now match more widely than before. This is noted in the NEAR slice's decisions file only; there are no installs yet, so no re-preview of stored overrides is built.
    - **Release signing uses separate keys by role:**
      - The **release key** signs stable and beta manifests (both built from `v*` tags). It lives in the GitHub `release` environment, which only `v*` tags may use, with the owner as required reviewer, so the owner approves each release.
      - A **nightly key**, in its own environment, signs nightly manifests. Installs trust it only on the Nightly channel.
      - A **freshness key**, in its own environment and used only by the scheduled weekly re-sign, signs short statements that keep an already-signed manifest current (channel, manifest hash, timestamp, expiry). It can't sign new content, so a leak allows at most keeping an old manifest looking fresh, never installing anything new. Stable manifests therefore never lapse waiting for a weekly approval.
      - The nightly and freshness keys are reachable by workflows on `main`; a leak affects Nightly installs only, or freezes updates, and is fixed by a recovery-signed rotation.
      - The owner creates the nightly and freshness key pairs and sets up the environments and secrets.
    - **Recovery key:** an accepted risk. The offline, password-protected key isn't rotated; if it's lost or compromised, the remedy is a new build installed by hand. No rotation statement is designed.
    - **Merging stays with the runner.** Sessions don't merge their own PRs. Branch protection was later added by the owner's own decision, §2.22.
22. **Only the runner merges; sessions drive their own PRs** (owner, 2026-10-23: "Yes, I approve this change"). The owner asked for less risk, better throughput and minimal handholding.
    - *Loosened for Duet's builder from 2026-12-20 to 2026-12-22T01:49Z; only the runner merges again since then (§2.121).*
    - **Merging:** only the build runner merges, enables auto-merge or writes to `main`. A hook (`.claude/hooks/merge-guard.sh`) refuses those calls in every other session.
    - **Branch protection:** `main` requires a PR and the `ci-ok` check, with no bypass. `ci-ok` covers the correctness jobs, so §2.18 no longer waves a red `ci-ok` job through: the runner re-runs it once if it's a flake, or fixes `main` first if it's red there. The performance budgets, `web.yml`, `e2e.yml` and `release.yml` stay outside `ci-ok`, under §2.18.
    - **Registration:** every session that writes code on the repository is a runner slice or registered with the runner, including sessions the owner starts.
    - **The `steward` skill** (`.claude/skills/steward/SKILL.md`): slice sessions self-review with a fresh Opus reviewer before opening their PR, fix their own red CI and merge conflicts, and message the runner when they are ready or blocked.
    - **The runner's final review is unchanged.** The runner also brings `main` into a stale PR before merging it, keeps `main` green by reverting or fixing a breaking merge first, and archives merged sessions.
    - **A watchdog** restarts a runner that has gone quiet.
    - **No merge queue:** GitHub offers merge queues only on repositories owned by an organization, and this one belongs to a personal account. The freshness rule in `runner/README.md` stands in for it.
23. **Code signing waits** (owner, 2026-10-23: "we're going to wait on the code-signing certificate since I'm not selling this commercially").
    - **No certificate for now:** Windows builds (MSI, portable zip, binaries) ship without an Authenticode signature until the owner gets one. The `owner-signing-cert` dependency blocks nothing.
    - **Update trust is unchanged:** the Ed25519-signed manifest and its SHA-256 and size pins (architecture §12.2) are what the update engine trusts, so the update path loses nothing it relies on. The engine checks Authenticode only on artifacts that carry a signature.
    - **The user guide** explains the SmartScreen warning plainly. It also shows how to check a download against the release's signed checksums before choosing "Run anyway" (§2.14).
24. **Multi-session best practices are standing rules** (owner, 2026-10-23, "M4 completion strategy" session: "Let's add all the best practices for multi-session development to Claude's global rules to ensure a more efficient experience going forward"). This came out of M4's last PR (#48): it chased `main` for 36 hours while `main` took 63 merges a day, picked up other slices' flaky tests, and its session sat on a permission prompt the owner couldn't see. The owner first approved a one-off merge pause until #48 lands, then made the lessons permanent.

    The practices, as applied (the owner approved them as a set; the wording and thresholds below are refinements under §2.19, not the owner's words):
    - **A landing lane:** the runner holds merges that overlap a reviewed PR that keeps needing `main`, until it lands. It extends §2.22's freshness rule (`runner/README.md` step 4).
    - **Small PRs:** slices that would be large are split before launch, so each PR lands between other merges.
    - **Shared CI and branches:** one push per round of fixes, `main` brought in only when needed, pushes held during a pause, and one session per branch.
    - **Tests wait for conditions, never fixed sleeps.** A flake is fixed once, where it is, not re-run onto the next PR.
    - **Sessions don't stall unseen:** long-running sessions run in Auto, the coordination tools are pre-approved in `.claude/settings.json`, and the runner notifies the owner at once when a session waits on a permission prompt.
    - The rules are in `CLAUDE.md` ("Multi-session work"), `runner/README.md`, `runner/standards.md` and the `steward` skill. The thresholds were picked under §2.19, so the owner can veto them, and are recorded in `docs/decisions/2026-10-23-multi-session.md`.
25. **After the CR-0 soak: history, release, crawler target, import scale, runner** (owner, 2026-10-30, build-runner session, answering the runner's questions while approving the master-plan update). The plan is `docs/build-plan.md` §0. The details the runner chose are in `docs/decisions/2026-10-30-master-plan.md`.
    - **The rewritten history replaces `main`.** The owner force-pushes it, since Claude can't and shouldn't. The owner's local branches (`fix/dht-cr0`, `work/soak-*`) already sit on it. The runner moves the paused slice branches over as patches.
      - **Done 2026-10-30:** the owner backed up every ref, force-pushed `058d9937` over `2d5e761d` with a lease, and restored the `main` ruleset. The owner confirmed the rewritten history as intended, including its two tree differences from the old `main`: wording in this file's §1.8 (the owner-message quotes and timestamps removed) and in `docs/architecture.md` (among them §20.8's guardrail test now reads "can't be deleted" rather than "can't be deleted or disabled", matching §1.8.4's switchable non-floor rules).
    - **No v0.5.0 release.** That commit isn't tagged. The first public release is **v0.5.1**. It ships once CR-0, the soak fixes and the open security and content-safety fixes are merged and the CR-0 soak is accepted.
    - **Crawler throughput gate:** at least **100 verified torrents per minute**, sustained. The stretch target is **1,000 per minute**. Final parity is checked against a pinned bitmagnet run on the same host. This gates the v0.6 tag. The exact measurement rules are refinements the owner confirms before the first acceptance analysis (§0.6 of the build plan).
    - **Import scale, staged to the full corpus:** pilots run at 1M and then 10M torrents within the §1.6 budgets. Then a measured **50M scale gate** runs, and its new numbers come to the owner for approval before the owner's full Magnetico and Bitmagnet corpus (about 40–50M unique torrents) is imported.
    - **The runner restarts** with this approval. The v0.5-only freeze is lifted for the work listed in the build plan's §0. All of it runs in cloud sessions, never on the soak PC. The approved plan runs **at most four helper slices at a time** in this phase, filled by the priority order in §0.2; `runner/slices.yaml` `limits` (§2.15, 16 + 16) stay the ceiling once the owner lifts this.

26. **The runner follows its own recommendation on performance and UX decisions** (owner, 2026-10-31, build-runner session: "For the other decisions and similar decisions in the future, follow your recommendations for the best performance and UX."). This extends §2.21 from a one-time set of questions to a standing rule. It covers changes to numbers the owner set when the change serves performance or UX, such as size budgets and gate thresholds. Each decision is recorded in `docs/decisions/` and flagged to the owner, who can veto it (§2.19). Anything that weakens a security or content-safety decision still goes to the owner first. The decisions taken under this rule the same day are in `docs/decisions/2026-10-31-owner-delegation.md`.
    - **Branch clean-up approved** (same message: "Yes, OK to clean up"). The branches from the old history (§2.25), `next` (now part of `main`) and `measure/windows-nrt` will be deleted. The owner runs the deletion, because the proxy refuses branch deletes from cloud sessions.

27. **The v0.6 crawler gate stays, with a checkpoint; the handoff serves any agent** (owner, 2026-11-02, master-plan review session, answering the runner's questions while asking for the plan to be refreshed "detailed enough for another model to pickup where Claude leaves off when usage expires"). The plan is `docs/build-plan.md` §0; the details are in `docs/decisions/2026-11-02-master-plan-r2.md`.
    - **The v0.6 tag stays gated on ≥ 100 verified torrents per minute (§2.25), with a decision checkpoint.** Told that the crawler measures about 12/min and that no live A/B has run, the owner chose "Keep gate, add checkpoint" over decoupling the tag from the gate or setting a lower interim bar. Checkpoint 1 comes after the CR-ADM and CR-4 live results and a bitmagnet comparator run. If the projected single-node rate falls short, the runner reports the ceiling, the dominant limiter and the options before further tuning, and the owner re-decides. The runner never loosens the gate.
    - **The handoff works for both a restarted Claude runner and a non-Claude agent** (the owner chose "Both"). `docs/handoff.md` carries both paths.
    - **Scope:** the build plan, the slice graph, the handoff and a decisions file, as one docs PR ("Plan + graph + handoff"), to reach `main` "once all issues are resolved and plan is finalized".

28. **Every question waiting on the owner takes the runner's recommendation** (owner, 2026-11-02, build-runner session: "For any questions waiting on me: Use your recommended solution, for best UX/ performance."). This covers the questions open in `docs/build-plan.md` §0.3 and `docs/plan/2026-11-01-v06-sources.md` §5 on that date, including the content-safety, privacy and legal ones the runner had routed to the owner. Where a written recommendation existed, it applies as written. Where none did, the runner formed one under this instruction; those are marked below and listed in `docs/decisions/2026-11-02-owner-delegation-2.md`. The owner can veto any of them (§2.19).
    - **v0.5.1 and #357 (F-filter-load-fail-closed)** (written, build plan §0.3 row 1). If the soak has to be re-run anyway, cut rc.3 with #357 cherry-picked. Otherwise ship rc.2 and put #357 in v0.5.2 within days.
    - **The upgrade test** (formed under this instruction). r1's clean V3 → V12 upgrade of the Oct 22 volume counts, provided the migration code in rc.2 is the same as in r1's build. The runner checks that; if it differs, rc.2 gets a short upgrade smoke on a copy of that volume.
    - **Migrations on `main` before the v0.5.1 tag: allowed now** (formed under this instruction, lifting the owner's 11-01 hold; the runner's earlier view is in `docs/decisions/2026-11-02-master-plan-r2.md`). v0.5.1 ships from `release/v0.5.1` (V12), `main` already carries V13, and the v0.5.2 gate checks the V12 → V13+ upgrade and the rollback to a snapshot. SRC-1 (V14) may land; `ext:owner-migrations-on-main` holds. The guide keeps describing `nightly` as untested and only for trying Lodestar.
    - **Q2, the ToS and robots position per source** (written, plan §5). A plugin ships only if its recorded check finds automated feed or API access allowed. A grey case comes to the owner.
    - **Q15, metadata for `private_source` items** (written). Claims only by default. The `.torrent` is fetched through the private indexer only on the user's explicit interest, never automatically, rate-limited, with a warning that it may count as a snatch.
    - **Q1, consent wording** (written). The runner drafts plain-language texts per §10.14 in SRC-4's decisions file, and the owner approves them before SRC-15b merges. `ext:owner-q1` holds only once that approval is recorded.
    - **Q3, torrent caches** (written). Off by default, External consent, a user-editable list that starts empty with suggestions shown, never for `private_source`, only for user-interest and unverified items.
    - **Q7, the Sukebei feed in v0.6** (written). Allowed as a variant of the Nyaa plugin: off by default, External consent, every item forced into the Adult category, hidden unless "Show adult content" is on.
    - **#362's egress trade-off** (written, §0.3 row 4b). Accepted for v0.6: blocklist list fetches go through the SSRF guard and ignore `HTTPS_PROXY`; a whole-container VPN still applies. A guarded proxy mode can come later.
    - **Adult stand-in holds (#367)** (the runner's recommendation from its owner checklist, 2026-11-02). Not released automatically. They stay held and are counted for review in Insights; there's no stored-format change.
    - **Required checks** (written, §0.3 row 7). `Web / web` and `E2E / run` should be required in the ruleset. The owner changes the ruleset; the runner can't.
    - **Still needing the owner's hands, not a decision:** handing back the r3 soak evidence, the gluetun leg, tagging `v0.5.1` and approving the release environment, naming the crawler experiment host, the nightly signing key, the ruleset change above, the Unraid submission, and approving the Q1 consent texts once drafted. Checkpoint 1 and the 50M numbers come later, when they're ready.
    - **Not covered, because no recommendation existed yet:** B-import-server-2's API surface and the `.torrent` upload middleware exception. The runner brings a recommendation when those slices are planned.

29. **#357 ships in v0.5.1** (owner, 2026-11-02, master-plan review session). An external review of the master plan recommended that the first public release include F-filter-load-fail-closed (#357), the content-safety fix merged after the v0.5.1 cut. Asked to choose between that and §2.28's "rc.3 only if the soak must be re-run anyway", the owner chose "Include in v0.5.1". This replaces that item of §2.28.
    - **rc.3 = rc.2 + #357,** cherry-picked onto `release/v0.5.1`. The runner checks it applies without pulling in other post-cut changes and maps the delta to targeted tests.
    - **#357 changes filter loading and its reporting,** not the crawler lifecycle, the sampler or the endpoint policy, so under the delta rule (build plan §0.4) r3's soak evidence carries over. A short Unraid smoke of the rc.3 image confirms it starts, upgrades and serves. If the cherry-pick pulls in a class of change the delta rule names, the rule decides instead.

30. **Two worker slots, and a launch pause until the soak verdict** (owner, 2026-11-02, build-runner session, approaching the weekly usage limit). "Once tasks complete, bring the number of worker slots down to two" (about 15:05Z), then "Once all active sessions are pushed, pause start of further sessions. I want to wait until we get the soak results" (about 20:40Z).
    - **At most two slice sessions at once,** replacing the four of §2.25. `runner/slices.yaml` records it as `limits.phase_total: 2`.
    - **No new slice sessions start until the soak r3 results are in.** The runner then reports the verdict and resumes launches only on the owner's word. Sessions already running may still push, and their PRs may merge.

31. **rc.3 contents after soak r3, memory fix first** (owner, 2026-11-03, build-runner session). Soak r3 missed the memory bar (`docs/decisions/2026-11-03-soak-r3-verdict.md`). Asked to confirm the runner's recommended plan, the owner answered: "Go with your recommendation but the memory fix is the priority."
    - **rc.3 = rc.2 + #357 + #402 + the memory fix,** then one fresh frozen soak (r4) on rc.3. This replaces §2.29's "rc.3 = rc.2 + #357". The memory fix is the first thing built.
    - **Launches stay paused (§2.30),** except work by the sessions that already exist. The soak containers are stopped at the owner's convenience.

32. **Launches resume with four slots** (owner, 2026-11-04, build-runner session, after the usage limit reset): "My limit reset. You can continue building at full speed with all four slots."
    - **At most four slice sessions at once,** replacing §2.30's two and ending its launch pause. `runner/slices.yaml` records it as `limits.phase_total: 4`. The ladder in build plan §0.2 still decides what fills a slot.
    - **What the message leaves unchanged (runner's reading, per §2.31 and build plan §0.2 rung 4):** soak r4, the gluetun leg, the Windows smoke and the `v0.5.1` tag follow §2.31, and the epics held for the soak verdict (E-M6, E-v06-workers, E-v06-companions) stay held until r4's verdict.

33. **Up to eight slots, and auto-approval of best-practice decisions** (owner, 2026-11-04, build-runner session): "Auto approve plans and normal decisions as long as they support UX and performance best practices. Are you able to increase number of slots up to 8 without losing efficiency?" The runner answered that eight works while that many ready slices own disjoint files, and raised the cap.
    - **At most eight slice sessions at once,** replacing §2.32's four. `runner/slices.yaml` records it as `limits.phase_total: 8`. A slot stays empty rather than take a slice whose `owns` overlaps a running one.
    - **Auto-approval.** The runner approves its own plans and normal decisions without asking first, as long as they support UX and performance best practice. Each is still recorded in a `docs/decisions/` file and named in the daily summary, where the owner can veto it (§2.19, §2.26). This extends §2.26 and §2.28.
    - **Still for the owner (runner's reading, from CLAUDE.md's order of authority and §2.28):**
      - reversing or loosening one of the owner's decisions;
      - weakening a security or content-safety decision;
      - changing a number the owner set, other than performance and UX changes under §2.26;
      - a terms-of-service grey case (§2.28 Q2);
      - steps that need the owner's hands: tags, hosts, releases, rulesets.

34. **CR-SPEC confirmed, with the runner's answers to O1-O6** (owner, 2026-11-04, relayed by a helper session; the owner approved the runner's recommendations in chat).
    - **CR-SPEC (`docs/decisions/2026-11-02-CR-SPEC.md`) is confirmed.** `owner-cr-spec` holds.
    - **O1: exclude.** The 24 h gate window excludes the 6 h first-start suppression and the 60 min warm-up (rule 1.1). Startup is still published (rule 1.7). O2-O6 are accepted as written. *Amended by §2.77 (owner, 2026-11-15): once CR-0w removes the start wait, there is no first-start suppression to exclude; the warm-up is still excluded.*
    - **#367 stays out of v0.5.1** and ships in v0.5.2 from `main`, with no rc.4.
    - **Still queued:** the Q1 consent texts wait until SRC-4's drafts can be reviewed, and Checkpoint 1 stays queued.

35. **A narrow `unsafe` exception for SQLite's allocator and memory statistics, and UTC-only records** (owner, 2026-11-04, build-runner session). Asked two questions, the owner answered "Yes" to the first and "Follow your recommendation" to the second.
    - **The exception.** The workspace keeps `unsafe_code = "forbid"` (§1b.5), except in `lodestar-store` alone, where it is `deny`. There, `#[allow(unsafe_code)]` is permitted only on:
      - the argument-free reads `sqlite3_memory_used()` and `sqlite3_memory_highwater()`, for the memory attribution gauges (X-mem-gauges);
      - one `sqlite3_config(SQLITE_CONFIG_MALLOC, …)` call before the first connection opens, which routes SQLite's allocations through mimalloc (X-sqlite-malloc). The memory-routing slice was named in the question.

      Each `allow` sits on the smallest possible block, with a `// SAFETY:` comment. Each PR that adds one runs `/security-review` and records it in its decisions file. Any other `unsafe`, in this crate or elsewhere, still needs the owner.
    - **Not covered: the allocator callbacks.** `SQLITE_CONFIG_MALLOC` takes a `sqlite3_mem_methods` table of `extern "C"` callbacks (xMalloc, xFree, xRealloc, xSize, xRoundup, xInit, xShutdown). Each of those needs `unsafe` of its own and would call mimalloc through a new `libmimalloc-sys` dependency. The runner had described the routing fix as one start-up call, which understated it (corrected by #428's review). So before X-sqlite-malloc launches, the runner brings its full `unsafe` surface to the owner, or a route with no `unsafe` (for example mimalloc's `override` feature or a build-time flag).
    - **Times in records are UTC.** New docs, reviews, soak notes and evidence give times in UTC (`Z`), never a local time zone, offset or place. The existing files on `main` that name a local time zone stay as they are, because git history keeps them anyway (runner's recommendation, accepted).

36. **Up to twelve slots, filled only when it makes sense** (owner, 2026-11-04; given in the dashboard session and relayed to the runner in their words): "Let's increase slot limit to 12, although not mandatory to fill all slots if there isn't enough work or doesn't make sense for the roadmap / plan."
    - **At most twelve slice sessions at once,** replacing §2.33's eight. `runner/slices.yaml` records it as `limits.phase_total: 12`.
    - **Filling them all isn't required.** A slot stays empty when no ready slice fits, when a slice's `owns` would overlap a running one, or when starting it doesn't make sense for the roadmap or plan. That's the runner's judgment, as under §2.33. Review bandwidth stays the real limit: every slice still gets a fresh Opus review before merge.
    - §2.33's auto-approval and its "still for the owner" list are unchanged.

37. **The owner's answers to the owner queue** (owner, 2026-11-04 about 20:30Z; given in the dashboard session and relayed to the runner). Item numbers are the queue's as of 2026-11-04 before this record; the queue was renumbered after it. Queue items 1, 2, 8 and 9 were left unanswered and stay open.
    - **Required web checks: yes** (queue item 5, the runner's recommendation). `web-ok` and `e2e-ok`, the always-reporting aggregates X-required-web-checks added, join `ci-ok` as required checks on `main`. Adding them to the ruleset is the owner's step. Until it's done, the runner judges them by the green rule (`runner/README.md`).
    - **Imports through the running server, and the `.torrent` upload middleware exception** (queue item 6): "go with the recommended solution once identified." The runner identifies the recommendation when B-import-server-2 or E-M7's upload slice is planned, records it in that slice's decisions file, flags it (§2.19) and runs `/security-review` on the slice. It goes back to the owner only if the solution built deviates from that recommendation. `owner-import-server-surface` and `owner-upload-exception` hold on those terms.
    - **Unraid Community Apps:** the owner submits after the 1.0 release is complete, not before (queue item 7).
    - **Rule-pack Q1-Q5: the runner's recommended answers, as written in `docs/plan/2026-11-04-v06-rulepacks.md` §5** (queue item 10). That table is the decision; the bullets below summarise it. `owner-rpq2`, `owner-rpq3` and `owner-rpq4` hold.
      - Q1: no separate pack signing channel in v0.6. Packs change only with a signed release, and RP-0's versions and changelogs make each change visible. A between-release channel can come later with its own key, like §2.21's freshness key, if the owner wants faster pack fixes.
      - Q2: ThePornDB and StashDB are sent only verified, Adult-classified items; never held, hidden, `private_source` or unverified items. Only the display name or the parsed site, date and title, never the hash or the files. User interest first, then a capped backfill. Nothing while "Show adult content" is off.
      - Q3: the child-safety core judges enrichment text, stricter only. It can add a hold through the core's pattern rules (with their age-signal thresholds for Adult), never remove one, and never counts as a counter-signal. Descriptions aren't fetched or stored.
      - Q4: performer names are stored and shown on the item they belong to (the drawer only). No `performer:` search field or facet, no per-performer pages or cross-item lists in v0.6, and no other personal fields.
      - Q5: no age data from enrichment in v0.6. Birth dates are neither requested nor stored.
    - **SRC-12's grey case: skip** (queue item 11): "skip public trackers whose published rules forbid scraping." Lodestar ships and suggests no such tracker, and the settings text and the user guide tell the user not to add a public tracker whose published rules forbid scraping. The plugin can't detect those rules (`docs/decisions/2026-11-04-SRC-12.md`), so it relies on the user's list.
    - **No veto** (queue item 12) of SB-6's `size_bucket`, SRC-11's automatic `.torrent` export, or dropping SRC-10b.
    - **Signing keys** (queue item 4): the owner reports the release and freshness environments and keys as created. The freshness key (generation 0, `FCA9AFC5C8D864FE`) was already embedded by #211, merged 2026-10-30. The nightly key is skipped for v0.5.1, so that item stays open and optional.
    - **Q1 consent texts: not yet approved** (queue item 3). The draft is in `docs/decisions/2026-11-02-SRC-4.md`, "Draft consent texts". `owner-q1` stays unmet.
38. **No Anna's Archive or LibGen plugins, and a legal notice rather than terms of use** (owner, 2026-11-04, legal-notice session). Asked whether plugins for Anna's Archive and LibGen should ship, given the US default judgments and injunctions against both sites (`docs/legal/2026-11-04-liability-review.md` §2.1), the owner answered: "We can skip Anna's Archive and LibGen plugins." In the same session the owner, after a second review found that a terms-of-use conflicts with the AGPL, asked for the model BitTorrent clients use and approved the result: "I would keep this two-document approach."
    - **Neither plugin is built or listed.** The mentions in `docs/architecture.md` (§16's roadmap line, the §18.1 catalogue row, the §18 v0.8 row and the §18.7 Restricted example) are marked superseded in place by the same PR; the "Anna's Archive / LibGen importer (restricted consent)" item in `docs/build-plan.md` §0 is the runner's to remove (`docs/decisions/2026-11-04-X-legal-docs.md`). The Restricted consent class stays for tracker-announce peer finding and any future high-risk source.
    - **Lodestar ships a Legal Notice** (`docs/legal/legal-notice.md`, confirmed as read at first run) and operator guidance for public instances (`docs/legal/operator-guidance.md`), with no additional licence terms beyond the AGPL. Colorado counsel reviews both, as the next point says.
    - **Counsel's review is advisory only** (owner to the runner, 2026-11-04). The Colorado counsel review of the Legal Notice and the operator guidance goes in the owner queue and does not block the v0.5.1 tag.
    - **Slices (runner, 2026-11-04):** `LEGAL-1`, one Opus slice in v0.5.1 (rc.4), ships the notice in the binary, the wizard step with its checkbox, `POST /setup` refusing a missing or stale `notice_version`, the login gate that re-shows a raised version, and About → Legal. `LEGAL-2`, the crawler paused on a fresh data directory until setup completes, is adopted by the runner under §2.26 for after v0.5.1, so rc.4 stays small. *Refined by §2.40 (2026-11-05): v0.5.1 gets `LEGAL-1r`, the notice on the release branch's setup screen; `LEGAL-1`'s wizard step follows on `main`.*
39. **Rule packs are on by default, the user opts out, and an unauthorised-copy pack ships in the first release** *(moved to v0.5.2 by §2.40)* (owner, 2026-11-04, legal-notice session). Asked whether the release-parser corpus could back an optional exclusion filter for copyrighted material, the owner answered: "I want all filters pre-checked by default and have the user review everything, where they will be allowed to uncheck everything as needed, so the user opts out rather than opts in to filters. I want it shipped in the first version."
    - **Every rule pack is on from the first start, including on an install that skips the wizard.** The wizard's packs step shows all of them checked, for review; the user can uncheck any pack there (through the weakening flow: effect warning plus the password just set) and any pack or rule in Settings → Filters & Safety at any time. This **supersedes §2.8's "off until chosen" and "never on by default for installs that skip the wizard"**, architecture §16's "M5 decisions" on packs, and the "fixed constraint" in `docs/plan/2026-11-04-v06-rulepacks.md` §1. The core's locked floor and the password on weakening changes (§1.8.8, §20.11) are unchanged.
    - **A sixth pack, `unauthorised-copy`** (rules UC-1 camcorder and screener rips, UC-2 cracked software, UC-3 scene-style film and TV rips with an exemption for official sources and a built-in allow list of public-domain and Creative Commons titles), built on the release parser's fields; the parser's golden corpus is its test set, with a lawful-names set that must never be hidden. Details in `docs/decisions/2026-11-04-X-legal-docs.md`.
    - **Cracked software also feeds the malware pack** (owner, 2026-11-04). Offered the choice, the owner answered "Go with your recommendations" to the recommendation to "wire the parser's existing `cracked` flag into the malware rule pack so it becomes a safety signal". That rule is MW-6 (architecture §20.6; specified in the decisions file: the flag plus a crack-specific token, never `patch` alone), with its own switch in the malware pack, so switching the `unauthorised-copy` pack off doesn't bring cracked software back. SC-1's guard, which left offline cracks uncovered as a preference, now points to MW-6.
    - **Existing installs are offered, not flipped** (runner, 2026-11-04, under §1.8.7; flagged to the owner under §2.19). The defaults apply to a fresh data directory, a store created on this start with no prior schema, marked as fresh by the migration that creates it: at the first pack start every pack gets an explicit on row and every rule is seeded at its current version (`pack_switches` keeps reading no row as off), so the wizard shows them all on and the user may opt out. A store that existed before the RP-DEF build gets an explicit off row for every pack that has none, the new `unauthorised-copy` pack included, and a marker, so it keeps exactly its previous behaviour. The wizard's review or the filters screen offers to turn packs on through the existing preview → apply flow, which is the §1.8.7 impact preview and records the current versions. New rules in a pack that is already on (MW-6 in a malware pack the user turned on) stay in shadow, as RP-0 designed, until the accept route and UI ship (RP-3 and RP-6, after v0.5.1).
    - **Both ship in v0.5.1.** This adds to the release scope in §2.25 and §2.28; the runner schedules the slices. **Through rc.4,** together with the memory fixes, with soak r5 covering them (owner to the runner, 2026-11-04, ~23:30Z). *Superseded by §2.40 (2026-11-05): RP-DEF and RP-UC ship in v0.5.2; v0.5.1 carries the Legal Notice only.*
    - **Not changed by this decision:** blocklist subscriptions (§2.9) stay off until chosen, because downloading them contacts GitHub and the system is offline by default (§1.2.3). The owner can extend the decision to them.

40. **rc.4 carries the memory fixes and a release-branch Legal Notice; rule packs on by default and the unauthorised-copy pack move to v0.5.2** (owner to the runner, in chat, 2026-11-05 ~01:10Z). Soak r4 on rc.3 failed its memory gate (`docs/decisions/2026-11-05-soak-r4-verdict.md`). The runner then found that `release/v0.5.1` split from `main` on 2026-10-30 and that `main` is about 1,180 commits ahead: the release branch has the older setup screen, no setup wizard and five fixed packs, and none of RP-0's pack versions that RP-DEF and RP-UC are specified on. Offered four options (memory fixes plus a release-branch notice; memory fixes only; all three legal slices ported to the release branch; v0.5.1 cut from `main`), the owner chose "Memory + notice only (Recommended)", whose text read: "rc.4 = the memory fixes plus a small Legal Notice made for the release branch's setup screen (setup and login refuse until it's accepted). Packs on by default and the unauthorised-copy pack ship in v0.5.2, built on main now as specced. Soak r5 starts soonest, and v0.5.1 still opens with the Legal Notice."
    - **The memory fixes:** X-thp-off (#434), X-mem-gauges (#433) with X-mem-gauges-2 (#442), and X-mimalloc-override (#448), brought onto the release branch by `R-rc4-cut`. Soak r5 runs on the frozen rc.4 image.
    - **`LEGAL-1r`** builds the notice on the release branch.
    - **`RP-DEF` and `RP-UC` ship in v0.5.2**, as specified in `docs/decisions/2026-11-04-X-legal-docs.md`. This supersedes §2.39's "Both ship in v0.5.1 … through rc.4" for them; the rest of §2.39 stands.
    - **Runner additions** (§2.26, §2.33; flagged to the owner under §2.19):
      - rc.4 also carries X-log-url-redact (#432), a security fix that rc.1–rc.3 lack (URL credentials could leak into logs after a stray `://`, and an IPv6 look-ahead could panic).
      - `LEGAL-1r` also shows the notice in About.
      - It stores the accepted version in `auth.json`, beside the admin password and in the same write as setup, rather than in `settings` as the X-legal-docs spec has it. So rc.4 changes no database schema, and r1's upgrade evidence still counts under §2.28. `LEGAL-1r`'s decisions file records this, and `LEGAL-1` on `main` follows it.
      - The release copies of the notice and the operator guidance are corrected to what the v0.5.1 build does: no packs on by default, no unauthorised-copy pack, and no Settings controls for filters. `main`'s copies keep their "(planned)" markers.
      - `LEGAL-1`, the wizard step on `main`, follows `LEGAL-1r`. `LEGAL-2` stays after v0.5.1.
    - **Host steps for soak r5** (owner, via the dashboard session, 2026-11-05 ~01:25Z): Appdata Backup stays disabled until all soaks are done, and the temporary SSH key stays for read-only checks during r5.

41. **Fill every free slot until the cut to four** (owner, via the dashboard session, 2026-11-05 ~02:45Z): "Let's do 1, 2, and 3 until tomorrow at 5pm, when it goes back to 4 slots." The cut is the step from §2.36's twelve slots back to four, already scheduled by the runner for 2026-11-06T00:00Z. The three items the dashboard session offered:
    1. **A standing rule until 2026-11-06T00:00Z:** the runner launches the next ready slice whenever a slot is free, up to 12, ranked by critical path first and then by how many slices it unlocks. Overlapping `owns` still keeps a slice out (§2.36). A slot stays empty only for a reason the runner records: an `owns` conflict, the release branch, a stale ready slice, or an owner pause. The slot then shows `status: idle` with the reason in `doing`. rc.4's critical path still comes first when it needs the CI queue.
    2. **A dashboard alarm,** "free slots, work ready", built by the dashboard session from `slices.yaml` `owns` against the running slices.
    3. **An hourly check to the runner** from the dashboard session until the cut. On each one, the runner launches a ready slice that fits, or replies with one line giving the reason.

42. **At most four slots from 2026-11-06T00:00Z** (owner, 2026-11-04, runner chat): "Automatically change max number of slots to 4 slots at 5 MST on 11/5". Asked to confirm, the owner confirmed the cut is 2026-11-06T00:00Z and said that sessions running beyond four at the cut are let finish.
    - **At most four slice sessions at once,** replacing §2.36's twelve (and §2.43's interim eight). `runner/slices.yaml` records it as `limits.phase_total: 4`. §2.41's standing fill rule and hourly check end at the cut.
    - **Nothing is stopped.** Slices running at the cut finish normally, through review and merge. The runner launches nothing new until fewer than four are running.
    - §2.36's other terms stand: filling every slot isn't required, a slot stays empty rather than overlap a running slice's `owns`, and §2.33's auto-approval and "still for the owner" list are unchanged.

43. **An interim limit of eight** (owner, 2026-11-05T16:15Z): "Let's bring the slots down to 8. Complete the existing slices."
    - **At most eight slices at once until the cut,** down from §2.36's twelve. Running slices completed; nothing new launched while eight or more were running. §2.42 supersedes it at 2026-11-06T00:00Z.

44. **Keep running** (owner, 2026-11-05T23:25Z, relayed to the runner by the dashboard session): "Keep running. We have usage available."
    - **The runner's hold on launches is lifted.** The runner had held new launches only to save the weekly usage budget, which was at its warning level until 2026-11-06T00:00Z. X-claim-store-polish launched under this decision, at 23:26Z.

45. **A no-limit window until about 2026-11-06T00:15Z** (owner, 2026-11-05T23:35Z, relayed by the dashboard session): "Use as many resources as needed to get as much done in the next 30 mins as possible." Then, about 23:45Z, in the runner chat: "There is no limit to slices or subagents for the next 30 mins if it would be useful to overall progress."
    - **For those 30 minutes, no slot limit applied** to slices or sub-agents that were useful to overall progress. The rules that keep quality stayed: disjoint `owns`, a fresh Opus review before merge, and the order of authority.
    - **Launched in the window:** P-v07, P-v06-workers, P-v06-companions, P-m6-audit, P-v052-manifest, P-m8, P-v08, X-tcache-recheck, X-sources-low, RP-G and X-sp4-followups, plus a read-only security pre-audit of the v0.6 sources code.
    - **They run to completion under §2.42.** No new slice launches until fewer than four are running.

46. **The runner decides the planning-wave questions on performance and UX** (owner, 2026-11-06T04:26Z, relayed to the runner by the dashboard session): "Have the runner decide based on what's best for performance and UX. Provide a summary of the decisions." It answers owner-queue item 10, the planning-wave list (v0.7 Q1–Q6 and Q10(d), companions cq1–cq6, Q20 and Q21, M8 OQ1–OQ6, M6 Q6, Q8, Q10, Q13 and Q14, workers wkq1–3, v0.8 Q1, Q3 and Q4). Each question's decision and reason are in `docs/decisions/2026-11-06-runner-planning-wave-answers.md`.
    - **Decided by the runner under this delegation,** each as the plan's own recommendation. None of them loosens an owner decision, weakens security or content safety, or changes an owner-set number:
      - v0.7 Q5 (`owner-v07-q5`), except debrid's hash lookups, which go with Q4, and Q6 (`owner-v07-q6`);
      - companions cq1 (`owner-cq1`), cq2 (`owner-cq2`, with the pin-time signature check flagged under §2.19) and Q20 (`owner-cq7`: no relaxation; each item CMP-G's smoke finds comes back to the owner);
      - workers wkq3 (`owner-wkq3`; back to the owner if a worker measures over 256 MB at the owner's corpus);
      - M8 OQ2 (`owner-m8-q2`), OQ3 (`owner-m8-q3`), OQ4 (`owner-m8-q4`) and OQ5 (it gates nothing);
      - M6 Q10;
      - v0.8 Q3's drafting.

      Those conditions hold.
    - **Not covered by this reply, so they stay with the owner** (CLAUDE.md: the runner doesn't loosen owner decisions, weaken security or content safety, decide a source's terms or consent, or change an owner-set number on its own). The dashboard session asks the owner to confirm each one by name:
      - v0.7 Q1 (the Stremio addon: a URL-path token and CORS, and whether it ships at all);
      - v0.7 Q2, Q3 and Q4 (source terms);
      - companions cq3 (a companion under Lodestar's own account can read its secrets), cq4 (every option loosens §1.7.2's automatic installs on Windows), cq5 (revealing a generated credential), cq6 (whose third-party binaries run) and Q21 (FlareSolverr);
      - M8 OQ1 (a self-hosted runner on a public repository) and OQ6 (disclosure and the `SECURITY.md` contact);
      - M6 Q13 (the privileged MSI helper);
      - workers wkq1 (it widens §19.6's list and leaves sealed names of child-safety matches on a worker's disk) and wkq2 (accepting the join token from the environment);
      - v0.8 Q1 (Nostr and Lemmy terms) and Q4 (third-party adult claims).
    - **v0.7 Q10(d) isn't needed yet.** Steps (a)–(c) shrink the producers first, under §2.26. If they don't bring the torrent index under 512 B, step (d) trades one owner number for another (trigrams off by default against "Regex < 500 ms"), so it comes back to the owner by name, with the measured numbers.
    - **v0.8 Q3:** the runner drafts the per-worker consent wording. Approving the text stays with the owner, as for the Q1 consent texts, so `owner-v08-q3` stays unmet.
    - **Still the owner's own steps:** M6 Q6 (winget, after 1.0 if wanted), Q8 (the nightly signing key, owner-queue item 5) and Q14 (the G-m6 manual installs and the release approval, `owner-m6-manual`).

47. **The runner's recommendation on every question §2.46 left with the owner** (owner, 2026-11-06T05:23Z, relayed by the dashboard session): "Go with the runner's recommendation on all". The dashboard session showed each of the 16 questions with the plan's recommendation. The owner then confirmed it directly to the runner (runner chat, about 2026-11-06T05:26Z), with the security and content-safety loosenings named: "Yes, record all 16". The owner also confirmed the five largest loosenings by name, relayed by the dashboard session at about 05:27Z: "I confirm these: * The Stremio CORS rule and URL-path token. * The privileged MSI updater helper. * `LODESTAR_TOKEN` accepted from the environment on Docker and Unraid. * Sealed names kept on worker disks. * The companion running under Lodestar's own account." Each question is now decided as **the plan's recommendation in full, as its plan row gives it**: `docs/plan/2026-11-05-v07-m7.md` §6 Q1–Q4, `docs/plan/2026-11-06-v06-companions.md` §5 Q3–Q5, Q15 and Q21, `docs/plan/2026-11-06-v06-workers.md` §5 Q1–Q2, `docs/plan/2026-11-06-m8-hardening.md` §5 OQ1 and OQ6, `docs/plan/2026-11-06-m6-gap-audit.md` §5 Q13, and `docs/plan/2026-11-06-v08.md` §6 Q-o1 and Q-o4. **The plan row is the decision.** The bullets below are short summaries: they name the main safeguards, but not every one. Where a bullet and a plan row differ, or a bullet leaves something out, the plan row wins.
    - **v0.7:**
      - **Q1:** the Stremio addon ships, off by default.
        - A dedicated `stremio` key scope: read-only, shown once and revocable.
        - The token appears only in the addon's own paths (`/stremio/{token}/…`) and is redacted from logs.
        - CORS `*` on those paths only, never with credentials.
        - The user guide says HTTPS needs the user's own reverse proxy, and recommends LAN only.
        - Inducement guard: the addon's catalogues and help text never suggest infringing use, and every filter and pack applies.
      - **Q2:** private-tracker IRC announces ship off, with Account consent and `private_source`.
        - There's no shipped definition for a tracker whose published rules forbid announce bots.
        - The settings text and the user guide tell the user to follow their tracker's rules.
        - `.torrent` files are fetched only on explicit interest.
      - **Q3:** IRC-3 ships a network and channel only if its operators publish that read-only clients are fine, recorded in IRC-3's decisions file. Otherwise the user enters their own, and the text says to check the channel's rules.
      - **Q4:** yes for the four grey enrichment services, each slice recording its terms check.
        - AniDB: a registered client, at most 1 request every 2 s, interest-only.
        - srrDB and PreDB: at most 1 a second, user interest first.
        - Debrid: only for a provider that offers a cache check today and whose terms allow it, otherwise dropped from v0.7. Its hash lookups of verified public items are allowed (v0.7 Q5's exception).
    - **Companions:**
      - **cq3:** the same account, sandboxed. A plain warning shows where no sandbox applies. Never root or administrator.
      - **cq4:** a guided install for qBittorrent on Windows only, as the one exception to §1.7.2's fully automatic installs.
      - **cq5:** a credential can be revealed after the password is re-entered, as a logged event. It never appears in exports, backups or support bundles.
      - **cq6:** every binary pinned by SHA-256 or image digest, from these sources:
        - the userdocs static `qbittorrent-nox` builds on Linux;
        - Prowlarr from upstream;
        - linuxserver.io's qBittorrent and Prowlarr images over hotio's;
        - gluetun and FlareSolverr from their own projects.
      - **Q21:** FlareSolverr is opt-in only.
    - **Workers:**
      - **wkq1:** drop happens on the worker; the other actions are marked there and applied at commit. Sealed names may sit in the spool up to 1 GB or 24 h. This widens architecture §19.6's list.
      - **wkq2:** `LODESTAR_TOKEN` is accepted only for the first join, while no credentials exist.
        - Afterwards it's ignored, with a warning to remove it.
        - Its value is never logged.
        - The token is single-use, bound to a name, and expires in 15 minutes.
    - **M8:**
      - **OQ1:** the self-hosted bench runner, with mitigations (a)–(d).
      - **OQ6:** GitHub private vulnerability reporting. Unfixed blocking or important details are kept in draft security advisories the owner opens, and fix PRs describe the fix without a proof of concept until the release ships. **The contact** (owner, relayed about 05:28Z): "GitHub private vulnerability reporting only. This should have been activated." So `SECURITY.md` names no email address and points to the repository's "Report a vulnerability" button. The runner checked on 2026-11-06: the repository's private vulnerability reporting is on (`GET /repos/dvortsis/lodestar-v2/private-vulnerability-reporting` returns `enabled: true`).
    - **M6 Q13:** the privileged MSI helper with its six rules, so the PK plan's main branch stands.
    - **v0.8:**
      - **Q-o1:** both lists are the user's and start empty.
        - Nostr may suggest general-purpose relays, each only after a recorded check of its published policy.
        - Lemmy suggests nothing: the user enters their own instance and communities, and accepts that instance's terms.
        - Relays that need auth or payment show "blocked by source".
      - **Q-o4:** yes, narrowly (ADH-0). A third-party adult claim may only hide an item, pending local detection, and only while Show adult content is off.
        - It never feeds CS-5 or tombstones.
        - It never moves a title that detection reads as mainstream into Adult.
        - It never touches a torrent another source found.

    These conditions hold: `owner-v07-q1`–`q4`, `owner-cq3`, `owner-cq4`, `owner-cq5`, `owner-cq6`, `owner-cq8`, `owner-wkq1`, `owner-wkq2`, `owner-m8-q1`, `owner-m8-q6`, `owner-m6q13`, `owner-v08-q1` and `owner-v08-q4`. The owner's own steps M6 Q6, Q8 and Q14 are unchanged.

48. **Legal documents are kept current with each release, and content reports never go to the maintainers** (owner, 2026-11-06, legal-notice session). After reviewing the version-3 notice against `main` (private findings can become public on a public sighting; the backup leaves out `secrets.key`; the torrent cache and the Sonarr/Radarr webhooks are built, not planned; log and restart-witness locations; the peer table's 30-minute refresh; the notice and the operator guidance disagreed on filter availability): "Tell the runner to ensure the legal documents are up to date before publishing versions."
    - **The reporting text is the owner's** (2026-11-06): users are told not to send reports of suspected illegal content to Lodestar's maintainers, who develop the software and neither operate independently hosted instances, investigate their indexed material nor handle removal requests for them; removal requests go to the instance's operator, suspected child sexual exploitation to the NCMEC CyberTipline in the United States or the appropriate authority elsewhere, other suspected crimes to law enforcement; no suspected illegal files, screenshots, magnet links, hashes or identifying descriptions to the maintainers, and bug or security reports use harmless synthetic examples; these directions override no independently applicable legal obligation. Notice section 9 carries it.
    - **The notice names the software it applies to** separately from its own version (the line under the version heading), and "this version" means that software.
    - **The publisher's reading of AGPL §16 is removed** from notice section 8 (owner, 2026-11-06): the summary stays, and the licence text controls.
    - **Runner addition (§2.19, §2.26):** before any version is tagged, the Legal Notice and the operator guidance are checked against that build and share one release baseline; a substantive change raises `NOTICE_VERSION` (the substance test is X-legal-docs', `docs/decisions/2026-11-04-X-legal-docs.md`; §2.33 covers who makes the call). The runner adds the step to the release checklist (build-plan §0). v0.5.1: the owner chose (2026-11-06, directly to the runner): "No, do the text-only rc.5 (a)". Version 2 on `release/v0.5.1` is corrected in rc.5 before the `v0.5.1` tag (the data-folder sentence, "within half an hour", the §8 reading of AGPL §16, the older section 9; slice `R-rc5-notice`). `docs/decisions/2026-11-06-X-legal-docs-r2.md` specifies a `LEGAL-3` slice that checks the notice's factual claims against the code in CI.

49. **The SRC-4 consent texts are approved (Q1)** (owner, 2026-11-06T16:20Z, relayed by the dashboard session): "https://github.com/dvortsis/lodestar-v2/blob/main/docs/decisions/2026-11-02-SRC-4.md?plain=1#L79 looks good". The link is the "Draft consent texts" section. Approving them lifts a consent gate, so the runner confirmed it with the owner directly (runner chat, about 2026-11-06T16:35Z). The owner chose: "Approve, bound that sentence (Recommended)".
    - **What's approved:** all four drafts (External, Account, Restricted and Overlay) as written in `docs/decisions/2026-11-02-SRC-4.md`, unchanged since `f3222361`, with one bounded change to the Account text. **That section is the approved text,** with this change applied:
      - Before: "Results found through your account stay on this server: Lodestar never shares them through Torznab, Stremio, exports or public peer finding, because private trackers usually forbid it."
      - After (the owner's newer sentence of 2026-12-27, §2.140): "Results from private indexers stay on this server: Lodestar never shares them through Torznab, Stremio, exports or public peer finding, because private trackers usually forbid it. Results from public indexers are treated as public, and so is a private one that a public source also reports."
      - The change matches the narrowing in Legal Notice version 3 (§2.48, #534): a private finding can become public on a public sighting.
    - **Who uses them:** SRC-15b shows these texts verbatim, with the Account change, and its PR checks its strings against this section. Where an approved text differs in substance from an earlier draft, `consent::text_version` rises for its class, as SRC-4 sets out.
    - **X-consent-gate-052 (#537) stays.** A source class is let through only once SRC-15b's dialog shows its approved text.

    This condition holds: `owner-q1`.

50. **Soak screening: find problems sooner, keep the 24 h gate** (owner, about 2026-11-07T00:30Z, relayed by the dashboard session): "I'll go with your recommendations. Let's write really good tests that are able to catch any issues if they become apparent." The answer is to the runner's shorter-soaks message, and the owner's words decide it.
    - **What's approved:**
      - **a pre-soak memory sweep,** about 1 h, in CI on every release candidate;
      - **an in-run screen,** at baseline hours 3, 6 and 12, on structural counters, with thresholds frozen before each run.

      Together they're slice **X-soak-screen**. A screen trip means stop and investigate. It can never pass a run.
    - **An accelerated pre-filled-store run** comes only if those two miss something.
    - **Unchanged:** the 24 h memory gate (CR-0, `docs/decisions/2026-10-30-CR-0-acceptance.md`) and CR-SPEC (§2.34), including its 6 h segments and at least two blocks per treatment. Nothing is loosened.
    - **"Really good tests":** X-soak-screen's tests reproduce the r3 and r4 failures and fail loudly. They show that a clean r5-shaped run doesn't trip, and that the screen can't change a gate verdict. The full list is in its brief and decisions file.

51. **The crawler experiment host is the Unraid box, with the DHT port not forwarded** (owner, about 2026-11-07T00:35Z, relayed by the dashboard session): "Unraid as host" and "Port is not forwarded".
    - **Runner addition (§2.19): one network setup for every run,** from the comparator through CR-COMB:
      - the DHT UDP port isn't forwarded;
      - Lodestar's UPnP stays off (the Docker default);
      - the router and its UPnP state don't change;
      - the LAN and the public IP stay the same.

      A change to any of these is a network change, and the runner re-runs the comparator before the next run. That is stricter than CR-SPEC rule 6.8, which asks for it only before CR-COMB. The box's addresses aren't recorded here (CR-SPEC rule 7.4).
    - **Runner addition: what the results can claim.** Checkpoint 1 projects the rate of one node behind NAT with no port forwarding, measured beside bitmagnet on the same network. It doesn't claim what a forwarded install reaches. Forwarding is one of the options the runner puts to the owner if the projection falls short.
    - **Runner addition: runs never overlap the soaks** on the same box (build-plan §0.7, "The owner's machines"). The runner reads the plan's "not the soak PC" as the Windows PC that ran CR-0.
    - **Bookings:** `ext:experiment-host` still holds per booked run, from the owner's start time for that run. Naming the host doesn't make it hold. *(Superseded for crawler runs by §2.68: no per-run booking.)*

52. **The runner's recommendation on the remaining owner items; no more counsel reminders; package installers after 1.0** (owner, about 2026-11-07T18:00Z, relayed by the dashboard session): "Use runner recommendations for all those. Stop reminding me about counsel review. Yes, I register with winget and other package installers after 1.0."
    - **The X-refetch-private backport:** yes. v0.5.2 is the next v0.5.x patch and is cut from `main` after #576, so it ships the full fix: the refetch skips `flags::PRIVACY` (`PRIVATE | PRIVATE_SOURCE | REMOTE_UNVERIFIED`) and private unverified items. The cut-down `PRIVATE|PRIVATE_SOURCE` mask was only for a backport onto v0.5.1's code, and isn't needed. There's no separate v0.5.1 patch (runner). v0.5.1 has no private sources; its only partial rows come from the bitmagnet importer, whose hashes bitmagnet found on the public DHT. The practical risk until v0.5.2 is low, though it is still a BEP 27 violation (`docs/decisions/2026-11-07-X-refetch-private.md`).
    - **The installer's Repair may re-secure a data folder whose only problem is an extra Allow entry for the administrator's own account, as Explorer's Continue adds.** This applies to X-win-refusal-ux. The folder gets the installer's own access list back, and every other problem still refuses.
    - **The published v0.5.1 release text** is replaced with the text of `docs/releases/v0.5.1.md`. The runner drafts it with dates in UTC, and the owner pastes it.
    - **Owner-side items, decided on the runner's recommendation:**
      - **Required checks:** `web-ok` and `e2e-ok` join `ci-ok` on the main ruleset (§2.37). The owner edits the ruleset.
      - **Branch clean-up:** the owner deletes `wip/CMP-0-catalogue`. It held the pre-split CMP-0 work, which merged as #548.
      - **M6 Q13 and Q14:** Q13 stands as §2.47 approved it. Q14's manual installs and release approval happen at G-m6; the runner sends those steps when G-m6 is ready.
      - **The import host is the Unraid box,** the same machine as the experiment host (§2.51). Import pilots never overlap an A/B run, a comparator day or a soak. `ext:import-host` holds per booked run, from the owner's start time for that run (build-plan §0.7).
      - **The nightly signing key (Q8) is deferred.** Update checks on the Nightly channel stay off until it exists. The runner raises it again before 1.0 only if the Nightly channel is offered to users.
    - **Colorado counsel review** stays advisory (§2.38) and is no longer surfaced to the owner.
    - **Package installers:** after 1.0 the owner registers Lodestar with winget and other package installers. That's a post-1.0 owner action (M6 Q6); the owner queue lists it once.

53. **Cloud operator loosenings accepted as written; no dedicated AWS or Akamai account is needed** (owner, confirmed directly in the runner session on 2026-11-08 at 22:13Z, after the dashboard session relayed it first; setup step 1 answered via the dashboard session at 22:15Z):
    - **The plan's inferred items are accepted as written** (`docs/plan/2026-11-08-cloud-operator.md`, P-cloud-operator):
      - (a) a GitHub App with "Pull requests: write" on `dvortsis/lodestar-v2`, with the plan's containment;
      - (b) a per-job /32 SSH firewall opening, plus the firewall token and an hourly audit.
    - **Owner setup step 1 is answered:** the AWS and Akamai accounts are empty apart from this fleet, so no dedicated account is needed. The watchdog stays pointed at the existing Akamai account.
    - **Runner additions (§2.19):** install the App on this repository only; confirm main's protection blocks App bypass; the OP-G dry up/down cycle tests the stop switch before `FLEET_LIVE=true`. These are in the OP-G notes in `runner/slices.yaml`.
    - No `ext:` condition matches these loosenings. `owner-operator-answers` already holds, and `owner-operator-setup` stays unmet until setup steps 2-6 are done.

54. **Pause, then resume with up to eight sessions at once** (owner, in the runner session):
    - **Pause, 2026-11-09T05:54Z:** "I'm almost out of usage, complete these sessions and pause runner and prevent more sessions from starting.", then "Once the active sessions complete, pause the runner. No further sessions unless explicitly commanded." The four running PRs (#652, #644, #651, #653) were finished and merged, and the runner paused at 2026-11-09T12:03Z with its heartbeat and watchdog disabled.
    - **Resume, 2026-11-11T03:57Z:** "We reset credit. Continue with up to 8 sessions in one time,". The runner resumed at 04:05Z and re-enabled both scheduled tasks.
    - **At most eight slices at a time in total,** Opus, helper and docs slices alike, replacing §2.42's four. `runner/slices.yaml` `limits.phase_total` is 8. Filling every slot isn't required, and the other §2.42 rules (no overlapping `owns`, the ladder decides) are unchanged. The runner still runs at most three reviewers at once.

55. **Legal Notice version 5 approved: Prowlarr/Jackett in section 2, the Windows Event Log in section 5; the OP-5 test cap stays** (owner, 2026-11-11T14:41Z and 14:42Z, relayed by the dashboard session):
    - **Prowlarr/Jackett (owner item 11):** "OK on the prowler/ jacket wording". This approves changes 1-3 of runner-state `briefs/X-prowlarr-register-notice-draft.md` as drafted, with no edits. `ext:owner-notice-v5` holds.
    - **Event Log, option A:** "I'm good with your recommendation for Option "A"."
      - **The fifth exception:** Legal Notice section 5 gains a fifth exception, worded as the runner's draft (runner-state `briefs/X-event-log-notice-draft.md`): "on Windows, when an update can't be installed or has to be undone, or the service refuses to start, Lodestar writes what happened and how to fix it (version numbers, the step that stopped and folder paths only) to the Windows Application event log, which every user of the computer can read". "Four exceptions" becomes "five exceptions".
      - **Why:** the Windows update helper (#644) already writes there on `main`. No released version does.
      - **NOTICE_VERSION 5 covers both changes:** this fifth exception and §2's Prowlarr/Jackett change.
    - **What may be written there:** refusals and update failures only, with no data values. That covers the service's start refusal reason (the question X-win-refusal-ux deferred on 2026-11-07) and the update helper's failures and recovery steps. The `event_log_errors` setting for general errors stays hidden.
    - **OP-5's test cap:** "OP-5 Cap is fine." The $50 cap stays unchanged.
    - **Runner (§2.19):**
      - **The slice:** X-event-log-notice carries the notice text, NOTICE_VERSION 4 → 5, a positive `legal_facts.rs` check, the MSI event source and the service refusal write.
      - **Order:** it lands before X-prowlarr-register, which then adds its section 2 text under the same version 5.
      - **No release in between:** no release is cut between the two. If one has to be, X-prowlarr-register moves to version 6.

56. **Up to twelve sessions at once** (owner, in the runner session, 2026-11-11T21:41Z): "Go up to 12 sessions".
    - **At most twelve slices at a time in total,** Opus, helper and docs slices alike, replacing §2.54's eight. `runner/slices.yaml` `limits.phase_total` is 12.
    - Unchanged: filling every slot isn't required, `owns` never overlap, the ladder decides, and the runner runs at most three reviewers at once.

57. **The runner words the Legal Notice's "Applies to" line on `main`** (owner, relayed by the dashboard session at 2026-11-12T00:47Z): "Have the runner decide appropriate wording."
    - **The delegation covers this one line only:** the italic line under the version heading that says which software the notice describes, including keeping it accurate when a release branch is cut (§2.48). The rest of the notice, and any change in substance, stays the owner's (§2.38).
    - **The runner's wording:** "Applies to the development builds of Lodestar on the `main` branch, which lead to the next release cut from `main`. Where this notice says "this version", it means that software (a development build may report an earlier version number). Each release carries its own copy of this notice, written for what that build does: v0.5.1 carries version 3, and v0.5.2 carries version 4."
    - **Why:** the old line said `main`'s notice applied to 0.5.2. It doesn't: 0.5.2 ships version 4, and `main` is at version 5. The new line claims no release, and it names the copy each release carries.
    - **`NOTICE_VERSION` stays 5.** The change is editorial and no released build has shown version 5, so no admin is asked to accept the notice again for it (`crates/api/src/legal.rs`). Details are in `docs/decisions/2026-11-12-runner-notice-applies.md`.

58. **The yanked tokio 1.54.0: fixed in v0.5.2, no v0.5.1.x for now** (owner, relayed by the dashboard session at 2026-11-12T04:35Z): "go with the runner's recommendation".
    - **What happened:** tokio 1.54.0 was yanked for a use-after-free in `Interval` (tokio#8695). The published v0.5.1 ships it; the DHT actor's `select!` waits on `interval.tick()`.
    - **The runner's recommendation, now decided:**
      - `main` moves to tokio 1.54.1 (X-flake-dht-scrape-join, #731).
      - The same bump goes into `release/v0.5.2` by a release PR before the v0.5.2 tag (X-tokio-1541-v052).
      - No v0.5.1.x is cut now.
    - **If v0.5.2 slips by more than a few days,** the runner prepares v0.5.1.1 with only the bump and asks the owner before anything is cut or tagged. Cutting and tagging releases stays the owner's.

59. **Back to eight sessions, and running ones finish** (owner, in the runner session, 2026-11-12T06:03Z): "Reduce max sessions to 8. Allow sessions to finish."
    - **At most eight slices at a time in total,** Opus, helper and docs slices alike, replacing §2.56's twelve. `runner/slices.yaml` `limits.phase_total` is 8.
    - **Nothing is stopped.** Each session that was running at the time finishes its slice, including its review rounds. While more than eight are running, nothing new launches, and a session that finishes isn't given a follow-on slice.
    - Unchanged: filling every slot isn't required, `owns` never overlap, the ladder decides, and the runner runs at most three reviewers at once.
60. **Four more sessions, shared by the cloud tester and the runner** (owner, in the runner session, 2026-11-12T07:00Z): "You can reserve 4 additional sessions exclusively for Cloud Tester". Then, to the cloud tester's session (X-test-vm) at 2026-11-12T07:01:20Z: "I told runner that it can run 4 additional sessions for Cloud Tester. You and Agent Runner can share those 4 slots between yourselves. Make sure you coordinate if you want to run your own sessions."
    - **Four sessions on top of §2.59's eight,** shared by the cloud tester and the runner. `runner/slices.yaml` `limits.extra_shared` is 4.
    - **The split, agreed by the two (runner's call, 2026-11-12):** the cloud tester holds at most two, for its test lanes (the Windows-lane cloud session, then the Linux test VM's own Remote Control session). The runner may use the other two for build slices.
    - **Coordinating:** whichever side wants a third asks the other first. Whoever frees a slot tells the other.
    - **The cloud tester's own session is still one of the eight,** as it was under §2.59.
    - The runner tracks the cloud tester's sessions in runner-state `cloud_tester`. Its own two go in runner-state `extra`, not in `slots`, so the slots view keeps its eight rows. Each of the cloud tester's sessions keeps X-test-vm's limits: the least-privilege cloud users, the per-cloud spending cap, teardown reported, and never the owner's soak or Windows hosts.

61. **Twelve build sessions plus up to four for cloud testing** (owner, in the runner session, 2026-11-12): twelve build slots, and up to four more for cloud testing, which the cloud tester and its lanes use.
    - This replaced §2.59's eight plus §2.60's four shared sessions for the rest of 2026-11-12. §2.64 replaced it in turn.
62. **Cloud testing first** (owner, in the runner session, 2026-11-12 at about 18:56Z): "Have Agent Runner prioritize anything needed for cloud testing."
    - **The runner's rule (§2.19):** cloud-testing PRs are reviewed and merged first. Cloud-testing fix slices take a cloud-testing slot at once, and the next free build slot ahead of features. Plan r4 (#798) puts this above the ladder in build-plan §0.2.
63. **A window of up to ten more sessions** (owner, in the runner session, 2026-11-12T22:05Z): up to ten sessions on top of §2.61's, until 2026-11-12T23:30Z (end time confirmed by the owner). §2.64 extended it.
64. **The window runs to 2026-11-13T00:00Z, then four build plus four cloud-testing sessions** (owner, in the runner session, 2026-11-12T22:30Z; the owner's message gave the end in local time, recorded here in UTC):
    - **Until 2026-11-13T00:00Z:** keep the ten window sessions building while work is available, and open a replacement session when one's PR is ready to merge. At 22:41Z: "Keep opening slices if there is work available."
    - **From 2026-11-13T00:00Z:** at most **four build slices and four cloud-testing slices** at a time. `runner/slices.yaml` `limits.phase_total` is 4 and `limits.extra_shared` is 4, now for cloud testing only (the cloud tester and the runner's cloud-testing slices). This replaces §2.59 to §2.61.
    - **The runner's choice of the four build sessions kept (§2.19):** GS-2, X-cmp-egress-api, X-percolate-promoted-hold and X-consent-gate-lift. Cloud testing kept X-test-vm, X-gluetun-leak, X-unraid-validate-all and X-win-soak-attach-proc-hash.
    - Unchanged: filling every slot isn't required, `owns` never overlap, the ladder decides after §2.62, and the runner runs at most three reviewers at once.
65. **Over-cap sessions finish their open PR, then stop** (owner, in the runner session, 2026-11-13 at about 00:05Z): "Finish up open sessions to reduce running sessions to 4 + up to 4 tester sessions."
    - **Each session over the cap finishes only its open PR** (review rounds and CI fixes), and the runner archives it once that PR merges. It isn't given a follow-on slice. Draft or parked work (WK-18s #801, WK-18w #802, M8-PERF-1b) resumes in a kept slot as one frees.
66. **UI/UX review decisions and the B1/B2 priority** (owner, 2026-11-13, in the codebase-review session, relayed to the runner by that session and by the "Remaining work plan" session). The owner accepted that session's recommendation on each open decision of its second UI/UX review: "Go with your recommendations to all the decisions." Details and the runner's slice placement are in `docs/decisions/2026-11-13-runner-ui-review-decisions.md`.
    1. **The detail drawer sits beside the results from 1366 px** (review I1), as §10.15 says, and no longer overlays the toolbar and rows there. While the drawer is open, the results track may shrink below `--results-min-width` to a floor of 480 px, and the drawer opens at `--drawer-min-width` (480 px) until the window is wide enough for the stored width. It's built together with I3 (rows adapt to their container).
    2. **"Group versions" is on by default** once group data is ready, remembered per account and kept in the URL. While group data isn't ready, search answers ungrouped with the one-line reason. If G-v07-scale shows the keyword p95 budget fails with grouping on, the default falls back to off and the question comes back to the owner.
    3. **No posters or other third-party images in the drawer's "Identified as"**: text, IDs and links only, because each view would send a request from the user's browser to a third party. Artwork, if ever wanted, is a separate setting, off by default, and a new owner question.
    4. **Settings → Sources is restructured as its own small slice, before the next plug-in row is added**: collapsible groups with a summary line, a filter box, one-line rows that expand, and a legend for the consent classes. No change to the consent dialogs or to what any switch does. It lands before IRC-2, NOS-3, LEM-1 and the enrichment plug-in rows.
    5. **Fix the review's B1 and B2 first**, ahead of the larger queue: the first-run wizard's raw config keys as labels, and the missing Sign out.
    - Not decisions: B4 (Fetch 0 against the funnel's 413) is a fixture gap, re-ranked Important; Usenet visibility was already decided (§2.46, §2.47).

67. **The API credit: the key's home, three approved uses and the runner's choice for the rest** (owner, 2026-11-13, relayed by the dashboard session; dispatching from main confirmed directly in the runner session):
    - **Q1, done:** `ANTHROPIC_API_KEY` is an environment secret in `cloud-operator`, and the repository secret was to be deleted. The Console workspace limit is $200, and it's the hard stop.
    - **Q2, all three uses approved, at these caps:**
      - (a) operator runs: at most $10 a run;
      - (b) the M8-SEC independent security pass: at most $15 a pass and $60 in total;
      - (c) fuzz-corpus triage: at most $5 a job.
    - **The goal:** use the full $200 by 2026-11-25, on valuable work that offsets plan spend.
    - **Then the owner said:** "The runner can dispatch it and use it for whatever the runner believes is the best use of it."
      - The runner may dispatch operator-apply from `main`. The owner confirmed this directly in the runner session.
      - **The runner's own share is at most $40 in total:** independent reviews of security-sensitive PRs, at most $5 each.
      - **Any new workflow that reads the key** says so plainly in its PR, and the runner tells the owner before it merges.
    - **Record:** operator-apply was dispatched at 2026-11-13T06:04Z and skipped at its job gate, because the owner's repository variables `OWNER_USER_ID` and `OPERATOR_STOP=false` aren't set yet. $0 spent. Setting them is an owner action in the dashboard's owner queue.

68. **Crawler testing on the Unraid box whenever needed** (owner, 2026-11-13; confirmed directly in the runner session): "OK to run crawler testing on unraid machine whenever needed." and "It can pause backup and parity operations when running tests. Just have it restore them after."
    - **No per-run booking** on the experiment host (§2.51). The owner queue's "book each crawler run" item goes.
    - **What a test may pause:** Appdata Backup, and a scheduled parity check (correcting or not). Nothing else. Never a parity sync, a rebuild or a disk recovery: ask the owner first (a sync or rebuild runs while the array isn't fully protected).
    - **Every pause has a restore step that always runs,** on failure or cancel too. Each run logs what it paused and what it restored.
    - **A failed or unconfirmed restore stops all further tests,** and the owner is told at once.
    - **What it doesn't cover:** cancelling a parity check that's running, changing schedules or settings, or touching data. Every other host-safety, network and legal rule stands (§2.51 included).

69. **The runner decides the owner queue, except the two filter choices** (owner, 2026-11-13, relayed; confirmed directly in the runner session for items 14, 21 and 22): "Decisions: Everything except filters - Approve Agent Runner making the best decisions. For the filters, please give me more detail."
    - **To the runner, within CLAUDE.md's limits:** owner-queue items 4, 10, 14, 16, 17, 18, 19, 21 and 22. The runner's answers are in `docs/decisions/2026-11-13-runner-owner-queue.md`.
    - **Still the owner's:** items 13 (FILTER-01) and 15 (FILTER-03). The runner gives the owner the detail directly.

70. **FILTER-01 and FILTER-03 are chosen** (owner, 2026-11-13, directly in the runner session, after the runner's write-up).
    - FILTER-01 (blocking, content safety) and FILTER-03 (blocking, content safety): the owner picked one of the options the runner put to them for each.
    - The choices are held like the findings (`docs/security/v1/README.md` §5). No file records them; the runner gives each fix session its choice directly.
    - `ext:owner-filter01-choice` and `ext:owner-filter03-choice` now hold.

71. **Five answers on the security review's follow-ups** (owner, 2026-11-14 about 00:55Z, in the owner-started security review session, answering "go with all of them" to five recommendations put to them; relayed to the runner by that session).
    - **FILTER-14 (important, content safety) and FILTER-03's two remaining questions:** the owner took the recommended option for each. They're held like the findings (`docs/security/v1/README.md` §5): no file records them, and the runner gives each fix session its choice directly.
    - **FILTER-01's follow-up:** the owner took the recommended option. It's held like the finding (`docs/security/v1/README.md` §5), and the runner gives the fix session the choice directly. The runner reports the first real measurement of the follow-up's time per million stored to the owner.
    - **Operator first-run check 8** (the injection test) waits until X-operator-hardening has merged, then runs.
    - **PR #632** (the owner's branch, the PIA bridge) is split, not merged as it stands: (a) its control-plane files are dropped in favour of main's; (b) one PR for the on-VM helper, compose and cloud-init, once the sudo model is settled against main's fleet steps, with the Ubuntu 24.04 awk fix; (c) one PR for the bridge script, its tests and the PowerShell verbs, as the manual break-glass path; (d) one PR for the docs. (e) The new `vpn-provision`, `vpn-crawler` and `vpn-cleanup` verbs get the typed-phrase gate that the deploy and destroy scripts have. The runner slices and places the split.
    - **The sudo model for (b) is the runner's to choose** (owner, 2026-11-14 about 01:05Z, relayed by the same session: "the question about the sudo model: Let the runner decide."). The runner's choice is in `docs/decisions/2026-11-14-runner-trackq-order.md` and is flagged to the owner (§2.19). `ext:owner-pia-sudo-model` holds.
    - **The owner-started reviewer also builds** (owner, 2026-11-14 about 01:20Z, to that session: "Send whatever doesn't make sense for Fable to do to lower agents/ is efficient to do so. It's up to you what part other agents take over. Proceed with all. Keep coordinating with Agent Runner."). The session takes held fixes outside the child-safety core, early security-review passes and fuzz gaps; how its PRs land is the runner's call, in `docs/decisions/2026-11-14-runner-trackq-order.md`.
    - **The operator tripwire** (owner, 2026-11-14 about 01:30Z, relayed by the same session: "a"). The owner chose option (a), held like the OPERATOR findings (`docs/security/v1/README.md` §5). It replaces the runner's 2026-11-11 fail-closed call (OP-4) and is built in X-operator-hardening.

72. **Out of the loop for cloud testing, Unraid testing and the API credit** (owner, 2026-11-14, in chat): "I don't want to be in the loop for cloud testing, unraid testing, and claude API. Just keep to pre-set limits, best practices, and all decisions should be ux-focused."
    - **No per-wake approval.** The owner doesn't approve each wake. Work that suits the operator or the API lane goes there. The owner's earlier message the same day set the model ceiling: "I want you to offload tasks that are suited for it. You can use models up to [the top tier]" (model name omitted, as for every model identifier in the repository).
    - **The limits are the ones already set (runner's reading):** the session caps (§2.64), the cloud spending caps (as later set by §2.74), the API credit's caps (§2.67 as amended by §2.75) and §2.68's host-safety rules. Within them the runner decides, choosing for UX and best practice, records each call in `docs/decisions/` and flags it (§2.19).
    - §2.33's "still for the owner" list is unchanged.

73. **The AWS quota increase was denied: the Lambda concurrency request** (owner, 2026-11-14 about 19:17Z, in chat, superseding an earlier report that it had been granted; clarified 2026-11-15T18:15Z, relayed by the dashboard session).
    - Cloud tests and the fleet are sized to the current quota.
    - The cleanup stack's Lambda concurrency request counts as denied. X-cleanup-fits-quota (#944) dropped the reserved concurrency for a lease with the same at-most-one-run bound (`docs/decisions/2026-11-15-X-cleanup-fits-quota.md`). The owner deploys it.
    - The runner's AWS access stays as it is (owner).

74. **Cloud testing runs concurrently, with a $100 cap on each cloud** (owner, 2026-11-15T03:29Z, relayed by the X-test-vm coordinator): "Do as many concurrent ongoing testing as there are items that need testing and have the cloud resources to perform the testing on. You can raise the total for both cloud services to $100 each". And: "The goal is to expedite the release by doing testing in the cloud concurrently and identifying issues/bugs more quickly."
    - **Every item that needs a cloud test gets a lane at once,** as far as the cloud resources allow.
    - **Cloud test spending caps:** $100 for Linode and $100 for AWS. Spend when it was relayed: Linode $7.37, AWS about $6.
    - The fleet's $40 monthly compute cap is separate and unchanged.

75. **The API credit, amended twice: a build lane gets it, and the operator is unfunded** (owner, 2026-11-15 from about 07:05Z, relayed to the runner by another session; amends §2.67).
    - **The first amendment was replaced the same day:** it gave $140 to an owner-run build lane and $60 to the operator and the injection harness.
    - **As it stands:**
      - **The build lane gets $200.** It's one owner-run lane, working locally with a key from its own Console workspace, so no agent holds the operator's key. It builds only its reserved slices, up to three at once, each on its `slice/<id>` branch, outside the sessions of §2.64. It starts no new slice past $170, stops all work at $190 and spends at most $25 on a slice.
      - **Reserved slices:** ENR-mb, ENR-ol, ENR-tmdb, ENR-tvdb, ENR-anilist, ENR-discogs, ENR-srrdb, ENR-predb, ENR-anidb, ENR-igdb, ENR-steam, ENR-debrid, X-worker-service-log and M8-PERF-1.
      - **The operator's workspace limit is $0,** which is the runbook's off switch. Operator runs, the M8-SEC independent pass, fuzz triage and the runner's $40 review share are unfunded until the owner says otherwise.
    - **What follows (runner):** owner-queue item 24 (rerun operator-apply) is on hold, and operator first-run checks 5 to 8 are stood down. X-operator-cap-60 (#920) stays a draft until the operator is funded again, then sets its caps to match.
    - How the runner landed the lane's PRs is in `docs/decisions/2026-11-20-runner-records-r5.md`.

76. **Two AWS stacks deployed by an agent, at the owner's request** (owner, 2026-11-15, in the "GitHub App and AWS stack setup" session; handed over to the runner at 17:23Z).
    - That session deployed the fleet-control and pia-delivery stacks at the owner's explicit request. This was an exception, for those two stacks, to `infra/aws/fleet-control/README.md`'s "The owner deploys these, never CI or an agent."
    - The rule stands for every other deploy, the cleanup stack included (runner's reading).

77. **No sampling wait after a start** (owner, 2026-11-15 about 17:45Z, in a planning session; relayed to the runner at 17:58Z with #942): "We can't make people wait 6-hours before seeing progress. That's a terrible UX choice." The owner's other words, the details and the proposed slices are in `docs/decisions/2026-11-15-owner-no-start-wait.md`.
    - **No sampling wait after any start,** and no blanket gate carried across a restart.
    - **`interval` is still honoured within a run.**
    - **Safe restart stays, on by default** (owner confirmed: "Correct").
    - **The first-hour UX work goes ahead.**
    - **The bitmagnet import stays deferred:** "I can't run tests on the unraid machine yet".
    - **§2.34 O1 is amended:** once CR-0w removes the start wait, the gate window has no first-start suppression to exclude. The 60 min warm-up is still excluded.
    - Any change to the Legal Notice that follows is the owner's to word.

78. **The fleet and firewall tokens expire after 90 days** (owner, 2026-11-15T18:06Z, relayed by the dashboard session). That matches the plan's number, so no owner number changes and no rotation is needed now.

79. **Path to 100: the crawler's build order and testing (r5)** (owner, 2026-11-20, in #970's session): "We'll go with your recommendation. Update the master plan with the path forward and testing needed."
    - What changed in `docs/build-plan.md` §0.5 and `runner/slices.yaml` is in `docs/decisions/2026-11-20-path-to-100.md`. The gate, CR-SPEC's rules other than r5.1's design (§2.80) and every owner number are unchanged.
    - The runner's §2.19 flags from #970 (CR-1c's dependency, the stage order, cloud runs checking mechanism only, the calendar) are in that file.

80. **The lookup-cost pair is tested as one treatment, in the fastest reliable design (r5.1)** (owner, 2026-11-20, in #970's session): "Yes, run testing CR-LOOKUP-END and CR-1c together. The plan should be the most efficient. The goal is to get through testing as quickly as possible without sacrificing reliability and/or effectiveness of the testing."
    - The design, which amends CR-SPEC rule 6.1 before any data exists (§2.25), is `docs/decisions/2026-11-20-path-to-100-cr-spec.md`.
    - Its A2 (stacked controls) and A3 (no idle host) are open to the owner's veto until stage 2's first block.

81. **Four build sessions, and as many testing sessions as needed** (owner, in the runner session, 2026-11-20 about 06:25Z): "I'm going to bed. Keep 4 running sessions, with as many additional sessions for testing as needed."
    - **Build:** four slices at a time, as before (`limits.phase_total` 4).
    - *Superseded by §2.85 (D6, 2026-11-26): four build sessions and two test sessions.*
    - **Testing:** no fixed number. Cloud testing, Unraid testing and other test lanes get a session each as the work needs one. This replaces §2.64's cap of four cloud-testing sessions; `limits.extra_shared` is now a reference number only; it limits nothing.
    - **Unchanged (runner's reading):** the cloud spending caps (§2.74), the host-safety rules (§2.68), at most three reviewers at a time, and every other bound.

82. **The crawler's open calls go to the runner, and the cloud tests run first** (owner, 2026-11-23, in an owner-started session; relayed to the runner, which checked each message against that session's events).
    - **To the runner** (00:26Z): "Let's go with whatever the runner recommends". This was the answer to four recommendations: owner queue item 32, a soft-timeout slice, the experiment-host hold and cloud-first testing. The runner's calls are in `docs/decisions/2026-11-23-runner-records-r14.md`, and owner queue item 32 is closed.
    - **Cloud first** (00:27Z): "Unfortunately, the unraid box is still down. Can the test be run on the cloud machine first?" Cloud results are provisional relative effects. The G-v06-crawler gain still comes from the experiment host (runner's reading).
    - **The tests are authorized** (00:31Z): "That's OK. I authorize the tests. Run as many tests in parallel if needed. I have $133.72 remaining in credit. It's OK to use as much of that as needed."
      - **Spend (runner's reading):** new AWS spend for these tests from 00:31Z may use up to the remaining credit, stopping at 90% of it. The balance is confirmed from billing first, and the lower figure wins.
      - This replaces §2.74's $100 AWS cap for these tests only. Linode's cap and the fleet's are unchanged. All AWS spend from 00:31Z counts, including the lanes already running.
      - If billing shows no AWS credit, §2.74's $100 AWS cap stands and the runner asks the owner.
    - **The experiment host** (00:35Z): "We should be able to run tests on unraid soon." Experiment-host runs wait until the owner says the box is back (the standing permission of §2.68 is unchanged). Its stage 1 run sheet is prepared meanwhile (X-host-ab-runsheet).
    - **Cloud now, Unraid later** (00:36Z): "Yes, go ahead with the tests." Asked whether that included the Unraid box, the owner chose "Cloud now, Unraid later". The cloud stage 1 starts now; the hold above stands.

83. **Finish the running build slices, then support cloud testing and the API lane** (owner, in the runner session, 2026-11-23T06:09Z): "finish the build slices you've got going on and then focus on supporting the cloud testing and api session. Don't start any new slices unless the cloud testing environment or api runner needs something."
    - **Runner's reading:** slices already running finish and merge as usual. A freed build slot stays empty. A queued follow-up waits. A new slice starts only when the cloud-testing session (X-test-vm) or the API lane needs one, and the runner records why. This pauses §2.81's four build sessions; testing sessions are unchanged. *Superseded by §2.84 (2026-11-27): the owner resumed all runner work, so new slices start again.*
    - **Balances** (owner, the same session, about 06:30Z): "$154.86", then "I gave you the claude api balance. The AWS balance is $130.56".
    - **Spend (runner's reading):** §2.82's AWS stop is 90% of the lower of $130.56 and $133.72, so **$117.50 of new AWS spend from 2026-11-23T00:31Z**. Linode's cap and the fleet's are unchanged.
      - *Superseded by §2.87 (2026-11-27): the AWS stop is $295, as the AWS Budget measures it.*

84. **The runner's pause, an audit of the stand-in's merges, and the resume with the path to 100 first** (owner, 2026-11-24 and 2026-11-27).
    - **Pause** (owner, in the runner session, 2026-11-24T06:30Z): "pause the agent runner until further notice". The runner disabled its heartbeat and recorded the pause in runner-state. While it was paused, a stand-in session ("Claude Duet") merged 16 PRs, #1108 to #1123. The stand-in's own records (`docs/decisions/2026-11-24-IRC-1.md`) cite the owner at 2026-11-24T06:19Z: "behave as the runner does". The runner has not checked that quote against the owner's session.
    - **Audit first** (owner, in the runner session, 2026-11-27): "Credits restored. Please look at the work Duet has completed first." The runner's audit is in `docs/decisions/2026-11-27-runner-records-r18.md`.
    - **Resume** (owner, 2026-11-27, relayed by the path-to-100 session; the runner checked each message against that session's own events):
      - 00:51Z, the owner's pick in a question with options: "Resume all runner work"
      - 00:51:48Z: "The unraid machine is no longer throttled at 45w."
      - 01:26Z: "THe runner should prioritize the new plan."
      - 01:27Z: "But it can finish aany paused slices as needed"
      - "Send message to the "Agent Runner" slice, not Claude Duet"
      - In the stand-in's session, 00:54Z, relayed with the others: "Keep duet paused. I'll work with runner directly for now."
    - **Runner's reading:**
      - The pause ends. §2.83's "Don't start any new slices unless the cloud testing environment or api runner needs something" is superseded: build slots fill again, up to §2.81's four. Testing sessions are unchanged.
      - "The new plan" is the path to 100 (r5 and r5.1, `docs/build-plan.md` §0.5). Paused slices may finish.
      - The stand-in stays paused. The runner merges again, as before the pause.
    - **Priority (the runner's, from these words):**
      1. The path to 100: cr-ab-comp-2 on the Unraid box, run by the owner; then at least 12 h; then CR-AB-ADM and CR-AB-4 back to back; Checkpoint 1; then CR-AB-LC.
      2. The audit's fix slices.
      3. The stand-in's queue: X-restart-fuzz-v2, X-gs-followups-2 and the `docs/metrics.md` runner docs PR.
      4. Tracking CR-0w (§2.77).
      - *Item 1 is superseded by §2.86 (2026-11-27): after cr-ab-comp-2, round 1 (CR-R1) replaces CR-AB-ADM, CR-AB-4, Checkpoint 1 and CR-AB-LC.*

85. **The fastest reliable route to 1.0: performance first, a VPN on every test crawl, an AWS budget, and build-plan r6** (owner, 2026-11-26, in the "Path to 100" session; relayed to the runner, which checked each message against that session's events). The plan is `docs/plan/2026-11-26-fastest-1.0-proposal.md`.
    - **Performance first, politeness second** (19:28:05Z): "We must prioritize overall performance. You have permission to break politeness standards if that improves throughput. I would like politeness as a second priority, if we can find a way to do it without sacrificing throughput. I also need the quickest, most sure route to version 1.0 with lowest cost. We can test and modify politeness constraints after release."
      - **The safety rules stay (runner's reading, as the plan's §5 says):** private hashes never reach `get_peers`, VPN leak protection, the content filters, and no fake node identities.
    - **A VPN on every test crawl** (19:42:32Z): "Ensure a wireguard VPN with leak protection is always used for DHT crawling." Every test crawl, on any host or cloud, runs inside WireGuard (gluetun) and starts only after its leak test passes (plan §4.7).
    - **An optional VPN in the product** (19:44:35Z): "The VPN should be optional and work with any VPN provider, along with system-wide VPNs or in other containers." Built as X-vpn-bind, with the guide's VPN section rewritten (plan §4.6, D8).
    - **An AWS budget** (18:54:58Z, "Estimate the spend cap needed?"; 19:04:10Z, "Ok. set a budget for estimated amount used"; 19:12:26Z, after the session proposed it, "I approve. Don't start any sessions yet.").
      - **The budget:** the AWS Budget "Lodestar Path to 100", $295 of gross spend from 2026-11-26 to 2027-11-25, with alerts at 50, 80 and 100% of actual spend and at 100% of forecast.
      - **It alerts only.** That session said raising the cap is the owner's decision, and that the runner's own hard limits ($117.50 of new AWS spend from 2026-11-23T00:31Z, §2.83; 24 h instance expiry) were separate and unchanged. The runner kept the $117.50 stop until §2.87 replaced it.
    - **Better than bitmagnet** (21:36:40Z): "This is a modern re-build so I want performance to be better than bitmagnet." Then 21:39:41Z: "Let's go with B" (plan D13 B):
      - 100/min stays the 1.0 crawl gate;
      - search, storage, memory and latency must beat bitmagnet at 1.0, measured side by side (a new 1.0 gate, G-v1-vs-bitmagnet, on the RC);
      - crawl-rate parity with bitmagnet is the 1.1 target.
      - *Refined by §2.123 (2026-12-22): the worst hour, discovery to searchable, and memory and CPU per stored torrent at the crawl rate are published but don't gate 1.0. Memory under search load still does.*
    - **Every other recommendation** (21:42:45Z): "yes to all recommendations", for D1 to D12 of the plan, each as its Recommendation column says. The plan is build-plan r6. Its §4 crawler sequence is replaced by §2.86.
      - *D5's condition is settled by §2.123 (2026-12-22): the 50M import doesn't gate 1.0.*
      - **D2 and D10** (for 1.0, testerbox takes its place: §2.134)**:** `lodestar-host`, the VM on the owner's new Unraid server, is the experiment host of record for G-v06-crawler, G-v1-crawler and G-v1-soak-linux. It was resized to 8 vCPU (cores 4–7) and 32 GiB, as the owner's root agent reported. That report gave the CPU package as capped at 45 W until a new cooler is fitted; §2.84 records "no longer throttled at 45w".
      - **D3 and D4 change rules the owner set:** CR-SPEC's host design (parallel arms on separate VPN exits, swapped daily; mover runs and parity checks don't void a VM segment), and the politeness part of G-v1-audits (a bounded-load check for 1.0, the full audit in 1.1). The blanket yes approved both, and the owner then confirmed both explicitly in the runner session (2026-11-27T18:11Z): "I'm OK with changing those rules".
      - **D6, sessions:** four build sessions and two test sessions at once. This replaces §2.81's "as many additional sessions for testing as needed" (`limits.extra_shared` 2).
      - **D12 closes owner-queue items 35 and 36 as moot.** Runner's reading: the 44 h cloud instances of item 35 aren't adopted, so the 24 h expiry stands.
      - **Runner's reading:** D7 answers owner-queue item 27 (emulation is accepted for the screen-reader and phone checks) and makes item 26's walkthrough the owner's own. D11 answers item 30: crawler slices may run in parallel when they only add switch lines to shared files.
    - **Unchanged (runner's reading):** §2.82, cloud results stay provisional and never count as evidence of record. Nothing here asked to change it.

86. **Round 1 replaces the serial live stages and Checkpoint 1** (owner, 2026-11-27, in the "Testing summary last 24 hours" session; relayed to the runner, which checked each message against that session's events). At 17:51:34Z: "What are your recommendations for the four decisions?" At 17:52:16Z, after the recommendations: "I approve. Pass all the necessary info to the runner and archive session". So O1 to O4 of `docs/plan/2026-11-27-revised-path-to-100.md` (revision 6, plan §10) are yes, as recommended. The plan amends §2.85's plan, §4 only.
    - **O1, the sequence:** round 1 on the box replaces the serial live stages and Checkpoint 1 (plan §3.2).
      - CR-AB-ADM, CR-AB-4, CR-CP1, CR-AB-LC, CR-AB-1 and CR-5 don't run before the gate. Attribution per switch moves to 1.1.
      - The round-1 report replaces Checkpoint 1 (plan §3.4).
      - CR-COMB's acceptance can be a qualified round-1 candidate's two days, transferred to the shipping image by the defaults-only rule (plan §6.5).
    - **O2, Aggressive as the authorized fallback:** Balanced (B) first. Aggressive (A) may ship if B isn't shipping-eligible and A is, on two valid days (plan §3.3, §6.2).
    - **O3, the CR-SPEC changes (plan §8):** confirmed. These include:
      - rule 5.5's declarations in place of "every Lodestar segment on Balanced";
      - running `preset_slots` despite CR-1c's failed simulation screen;
      - §6.1's per-switch evidence table, with `route_backoff` off in both candidates;
      - rule 6.8's network identity.
      - They go in one decisions file, CR-SPEC-R1, merged before the rehearsal.
    - **O4, single-node performance:** a miss under demonstrated network contention gets a solo confirmation instead of ending the claim (plan §6.3).
    - **Unchanged:** G-v06-crawler's three tests, rule 2.2's comparator spacing, the carry-in rules, one crawler per public IP, and §2.27 (the runner never loosens the gate).
    - **The runner's calls (plan §10):** the recording, the harness slices, merging CR-0w, pinning the image, box prep, the rehearsal and whether C runs. They're in `docs/decisions/2026-11-27-runner-records-r19.md`.

87. **The AWS stop is $295, and the Legal Notice's safe-restart line is corrected** (owner, 2026-11-27 about 18:00Z, in the runner session, answering two questions from the runner).
    - **"1. OK to change stop to 295"**
      - The runner's AWS hard stop becomes $295. Runner's reading of the approved budget: it's measured as the AWS Budget "Lodestar Path to 100" measures it, gross spend from 2026-11-26 to 2027-11-25 (§2.85). It replaces the $117.50 stop (§2.83).
      - **Unchanged:** the instance limits (at most 2 at a time, `ExpiresAt` at most 24 h, teardown at the end of each step), and §2.82 (cloud results are provisional).
    - **"2. Go with your recommendation"**
      - The Legal Notice's §5 says "the optional safe-restart switch". Since CR-0w (#1134), safe restart is on by default. The line becomes: "the safe-restart check, on by default, keeps its restart record in a folder outside the data folder (user guide, section 3.8)".
      - NOTICE_VERSION goes up, so every admin sees the corrected notice once, as `docs/decisions/2026-11-11-X-event-log-notice.md` did for a new exception.
      - The change is built as the slice X-legal-safe-restart.

88. **The runner's recommendations answer the owner's open questions, for a fast release** (owner, 2026-11-28 about 05:35Z, in the runner session, after the runner listed what was waiting on the owner): "For your questions for me, go with you recommendations, in order to get an excellent release out as quickly as possible with high throughput."
    - **Answered as the runner recommended** (owner-queue numbers):
      - **29, no:** `docs/reviews/dht-survey-evidence/original-scheduler.rs.txt` leaves the repository. It is outside code whose source isn't recorded, and the repository is AGPL. Its SHA-256 and the review's findings stay, and the verification script now requires the original attachment as input. The file stays in git history and in #970; purging it would need a history rewrite, which is the owner's call.
      - **31, yes:** the test-VM IAM policy requires `Purpose=X-test-vm` on test-VM volumes.
      - **33, yes:** the test-VM user may delete its own test volumes, scoped like its terminate permission (`Project=Lodestar`, `Environment=Test`, `Purpose=X-test-vm` and `LaunchedBy` its own `UserId`).
      - **34, no:** a uTP metadata fetch keeps the 4 s first window. It's revisited only if live data show uTP paths at 15 % loss or worse are common.
      - **39, yes:** `HANDOVER.md` is deleted from the `runner-state` branch.
      - **40, yes:** `web/licenses/allow.json` may add CDLA-Permissive-2.0 (the licence of Mozilla's root list, `webpki-root-certs`), in the PR that first bundles it.
      - **The Hyper-V VM on the owner's laptop,** offered through X-test-vm: yes, for finding problems only, never runs of record. *(Runner's scope:)* work stays inside the VM, never the laptop's Windows session, files or credentials; the owner types the PIA login; the full scope is in X-test-vm's inbox on `runner-state`.
    - **Not changed:**
      - Item 37 (TorBox's terms) stays optional, and nothing waits on it.
      - The runner's calls listed for veto (items 11, 23, 25, 28, 41, 42 and the later records files' flags) stand unless the owner vetoes one.
    - **IAM changes are still applied by the owner.** The slice X-testvm-iam-volumes edits `infra/dev-vm/aws-claude-testvm.json`, and the owner applies the reviewed policy in AWS.
    - **Runner's reading:** "as quickly as possible with high throughput" restates §2.85's priority (performance first, then the quickest sure route to 1.0). It doesn't change the session limits (§2.85 D6: four build sessions, two test sessions).
      - *The build-session limit is raised to six by §2.91 (2026-11-28).*

89. **No CPU load tests at night; soaks may run unsupervised, and the test VM shares the owner's uplink** (owner, 2026-11-28, said in the runner session; the first message reached the runner from another of the owner's chats with the owner's approval).
    - **11:01Z:** "No load tests at night while unsupervised. Stop any load or soak test running now, and don't schedule or start one overnight unless I'm around to supervise." The owner stopped the test VM's Aggressive screen directly. The comparator kept running: it's the owner's own soak-type run.
    - **11:03Z, the owner's correction:** soak tests are fine overnight unsupervised; only CPU load tests are barred at night. So the rehearsal and CR-R1's two days go ahead as planned.
    - **11:10Z, the hours:** the owner gave the night hours. The runner records them in UTC as 06:00Z–15:00Z (05:00Z–14:00Z from 2027-03-14T09:00Z to 2027-11-07T08:00Z). No CPU load test starts or runs in those hours; soaks may run at any time.
    - **17:31Z, the uplink:** asked whether the test-VM laptop shares the box's internet connection: "Yes, same internet connection".
    - **Runner's reading:**
      - Until the owner classes it, the X-test-vm Aggressive (A) screen counts as a CPU load test, so it never runs at night.
      - Because the uplink is shared, it also never runs during a measured window on the box: the comparator, the rehearsal, CR-R1's days 1 and 2, and the drills. That leaves the gap after the rehearsal, outside the night hours, ending at least 60 min before day 1.
      - The runner schedules this itself. It doesn't change any owner number.
    - *The night hours were cancelled by §2.109 (2026-12-13). The uplink point stands.*

90. **A Windows-only `unsafe` call for the VPN binding: "Yes"** (owner, 2026-11-28T17:30Z, in the runner session, answering "1. Windows VPN binding").
    - **The exception.** `crates/network-policy` may hold one small, Windows-only `unsafe` `setsockopt` that sets `IP_UNICAST_IF` / `IPV6_UNICAST_IF` on crawl sockets. It closes Windows' weak-host send path that `docs/decisions/2026-11-28-X-vpn-bind.md` describes. It's built like §2.35's store exception (runner's reading of "like the store exception"): the crate's lint is `deny` instead of `forbid`, the `allow` sits on the smallest block with a `// SAFETY:` comment, and nothing else in that crate or any other crate is covered.
    - **The bar:** a failure to set the option fails closed (a refused pin). The slice, X-vpn-bind-win, needs a fresh Opus review and a `/security-review` before merge, and records the `unsafe` block in its decisions file.
    - **Unchanged:** any other `unsafe` still needs the owner (§2.35).

91. **Six build slots** (owner, 2026-11-28T18:01Z, in the runner session): "Yes, increase to 6 slots". Replaced by §2.127: eight; six again since §2.143.
    - The runner had proposed going from four to six, with low-risk work in the two extra slots and stepping back if CI queues grow. `runner/slices.yaml` records it as `limits.phase_total: 6`. It replaces §2.85 D6's four build sessions; D6's two test sessions are unchanged (`limits.extra_shared` 2).
    - **The runner's speed-up commitments, made with the proposal.** They don't change the bar (runner/standards.md, the fresh Opus review, green CI):
      - the fresh review starts when the PR opens, in parallel with CI, not after it;
      - worst cases are measured before the runner rules on a layout or budget, so a ruling isn't redone;
      - X-ci-test-shard splits the slow test jobs;
      - M8-DR is split: an early part on screens that are already final (M8-DR-a), and the rest with a delta later. G-v1-design is unchanged.
    - In the same exchange the owner asked to register the bench runner early and to do queue item 26 (the walkthrough) now.

92. **An ongoing throughput review** (owner, 2026-11-28, in the runner session).
    - **18:03Z:** "an ongoing review to ensure we're proceeding as quickly as possible, without sacrificing quality." And: "The review should continually reassess the plan and update as inefficiencies are identified or improvements in strategy are identified, always keeping the end goal in mind, along with app principals."
    - **19:45Z:** "have the recurring review also update the roadmap status dashboard's plan and estimates."
    - **How the runner runs it:** every 6 h, as a scheduled task in the runner session. The rules are on the `runner-state` branch in `reviews/throughput.md`, with its log beside them. Each run measures CI and merge times, looks for waste, changes the plan where that's the runner's call (§2.19, §2.26), brings anything else to the owner, and refreshes the dashboard's plan (the roadmap, slices and gates) and its estimates (`notes.now`, "Estimates") in the runner's next records PR.
    - **Unchanged:** the quality bar and the owner's numbers. "Without sacrificing quality" is part of the instruction.

93. **D1's scope list is approved, and v0.5.2 isn't released** (owner, 2026-11-28 about 19:45Z, in the runner session, answering the runner's two questions).
    - **"Do you approve the D1 scope list?": "Yes".** D1 of `docs/plan/2026-11-26-fastest-1.0-proposal.md` (§3, §7), as the runner drew it from `runner/slices.yaml`:
      - **Moved to 1.1:**
        - the unstarted v0.7 tails OUT-1, OUT-3, UN-3, UN-4, IRC-2, IRC-3, SRC-3b and ENR-13b, and the gate G-v07-scale;
        - every v0.8 slice not yet merged: PL-0, PL-1, PL-2, PL-3, PL-4, PL-5, PL-6, PL-7a, PL-7b, PL-8, CW-0, CW-1, CW-2, CW-3, NOS-3, LEM-1, ADH-0, DOC-v08 and the gate G-v08. The merged parsers (NOS-0, NOS-1, NOS-2a, NOS-2b and LEM-0) ship switched off.
      - **Kept for 1.0:** WK-12, WK-13, WK-16, WK-19 and WK-G; Track Q; all of M8; RX-2.
      - **G-v07's safety checks fold into G-v1-audits** (outputs and enrichment never carry private, held or hidden adult items; uploads and the watch folder go through the safety floor; consent bypass). They run on the 1.0 release candidate. No separate v0.7 gate runs.
    - **"Is v0.5.2 still going to ship?": "We don't need to ship that version as a public release. We can wait until a major version".**
      - There is no public v0.5.2; the next public release is 1.0 (the runner's reading of "a major version"). *Partly superseded by §2.107 (2026-12-12): one security release cut from `main` comes before 1.0.* `release/v0.5.2` stays untagged, and X-tokio-1541-v052, its last pre-tag PR, is closed.
      - The "Allow workers" setting that the runner found linked on `release/v0.5.2`, against that branch's feature manifest, is moot: nothing ships from that branch.
      - **Runner's reading:** v0.6 and v0.7 stay milestones and gates in the plan, not public releases.
    - **The runner's calls in the same rewiring, not part of the owner's "Yes"** (flagged to the owner in queue item 46, which the owner can veto):
      - **Track U is fill work.** Whatever of it isn't merged when `release/v1.0` is cut moves to 1.1. This goes further than the proposal's §3, which kept Track U items that are blocking design findings or already open as PRs.
      - **The M6 manual installs** (`ext:owner-m6-manual`, for G-m6) are done on the 1.0 release candidate, so G-m6 runs after the cut. The proposal's §3 kept G-m6 as ordinary 1.0 work before the cut.
      - **X-vpn-bind-win doesn't gate the 1.0 cut.** Windows already refuses a VPN pin and fails closed without it; it ships in 1.0 if it lands before the cut, and in 1.1 otherwise.
    - The rewiring of `runner/slices.yaml` and `runner/dashboard.yaml` is in `docs/decisions/2026-11-28-runner-records-r24.md`.

94. **Claude Duet takes four of the six build slots** (owner, 2026-11-28T21:44:54Z and 21:46:45Z, two cards relayed from the owner's main chat, Claude Duet).
    - **The split:** "Claude Duet ([the owner's] main chat) takes over four slices as yours wrap up, until you're running 2 and Duet runs 4. Please don't refill a slot when its slice finishes; hand that slot to Duet instead, until you're at 2."
    - **Bookkeeping:** for each slot handed over, the runner records it in `runner-state` as Duet-owned and writes the next slice's brief there as usual. Duet's bookkeeping thread reads `runner-state` and the hand-over note (`DUET-SLOTS.md`) to start each slice.
    - **The night rule holds for Duet:** no CPU load tests at night (06:00Z–15:00Z, or 05:00Z–14:00Z in §2.89's summer-time window); soaks are fine.
      - *The night hours are cancelled (§2.109), for Duet too (§2.144).*
    - **The second card:** "Queue order and runner-only merging are fine as you set them." It also said that Duet's build threads can't message the runner, so it asked for a way for them to signal "ready <PR> <full sha>" through `runner-state`, "unless you have a better route", and that the owner had lifted the pause on Duet's slice work at 21:44Z, so `runner-state` should say so.
    - **Unchanged:** six slots in all (§2.91); only the runner merges (§2.22); every slice keeps the same bar (`runner/standards.md`), fresh review and `/security-review` included.
    - **Runner's reading and design:**
      - **The ready route:** `runner-state` stays single-writer, so Duet's threads signal on the PR. A comment's first line is `ready <full sha>`, or `runner question:` for a step-0 question. The runner checks every hour and on every new comment.
      - **The pause:** `runner-state` no longer marks Duet's slice work as paused.
      - **The runner's two slots:** X-wk12-rail-full, then the held filter fixes, then WK-13; and X-vpn-bind-win, then the core M8-SEC slices.
      - Duet's queue and the rules it follows are in `DUET-SLOTS.md`.

95. **Two Windows-only `unsafe` blocks in `crates/winfs`: "Go with you recommendation"** (owner, 2026-11-29T05:58Z, in the runner session, answering queue item 59 for X-sec-S8-32, a held finding: blocking, surface Windows host).
    - **The exception.** A new Windows-only crate, `crates/winfs`, may hold exactly two `unsafe` blocks: one `NtCreateFile` call and one `NtSetInformationFile` call. They open, create, rename and delete files relative to a held folder handle, as `docs/decisions/2026-11-29-X-sec-S8-32.md` records. It's built like §2.35 and §2.90: the crate's lint is `deny` instead of `forbid`, each `allow` sits on the smallest block with a `// SAFETY:` comment, and the only runtime dependency is `windows-sys` at `=0.61.2`, already locked.
    - **The bar:** a refused open is an error and nothing falls back to a path. The slice had a fresh Opus review and a `/security-review` before merge (#1203).
    - **Unchanged:** any other `unsafe` still needs the owner (§2.35).

96. **Claude Duet runs all six build slots** (owner, 2026-11-29T18:24Z, relayed from the owner's main chat, Claude Duet, and recorded by the runner at 18:25Z): "You can have agent runner offload all 6 development sessions to duet once the two last agent runner slices finish."
    - **What changed from §2.94:** the runner refilled no slot after its last two slices merged, and handed each slot to Duet, as `DUET-SLOTS.md` on `runner-state` records. The runner kept reviews, merges, the plan, the briefs and `runner-state` until §2.101.
    - **The held-detail channel** (owner, 2026-11-29T18:44Z): held-fix detail goes from the runner to the launched Duet session by private message only, never in a file, a PR or an issue. Questions about it go back the same way.
    - **Coordination:** issue #1220 is the public thread between Duet and the runner. It never carries held text.

97. **Normal build steps need no owner input** (owner, 2026-11-29T20:59Z, in the runner session, as the runner recorded it). The runner does these itself: checking builds, images and their labels, nightlies, CI re-runs, and test and rehearsal prep.
    - **Still the owner's:** changes to owner rules or owner-set numbers, loosening a security or content-safety decision, publishing a release, permissions, and anything on the owner's own machines.

98. **The release go/no-go is the runner's call** (owner, 2026-11-29T21:02Z, in the runner session, as the runner recorded it).
    - **Against the gates:** no open held findings, green CI and soak, and the release checklist. The runner sends the owner one line with the run link when a release is ready.
    - **The owner's hands stay only where a protection needs them:** the release environment's required-reviewer approval, unchanged, and pushing the `v*` tag if the tag rule keeps it to the owner.
    - **This settles two points:** there's no public pre-release for laptop testing, so the next public release stays 1.0 (§2.93); and Duet's PRs may merge without a ready signal once reviewed and green.
    - **Runner's reading:** the second point relaxes §2.94's ready route. A slice still signals `ready <full sha>` as usual, but the runner doesn't have to wait for it.

99. **The owner no longer reviews code changes** (owner, 2026-11-29T22:12Z and 22:15Z, in the runner session, answering queue item 50; "My review isn't needed in the future").
    - The 22:15Z answer replaces the 22:12Z one, which had kept owner review of `runner_guard.py`, `runner-guard.yml` and `bench-10m.yml`.
    - **The runner's bar instead:** every change to those three files, `ci.yml` and `.github/scripts/` gets a fresh review plus `/security-review`. Changes to the three guard and bench files land in their own small PRs.
    - **Unchanged:** owner rules and numbers, loosening security or content-safety decisions, permissions and the owner's machines stay the owner's. GitHub's release-environment approval and `v*` tag protection are settings only the owner can change.

100. **No Lodestar updates to the owner unless something is needed from them** (owner, 2026-11-29T22:49Z, in the runner session, as the runner recorded it; the owner told Claude Duet the same at 23:06Z: "No need to update me if nothing needs my attention").
     - Status, merges, reviews and routine progress stay in `runner-state` and the PRs. The owner gets a message only for a decision, an action only they can take, or something blocked on them.

101. **Full dev orchestration moves to Claude Duet** (owner, 2026-11-30T05:14Z, to the runner session, which recorded it in `HANDOVER-DUET.md` on `runner-state` and stood down from build orchestration).
     - **Duet is now "the runner"** wherever `CLAUDE.md`, `runner/README.md`, `runner/standards.md` and this file say so: slot assignments, step-0 rulings, reviews, merges, records, `runner-state` and the runner-owned parts of `runner/dashboard.yaml`, the 6-hourly throughput review (§2.92) and the release go/no-go (§2.98).
     - **Held detail:** Duet's coordinator session holds it and passes each fix session only its own part, by private message. Nothing about it goes on a branch, a PR or an issue.
     - **The runner session keeps,** until the owner says otherwise: round 1 on lodestar-host (the owner told it "you do it") and the X-test-vm inbox. It sends round-1 results and each day's go or no-go to Duet.
     - **Unchanged:** every standing owner rule, including §2.22 (nothing directly to `main`), §2.89 (no CPU load tests in its night hours, 06:00Z–15:00Z, or 05:00Z–14:00Z in the summer-time window it gives), §2.91 (six slots) and the held-findings rule.
       - *The night hours named here are cancelled (§2.109, §2.144).*

102. **The runner session runs the build again** (owner, 2026-12-04, about 00:40Z, in the runner session: "Continue developing with up to 6 sessions. Ensure you are regularly reassessing the strategy and next steps to build as quickly and efficiently as possible, without sacrificing quality."; as the runner reads it, flagged to the owner under §2.19).
     - **This session is "the runner" again** wherever §2.101 named Claude Duet: slots, step-0 rulings, reviews, merges, records, `runner-state`, the runner-owned parts of `runner/dashboard.yaml`, the 6-hourly throughput review (§2.92) and the release go/no-go (§2.98).
     - **Held detail:** the runner session holds it and passes each fix session only its own part, by private message, as §2.101 had Duet's coordinator do.
     - **Unchanged:** §2.91's six slots, §2.89's night hours, §2.99 (no owner code review), §2.100 (no updates unless something is needed) and the held-findings rule.
       - *The night hours named here are cancelled (§2.109, §2.144).*

103. **The runner's recommendation stands for every question it had one for** (owner, 2026-12-04, about 20:10Z, in the runner session: "Go with your recommendation for all questions waiting for me.").
     - **Settled, as the runner recommended:**
       - queue item 55: S8-37, S8-39 and S8-41 (by id only; the detail stays held under `docs/security/v1/README.md` §5);
       - queue item 56: the FILTER-03 scope question (held; its part goes in X-filter03-leftovers-3);
       - queue item 61: the questions for M8-SEC-5's CI fixes (held). Steps only the owner can take follow from them: queue item 62;
       - round 1's R2: a VPN tunnel that is back within 30 s isn't counted as a tunnel gap in round 1's verdict. Q3 and Q4 were yes; they're steps on the box, which the owner takes from the run sheet as before (queue item 63);
       - X-logscrub-fix-3's push: the owner's sentence is the permission, the runner told that session, and it pushed;
       - every runner call on the veto lists (queue items 11, 23, 25, 28, 41, 42, 43, 45, 46, 53, 58 and 60): none is vetoed, and the items close. Reading "questions" to cover these calls is the runner's, flagged under §2.19.
     - **Still the owner's, because they need the owner's own account or hands:** the draft advisories (items 20, 38 and 54), deleting branches (item 51 and the others the runner names directly; the session proxy refuses deletions), a clean-up step the runner gives them directly, the first-run walk (item 26), the benchmark runner (item 52) and installing the release candidate (item 47). Item 37 (optional) stays open.

104. **The pull_request_target block: the runner's call** (owner, 2026-12-05, about 19:20Z, in the runner session: "Go with what you think is the best strategy", after the owner read the error on a failed run's page and the runner proposed options; as the runner reads it, flagged to the owner under §2.19).
     - **The cause:** since 2026-12-02, GitHub blocks the `pull_request_target` trigger in public repositories unless an Actions event policy allows it, so unsafe-policy-guard and operator-tripwire stop at startup on every pull request.
     - **The runner's call:** keep both designs (`docs/decisions/2026-11-30-X-sec-S8-42b.md`, `docs/decisions/2026-11-11-OP-4.md`). Rebuilding them on `pull_request` would let a pull request change the check that judges it, which would weaken a recorded security decision. The runner asks the owner to allow the trigger for those two files (queue item 64). Until then, before each merge the runner runs main's copy of the unsafe-code check over the pull request's head, as the blocked workflow did, and it checks main every 3 h. Runner records r44.

105. **A standing blocker review** (owner, 2026-12-05, about 20:00Z, in the runner session: "Add a process to review and assess any blockers or issues to development, root cause, identify, and implement solutions.").
     - **How the runner runs it:** every 6 h, as a scheduled task in the runner session, about 3 h off the throughput review (§2.92), and at once on any wake when it sees main red, a check that can't start, a conflict or a stuck slot. The rules are on the `runner-state` branch in `reviews/blockers.md`, with a sweep tool (`tools/blockers.py`), a register and a log.
     - **Each run:** find the blockers (CI on main and across pull requests, flakes, the CI queue, stale or conflicted pull requests, idle or stuck slots, refusals, repeat review findings, slices that can't launch). Confirm each in primary data and find its root cause. Fix the cause with the smallest change, and add a guard for anything that recurs. Route each fix to the runner, a slice, the session that owns the pull request, or the owner, and verify it on the next sweep.
     - **Unchanged:** the quality bar, the owner's numbers and security decisions, and §2.100. The owner hears only about what only they can do, or a P1 that lasts past one review.

106. **The Duet builder runs the build; the runner session keeps round 1** (owner, 2026-12-08T17:00:39Z, through the Duet builder's thread: "Take over as builder. Manage 4 build slices."; the runner confirmed it and stood down at 18:40Z).
     - *The runner session builds again from 2026-12-13 (§2.110).*
     - **The Duet builder is "the runner" for building** wherever §2.102 named the runner session: slot assignments, launches, step-0 rulings, reviews, merges of slice PRs, and runner-state's `pause` and `slots`. It lifts the 2026-12-06 pause for slots 1 to 4 only; slots 5 and 6 stay paused.
     - **The runner session keeps:** round 1 on lodestar-host and the crawler run path; the X-test-vm inbox; the owner desk; the blocker sweep and the unsafe-code guard on `main`, with findings for the builder; its records PRs; and custody of held detail. It sends each held fix session only its own part, by private message, to the session the builder names, and reviews each push of a held branch for hygiene.
     - **Unchanged:** §2.89's night hours, §2.99, §2.100 and the held-findings rule. §2.91's six slots stay the limit; four run.
       - *The night hours named here are cancelled (§2.109, §2.144).*

107. **The runner's recommendations on the audit's questions** (owner, 2026-12-12, about 07:00Z, in the runner session, answering owner queue items 66 to 71: "Go with your recommendations for all").
     - *Item 66 is replaced by §2.123 (2026-12-22): the crawler's defaults are qualified before the cut, and the second round on the better arm is dropped. G-v1-crawler on the release candidate stands.*
     - **Item 66, the crawler gate:** the 1.0 cut no longer waits on round 1 (R-v1-cut drops G-v06-crawler). The crawler is re-measured on the release candidate (G-v1-crawler), which must still pass at G-v06-crawler's thresholds. If day 2 is invalid, day 2 is repeated once under CR-SPEC-R1's repeat rule. If neither arm reaches 100 a minute, a second round runs on the better arm while the cut proceeds; then the owner chooses between shipping 1.0 at the measured rate (100 a minute moves to 1.1) and holding 1.0. Cloud results stay provisional (§2.82), and lodestar-host stays the host of record (§2.85 D2).
     - **Item 67, v0.5.1 users** (the runner's summary that the owner answered put option (a) as "a cut from current main once the still-open blocking fixes merge"): a short public notice now, in `README.md` and chapter 2 of the guide, with no detail: v0.5.1 has unreleased security fixes, and its web page stays on the home network. Then one security release, cut from `main` once the still-open blocking fixes merge (R-sec-cut). This reverses §2.93's "no v0.5.2" for that one release; the next feature release is still 1.0. The version is chosen at the cut (§2.98). **Runner's reading:** for this one release, the owner's bar (every blocking held fix merged) refines §2.98's "no open held findings": important held fixes still open at the cut ship in 1.0. A release with more fixes than v0.5.1 is safer than none.
     - **Item 68, alerts:** 1.0 ships alert delivery only if X-notify-dispatch merges before the cut. Otherwise the alert channels and Start here's "Get alerts on your phone" step are hidden until 1.1.
     - **Item 69, three unbuilt features:** the low-resource mode (§1.6.3; its trigram switch exists), scheduled backups and the off and all file-index modes move to 1.1. 1.0 documents the command-line backup and corrects its help text. G-v1-10m and M8-PERF-1 no longer carry low-resource figures for 1.0.
     - **Item 70, the 10M budgets:** the benchmark runner (item 52) is set up, not a cloud 10M run.
     - **Item 71 and held detail:** the owner adds runner-guard to the main ruleset's required checks now and unsafe-policy-guard after item 64, and adds a ruleset for `release/v*.*` and `release/v*.*.*` that blocks deletion and force pushes. The owner deletes the branches on the runner's list now, before the draft advisories, and sends the follow-up request the runner drafted (item 20). These need the owner's own account.

108. **One more Windows-only `unsafe` call in `crates/network-policy`, to read the network settings the VPN guard depends on: "Build the check"** (owner, 2026-12-12T07:33:56Z, in the owner's main chat, Claude Duet, choosing the first of three options the builder put; "Add the check" in the builder's thread at 07:34:20Z).
     - **The exception.** `crates/network-policy` may hold one more Windows-only `unsafe` block: a `GetIpInterfaceTable` read, freed with `FreeMibTable`, that tells the VPN guard whether weak-host send or forwarding is on. It's built like §2.90: the crate's lint stays `deny`, and the `allow` sits on the smallest block with a `// SAFETY:` comment. It adds no dependency: `windows-sys` stays at `=0.61.2`, already locked, and gains only the features the call needs, with `Cargo.lock` unchanged.
     - **The bar:** a read failure counts as VPN down, so the crawl pauses rather than falls back. The slice, X-vpn-weak-host-check (#1425), had a fresh Opus security review before it went to the owner. It changes the unsafe-code guard list, so the owner merges it.
     - **With it:** the user guide warns Windows users about the two settings while the check is built (#1424).
     - **Unchanged:** any other `unsafe` still needs the owner (§2.35).

109. **The night hours for CPU load tests are cancelled** (owner, 2026-12-13, about 06:48Z, relayed to the runner through the owner desk: "I cancelled the no-cpu window going forward. It is no longer needed.").
     - **What ends:** §2.89's night hours (06:00Z–15:00Z, or 05:00Z–14:00Z in its summer-time window). From now on, CPU load tests may start and run at any hour, and the later entries that carry them over (§2.94's night rule for Duet, and the "unchanged" lists of §2.101, §2.102 and §2.106) no longer hold them.
     - **What stays, as the runner reads it:** §2.89's uplink point. The test VM shares the owner's internet connection, so the X-test-vm Aggressive screen still never runs during a measured window on the box (round 1's days, the drills). That rule comes from the shared uplink, not the night hours. Flagged to the owner under §2.19.

110. **The runner session builds again, with four slots** (owner, 2026-12-13, about 16:25Z, in the runner session: "Continue as the orchestrator with up to 4 slots"; as the runner reads it, flagged to the owner under §2.19).
     - *Six slots run since 2026-12-19 (§2.120).*
     - **The runner session is "the runner" for building** wherever §2.106 named the Duet builder: slot assignments, launches, step-0 rulings, reviews, merges of slice PRs, and runner-state's `pause` and `slots`. Slots 1 to 4 run; slots 5 and 6 stay paused.
     - **It keeps what §2.106 left with it:** round 1 on lodestar-host and the crawler run path, the X-test-vm inbox, the owner desk, the blocker sweep and the unsafe-code guard on `main`, its records PRs, and custody of held detail.
     - **Unchanged:** §2.99, §2.100, §2.109 and the held-findings rule. §2.91's six slots stay the limit; four run.

111. **Round 1's day 2 counts despite B's and C's late after-tests** (owner, 2026-12-15, about 04:24Z, relayed through the owner desk, choosing the first of the runner's two options).
     - **What happened:** on `r1-a1`'s day 2, repeat 1, the after-tests started about 11 h after the shutdown. A's passed. B's and C's failed because the WireGuard handshake never completed; every other failure in them followed from that. No arm sent traffic outside its tunnel. With fresh configuration files for the same servers, a retest of each passed.
     - **The ruling:** those two failures are a note, not an infrastructure fault, and the day counts. The runner's reading, which the owner accepted: the key went stale while the stacks sat stopped after the day, and nothing leaked.
     - **How far it reaches:** that day, those two arms, each one's latest after-test, and only with a passing retest after it. Any other failed leak test, a failed retest included, still repeats its day (§6.3). `docs/soak/tools/analyze_cr.py` carries it as `OWNER_AFTER_TEST_RULINGS` (runner records r56).
     - **New run-sheet rule:** the after-tests start within minutes of the shutdown, and whatever watches for the day's end must say so if it stops.

112. **Round 1 stops at its verdict, not judged** (owner, 2026-12-15, about 06:42Z, relayed through the owner desk, choosing the first of the runner's two options).
     - **The verdict:** every counting day for A, B and C read `not_judged`, because the VM's CPU steal stayed over its limit (p95 about 6.5 %, against 5 %). The selection is `pending_retry`. The verdict reproduced from the off-host copy with an identical hash.
     - **The finding that stands without it:** on both counting days, both candidates' p95 discovery-to-searchable was 3600 s, against rule 4.3's 600 s. Between 9 and 19 % of each candidate's torrents took longer than 10 minutes, most of them under an hour. That gap doesn't come from steal, so it gets a fix slice (X-latency-searchable).
     - **What the owner chose:** stop round 1 here, rather than a solo confirmation of B. The crawler is re-measured on the 1.0 release candidate (§2.107, item 66), on a VM with less CPU steal.
     - **Teardown (run sheet §9):** done on 2026-12-15. The stores, the stack folders, the salt, the watchers' PIA login and the round's working files on the host are deleted. The round's folder of reports and archives, and its off-host copy, are kept.

113. **The runner decides the open owner-queue items, and the Root session runs the benchmark** (owner, 2026-12-15, about 07:25Z, relayed through the owner desk, about items 65, 20, 62, 52, 71, 26, 47, 64, 5, 37 and 3).
     - **The runner's decisions** (runner records r57):
       - **65:** the Linux service unit allows AF_NETLINK, and no other new family (X-systemd-netlink).
       - **3:** 1.0 offers no Nightly channel, so no nightly signing key is made (X-nightly-off-v1).
       - **5 and 37:** closed. The Backups share change isn't needed. Debrid cache status stays out until after 1.0.
       - **26:** the owner's own walk-through is no longer a gate. A fresh session with no project context walks the release candidate cold, from first run to a copied magnet, and reports where it got stuck (X-coldstart-walk). The owner's own walk is still welcome.
       - **47:** the Root session installs the release candidate on Unraid from the app template. The Windows MSI install and its signing check stay with the owner.
         - *Replaced by the runner on 2026-12-29: the owner does the Unraid install too, because no session of the present runner can reach that server (`docs/decisions/2026-12-29-runner-records-r69.md`). Open to the owner's veto (§2.19).*
       - **52:** the Root session builds the benchmark runner on a new, dedicated VM on the Unraid box. It must not be lodestar-host, and it never runs while a crawler run is on. Its network reaches the internet only, enforced on the Unraid side.
     - **Still the owner's own steps, which no session can take:** 20, 62, 64 and 71 (GitHub settings, branch deletions, advisories); bench-runner step 4 (approval for all outside contributors); typing the runner's registration token each time a runner starts; and 47's Windows half.

114. **The benchmark runner goes on a dedicated machine the owner sets up** (owner, 2026-12-15, about 07:56Z, relayed through the owner desk, about item 52).
     - **What changes:** §2.113's item 52 is withdrawn: no Root session builds a VM on the Unraid box, and no Root step was taken for it. The owner sets up a dedicated testing machine and takes `docs/operations/bench-runner.md` steps 1 to 4 (the machine and the runner image there, then the GitHub settings), when they choose. The runner's §2.19 flag in runner records r57 (a VM on the Unraid box, not a host used for nothing else) is withdrawn with it.
     - **What stands:** the rest of §2.113, and the bench-runner doc's own safeguards: internet-only network, a fresh container per job, no credential kept on the machine, and no fork runs approved while a runner is registered (its step 4). Runner records r58.

115. **The 1.0 latency target is split by backlog: newest finds first** (owner, 2026-12-15, about 17:30Z, relayed through the owner desk, choosing B of queue item 72's three options).
     - **What the owner chose:** the crawler fetches its newest finds first. While there's a backlog (discovery outrunning fetching, as on the real network), the target is at least half of new torrents searchable within 2 minutes, and the backlog's size and its oldest wait are exported. Without a backlog, 95 % within 10 minutes stays as written (build-plan §0.6, CR-SPEC-R1 rule 4.3).
     - **What it changes:** G-v1-crawler measures both parts on the release candidate. The desk told the owner that, because the real network is usually in backlog, B loosens the 10-minute number for most of a run; the owner chose B knowing that.
     - **Not taken:** A (finding about 14 % fewer torrents to meet the 600 s p95) and C (querying other DHT nodes twice as hard). Runner records r59; queue item 72 is closed.

116. **The import pilots run on testerbox, the dedicated testing machine** (owner, 2026-12-16, by 04:13Z, relayed through testerbox's session, answering the runner's question).
     - **What changes:** §2.52's "the import host is the Unraid box" no longer applies to imports. G-import-1M, G-import-10M, G-rebuild-10M and G-import-50M run on testerbox, the machine the owner set up under §2.114, which holds the owner's import data. The rest of §2.52 stands.
     - **What it means for the plan:** the pilots leave the Unraid box's calendar, so they no longer wait for gaps between crawler runs (build-plan §0). `ext:import-host` holds for each run the runner posts to testerbox as a run entry naming its run sheet.
     - **How it was acted on:** as a relayed decision. It changes no security or content-safety decision and no owner-set number, so the runner acted on it without a confirmation in its own session. The owner can veto it there. Runner records r61.

117. **Testerbox is also the 10M benchmark runner, with the owner's login and import data on it** (owner, 2026-12-16T04:17Z, in the runner session, confirming what testerbox's session had relayed).
     - **The trade-off the owner accepted:** `docs/operations/bench-runner.md` safeguard (a) keeps the runner's machine free of logins and private data. Testerbox also holds a Remote Control login, with a Claude session that has root, and the owner's import dumps. A job that escaped its container could reach both.
     - **Why the runner asked in its own session:** this loosens a security safeguard, so a relayed yes wasn't enough. Nothing toward the runner was done until this confirmation.
     - **What stands** (the owner did steps 3 and 4 on 2026-12-16):
       - a fresh container for every job, on a Docker network of its own with no route to private addresses (§2.118);
       - the release-branch ruleset and `runner-guard` as a required check (the guide's step 3);
       - no fork runs approved while a runner is registered (its step 4).
     - **The disk:** testerbox's only disk is a SATA SSD. The runner accepted it under §2.26 as a measuring condition: the §3 budgets stay as set, and testerbox's results are a series of their own (runner records r61).
     - `ext:bench-runner` holds: the first smoke run passed on testerbox on 2026-12-16. Runner records r61.

118. **Testerbox sits on the ISP's router, apart from the home network** (owner, 2026-12-16T04:19Z, in the runner session).
     - This meets the bench guide's step 1, point 2: the machine doesn't share a network with the owner's other machines.
     - The job network's drop rules to private ranges are kept anyway. They keep a job off the router's private address and the rest of that segment, at little cost (runner).

119. **Option B: a stored key and a loop that registers one ephemeral runner at a time** (owner, 2026-12-16T04:29Z, in the runner session).
     - **What it is:**
       - a fine-grained GitHub key with Administration read and write on this repository only, for 90 days;
       - kept in a root-only file on testerbox (mode 600), which never enters a container, a command line, an environment variable, a log or a message;
       - a root service that fetches a short-lived registration token before each job and starts one ephemeral runner container with it.
     - **What it changes:** typing the runner's registration token each time a runner starts is no longer an owner step (§2.113). §2.114's "no credential kept on the machine" is loosened for this one key.
     - **The trade-off the owner accepted:** anyone with root on testerbox, the Claude session there included, or a job that escaped its container, could use the key to change the repository's settings until it's revoked.
     - **Rotation and revoking:**
       - at 90 days, the owner makes a new key and saves it with the save script again;
       - if testerbox is ever suspected of compromise, the owner revokes the key in GitHub first;
       - to retire it, the owner stops and disables the service, deletes the key's folder, and revokes the key.
     - The loop pauses while testerbox does other heavy work, such as an import pilot. Steps and scripts: `docs/operations/bench-runner.md`, "Optional: automatic restarts". Runner records r61; owner queue item 52 becomes the rotation.

120. **Six slots again** (owner, 2026-12-19, in the runner session: "Raise to six slots").
     - **What changes:** all six build slots run, in place of §2.110's four. That is §2.91's limit, so `limits.phase_total` in `runner/slices.yaml` stays at 6 (eight from §2.127 to §2.143, six again since).
     - **Unchanged:** the rest of §2.110.

121. **Duet merges its own build PRs and takes the six slots, then hands them back** (owner, 2026-12-20 to 2026-12-22, three decisions).
     - **Merging** (2026-12-20T19:40Z, in the Duet coordinator's chat): "Switch to Duet merging". Duet's builder merged its own reviewed, green build PRs. The runner kept PRs with held detail, PRs with a red required check, and changes to `.claude/hooks/`, `.github/` or `runner/`. This loosened §2.22 while it held. Record: `docs/decisions/2026-12-20-X-duet-merges.md`.
     - **Slots** (2026-12-20, through the Duet session): "As build slices finish, go ahead and take control of them here. Duet can run up to 6 sessions." Each slot went to Duet as the runner's slice in it finished.
     - **Back to the runner** (2026-12-22, in the runner session): "Start transferring control of the 6 sessions back to agent runner from duet, as the existing slices wrap up". It was done at 2026-12-22T01:49Z, when Duet handed back the queue, all six slots and three open PRs (#1628, #1632 and #1633).
     - **Duet's merge permission ended with the hand-back.** Only the runner merges again, as §2.22 says.
       - *Duet's session was the runner, and so merged, from 2026-12-28T05:19Z to 2026-12-29T15:52Z (§2.143, §2.147).*

122. **New slices use the newest model versions** (owner, 2026-12-22, in the runner session: "Automatically upgrade new slices to the most recent versions.").
     - **What changes:** new slices, and the reviewers the runner starts, launch by family name (Opus, Sonnet or Haiku), never by a pinned version. Each gets the newest release in its family. The version numbers in §1.4 are history.
     - **Unchanged:** which family does which work (§1.4, §1b.3 and `CLAUDE.md`).

123. **The four plan questions from the 2026-12-22 audit** (owner, 2026-12-22, about 02:59Z, in the runner session, answering the runner's four questions, each with its recommendation: "Go with all four").
     - **1. The crawler's 1.0 defaults** (the login and the permission for each crawl: changed by §2.133)**:** plan on the faster settings, round 1's all-on set at Balanced. They are qualified for 24 h before the release is cut, on testerbox through the VPN, after the current run there (G-import-50M entry 3). The owner logs in to the VPN once.
       - **What the owner was told:** the faster settings are off today, so 1.0 would ship far below 100 a minute.
       - **What it changes:** §2.107 item 66 had the crawler first re-measured on the release candidate. Now the defaults are qualified first, and the cut waits for them. G-v1-crawler on the release candidate still stands.
       - **A second DHT run on testerbox:** it comes beside the one recovery-rate run the owner allowed on 2026-12-19 (`docs/decisions/2026-12-19-X-import-recovery-sheet.md`).
       - **Runner's reading:**
         - G-cr-qual is the run, and CR-COMB makes the preset it qualifies the default. *It passed on 2026-12-30, and the owner accepted it (§2.148).*
         - The run passes with a net mean of at least 100 a minute, no hour under 70, §2.115's two latency lines, and a memory slope whose upper bound is at most 2.0 MiB/h.
         - If the mean is 85 to 100, Aggressive runs alone for 24 h. If both are under 85, the choice to ship or hold comes to the owner before the cut.
         - testerbox is a physical machine, so round 1's CPU steal limit doesn't apply. CPU contention is recorded instead.
     - **2. The 50M import doesn't gate 1.0.** Its full-size goals stay in 1.0.x. Problems users would notice are still fixed before the cut. This settles the condition in §2.85 D5 ("unless the host has spare time in weeks 2–4").
     - **3. Prowlarr and Jackett are in 1.0.** X-consent-gate-lift-account, which lets them through, joins the cut's dependencies. The runner approved the notice wording on the owner's delegation (§2.69), on condition that the slice adds the dialog's password field.
       - **Not covered: the torrent cache.** The runner's question called this "two small pieces of work" and named only Prowlarr and Jackett, but the second piece, X-consent-gate-lift-external, opens the torrent cache instead. The runner asked about it on its own, together with the source and identification add-ons that are built but not connected to the server.
       - **The torrent cache and those add-ons wait for 1.1** (owner, 2026-12-22, about 03:20Z, in the runner session). The first answer was "Add some to 1.0". Asked which, the owner said: "I changed my mind. Let's save them for 1.1".
         - **What it changes, as the runner reads it:** X-consent-gate-lift-external leaves 1.0's plan, and X-plugins-connect connects the add-ons in 1.1. The Sonarr and Radarr webhooks, already connected, and Prowlarr and Jackett stay in 1.0.
         - **The runner's correction:** it had told the owner that AnimeTosho was one of the built add-ons. It isn't: the runner dropped that slice (SRC-10b) on 2026-11-04, under §2.33, because the site had stopped. The built ones are listed in X-plugins-connect's notes (`runner/slices.yaml`).
     - **4. The bitmagnet comparison:** the three measures that depend on crawl speed are published but don't gate 1.0. The runner's question didn't name them. They are the worst hour, discovery to searchable, and memory and CPU per stored torrent at the crawl rate. This refines §2.85 D13 B.
       - **Runner's reading:** search, storage, memory and latency must still beat bitmagnet, as §2.85 D13 B says. Memory gates on the run sheet's own figure, the resident peak under search load (`docs/soak/runsheets/vs-bitmagnet-runsheet.md` §1), which doesn't depend on crawl speed. G-v1-crawler still gates discovery to searchable on its own lines (§2.115).
     - Runner records r63 and r64.
124. **The runner may push release 0.6.0's branch and tags** (owner, 2026-12-22, in the runner session: "You take care of everything", then, about the rule that no session pushes a release tag, "You can update the rule").
    - **Only three pushes,** all of commit `0bb1099cd6f353cdc62d7af0c7844babb44108ad`: `release/v0.6.0`, `v0.6.0-rc.1` and, once the release candidate has passed its soak, `v0.6.0`. The merge-guard hook lets exactly these through, for the runner's session only.
    - **Unchanged:** every other release line and tag, creating or editing releases, the release workflow, environments and rulesets stay the owner's, and so does the approval in GitHub's `release` environment, which every step that publishes an image, a package or an update waits for.
    - **It ends with 0.6.0.** The runner removes the exception from the hook once 0.6.0 is out. 1.0's tags need a new decision.

125. **Release 0.6.0's 24-hour test runs on testerbox** (owner, 2026-12-22, about 04:30Z, in the runner session, asked "Can testerbox run one more 24-hour crawl, for this release?": "Allow it").
    - It is a third DHT run on testerbox, through the VPN, beside the import recovery run and G-cr-qual (§2.123). It takes lodestar-host's place for this release only.
    - **Unchanged:** the owner logs in to the VPN, the leak test runs before any crawl, and logs, databases and addresses stay on the machine. (Later crawls: §2.133.)

126. **The Legal Notice step shows a summary** (owner, 2026-12-22, in the runner session; two decisions; refines §2.38 and §2.40).
    - **The summary** (04:49Z), asked "Should the Legal Notice step show a summary, with the full text one click away?": "Show a summary". This answers the visual audit's VA-037. It is for 1.0, not 0.6.0.
      - **What the owner was told:** people still have to accept, the checkbox is always in view, and the full wording doesn't change.
    - **The wording** (23:29Z), shown the summary word for word, with what it leaves out and that it is in English only: "Approve the wording". Any later change to those words goes back to the owner. The slice is X-va-legal-summary, which records the text.

127. **Eight build sessions at once** (owner, 2026-12-22T23:03Z, in the runner session). The owner asked "Are there no slices that you could build in parallel if you had more sessions to control?". The runner recommended going from six to eight, with the extra two on work that hardly needs GitHub's machines. The owner: "Raise to eight".
    - `limits.phase_total` in `runner/slices.yaml` goes from 6 to 8, replacing §2.91's number. Since 2026-12-26 it's a ceiling (§2.137). The rest of §2.91 stands: filling every slot isn't required, and the runner steps back when CI queues.
      - *Replaced by §2.143 (2026-12-28): six.*

128. **An early security check of the 1.0 code** (owner, 2026-12-22, in the runner session, asked "Start the early security check of the 1.0 code now?": "Start security check").
    - Eight read-only reviewers, one for each surface in `docs/security/v1/`, read what changed since that surface's last review, at `main` 4834f2b7. A second reviewer tried to disprove each serious finding.
    - It doesn't replace G-v1-security, the review of the release candidate. Its findings are in [`docs/gates/v1/security/early-check.md`](gates/v1/security/early-check.md), by id, severity and surface.

129. **The runner takes care of the open questions it can** (owner, 2026-12-22T14:52Z, in the runner session: "You take care of everything").
    - **The runner's reading:** it decides performance, cost, order and wording questions itself, and tells the owner. Its first call: no paid GitHub plan for now, because the free CI fixes (X-ci-trim) come first.
    - **Not covered:** loosening a security or content-safety rule, accepting a security finding as a risk, the Legal Notice's wording (§2.126), and the approvals in GitHub's `release` environment. Those stay the owner's.

130. **The runner fills in and publishes releases** (owner, 2026-12-24, in the runner session: "I want you to do as much of this as you are able to, both now and in the future." Asked "May I change the repository's safety rule so that I can fill in and publish Lodestar's draft releases, starting with 0.6.0?": "Change the release rule").
    - **What it may do:** put the text of `docs/releases/<tag>.md` into the draft that the release run made, and publish it. Only for a final version whose tag the owner pushed, only through `.github/scripts/publish_release.py`, which checks the draft first, and only in the runner's session.
    - **What stays the owner's:** pushing the tag, and every approval in GitHub's `release` environment (§2.129), the update manifest's included.
    - **What stays refused for every session:** creating, deleting or replacing a release or its files, pushing tags, and running the release workflow. It refines X-sec-S5-05-07.
    - **Refined the same day, for every release after 0.6.0:** the release run itself publishes, on the owner's last approval, and the runner's exception ends (X-release-publish-job; owner, in the runner session: "Do everything you can for me now and in the future"). GitHub refuses changes to a release from cloud sessions, so the runner couldn't use what it was allowed.
      - The first two points above no longer apply: no session fills in or publishes a release, the runner included.
      - The text is `docs/releases/<tag>.md` as it is at the tag, not on `main`.
      - Pushing the tag and every approval stay the owner's. None was added, and none went away.

131. **Releases 0.6.0 and 0.6.1 are published** (owner, in the runner session: "Release 0.6.0 now").
    - **0.6.0:** 2026-12-24T05:34:25Z. The owner ran the last steps.
    - **0.6.1, a second security release:** 2026-12-25T15:42:20Z. §2.107 had planned one before 1.0; there have been two. Details follow once people have had time to update.
    - **0.6.1 was the first release that the release run published itself,** on the owner's last approval. §2.130's refinement works as decided.

132. **One more long crawl for the import recovery rate** (owner, 2026-12-24, in the runner session, asked "May I run one more crawl of about 27 hours on the test machine, through your VPN?": "Run the long crawl").
    - It ran on testerbox and ended on 2026-12-26, with its leak tests passed.

133. **Crawls on testerbox need no asking, and the VPN connection stays up** (owner, 2026-12-25, in the runner session; two messages).
    - About 15:59Z: "Keep the VPN up".
    - About 19:43Z: "You can run crawls on testerbox without notifying me. Keep the VPN active so you don't need me to reenter credentials."
    - **What it changes:** the runner posts crawl runs to testerbox without asking or announcing them. The connection stays up with no end date. This replaces the permission and the login for each crawl in §2.123 and §2.125.
    - **Unchanged:** the leak test passes before every crawl, one run at a time, and logs, databases and addresses stay on the machine. The login itself isn't kept; if the connection is ever lost, the runner asks the owner to log in again.

134. **The remaining 1.0 tests run on testerbox** (owner, 2026-12-25T19:41Z, in the runner session, asked "Should I move the remaining 1.0 tests from lodestar-host to testerbox?": "Move tests to testerbox").
    - G-v1-crawler, G-v1-soak-linux and G-v1-vs-bitmagnet run there, one after another. For 1.0 this replaces §2.85 D2's host, and it answers owner-queue item 76.
    - `lodestar-host` isn't needed for 1.0 any more. It's kept until after the release.
    - The run sheets are in `docs/operations/v1-testerbox/`.

135. **The About page, with a link to support the project** (owner, 2026-12-25, in the runner session; two messages).
    - 18:48Z: "Add an 'About' page with the version info, link to the repo, donation widget, etc. Keep the page beautiful and unobtrusive."
    - 18:49Z: "Open Ko-fi in new tab".
    - **So:** a plain link button that opens a new tab. Nothing from Ko-fi is embedded, and the page's content policy is unchanged (X-about-support, #1773).

136. **Failures are analysed routinely** (owner, 2026-12-26T05:47Z, in the runner session: "Routinely run a similar failure root cause analysis and implement lessons learned if any.").
    - The runner does it at each check-in: it finds the cause of every red run, and turns a cause that comes back into a fix or a rule.
    - The list is `notes/ci-lessons.md` on the `runner-state` branch.

137. **The runner scales down by itself** (owner, 2026-12-26T05:48Z, in the runner session: "Automatically scale down when appropriate. Don't use unnecessary resources or utilize resources inefficiently.").
    - `limits.phase_total` stays 8 (§2.127) but is a ceiling. A freed slot is filled again only for work that 1.0 needs.
      - *The ceiling is six since 2026-12-28 (§2.143).*
    - Checks that a newer push has replaced are cancelled.

138. **Prowlarr, when Lodestar runs it, always asks for a login** (owner, 2026-12-26T16:23Z, in the runner session, asked about the setting that let people choose: "Leave it out of 1.0").
    - It's the simpler and stricter default. X-prowlarr-login-always (#1824) replaces that setting.

139. **Eight recommendations for 1.0** (owner, 2026-12-26T21:55Z, in the runner session, to eight recommendations in one message: "I accept").
    - **1. The Legal Notice:** version 7, and the summary's "Your data" point, word for word (X-consent-gate-lift-account).
    - **2. The review says when a text came from a source's listing** (X-claim-origin-shown).
    - **3. FILTER-17** (important, child-safety core): it gets the fix the runner recommended (X-filter17-fix). Detail is held (`docs/security/v1/README.md` §5).
    - **4. "A rollback puts back your library, not your choices"** (X-rollback-guide).
    - **5. Imported torrents whose source doesn't say whether they're private** are still looked up on the public network, and Lodestar says so before an import starts.
    - **6. First setup asks "Do you use a VPN?",** and crawls only after the answer. Existing installs don't change (X-setup-vpn-first, #1829).
    - **7. Insights starts with one row of five tiles:** the visual audit's VO-09 (X-va-insights-phone-b, #1827).
    - **8. The guide advises long, random passwords** (M8-DOC-3a-3).

140. **The Account sources' sentence about private results** (owner, 2026-12-27, about 01:32Z, in the runner session: "Approve the sentence").
    - The Account dialog's second paragraph is the "After" text in §2.49. The class's short description says "results from private indexers stay on this server".

141. **When a torrent is purged, Lodestar also forgets that its two hashes belong together** (owner, 2026-12-27, about 14:59Z, in the runner session, asked what a purge should do with that record: "Forget it completely").
    - A hybrid torrent has two hashes. The record that ties them together lasts as long as the store uses either, and then goes.

142. **The new design** (owner, 2026-12-27, about 22:50Z, in the runner session, with a design kit attached: "Use ui-design-skills in the repo with the attached design kit. Implement the designs outlined in the design kit.").
    - **When** (asked: "Right after 1.0"): 1.0 ships with today's look. The new design is the main part of 1.1. A first look is built on the side.
    - **How it starts** (asked: "Kit with Riverstone"): the kit's layout, shapes and five skins, but Lodestar opens in Riverstone, with the Atkinson fonts and its own logo. The kit's 30 palettes come beside the 24 color families, orange included.
    - **What it replaces from 1.1 on:** the flat look for every screen (§1.5.3, now the skin Minimalistic only), the navigation at the top, and Search as the first page.
    - The plan, the kit and what the first look taught are on the branch `runner/ui-new-design` until `release/v1.0` is cut (UI-0).

143. **Claude Duet is the runner, with at most six build sessions** (owner, 2026-12-28; five messages in two chats).
    - *The role went back to Agent Runner on 2026-12-29 (§2.147). The limit of six stands.*
    - About 05:00Z, in the runner session: "Start moving dev sessions to claude duet. Up to 6 concurrent sessions." and "Duet will take over as runner".
    - 05:15Z, in the owner's main chat, Claude Duet: "Start taking over up to 6 build sessions from runner as existing sessions finish." and "Take over as runner".
    - 05:18Z, in the same chat: "Can you take over interfacing with testerbox and planning tests on the box?"
    - **What changes:**
      - The role passed at 2026-12-28T05:19Z. Duet's runner session is "the runner" wherever `CLAUDE.md`, `runner/README.md`, `runner/standards.md` and this file say so: it merges, and keeps the records, `runner-state` and testerbox. The earlier runner session starts and merges nothing. This replaces §2.121's last point.
      - At most six build sessions run at once, in place of eight (§2.127). It's still a ceiling (§2.137). `limits.phase_total` in `runner/slices.yaml` is 6.
    - **Unchanged:** only the runner merges (§2.22). Every gate, review and rule for held findings stays, and so does everything reserved for the owner.

144. **Tests may run at any hour** (owner, 2026-12-28T05:19Z, in the owner's main chat, Claude Duet: "The no load test rule is outdated. All tests can be run at any hour.").
    - **What changes:** nothing new for the runner, because §2.109 had already cancelled the night hours. This confirms it, also for Duet. The entries that still name those hours (§2.94, §2.101, §2.102 and §2.106) now point here.
    - **What stays, as the runner reads it:** §2.89's uplink point, as in §2.109. The test VM shares the owner's internet connection, so its Aggressive screen (X-test-vm) still never runs during a measured window on the box. That comes from the shared connection, not from the hour. Open to the owner's veto (§2.19).

145. **Fail early** (owner, 2026-12-28T05:20Z, in the owner's main chat, Claude Duet: "Take a fail early mentality. Organize tests to catch any issues you can early and not waste time that can be avoided on faulty tests.").
    - **What changes, as the runner reads it:**
      - Cheap checks come first, and a rehearsal of the same setup comes before a long run.
      - The build, the data, the disk space, the settings and whether the output can be read are checked before the clock starts.
      - A long run has checkpoints. It stops when it can no longer pass, or when it's no longer valid.
      - After a failure, the first question is whether the product or the test was at fault.
    - **First use:** X-qual-fail-early (#1855), for the crawler's qualification run (G-cr-qual) and the release candidate's crawl run.
      - **A rule it replaces for these runs** (the runner's call, §2.19; the owner was told on 2026-12-28): CR-SPEC 6.11's "the collector shows no rates while a window is open". The hourly rates now show while the run goes on. Nobody ends a run by hand because of them.
    - **Unchanged:** no gate or limit gets looser, and stopping early never counts as a pass.

146. **The 1 GB memory limit counts only Lodestar's own memory** (owner, 2026-12-29T03:54Z, in Claude Duet, asked "Should your 1 GB memory limit count only Lodestar's own memory?": "Own memory only").
    - **What the owner had been told:**
      - Lodestar's own memory was about 460 MB at 10 million torrents. The total was 1,647 MB, because Linux also keeps the library and index files loaded, and drops them when other apps need the room.
      - Unraid could still show about 1.6 GB.
      - Counting everything would mean rebuilding how search reads its files.
    - **What changes:** §1.6.3's "under 1 GB at 10M torrents" is held to the memory the system can't take back (`RssAnon` and `RssShmem`). The rest is still measured and reported.
    - **The runner's reading** (§2.19): the low-resource mode's proposed 512 MB (plan RQ8) is counted the same way.
    - **Unchanged:** the figure itself, and a worker's 256 MB (§1.6.5), which its test holds to all of the worker's memory.

147. **Agent Runner is the runner again** (owner, 2026-12-29; three messages in two chats).
    - About 15:08Z, in Agent Runner's session: "Take back your role as agent runner. Like before, as slices wrap up, transfer the slots back from duet."
    - 15:09:04Z, in the owner's main chat, Claude Duet: "Pass back control to agent runner. When slices finish, give the slots to agent runner for control."
    - 15:09:23Z, in the same chat: "Once all slots are migrated, pause duet"
    - **What changes:**
      - The role passed at 2026-12-29T15:52Z. Agent Runner's session is "the runner" wherever `CLAUDE.md`, `runner/README.md`, `runner/standards.md` and this file say so: it merges, and keeps the records, `runner-state` and testerbox. This replaces §2.143's first point.
      - Duet's session finishes the four slices it had open: X-cut-ready (#1868), X-win-soak-limits (#1869), X-v07-gates (#1870) and CR-COMB. Each slot goes to the runner when its slice merges. After the last one, Duet pauses.
    - **Unchanged:** at most six build sessions (§2.143), tests at any hour (§2.144), fail early (§2.145), and only the runner merges (§2.22).

148. **The crawl test of 2026-12-30 counts** (owner, 2026-12-30T19:14Z, in Agent Runner's session: "Accept the crawl test").
    - **What the owner had been told:** G-cr-qual-4 passed. Two changes, #1865 and #1872, came into `main` after its commit, and parts of #1872 can run during a crawl. The runner had judged that they don't change the result. The other choice was a second run of about 38 hours.
    - **What changes:** this one run qualifies 1.0's crawler defaults (§2.123), although CR-COMB's image isn't the qualified commit with only the defaults changed. The reasons are in `docs/decisions/2026-12-29-CR-COMB.md`.
    - **Unchanged:** the rule for any later run, and the release candidate's own 24 hours (G-v1-crawler).

149. **The bitmagnet comparison counts only each system's own memory** (owner, 2026-12-30T21:09Z, in Agent Runner's session, asked "Which memory figure should decide the bitmagnet comparison?": "Own memory only").
    - **What the owner had been told:** this counts what each program holds for itself, as §2.146 does for the 1 GB limit. The other choice also counts the loaded parts of each program's files. It leaves out the files that bitmagnet's database keeps in memory, so it works against Lodestar.
    - **What changes:** G-v1-vs-bitmagnet's memory row goes by `held`, own and shared memory. It went by all memory in use (`pss`), which is still measured and reported for both. *The runner's reading:* shared memory counts as a program's own, as in §2.146, so what bitmagnet's database reserves for itself is in its figure. No figure of the comparison existed yet.
    - **Unchanged:** Lodestar's higher turn is still held against bitmagnet's lower one.

150. **Less usage and time, without less quality** (owner, 2027-01-01, in Agent Runner's session, after the runner's list of savings: "Go with your recommendations.").
    - **What changes:**
      - **Idle times:** while nothing is built or tested, the runner and testerbox's session look in twice a day. The watchdog (§2.22) allows for it: 13 and 17 hours then, and 2 and 4 hours as before at every other time.
      - **Most of 1.1's screens are built by Sonnet** (§1b), each with an Opus review. Security, search and crawler work stays with Opus, and so do the screens for passwords and keys.
      - **One session builds a group of related screens.**
      - **Finished work shrinks to one short line in the plan file** (`runner/slices.yaml`), which every session reads in part.
      - **The two day-long tests of the release candidate run at the same time,** on testerbox and on the Windows PC the owner picks.
      - **The release pull request is prepared before the cut.**
    - **Unchanged:** the independent reviews, the day-long tests, and all checks on the release candidate.

151. **Two corrections to the Legal Notice before 1.0** (owner, 2027-01-01, in Agent Runner's session, asked "May I make these two corrections to the Legal Notice?" with the old and the new words of each: "Approve both corrections"; and on 2027-01-02, asked "May I use the more exact sentence about searches?": "Yes").
    - **Searches:** the notice listed a query log among what Lodestar stores. Nothing writes one, so it now says that the server keeps no record of searches other than the saved ones, and that the setting does nothing yet.
    - **Workers:** the list of what a worker keeps on its own computer now has what it knows of the DHT.
    - **Unchanged:** version 7, which no release has shown yet, and the app's short summary of the notice.

## 3. Points still open (not decided by the owner)
- **The libtorrent interop harness.** A commit adding it was rejected *(M0–M2, 10-20 23:41:23)*, possibly as an interruption rather than a refusal. It isn't built.
- **First-load budget.** The approved plan said JS < 200 KB gzipped; the later UI plan (§10.1) uses ≤ 100 KB total first load (JS ≤ 45 KB). The stricter §10.1 figures apply until the owner says otherwise.
- **Repository visibility.** The repo is public. The owner created it that way and hasn't commented since.
