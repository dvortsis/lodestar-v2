# X-upgrade-smoke-main decisions

- **`main` now makes the update every released version's user makes,** in the release checks: the published image or MSI, this build over it, back with `lodestar rollback`, and forward again, all on one library. The 0.6.1 release line had this from v0.5.1 only, and `main` had none.
- **One row per released version** in `packaging/smoke/released.json`: the image's digest, the MSI's SHA-256 and the library's folder. The three so far each have another store format: 0.5.1 has 12, 0.6.0 has 26, 0.6.1 has 27.
- **Each library was written by that version's own published binary,** never by hand or by a newer one. `crates/lodestar/tests/fixtures/make-library.sh` makes them all. It grew out of v0.5.1's script, and still makes v0.5.1's library; the committed one is unchanged.
- **After each release:** one line in `make-library.sh`, one run of it, a README, and one row. Without it, the update from that release isn't tested.
- **The saved copy's name is read from the folder,** so a new store format needs no edit. Where the format didn't change there's no saved copy: the old version then starts on the updated library as it is.
- **An older version must refuse a newer library** rather than open it. The image test checks that for each row whose format changed.
- **It costs little:** the one row in v0.6.1's run took 23 seconds on Windows.
- **A library's throwaway key is stored as `seal.key.fixture`.** `.gitignore` keeps every `seal.key` out, and that rule has no exception. The test gives the key its name back. v0.5.1's library is older and keeps its name, because its own tests read it.
- **`packaging/smoke/test_released.py` runs on every pull request:** the rows are complete, and each library's files are committed and match their checksums.
- **A release is updated only from versions older than it** (`packaging/smoke/released.py`, for both tests). 0.6.2 can still be released after 1.0.0: the row 1.0.0 is left out, and the log says so. The release stops when no older row is left, or when a patch has none of its own line, which means that the last release's row was forgotten. The first job of the release run checks that, before anything is built.
- **On Windows the installer under test is always newer than every released one.** A build that isn't a release carries `Cargo.toml`'s version, which can be older, and Windows would then see a downgrade. The same program goes into an MSI one patch above the newest released version. The test also checks after each step that `lodestar.exe` really changed.
