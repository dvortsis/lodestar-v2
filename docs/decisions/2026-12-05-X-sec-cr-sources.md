# X-sec-cr-sources decisions (part 1)

IMP-02 (important, importers) and the parse-pool plumbing for plugins. The detail stays held under `docs/security/v1/README.md` §5. The runner made these calls by message.

## Calls
- **The Bitmagnet importer reads only plain tables, as a role that can only read.**
  - A source is refused as unsupported (`unsupported_schema`) when a read table inherits or is inherited, has row security on, or has an index, constraint, default, policy or extended statistic that uses a function or operator outside `pg_catalog`. The check runs before any statement plans a read of those tables, and again at every batch.
  - A connection whose role is a superuser is refused (`superuser_role`), and the job fails with a message pointing at the read-only role in step 6 of the restore guide. This tightens the rule: an import that connected as `postgres` before now fails with that message.
  - The importer's PostgreSQL tests connect as a non-superuser reader role, as the guide's role is.
- **Plugins parse within the node's parse pool.**
  - The pool lives in `lodestar_sources::parse`; `lodestar_pipeline::parse` re-exports it. A plugin's kit carries the node's pool, which the pipeline sets on every plugin it runs.
  - The torrent-cache plugin reads a fetched file within it. The download-client plugin reads an export within it and, with no room in time, uses the list's own claims.
  - The main pool's floor is the reserve of the largest dict a source may hand over under the default limits; a test holds the largest upload's reserve under it.
  - The Sonarr and Radarr webhook body is read by its own bounded parser, not a torrent parser, and stays outside the pool.
