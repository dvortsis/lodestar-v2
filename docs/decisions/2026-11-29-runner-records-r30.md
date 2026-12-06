# runner-records-r30 decisions

This file records the slices the runner added at the 18:03Z throughput review, and the dashboard's estimates from it. The rulings are the runner's under §2.19 and §2.26.

## Plan changes

- **X-docker-build-date (new, helper):** the Docker image records its build date.
  - The system page shows no build date in the image, because the image build has no commit to read it from.
  - The image takes the built commit's time as `SOURCE_DATE_EPOCH`.
  - The release workflow checks that every built binary reports a build date before it publishes.
  - R-v1-cut gains it.
- **X-win-service-smoke (new):** one Windows CI job installs the service from a built MSI and runs its update and rollback steps through the real service control manager. Today they're tested only through fakes.
  - It changes no product code; anything it finds goes to the runner.
  - It follows the slices that change the update engine, so it tests the engine as 1.0 ships it, and never runs beside another slice that changes `ci.yml`.
  - R-v1-cut gains it.

## Runner calls

- **The estimates** moved by a day for the crawler gate and the tag, at the 18:03Z review: the crawler at 100 a minute likely 2026-12-06, the 1.0 cut 2026-12-06, and the tag 2026-12-09. Round 1 on the box hasn't started yet, and the crawler chain sets the tag date.
- **One red run on `main`** came from the filter budget job: it couldn't decide after three attempts, because one case's passes varied on a busy runner. The next runs passed it. The runner watches it, and a second occurrence gets a fix slice.
- **The other red run** was the macOS adult-visibility test, which X-flake-adult-visibility (#1194) fixes.
