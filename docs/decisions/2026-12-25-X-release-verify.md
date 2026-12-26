# X-release-verify decisions

- **One check after a release:** `.github/scripts/release_verify.py vX.Y.Z` says ALL FINE, WRONG or NOT ALL KNOWN. The release run checks itself from the inside. This looks at what a user gets, from outside, and can be run again at any time.
- **What it compares:** every file, downloaded, with the signed `SHA256SUMS`; each package's and the image's build record with this workflow, tag and commit; `:X.Y.Z`, `:X.Y` and `:latest` with each other, for amd64 and arm64; and both update lists with the release's files and the tagged commit's metadata.
- **It only reads.** It uses the functions of `publish_release.py` and `update_manifest.py`, so names and formats are written down once.
- **What didn't answer is never fine.** "There is none" (404) is an answer, and wrong for a published release. A part that rests on a failed part is reported as not looked at.
- **Sigstore's trust file** comes from Sigstore's own servers. Where a network blocks them, as in our cloud sessions, it comes from Sigstore's repository on GitHub, and only the one file whose SHA-256 the script holds. Another file is NOT ALL KNOWN: read what Sigstore changed, then set the new checksum. The output says that this way is weaker, and why `gh` failed.
- **Tried on 0.6.0 and 0.6.1:** ALL FINE for both, signatures included.
- **`migrates` and `reindex` are compared with what the update does** (`packaging/smoke/claims.py`, at the end of both update tests). They were written by hand, and people read them before they update. Only versions that may update directly (`min_from` or newer) count. Without a tag it's `Cargo.toml`'s version, once that has metadata: so the pull request on the release line finds a wrong claim, before the tag. Until then the tests print what they saw, which is what to write into the metadata.
- **`reindex_bytes` isn't checked:** the test's library has six torrents, so its size says nothing.
