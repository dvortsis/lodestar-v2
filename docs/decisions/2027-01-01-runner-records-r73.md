# Runner records r73 decisions

Before a version is tagged, the Legal Notice and the operator guidance are checked against that build (`docs/owner-decisions.md` §2.48). The check for 1.0 compared both with `main` at a66a80c306 and found six differences, none of them in substance.

## The notice
The owner approved both corrections (§2.151).
- **Searches aren't stored.** The setting for a query log exists, but nothing writes the log.
- **A worker also keeps its DHT state** on its own computer (`dht-state.bin`).
- **`NOTICE_VERSION` stays 7.** No released build has shown version 7, so nobody has to accept it a second time. The summary was read against the new words and says nothing that changes.

## The operator guidance
Facts only, the runner's call (§2.19):

| Was | Is |
|---|---|
| Any signed-in user can retrieve hidden items | Only someone with the admin password. API keys never see them |
| A quarantined item leaves its hash and sealed name | The rule that matched and details of the files' sizes stay too |
| Restoring a backup restores the records as they were | Later removals also reach the backups in Lodestar's own `backups` folder, which go after 90 days |
| Searches and user accounts count as personal data kept | This version records no searches and has no user accounts |
| Private sources today are the Sonarr and Radarr webhooks | And the private indexers in Prowlarr or Jackett |

## Checked again only if needed
A change to the program before the cut means another check.
