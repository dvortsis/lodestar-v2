# X-docker-cache-lock: the image build's shared cargo cache mounts race (blocker B-17)

- **Kind:** packaging, small. **Branch:** `slice/X-docker-cache-lock` from fresh `origin/main`. **PR title:** `X-docker-cache-lock: Lock the image build's cargo cache mounts`.
- **Owns:** `packaging/docker/Dockerfile`, `docs/decisions/*-X-docker-cache-lock.md`.
- **Evidence:** main's scheduled Release run on 71542b3d (2026-12-06T11:48Z) failed in "publish (amd64 + arm64)". The amd64 and amd64->arm64 build stages ran `cargo install --locked cargo-zigbuild@0.24.0` at the same time, sharing the `/usr/local/cargo/registry` cache mount. One failed with "failed to unpack package `semver v1.0.28` … `.cargo-ok` … File exists (os error 17)". The run on 2026-12-05 was green on the same Dockerfile, so it's an intermittent race.
- **Root cause (runner):** BuildKit cache mounts default to `sharing=shared`, so two parallel stages write the same registry at once.

## The work
1. Add `sharing=locked` to every `/usr/local/cargo/registry` and `/usr/local/cargo/git` cache mount in `packaging/docker/Dockerfile` (lines ~63–64 and ~82–83). Leave the per-arch target mount (`id=lodestar-target-${TARGETARCH}`) as it is: it's already one per architecture.
2. Check for other shared mounts that parallel stages write (`/root/.npm` runs once, but say so).
3. Prove it if the PR's CI builds the image. If not, say which job will (the next scheduled Release run on main) and that the build takes a little longer when serialised.

## Rules
- No other changes. A decisions file naming the cause.
- Self-review per `.claude/skills/steward/SKILL.md`, then message the runner `ready` with the head sha.
