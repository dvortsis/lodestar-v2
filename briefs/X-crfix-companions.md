# X-crfix-companions: Code review: CMP-02 to CMP-05 fixes (important, companions)

Runner brief, 2026-12-04. Opus, core work. From the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32). These findings aren't held: their text is below. CMP-06 is closed by X-vpn-companions (#1271, #1276), so X-sec-cr-cmp06 is recorded done and this slice follows it.

- **Branch:** `slice/X-crfix-companions` from current main. **PR title:** `X-crfix-companions: Code review: CMP-02 to CMP-05 fixes (important, companions)`.
- **Owns:** `crates/companions/**`, `crates/lodestar/src/companions.rs`, `crates/lodestar/src/companion_wiring.rs`, `crates/lodestar/src/cli/companion.rs`, `docs/decisions/*-X-crfix-companions.md`. Anything else a fix needs (a setting, the API, the web UI, `packaging/companions/README.md`, user docs) goes in step 0 for the runner's go.
- **Spec:** `docs/architecture.md` §18.10, the CMP decisions the findings cite, `runner/standards.md`. User-facing text follows `.claude/skills/user-docs/SKILL.md`.
- **One at a time** with X-cmp01-fix, which shares `crates/companions/src/**`. It isn't active now.

## Step 0
Re-check each finding against current main (X-vpn-companions changed this code today), then reply to the runner with:
- per finding: still open or not, the design, and the files it touches;
- for CMP-02, the downloads-folder setting's shape (where it's asked, how `limits::check` checks it, what Remove does with a non-empty downloads folder), and the user-visible text;
- for CMP-05, whether the Prowlarr hand-over is built on both paths or recorded as manual with the screen saying so (runner's preference: build it, if it fits);
- the tests: each fails without its change (checked by mutation), a CLI test for CMP-04;
- the size. Over about 3k changed lines, propose a split (CMP-02 can go on its own).
Wait for the go.

## Rules
- No fixed sleeps; condition waits need deadlines of at least 10 s. No CPU load tests 06:00Z–15:00Z.
- /security-review (CMP-03 is a security fix) and a fresh second read before you mark ready. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.

## The findings (2026-11-13 review; line numbers as of then)

### CMP-02 A native qBittorrent has no downloads folder, so downloads land in its own folder, which Remove deletes
- Severity: important (blocking once the Linux qBittorrent pin lands)
- Kind: data-loss
- Confidence: confirmed for the wiring and the deletion; likely for where qBittorrent saves (upstream's custom-profile default, from memory, not checked against a pinned build)
- Where: `crates/lodestar/src/companions.rs:423` (`Supervised::new(..., None)`); `crates/companions/src/manager.rs:2227-2229` (`Api::configure` never calls `.downloads()`); `crates/companions/src/supervise/limits_linux.rs:537` (writable grants are home and the downloads folder only); `crates/companions/src/manager.rs:1141` and `crates/companions/src/layout.rs:527-549` (removal deletes every child of `<data>/companions/<id>`); `crates/lodestar/src/companions.rs:1451-1465` (the removal plan names only the folder)
- What: `Supervised.downloads` is documented as "where qBittorrent saves, if set", and nothing can set it: serve passes `None`, and no setting or API field feeds it. The configuration step never sets a save path either. Under Landlock the companion can write only its home, so the only place a native qBittorrent can save is inside `<data>/companions/qbittorrent/home/` (with `--profile=<home>` its default is `<home>/qBittorrent/downloads`).
- Failure scenario: You install qBittorrent natively on Linux, download for a month, then select Remove. The confirmation says "Folder: companions/qbittorrent" and deletes it, with every downloaded file. Separately, downloads fill the disk that holds Lodestar's database and index, and choosing another save path in qBittorrent's own UI fails with permission errors under the sandbox.
- Suggested fix: A downloads-folder setting (asked at install, checked by `limits::check`), passed to both `Supervised` and `ConfigureInput::downloads`. Until then, have the removal plan say that downloads inside the folder go too, or refuse removal while the downloads folder isn't empty.
- Tracked?: not found in `runner/slices.yaml` or the CMP decisions (CMP-4b's file describes the grant; nothing says who sets it).

### CMP-03 In a container, generated templates never check the host folder against Lodestar's own data folder or other companions' folders
- Severity: important
- Kind: security
- Confidence: confirmed
- Where: `crates/lodestar/src/companions.rs:1180-1187` and `:1199`; `crates/lodestar/src/cli/companion.rs:278-279`; contract in `crates/companions/README.md` ("The CMP-7 contract", item 3) and `docs/decisions/2026-11-06-CMP-0.md:108-111`; `crates/companions/src/compose.rs` `check_path`
- What: `check_path` refuses a folder that overlaps `input.data` or `input.taken`. Inside a container the API passes `DataFolders::none()`, and every caller passes `taken: Vec::new()`. `DataFolders::new(main, hot, cold)`, written for exactly this case, has no production caller, and `TemplateRequest` has no field for the host data path. Docker and Unraid are the only deployments that use the templates, so there the two checks never run; only `HostPath`'s fixed list applies, which the README says can't see `/srv/lodestar`, `/data/lodestar` or `$PWD/data`.
- Failure scenario: Lodestar's data is bind-mounted from `/srv/lodestar`. You ask for a qBittorrent template with downloads `/srv` or settings `/srv/lodestar/qbit`. The template is generated, and the qBittorrent container gets read-write access to `secrets.key`, the database and the auth file. `packaging/companions/README.md` tells you "Lodestar refuses a folder that overlaps its own data folder", which is false in that deployment. The same gap lets Prowlarr's settings folder be given to qBittorrent as its downloads folder outside `appdata/<name>`.
- Suggested fix: Take the host data path as a template input in a container (required, or read from the Unraid template's values as CMP-0 said), remember generated folders for `taken`, and correct the README until then.
- Tracked?: not found as a gap. `docs/decisions/2026-11-11-PK-unraid.md:11` notes every production caller passes `DataFolders::none()` and calls the parameters "dead API for the companions owners to drop", the opposite direction.

### CMP-04 `lodestar companion remove --yes` leaves the managed download client in Integrations
- Severity: important
- Kind: correctness
- Confidence: confirmed
- Where: `crates/lodestar/src/companions.rs:139-149` (`Unwired` implements only `configure`); `crates/companions/src/manager.rs:371-373` (the trait's default `release` answers `Ok`); `crates/companions/src/manager.rs:1681-1705`; `crates/lodestar/src/cli/companion.rs:224-249`
- What: A removal first releases the `lodestar-qbittorrent` entry (`ApiConfigure::release`), and `docs/decisions/2026-11-11-X-cmp-native-handover.md:38` says that without the sink a removal "is refused at … the release (`not_wired`)". Serve's `Wiring` does that. The CLI's manager uses `Unwired`, whose `release` is the default no-op, so the CLI removes the companion, its credential rows and its folder and reports success, while the entry and its sealed password stay in `integrations.clients`. The CLI's list of what it deletes doesn't mention the entry.
- Failure scenario: With the server stopped you run `lodestar companion remove qbittorrent --yes`. At the next start Integrations still shows "qBittorrent (Lodestar)", the companion gate counts it as your own client and releases the download-client source against nothing, and a new install is refused `managed_client_in_use` until you delete the entry by hand. The CLI also stops nothing (`Unwired::stop` is a no-op and no supervisor is built), so a companion orphaned by a hard kill keeps running from a folder being deleted.
- Suggested fix: Make `Unwired::release` refuse `not_wired` for qBittorrent, as the decision says, or give the CLI the settings sink; add a CLI test.
- Tracked?: not found.

### CMP-05 Prowlarr is never handed to the Prowlarr source; the sink for it is unreachable
- Severity: important
- Kind: gap
- Confidence: confirmed
- Where: `crates/lodestar/src/companion_wiring.rs:757-759` (`HANDED_OVER = "qbittorrent"`), `:1022-1026` (`handover_later` for anything else), `:626-646` and `:704-734` (`Sink::indexer_manager`, `hand_over_prowlarr`); `crates/lodestar/src/companions.rs:514-528` (native hand-over returns `Ok` for every id but qBittorrent)
- What: Both comments say Prowlarr waits for `X-prowlarr-settings` / `X-prowlarr-register`. Both merged (#709 and earlier). The guided path still refuses Prowlarr's target, paste, plan and confirm, and a native install still skips its hand-over. So `Sink::indexer_manager` and `hand_over_prowlarr` have no production caller, and a Prowlarr that Lodestar installs or detects is never written into the Prowlarr source. §18.10's "configures it through its API … keys handed to plugins" isn't met for Prowlarr.
- Failure scenario: Once pinned, you install Prowlarr from the Companions screen. It reports installed and healthy; the Prowlarr source still has no address or key, and nothing tells you to reveal the key and enter it under Sources.
- Suggested fix: A slice that enables the Prowlarr hand-over on both paths (regenerate must redo it, per CMP-5g-3's note), or a recorded decision that it's manual, with the screen saying so. Fix the stale comments either way.
- Tracked?: not found. No slice in `runner/slices.yaml` enables it; `docs/decisions/2026-11-09-CMP-5g.md:130` records the wait, not what ends it.

