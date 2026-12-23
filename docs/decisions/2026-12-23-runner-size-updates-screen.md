# Updates screen size limit (runner, §2.26)

- **"Settings UpdatesScreen (first view)" gets its own limit, 45,248 B** (it was 45,000 B, the default for a settings screen).
- **Why:** three security fixes add to this screen: X-sec-SD-01-b (#1680), X-sec-SD-23 (#1681) and X-sec-SD-06 (#1682). Each fits by itself. Together they measure 45,176 B, 176 B over. `main` with the first two measures 44,674 B.
- **This merges before #1682,** so `main` stays green.
- The other limits don't change.
