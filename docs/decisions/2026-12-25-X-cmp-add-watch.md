# X-cmp-add-watch decisions

**Supersedes one line of `2026-11-09-CMP-5g.md`:** "A target alone (added, not confirmed) is no record: it isn't watched, and the gate doesn't count it." It is still no record and the gate still doesn't count it, but it is now watched. The app's screens add a companion by its address and have no step that confirms it, so nothing ever said whether it answered.

- **A companion added by its address is checked every 30 seconds,** as a confirmed one is, from the moment it's added and again after a restart. No new row on disk: a target row without an origin row is what "added, not confirmed" reads as. An address saved by an earlier version is watched too.
- **Two lists, not one with a flag.** `Listed` holds the confirmed companions and the unconfirmed ones apart. The gate for sources and the managed download client read only the first, so a mix-up can't let an unconfirmed one count. "Already added" asks for the origin row, as before. `Record::read` is as strict as before.
- **An answer confirms nothing.** Any program can answer as qBittorrent does. The row says "Something there answers as qBittorrent would"; the API's `seen` is `answers`, `answers_otherwise` or `no_answer`. No setting, credential or address follows from it, and confirming goes only through the step that exists.
- **A check carries nothing:** a plain request for the version, with no saved password, no cookie and no key, and it follows no redirect. That also is why the check of who listens on a loopback port doesn't apply to it: the client asks that of requests that carry something.
- **A result belongs to its address.** After a change of address the row says "Not checked yet" until the new one has been checked.
- **A companion Lodestar has installed since** is judged by its own health: its earlier address isn't checked, and the row doesn't show it.
- **Remove address** on the row forgets the companion (the existing `…/guided/forget`), after a question that says a password Lodestar set can't be shown afterwards.
- **If the rows can't be read back after a change,** the changed companion leaves the list of what's checked and counted, and the others stay.
- **Its address stays saved when Lodestar installs the same companion.** Once that one is removed, the row shows the address again and the checks go on. Remove address ends it.
- **"Where it runs" keeps saying where an install would run** when there is one to offer. With none, an added address reads as run by you.
- **`no_answer` covers every way of not reaching it:** nothing listens, the name doesn't resolve, or its certificate or address is refused. So the row says "Lodestar can't reach it there", and names all of them.
- **The row is read again every 30 seconds** while the screen is open and the tab is shown, so it doesn't go on saying so after the app was started.
- **The row doesn't say "added by address".** A target without an origin can also be a confirmation that stopped part-way.
- **Two size limits of the Companions screen rise** (runner, §2.26): the first view 35,041 to 35,118 B (measured 35,106 B), and the parts loaded on demand 35,732 to 37,710 B (measured 37,698 B), for the new part of the row and its texts in two languages.
