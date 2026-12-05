# Lodestar status connector

A small read-only MCP server that runs as a Cloudflare Worker. It reads GitHub and gives the roadmap dashboard (a Claude dashboard artifact) its live data. It writes nothing to GitHub or anywhere else.

## Why it works for any agent
It doesn't ask agents to report progress. It reads the trace every agent leaves:

| What GitHub shows | What the dashboard shows |
|---|---|
| A branch `slice/<id>`, or an open pull request titled `<id>: <title>` | The slice is **in progress** |
| That pull request merged into `main` | The slice is **done** |
| A slice in `runner/slices.yaml` with neither | **Ready**, **waiting** or **waiting on you**, from its `deps` and `ext:` conditions |

`<id>` is the slice id in `runner/slices.yaml`, for example `SRC-4`. This is the rule in `docs/handoff.md` §5 (Path B), so Claude, other vendors' agents and people all show up the same way. A pull request counts as Claude's when its body carries the Claude Code footer or its branch starts with `claude/`; anything else shows as "Not Claude".

`runner-state/state.json` is read when it exists (it carries the runner's older statuses). Nothing needs it.

## What it reads, and what you edit
The connector reads three things live from GitHub and caches them for a minute:
1. `runner/slices.yaml`: the slices, their dependencies and the `ext:` conditions.
2. **`runner/dashboard.yaml`**: everything GitHub can't show. Phases and workstreams, which workstream each slice belongs to (`placement`), which outside conditions hold (`conditions`), the owner queue, the gates, the roadmap steps and arrows, the top-of-page notes, the crawler rate and the soak timeline. Its header says which key fits which change.
3. Pull requests, branches and tags.

So a plan change needs **no redeploy**. The dashboard follows within a minute of the change reaching `main`. Who edits what is a repository rule: slice pull requests edit only their own `placement` and `gates` entries, and the runner edits the rest. See "Keeping the dashboard current" in `CLAUDE.md`.

What follows by itself, with no edit:
- Progress: a branch, a pull request, a merge.
- A condition with `auto: tag:<name>` or `auto: branch:<name>` (for example `v051-tagged`) flips when that tag or branch appears on GitHub.
- A gate with `slice:` takes its status from that slice.
- A new slice appears. If no `placement` rule covers it, it lands in "Planned follow-ups", and the dashboard shows a warning naming it.

What needs a one-line edit to `runner/dashboard.yaml`: an owner decision made (`met: true`), a new workstream or roadmap step, an epic that has been cut into slices (`expanded:`), a gate measurement, the notes.

## The check that keeps it honest
```bash
npm test
```
`test/consistency.mjs` compares the real `runner/dashboard.yaml` with the real `runner/slices.yaml` and fails on any drift: a slice no rule covers, an `ext:` condition with no entry, a roadmap step or gate naming a slice that no longer exists. CI runs it on any pull request that touches either file and again on `main` after each merge that does, and the dashboard shows the same problems as a warning at the top. `test/run.mjs` runs the handler against mocked GitHub and a fixture.

## Deploy from GitHub (recommended)
`.github/workflows/status-connector.yml` tests the connector and the plan files on every pull request that touches them, and `status-connector-deploy.yml` deploys the connector when a change to it reaches `main`. The deploy runs only from `main`, in a GitHub environment named `status-connector-deploy`, and its Cloudflare secrets belong to that environment, not to the repository: a repository secret can be read by a workflow on any branch, an environment secret only by the branches the environment allows. Set it up once:

1. Under Settings, Environments, open `status-connector-deploy` (or create it with **New environment**).
2. Under **Deployment branches and tags**, choose **Selected branches and tags** and add one rule: **Branch**, `main`.
3. Under **Environment secrets**, add the two secrets below.
4. If the two secrets also exist under Settings, Secrets and variables, Actions, **Repository secrets**, delete them there.

| Environment secret | Value |
|---|---|
| `CLOUDFLARE_API_TOKEN` | A Cloudflare API token limited to your one account, with only **Account, Workers Scripts, Edit** |
| `CLOUDFLARE_ACCOUNT_ID` | Your Cloudflare account id (Workers & Pages, right-hand side) |

You can also add yourself as a required reviewer in the environment, so each deploy waits for your approval. Without the two secrets the workflow still runs the tests and skips the deploy. The Worker's own two secrets (below) are kept in Cloudflare and survive redeploys.

## Deploy from a terminal
You need Node 20 or newer and a free Cloudflare account. From this folder:
```bash
npm ci
```
```bash
npx wrangler login
```
```bash
npx wrangler secret put GITHUB_TOKEN
```
```bash
npx wrangler secret put PATH_SECRET
```
```bash
npx wrangler deploy
```
- `GITHUB_TOKEN`: a fine-grained token for this repository only, with Contents (read-only) and Pull requests (read-only).
- `PATH_SECRET`: a long random string of at least 32 characters, for example the output of `openssl rand -hex 24`. It is the last part of the connector URL and works as its password. The Worker serves nothing while it is unset or shorter than 32 characters.

## Add it to claude.ai
Settings, Connectors, Add custom connector.
- Name: `Lodestar status` (exactly; the dashboard looks for this name)
- URL: `https://lodestar-status.<your-name>.workers.dev/mcp/<PATH_SECRET>`, with no sign-in.

## Limits
- Read-only. The token can't write and the server never calls a write endpoint.
- Answers are cached in Cloudflare for 60 seconds (older pages of closed pull requests for ten minutes), and a GitHub error is remembered for 30 seconds. A GitHub server error (or a thrown fetch) is retried once after a short random wait of 250 to 500 ms, except for older pages of closed pull requests, which are never retried. On a completely cold cache one refresh can therefore use up to about 56 subrequests, above the free plan's 50 per request; the 60-second cache means this happens rarely, and a refresh that runs out of subrequests fails and is remembered for 30 seconds. See `docs/decisions/2026-11-02-status-connector.md` for the quota limits and how to rotate the secret and token.
- Anyone with the URL can read slice names and pull request titles. Keep it private. To stop it, delete the connector in claude.ai and the Worker in Cloudflare, and revoke the token.
- Tools (none takes arguments): `plan_nodes`, `plan_road`, `plan_edges`, `plan_activity`, `plan_recent`, `plan_meta`, `plan_gates`, `plan_owner`, `plan_ext`, `plan_notes`, `plan_crawler`, `plan_soak`, `plan_slots`.
- `plan_meta` rows with `key: warning` mean the plan files are out of step. A row with `key: idle` ("Free slots, work ready") means a slot is free and a ready slice does not overlap a running slice's `owns`; it is a prompt to launch, not a plan-file problem. Rows with `key: note` are quieter: work in flight (an open PR or a `slice/<id>` branch) that `runner/slices.yaml` does not list yet. A pull request counts for the slice its branch is named after as well as its title id.

## Tests
```bash
npm test
```
Runs the consistency check and the handler against mocked GitHub. It needs no network and no secrets.
