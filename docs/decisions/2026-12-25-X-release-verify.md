# X-release-verify decisions

- **One check after a release:** `.github/scripts/release_verify.py vX.Y.Z` says ALL FINE, WRONG or NOT ALL KNOWN. The release run checks itself from the inside. This looks at what a user gets, from outside, and can be run again at any time.
- **What it compares:** every file, downloaded, with the signed `SHA256SUMS`; each package's and the image's build record with this workflow, tag and commit; `:X.Y.Z`, `:X.Y` and `:latest` with each other; and both update lists with the release's files and the tagged commit's metadata.
- **It only reads.** It uses the functions of `publish_release.py` and `update_manifest.py`, so names and formats are written down once.
- **What didn't answer is never fine,** and a part that rests on a failed part is reported as not looked at.
- **Sigstore's trust file** comes from Sigstore's own servers. Where a network blocks them, as in our cloud sessions, it comes from Sigstore's repository on GitHub, and the output says so. That is weaker: it then rests on GitHub alone, as the rest of the check does.
- **Tried on 0.6.0 and 0.6.1:** ALL FINE for both, signatures included.
- **`migrates` and `reindex` are compared with what the update does** (`packaging/smoke/claims.py`, at the end of both update tests, for a tag). They were written by hand, and people read them before they update. Only versions that may update directly (`min_from` or newer) count. Without a tag the tests print what they saw, which is what to write into the metadata.
- **`reindex_bytes` isn't checked:** the test's library has six torrents, so its size says nothing.
