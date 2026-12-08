# X-pia-login-case decisions

`infra/dev-vm/pia-login.sh` picks a US WireGuard region only if its first server's certificate name passes the check that the fleet's reviewed step (`infra/pia-bridge/vm/pia-wireguard.sh`) applies. Its own copy of that check accepted lower case only. PIA's names now carry capitals, so no US region passed (runner records r27, `2026-11-29-runner-records-r27.md`). This slice copies the step's check as it is.

## The check is the step's, in full
- **The name is checked as the step checks it, in three parts:**
  1. jq: a string of ASCII letters, digits, `.` and `-`, 1–253 bytes, anchored with `\A` and `\z`;
  2. lowercased;
  3. a DNS hostname: labels of `[a-z0-9-]`, 1–63 bytes, no leading or trailing hyphen, at most 253 bytes.
- **Capitals are the only thing added.** The characters and the length are the same as the old check's. The hostname shape (labels, hyphens, no empty label) is new to this script but is the step's, so it only refuses names the step would refuse anyway.
- **The old check's anchors were `^` and `$`.** In jq, `$` also matches before a final newline, so a name ending in a newline passed it. `\A` and `\z`, as in the step, close that.
- **`server_name()`** does parts 2 and 3 in bash with `local LC_ALL=C`, so `[a-z]` and the lowercasing are ASCII only, whatever the owner's locale. The step sets `LC_ALL=C` for its whole run. Here it's set inside the function only, so the sort order of region ids, and so the default region, stays as it was.
- **`us_wg_regions()`** keeps the old selection: US, has WireGuard servers, not offline, no port forwarding. It also needs the region id to be a string. jq prints each candidate as one `@tsv` line (id, name), so a tab or newline in PIA's list can't split one region into two. A list jq can't read gives no region, and the script stops with "no US WireGuard region found" (exit 3), as before.

## Tests
- `infra/dev-vm/tests/test_pia_login.py` runs both functions in bash on local server lists: no network, no root.
  - Capitalised names pass and come out lower case.
  - The step's own list of bad names still fails, with capitalised forms of most of them added. Names with a NUL byte, and names that aren't strings, go through the server list, since bash's arguments can't hold a NUL.
  - Region filtering is unchanged.
  - A hostile id stays on one line.
- One test ties the copy to the step: the label pattern, the jq check and the lowercasing must match the step's text, so a change to either side shows.
