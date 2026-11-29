# 1.0 security review 5: the update engine, signing and the key chain; workflows, the self-hosted runner, pinning and dependencies

The method is [`README.md`](README.md). Blocking and important findings are held (§5): this page names only their id, severity, surface and status. Their detail is with the runner.

## 1. Head
- **Commit reviewed:** `648915068c425f94256ae5fe883fc1609ff56b80` (`main`).
- **Date:** 2026-11-29 (UTC). The review started at 08:05Z.
- **Slice:** M8-SEC-5.
- **Ids:** S8-01 to S8-56 are already in use (the M8-SEC-8 report ends at S8-56), so this review's ids start at S8-57 (§4: an id is never reused).

## 2. Threat model
- **Assets:**
  - the release, nightly and freshness signing keys and their passwords, and the authority of the offline recovery key;
  - the trust state: `trust.json`'s sequence number, high-water and freshness marks and revocations, and each build's embedded trust floor;
  - the installed binary or overlay, and the host that runs it: the supervisor as PID 1, the Windows SYSTEM update helper;
  - the user's data across an update, a probation failure and a rollback, including the deletions and holds that content safety records;
  - the "no telemetry" promise and the egress settings during update checks and downloads;
  - repository secrets and tokens: Cloudflare, the AWS OIDC roles, the Anthropic key, the operator App key, the fleet SSH key, the Windows certificate, and `GITHUB_TOKEN`'s write scopes (contents, packages);
  - the published images and release assets, and the self-hosted benchmark runner's host.
- **Attackers:**
  - a network attacker or malicious mirror serving manifests, freshness statements, key statements, signatures and artifacts;
  - the holder of one leaked release, nightly or freshness key (never the recovery key);
  - a local user on the host without Lodestar's privileges (on Windows, a standard user against the SYSTEM helper);
  - a LAN client, with or without a login, reaching the update routes;
  - a malicious fork pull request author, or any GitHub user who can open pull requests, issues or comments;
  - a compromised dependency, action or base image;
  - someone who can write to `<data>` (§12.2's accepted residual, checked only for scope).
- **Entry points:**
  - **Verification:** the manifest envelope, minisign signatures, freshness statements and key statements (`crates/update`), and the embedded keys (`packaging/keys`, `crates/update/keys`).
  - **The engine:** check, download, stage, install, probation, rollback, skip and pause (`crates/lodestar/src/update`), with `trust.json`, `active`, `pending`, the journal and the overlay folders.
  - **Windows:** the update helper, the MSI and portable paths and their rollback (`crates/lodestar/src/update/windows`), `crates/winfs`, and the WiX package.
  - **The API:** the `/updates*` routes (`crates/api/src/updates.rs`).
  - **Workflows:** every file in `.github/workflows` and the scripts they run, with their triggers, permissions, secrets, environments, artifacts and caches.
  - **The supply chain:** action pins, `Cargo.lock`, `fuzz/Cargo.lock`, `deny.toml`, the two `package-lock.json` files, the Dockerfile's base images and the release build's tool installs.
- **Trust boundaries:**
  - network bytes into signature verification, and a verified manifest into filesystem paths;
  - `<data>` files into the supervisor and the SYSTEM helper;
  - pull request, issue and comment text into workflow shells, privileged jobs and the operator's prompts;
  - environment-scoped secrets into the jobs that refs can reach;
  - third-party code into build output.

## 3. What was checked
- **Hand reads.** Four fresh Opus reviewers each read one part of the surface. Each was given the code and the spec sections, not anyone's view of the code:
  1. the signature and key-chain core, and `trust.json`;
  2. the Linux and Docker engine, the supervisor and the update routes;
  3. the Windows helper, `crates/winfs` (both `unsafe` blocks included) and the WiX package;
  4. every workflow, its scripts and the self-hosted runner.

  This session then checked every blocking and important finding against the code itself.
- **Checks at each entry point:** bounds on sizes, counts, depth and time; panics and allocations reachable from untrusted bytes; authentication on every route; secrets in logs; failing closed; and each `unsafe` invariant.
  - **Spec checked (§12.2):** channel binding, the role and sequence rules, the 1-day-ahead and 30-day expiry checks, high-water and freshness marks, forward-only trust state, the trust floor, verify-before-run, probation and rollback.
  - **Workflows:** `pull_request_target`, `issue_comment`, `workflow_run` and reusable workflows; event text reaching `run:` or prompts; environment gating by ref; artifact and cache flow into privileged jobs; and action pins.
- **`/security-review`:** it could not run. Its harness diffs against `origin/HEAD`, which this shallow clone doesn't have, and a diff of the whole surface would be about 35k lines. The hand reads above are the review.
- **Tests re-run at the head:**
  - `cargo test -p lodestar-update -p lodestar-winfs`: 44 passed, 0 failed.
  - `cargo test -p lodestar --bin lodestar update::`: see the result line below.
- **Dependencies:**
  - `cargo deny check advisories` 0.20.2 (CI's version), run offline against a fresh clone of the RustSec database from 2026-11-28, for the workspace and `fuzz/`: both `advisories ok`.
  - `npm audit --omit=dev`: in `web/`, 1 high and 1 low (S8-88); in `tools/status-connector/`, 1 moderate (S8-89).
- **Fuzzing:** the surface has no fuzz target. The envelope and minisign parsers have property tests (`crates/update/src/tests/props.rs`).
- **Not verifiable from the repository** (repository settings, for the owner to confirm):
  - the fork pull request approval setting;
  - each environment's deployment-branch policy and reviewers;
  - whether a `v*` tag ruleset exists;
  - whether any signing or certificate secret also exists at repository level.
- **No workflow was triggered,** no secret was touched, and the self-hosted runner was not contacted.

## 4. Findings

| Id | Severity | Status | Surface | Summary |
|---|---|---|---|---|
| S8-57 | blocking | held | update | held until a release with the fix (§5) |
| S8-58 | important | held | update, API | held until a release with the fix (§5) |
| S8-59 | important | held | update | held until a release with the fix (§5) |
| S8-60 | important | held | update, key chain | held until a release with the fix (§5) |
| S8-61 | important | held | update | held until a release with the fix (§5) |
| S8-62 | important | held | CI, release | held until a release with the fix (§5) |
| S8-63 | important | held | CI, supply chain | held until a release with the fix (§5) |
| S8-64 | important | held | CI, status connector | held until a release with the fix (§5) |
| S8-65 | important | held | CI, operator | held until a release with the fix (§5) |
| S8-66 | important | held | CI, self-hosted runner | held until a release with the fix (§5) |
| S8-67 | polish | backlog | update | **Working-folder names can be versions.** Staging (`<v>.tmp`, `install.rs`), downloads (`<v>.part`, `download.rs`) and failed overlays (`<v>.bad`, `supervisor.rs`) add a suffix to the version. A semver pre-release such as `1.0.0-a.tmp` is a valid version, so staging `1.0.0-a` removes the folder of release `1.0.0-a.tmp`. Only a signed manifest can name such versions. **Fix:** use a suffix that no version can contain, such as a leading `.`. |
| S8-68 | polish | backlog | update | **Overlay verification hashes before checking the signature.** `overlay::verify` makes a sealed copy of up to 256 MiB and hashes it before checking the manifest's signature. The engine does this for every overlay on every check. Someone who can write `<data>` can plant many large fake overlays and cost repeated copies. **Fix:** check the signature, the release and the artifact size first, then copy and hash. |
| S8-69 | polish | backlog | update | **The skip list's cap can drop supervisor entries.** Past 64 entries, `pending.rs` trims from the front after the user's own entries are gone, so `failed` and `manual` entries can go. That would weaken "once per failed version". Needs 64 failed versions. **Fix:** never trim supervisor entries; leave them to `prune_skipped`. |
| S8-70 | polish | backlog | update | **A queued install doesn't re-check manual steps.** `engine.rs` runs a queued version as confirmed. If that version's manifest entry later gains manual steps, it installs without a new confirmation. **Fix:** store the confirmation with the queued version and re-check `manual_steps` when it runs. |
| S8-71 | polish | backlog | update | **Install now under Off.** **Install now** and queued installs still run when the mode is Off, including when `LODESTAR_UPDATES=off` locks it (`policy.rs`, `engine.rs`). Only signed releases can install. Whether a host lock of Off should forbid manual installs is not recorded. **Fix:** decide it in a decisions file, then enforce it or document it. |
| S8-72 | polish | backlog | update | **"Not busy" only knows about rebuilds.** The probe that defers an install (`services.rs`) reports only an index rebuild. It doesn't check jobs in the API's job registry (exports, for example), or a backup. An automatic install can stop the service in the middle of one. **Fix:** include the job registry, and backups where they exist. |
| S8-73 | polish | backlog | key chain | **The merged revocation list has no cap.** `TrustState` merges `revoked` with no cap, but `load` refuses more than 67 entries. A `trust.json` padded by someone who can write `<data>` is merged and rewritten, and then reads as damaged, which blocks installs. That is inside the accepted residual, but a merge should never write a state its own `load` refuses. **Fix:** cap the merged list, or keep only the entries this build's chain derives. |
| S8-74 | polish | backlog | update | **The channel-key check looks at the first key generation only.** `engine.rs` tests `keys.nightly.is_some()`. A nightly key introduced by a statement would make automatic installs report `channel_unavailable` while checks still verify. This fails closed. **Fix:** ask the merged chain for the role's current key. |
| S8-75 | polish | backlog | key chain | **The freshness expiry isn't kept.** `trust.json` keeps the freshness mark, but not the newest accepted freshness statement's expiry. A network attacker who strips the statement from the envelope makes the manifest not current. That is a denial of service, which a network attacker can cause anyway. **Fix:** keep the newest freshness expiry beside the mark. |
| S8-76 | polish | backlog | key chain | **A first run has no high-water floor.** With no `trust.json` and no overlays, the floor's mark comes only from rotation resets. A network attacker can replay any genuine manifest that hasn't expired, which can bring back a release that a newer manifest withdrew. This stays inside the spec's 30-day window. **Fix:** seed a missing state's marks with this build's own release timestamp. |
| S8-77 | polish | backlog | update | **The test trust root in debug builds.** `LODESTAR_UPDATE_TEST` (`update/testing.rs`) replaces the trust root, and only `cfg(debug_assertions)` keeps it out of release builds. **Fix:** a CI assertion that the release binaries don't contain the string. |
| S8-78 | polish | backlog | Windows host | **The helper reads `trust.json` by path.** `trust_floor` (`windows/helper.rs`) reads `<data>\bin\trust.json` by path, not through the pinned folder that every other SYSTEM read in `<data>` uses. No impact was found: the read is capped, statements are re-verified, the revocation list is dropped and marks can only raise the floor. **Fix:** read it through the pinned `bin` handle. |
| S8-79 | polish | backlog | Windows host | **The service-account process check matches a name.** The check that no process runs as the service account (`windows/helper.rs`) filters `tasklist` by `NT SERVICE\Lodestar`. A localised name or a format change gives zero rows, and the check passes. **Fix:** compare owner SIDs, and refuse when the output can't be parsed. |
| S8-80 | polish | backlog | Windows host | **Old helper copies are cleaned before staging is checked.** On the quick path, the helper deletes old `run-*` copies before `secure_staging` and `pin_dir`. Staging is under `%ProgramFiles%\Lodestar`, which standard users can't write. **Fix:** secure and pin staging first. |
| S8-81 | polish | backlog | Windows host | **Two `SAFETY` comments in `crates/winfs`.** Both invariants hold. The `NtCreateFile` comment doesn't say that the handle is opened for synchronous I/O, which `std::fs::File` relies on. `set_info` takes any `&File`, while its comment relies on the handle being synchronous, as every current caller's handle is. **Fix:** state the synchronous-handle invariant, and narrow `set_info` and `set_either` to the opened-handle type. |
| S8-82 | polish | backlog | CI | **Checkouts keep their credentials.** `release.yml`'s `publish`, `smoke`, `arm64-needed` and `build-arm64` check out without `persist-credentials: false`, and so do the jobs in `ci.yml`, `web.yml` and `companions-smoke.yml` (read-only tokens). `.dockerignore` keeps `.git/` out of the image. **Fix:** add `persist-credentials: false`. |
| S8-83 | polish | backlog | CI | **`operator-tripwire.yml` has no branch filter.** Its `pull_request_target` trigger has no `branches: [main]`, so a pull request against another branch runs that branch's copy of the workflow. It's safe while every branch's copy matches `main`'s. **Fix:** add `branches: [main]`. |
| S8-84 | polish | backlog | CI | **`minisign` from apt in the signing jobs.** `freshness.yml` and `release.yml`'s signing jobs install `minisign` with apt while the private key is in the job. `ci.yml` already uses a SHA-256-pinned `minisign` download. **Fix:** use that pinned download in the signing jobs. |
| S8-85 | polish | backlog | CI | **The `update-manifest` concurrency group.** The `freshness` and `release` manifest jobs share it with `cancel-in-progress: false`. A newer pending run replaces an older pending one, so a freshness run can cancel a queued release-manifest job. Only the owner or the schedule can cause this. **Fix:** give each its own group, or document it. |
| S8-86 | polish | backlog | CI | **`bench-10m.yml`'s dispatch condition is loose.** The `if:` accepts any `release/v…` ref that contains a `.` and no `-`, such as `release/vfoo.bar`. Only writers can dispatch. **Fix:** match the version pattern exactly. |
| S8-87 | polish | backlog | CI | **`postgres:16` is pinned by tag.** The service image in `ci.yml` has no digest. That job has no secrets. **Fix:** pin it by digest. |
| S8-88 | polish | backlog | dependencies | **`web/`: `@sveltejs/kit` 2.70.3.** `npm audit --omit=dev` reports a high advisory (several SvelteKit advisories), plus a low one through `cookie` < 0.7.0. None reaches Lodestar: the UI is a static SPA (`adapter-static`, `ssr = false`, `prerender = false`), and every advisory is in server-side rendering, form actions, remote functions or `adapter-node`. **Fix:** update SvelteKit in a normal dependency bump. |
| S8-89 | polish | backlog | dependencies | **`tools/status-connector`: `yaml` 2.8.1.** It has a moderate advisory: a stack overflow from deeply nested YAML. The Worker parses only this repository's own `runner/*.yaml` from `main`. **Fix:** update to a fixed release. |
| S8-90 | polish | backlog | CI | **"Main only" is checked inside the workflow.** `companion-pins.yml` and `freshness.yml` check for `main` inside the workflow file itself. A dispatch from another branch runs that branch's copy, which can drop the check. For `freshness`, the environment's branch policy is the real control. `companion-pins` holds no secrets. **Fix:** rely on, and document, the environment branch policy. |

## 5. Cross-surface notes
- **S8-57** is on the update surface, but what it weakens is content safety (M8-SEC-4's surface) and the store's restore rules (M8-SEC-8's). It may duplicate an open restore-path finding; the runner deduplicates.
- **S8-58** is on the API surface (M8-SEC-2).
- **S8-62 to S8-66** concern CI and operator infrastructure that no other surface covers. Part of S8-65 concerns the fleet's control plane (`infra/fleet`).
- **S8-72** touches API jobs (M8-SEC-2), and S8-78 to S8-81 the Windows host (M8-SEC-8).
- **S8-32** (Windows host, fixed in #1203) was read again here as code. No new finding beyond S8-78 to S8-81.
