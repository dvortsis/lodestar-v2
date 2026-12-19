# X-store-blob-checks decisions

S6-25 (important). Surface: the store (M8-SEC-6). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).

## Behaviours
- **Stored blobs are checked before they are decoded; one not in the form the store writes is refused as corrupt** (runner call, step 0, 2026-12-18Z). No migration: the runner knows of no writer that differs.

## Tests
- `crates/store/src/compress.rs`, module `tests`: `a_blob_the_store_did_not_write_is_refused`, `a_blob_with_a_dictionary_still_reads`.
- `crates/store/src/claims.rs`, module `tests`: `claims_the_store_did_not_write_are_refused`.
- `crates/store/tests/blob_frames.rs`: `every_read_refuses_a_blob_the_store_did_not_write`.
