# X-crfix-settings-logging decisions

Code-review findings LOGSET-01 and LOGSET-02 (2026-11-13 review, re-checked 2026-12-04). Runner calls recorded below are the runner's (2026-12-04Z).

## Settings load (LOGSET-01)

- **Saved settings are checked as a whole section at start, the way a save checks them.**
  - **Pass 1, each row alone over the defaults:** the name is known, the field isn't read-only, a secret opens, the JSON parses, then the type and range.
  - **Pass 2, every field's own check on the section all the passing rows make:** a field that fails is dropped and logged `settings.saved_ignored` with reason `invalid`. The rest are checked again, because a dropped field returns to its default, which can make its partner fail. The set only shrinks, so this ends.
  - **Why:** the old load checked rows one at a time in key order against the rows read so far. A field whose check needs a field that sorts after it was judged against that field's default. "Hashes, until I turn it off" loaded as Private, and `file_size_mib = 512, file_total_mib = 1024` as 16, at every start.
- **Order no longer matters, so the store's `ORDER BY key` stays as it is.**
- **Sections with checks that compare fields:**
  - logging: `data` with `data_until`, and `file_size_mib` with `file_total_mib`. Both were broken.
  - integrations: `clients` with `default_client`.
  - notifications: each channel's sender, built from all of its fields.

  The last two loaded only because of key order. Each section has a reload test, and the tests load the saved rows in both orders.

- **A fail-closed field (`crawler.interface`) is never dropped.** It keeps the old rule: a value of the wrong type becomes the poison, and a value that fails its check is kept. Either way the start fails, so it never runs without the field.
- **A field the environment sets is skipped in pass 2.** Its saved value isn't used while the environment's is. It's checked at the first start without that variable.
- **A secret that can't be opened takes its whole channel with it (accepted, runner).** The secret is dropped in pass 1, and pass 2 then drops the rest of the channel's fields, which fail the sender check without it (an email channel with a login and no password). The channel would fail to deliver without the password either way; dropping it and asking for the channel again is the safe outcome.
- **Log lines name the section, the field and the reason, never the value.** A test saves a password and a token, drops them at load, and checks that neither appears in the log.

## Logs folder cap (LOGSET-02)

- **The logs folder never goes over its total cap.** That holds at every point, not only when a prune runs (architecture: "the logs folder never goes over a total cap"; the runner asked for the strict rule).
- **What a prune counts:** every log file, meaning the current file, every rotated file (compressed or not) and any `.part`. The index (a few hundred bytes) isn't a log file and isn't counted.
- **How a prune holds room:**
  - **With no compression pending:** room for the current file at its size limit twice. It may fill up, rotate and start another file before the next prune runs.
  - **Before a compression:** room for the `.part` beside its source, up to the source's size. The oldest rotated files go first to make that room. The compression writes through a byte limit equal to the room left. A `.part` that would pass it is removed, and the file stays uncompressed; it's already counted.
  - **When the rotated file doesn't fit even without its `.part`,** it's deleted.
- **The current file never passes its size limit.**
  - **While a rotation is failing:** before, the current file could grow to the folder's total during the 60 s retry. Now new lines stop at the file's size until a retry succeeds. The retry interval is unchanged.
  - **While the last rotated file is still compressing:** the file doesn't rotate again until the compression ends, so in a burst faster than one compression new lines stop at the file's size. Under a total of less than two files, the limit while compressing is the total minus the rotated file.
  - **Dropped lines are counted, never written over the cap:** `logging.over_cap` once when lines stop. When writing resumes, the new `logging.lines_dropped` event gives the count and the reason (`rotation_failed`, `compressing` or `deleting`), once per run of dropped lines. A run with more than one cause reports the last. A count not yet reported goes out when the file stops on a full disk, is turned off, or the app stops. Like the runtime's other notes about itself, both go to the console, the event log and the live view, not the file. No metric exists for dropped log lines, and none was added (runner).
  - **One exception:** a single line longer than the size limit still goes into an empty file, when no compression or deletion is pending. That's one line, and the next prune counts it.
- **How many rotated files are kept:**
  - `total == size` keeps none.
  - Any total under two files' size keeps none.
  - Otherwise up to one to two files' size less history than before, as the price of the strict cap. At the defaults (16 MiB files, 256 MiB total, 7 files) the count of 7 binds first, so nothing changes.
- **The compression's busy count can't stick.** Each compression job carries its own count, released when the job value is dropped: when it ran, failed, panicked or was never received. A compression that panics counts as a failed one, and the prune after it still runs before the writer may rotate again. Each job on the cleanup thread also runs inside a panic catch, so the thread goes on. Tests cover a panicking compression under a tight total, a byte limit being hit, and a job never received.
- **Deleting logs while writing:** the current file set aside for a deletion is counted until the deletion job has run and pruned after it, not until the file is gone.
  - Until then the file doesn't rotate, and the new current file's limit shrinks by the size of every set-aside file still pending, since they take the room the cap held for the current file. Lines refused meanwhile have the reason `deleting`.
  - The prune after a deletion runs before the set-aside file is released, even if the deletion panics.
  - A file the deletion couldn't remove (another program holds it, on Windows) is then an ordinary rotated file: counted and pruned. Rotation goes on.
- **Web:** `logging.over_cap`'s name and help now say file logging pauses at the size cap, rather than that old files are removed (runner).
- **The cap holds from the first prune after a start or a change to the limits.** A folder an earlier run or a lower total left larger is trimmed by that prune.
- **Web:** the event's name and help, in en and zh, are in the logging event list (runner granted those three files).
