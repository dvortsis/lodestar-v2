# X-sec-cr-windows decisions (#1307)

A held follow-up (important, Windows host). Its detail is held until a release ships it (the security README, §5), so this file says only what the code now does. Owns the Windows host code, the command-line tools, the Windows packaging and this file (runner, 2026-12-05).

## The data folder at start (§11, §12)

- **Everything directly inside the data folder passes the installer's rule for what's inside it:** allow entries, inherited or its own, only for `SYSTEM`, `Administrators`, the service's own SID, `OWNER RIGHTS` and `CREATOR OWNER`, and no deny entry. This is on top of the existing checks on each entry's owner and on links. The service and the installer now judge an entry's permissions the same way.
- **The rule is shared with the logs folder's check,** which still takes a deny entry, as before. The data folder's own DACL keeps its stricter check (protected, nothing inherited).
- **The files below the top level that hold a secret are checked the same way:** every file directly in the logs folder (the logs hold the first-run setup token; rotation bounds their number) and, by name, a worker's credentials. A start's cost doesn't grow with the store or the index.
- **Known limit:** deeper files that hold no secret aren't checked at start; the installer checks everything inside. A folder directly inside has its own permissions checked, so a folder others can open is caught.
- **A start refuses on a bad entry and never repairs it,** as for the folder itself: a file whose permissions let others in may already have been read or replaced. The refusal names the entry and what it lets in, with the usual advice. When the only problem everywhere is one administrator's own entry, the one Windows Explorer adds to the folder and everything in it, the refusal still gives the installer's Repair and the `icacls` command.
- **The update helper's check of the data folder applies the same rule,** since it uses the same check.

## Backups on Windows (§11)

- **`lodestar backup` creates its new folder already private, in one call:** full control for its owner, `SYSTEM` and `Administrators`, inherited by every file made in it. It's then held open, without sharing delete, until the last file is written, so it can't be renamed away or replaced meanwhile. It must read back as private and empty. Otherwise the backup fails, and an empty folder is removed. On Unix the folder stays 0700 and the files 0600.
- **A backup needs a target that keeps permissions:** a FAT32 or exFAT drive, or a share without NTFS permissions, can't hold a private folder, so a backup there now fails, with that next step in its message. Creating the folder this way also needs PowerShell's full language mode, as creating the service's data folder does.
- **The copies take the folder's permissions:** the store copy, `config.toml`, `seal.key`, `auth.json` and the README are all created inside it.
