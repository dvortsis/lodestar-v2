# X-sec-cr-sources decisions (part 1)

IMP-02 (important, importers) and the parse-pool plumbing for plugins. The detail stays held under `docs/security/v1/README.md` §5. The runner made these calls by message.

## Calls
- **The Bitmagnet importer reads only plain tables, as a role that can only read.**
  - Before any statement that plans a read of the read tables, and again at every batch, a source is refused as unsupported (`unsupported_schema`) when a read table inherits or is inherited, has row security on, has an index with an expression or a predicate, has a statistic with an expression, has an index on a column the importer filters or orders on whose operator class isn't built in, or has an index, constraint, default, policy or statistic using a function or operator that isn't built in. "Built in" means an OID below 16384 (`FirstNormalObjectId`), whatever the schema.
  - The refusal names the objects, reduced to safe text (at most 8, each at most 128 bytes). An index or statistic named there can be dropped from the restored copy, as the restore guide's step 7 says; a child table, a policy or row security can't.
  - Check constraints of plain tables are never planned: the session sets `constraint_exclusion = partition`, its default.
  - PostgreSQL 17 or later is refused: the restore guide runs PostgreSQL 16.
  - A session whose role, or the role it logged in as, is a superuser, bypasses row security, or may run programs or read or write the server's files is refused (`superuser_role`), and the job fails with a message pointing at the read-only role in step 6 of the restore guide. This tightens the rule: an import that connected as `postgres` before now fails with that message.
  - Before any of its own statements, and again at every batch, the importer refuses a source whose catalog would change what those statements resolve to: a function, operator, type, operator class or family, collation or conversion added to `pg_catalog`, any added cast, or the enum with other input or output functions than the built-in ones. That check is written to resolve to built-ins alone.
  - The importer's catalog checks are defence in depth. A restored copy, from a dump or a copied data directory, is trusted only as far as its source, and is run only in the guide's disposable container; the checks don't replace that.
  - The importer's PostgreSQL tests connect as a non-superuser reader role, as the guide's role is.
- **Plugins parse within the node's parse pool.**
  - The pool lives in `lodestar_sources::parse`; `lodestar_pipeline::parse` re-exports it. A plugin's kit carries the node's pool, which the pipeline sets on every plugin it runs.
  - The torrent-cache plugin reads a fetched file within it. The download-client plugin reads an export within it and, with no room in time, uses the list's own claims.
  - The main pool's floor is the reserve of the largest dict a source may hand over under the default limits; a test holds the largest upload's reserve under it.
  - The Sonarr and Radarr webhook body is read by its own bounded parser, not a torrent parser, and stays outside the pool.
