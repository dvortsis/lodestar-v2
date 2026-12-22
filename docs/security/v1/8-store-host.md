# 1.0 security review 8: the store and host, packaging, every `unsafe` block

The method is [`README.md`](README.md). Blocking and important findings are held (§5): this page names only their id, severity, surface and status. Their detail is with the runner.

## 1. Head
- **Commit reviewed:** `987926f2501f89be59fe9f7d31533aea760041e2` (`main`).
- **Date:** 2026-11-29 (UTC). The review started at 04:09Z.
- **Slice:** M8-SEC-8.
- **Ids:** earlier security fixes used S8-01 to S8-27, so this review's ids start at S8-28 (§4: an id is never reused).

## 2. Threat model
- **Assets:**
  - the data folder: the store and its WAL, snapshots, backups, hot columns, the search index, sealed quarantine names, `seal.key`, `auth.json`, API keys and sessions at rest;
  - the protection that `secure_delete` and the snapshot purge give (owner-decisions §2.16, §2.17, §2.21);
  - the host: the service account (PUID/PGID, systemd's DynamicUser, `NT SERVICE\Lodestar`), the install folder and binary, and the SYSTEM update helper.
- **Attackers:**
  - a local user on the host without Lodestar's privileges;
  - a compromised Lodestar process;
  - anyone holding a copy of the data folder (the reader §2.17 names);
  - a crafted file the user restores or imports;
  - a container co-tenant, or a mount the user sets up wrongly;
  - a LAN client reaching store operations through the API (authorization is M8-SEC-2's);
  - a malicious pull request or dependency.
- **Entry points:**
  - **The store:** open and migrate; snapshots and their purge; import; rollback, restore, backup and vacuum.
  - **Host files:** the data, log and temporary folders; the privilege drop; the update journal and its file moves.
  - **Windows:** the service, the data folder's ACL and the update helper.
  - **Packaging:** Docker, compose, Unraid, systemd, the tarball, and the WiX MSI and its scripts.
  - **`build.rs`.**
- **Trust boundaries:**
  - files on disk → store code;
  - paths from config, env, the CLI and the API → filesystem operations;
  - an unprivileged local user ↔ Lodestar's folders;
  - root → the dropped user;
  - the service account → the SYSTEM helper.

## 3. What was checked
- **Method:** four fresh Opus reviewers read the surface by hand at the pinned head. They were given the code and the spec (architecture §7, §11 and §12; owner-decisions §2.16, §2.17, §2.21, §2.35 and §2.90; the decisions those cite), not anyone's opinion of it. The review session checked every blocking and important finding against the code before rating it.
- **Checked at entry-point level:**
  - **The store:** store connection setup, migrations, snapshots and their purge, import, the CLI's store commands, SQL construction, API keys at rest, the stored blob and hot-column formats.
  - **The host:** the privilege drop and the data-folder hand-over, file modes, log files, temporary files, the update journal, staging and overlays, the watch folder, `build.rs`.
  - **Windows:** the installed ACL, Repair, the service account and its privileges, the update task and helper, `msiexec`, the PowerShell calls, firewall rules, the Defender exclusion, uninstall.
  - **Packaging:**
    - the image and its base-image pins;
    - the compose and Unraid defaults;
    - the systemd unit;
    - the tarball;
    - companions;
    - the first-run defaults a user gets: data-folder modes, PUID and PGID, and the Windows ACL as installed.
- **Every `unsafe` block.** A grep of the whole tree (crates, `bench/`, `fuzz/` and `tools/`; there are no C sources) finds exactly three. Each one's stated invariant holds:

  | Site | Allowed by | Invariant checked |
  |---|---|---|
  | `crates/store/src/memstats.rs:37` `sqlite3_memory_used()` | owner-decisions §2.35 | It takes no arguments and no caller pointer. It reads a global counter under SQLite's own mutex, and SQLite documents it as callable from any thread at any time. A negative count becomes "absent". Holds. |
  | `crates/store/src/memstats.rs:47` `sqlite3_memory_highwater(0)` | §2.35 | Its one argument is an integer flag, and 0 only reads; it never resets. Holds. |
  | `crates/network-policy/src/iface.rs:262` Windows `setsockopt` `IP_UNICAST_IF` / `IPV6_UNICAST_IF` | §2.90 | The call matches windows-sys 0.61.2's signature `(SOCKET, i32, i32, PCSTR, i32)`. The socket is borrowed for the whole call. `optval` points at a `u32` on the stack, with `optlen` 4. Byte order is network order for v4 and host order for v6. Index 0 or none, and IPv4-mapped addresses, are refused before the call. `SOCKET_ERROR` becomes a refused pin, so it fails closed. Holds. |

  - **The `allow`s:** each `#[allow(unsafe_code)]` sits on the one statement that holds its block, with a `// SAFETY:` comment. There's no module-level or crate-level `allow`, and no `expect(unsafe_code)`.
  - **The lints:** both crates with an exception set `deny`, as §2.35 and §2.90 require. The lint setup in every crate was checked.
  - **Tests re-run at the head:** `cargo test -p lodestar-store memstats` (3 passed) and `cargo test -p lodestar-network-policy` (25 passed).
- **The `.rs` files under `docs/`** (five, all evidence) aren't compiled. No `Cargo.toml`, `#[path]` or `include!` names them.
- **`/security-review`:** run as the supplementary pass, on a local scratch branch that was never pushed. The branch's diff adds 32 of the surface's files to an empty base.
  - It reported one medium finding, under its own confidence threshold, and no high ones.
  - The hand review rated every finding independently.
- **Fuzzing:** none; this surface has no fuzz target.

## 4. Findings
The Surface column uses surface 8's parts (store, host, Windows host, packaging, CI) and the names of README §1's surfaces. Each polish row is one backlog item, which may need more than one change.

| Id | Severity | Status | Surface | Summary |
|---|---|---|---|---|
| S8-28 | blocking | fixed on main, held | store | held until a release with the fix (§5) |
| S8-29 | blocking | fixed on main, held | store | held until a release with the fix (§5) |
| S8-30 | blocking | fixed on main, held | store | held until a release with the fix (§5) |
| S8-31 | blocking | fixed on main, held | store | held until a release with the fix (§5) |
| S8-32 | blocking | fixed on main, held | Windows host | held until a release with the fix (§5) |
| S8-33 | important | fixed on main, held | store | held until a release with the fix (§5) |
| S8-34 | important | fixed on main, held | host | held until a release with the fix (§5) |
| S8-35 | important | fixed on main, held | host | held until a release with the fix (§5) |
| S8-36 | important | fixed on main, held | host | held until a release with the fix (§5) |
| S8-37 | important | fixed on main, held | store | held until a release with the fix (§5) |
| S8-38 | important | fixed on main, held | store | held until a release with the fix (§5) |
| S8-39 | important | fixed on main, held | content safety (M8-SEC-4) | held until a release with the fix (§5) |
| S8-40 | important | fixed on main, held | packaging | held until a release with the fix (§5) |
| S8-41 | important | fixed on main, held | packaging | held until a release with the fix (§5) |
| S8-42 | important | held | CI | held until a release with the fix (§5) |
| S8-43 | polish | backlog | Windows host | **The temporary service log.** A standard user can create `C:\Windows\Temp\lodestar-service.log` first. The service refuses links and reparse points there, but accepts a regular file that anyone owns. That user can then read the refusal reasons appended to it (paths, SIDs, account names), or deny the service write access. The log holds no secret and no setup token. This row only adds the impact assessment: the fix is already specified as follow-up X-win-temp-log-owner (`docs/decisions/2026-11-07-X-win-refusal-ux.md`), which has no `runner/slices.yaml` entry yet. |
| S8-44 | polish | backlog | Windows host | **ACL checks.** A reinstall over a data folder that's already private checks only the top-level owners (`packaging/windows/secure-datadir.ps1`). An explicit entry set further down survives the reinstall. Setting one needs a trusted account first. This is the open follow-up X-win-deep-check-reinstall. Separately, the service reads ACLs through `Get-Acl .Sddl` (`windows/acl.rs`), while `dacl-check.ps1` reads the raw descriptor. No exploitable difference was found, but one reader would be simpler. |
| S8-45 | polish | backlog | host | **Failed overlays.** A failed overlay renamed to `<v>.bad` (`update/supervisor.rs`) is never deleted, and each one is a full binary. If `<v>.bad` already exists, the rename fails silently. `<v>` is then verified again, and refused again, at every start. |
| S8-46 | polish | backlog | host | **Which folder the privilege drop hands over.** It finds the data folder from `LODESTAR_DATA_DIR` only, so a `--config` that sets `data_dir` is ignored for the hand-over. With neither set, root creates and chowns a relative `./data` in the working folder. A bare-metal `sudo lodestar <cmd>` with `PUID` unset hands the tree to 65532. These are operator mistakes waiting to happen, not attacks. |
| S8-47 | polish | backlog | host | **The update journal's step 4.** It renames the snapshot over the store without checking again the SHA-256 recorded at step 2; the hash is checked only when a step repeats. Changing the snapshot in between needs write access to the data folder. |
| S8-48 | polish | backlog | host | **Unbounded reads and truncating creates.** `config.toml` is read whole, following links, with no size cap. The log index and the `.gz.part` files are created with create and truncate, not `O_EXCL`. That's harmless in a private folder. |
| S8-49 | polish | withdrawn at review | store | **Hot-column files: withdrawn.** The first reading was that `hot.rs` `load` trusts a `.col` file's length and that a short read gives an error rather than a rebuild. Neither holds at the head. `load` checks the length against `MAX_ID` and against the file's real size, so the allocation is bounded by what is on disk. Its only caller (`open_hot`, `crates/pipeline/src/lib.rs`) maps any error to a rebuild. |
| S8-50 | polish | backlog | host | **Recognising Lodestar's data folder.** The check uses generic marker names (`config.toml` or `index`, of any type) (`data_dir.rs`). If the data path is pointed by mistake at another app's appdata folder, that folder is chowned to PUID and set to 0700, which breaks the other app. That's a misconfiguration, not an attack. Requiring `lodestar.db`, `seal.key` or `auth.json`, or checking the entry's type, would avoid it. |
| S8-51 | polish | backlog | packaging | **Container hardening.** The compose file and the Unraid templates set no `no-new-privileges`, no `cap_drop` and no read-only root filesystem. The binary itself sets `no_new_privs` and drops every capability, and CI checks that. The docs' recipe of `cap_drop: ALL` plus `SETUID`, `SETGID` and `CHOWN` fails closed when an existing tree holds owner-only folders belonging to another uid, because the walk then needs `DAC_READ_SEARCH`. |
| S8-52 | polish | backlog | packaging | **The tarball run by hand.** `./lodestar serve` from the tarball listens on `0.0.0.0:8090`, while the tarball's `README.txt` says to open localhost. The setup token still guards the first claim. Either bind 127.0.0.1 when it's run by hand, or say in `README.txt` that it listens on the LAN. |
| S8-53 | polish | backlog | packaging | **Image pins.** The user guide's gluetun compose example pins `qmcgaw/gluetun` by tag, not digest (`docs/user/03-keep-lodestar-safe.md`), and gluetun runs its post-rules as root with `NET_ADMIN`. The compose file and the Unraid templates use `lodestar-v2:latest`. Generated companion files already pin by digest. |
| S8-54 | polish | backlog | packaging | **Port 6881/tcp.** It's published by default (`docker-compose.yml`, `packaging/unraid/lodestar.xml`). Both files document it as reserved, with nothing listening yet. The question is whether to publish it before anything uses it. |
| S8-55 | polish | backlog | packaging | **systemd and template checks.** The unit sets no `SystemCallFilter=@system-service`, `ProtectProc=invisible`, `ProcSubset=pid` or `MemoryDenyWriteExecute` (`packaging/systemd/lodestar.service`). Its `RestrictAddressFamilies` leaves out `AF_NETLINK`, so `dht.interface` reports the interface missing under the unit. That fails closed, and it's the known plan Q20 (`docs/plan/2026-11-06-v06-companions.md`). Separately, `packaging/unraid/validate.py` doesn't check `<Privileged>false`, or that PUID and PGID aren't 0. |
| S8-56 | polish | backlog | store | **Clock set far back.** With the system clock set well into the past, every existing snapshot looks dated ahead of the clock. The snapshot purge (`crates/store/src/snapshots.rs`) then redates them to now, which restarts their 90 days. The store's quarantine expiry, measured against the same clock, stops until the clock is right again. Nothing is lost, but expiry waits. A guard against time going backwards (a stored high-water time) would keep expiry moving. |

## 5. Cross-surface notes
- **S8-34** also belongs to M8-SEC-7.
- **S8-39** belongs to M8-SEC-4.
- **S8-42** also belongs to M8-SEC-5.
- **Store operations the API reaches** are listed for M8-SEC-2, which reviews their authorization. The runner has the list.
