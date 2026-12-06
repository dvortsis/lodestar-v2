# TEST ONLY keys for the Windows service smoke

These are the public halves of `lodestar_update::testing::TestTrust` (recovery, release and freshness), whose seeds are public. Its tests sign manifests with them. The `windows-service-smoke` job in `.github/workflows/ci.yml` copies these files over `crates/update/keys/` in its own checkout before it builds. That way its three test MSIs trust only these keys, and its smoke test (`crates/lodestar/tests/windows_service_smoke.rs`) can sign the update manifests the real helper verifies.

- Never copy them into `crates/update/keys/` or `packaging/keys/` in a commit.
- A binary built with them must never leave that job. The job uploads no artifacts, its build cache has its own key, and it never runs on a tag or a release branch.
- `the_fixture_keys_are_test_trusts_and_never_the_real_ones` checks two things on every test run: that these files are `TestTrust`'s keys, and that none of them is a real key.

See `docs/decisions/2026-12-06-X-win-service-smoke.md`.
