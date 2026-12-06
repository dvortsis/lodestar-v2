# X-sec-cr-sources decisions (part 1)

IMP-02 (important, importers) and the parse-pool plumbing for plugins. The detail stays held under `docs/security/v1/README.md` §5. The runner made these calls by message. This part was rebuilt from `main` as `X-sec-cr-sources-b`.

## Calls

- **The Bitmagnet importer reads only plain tables.**
  - First in the open and in every batch, a source is refused as unsupported (`unsupported_schema`) when anything was added to `pg_catalog`: a function, operator, type, operator class or family, collation or conversion with an OID of 16384 (`FirstNormalObjectId`) or more. It is also refused for any added cast, for a function or operator added to a built-in operator family, or for its enum having input or output functions other than the built-in enum ones.
  - Before any statement that plans a read of the read tables, and again at every batch, a source is refused as unsupported when a read table:
    - isn't a plain table, inherits or is inherited, or has row security on;
    - has an index with an expression or a predicate, or a statistic with an expression;
    - has an index on a column the importer filters or orders on whose operator class isn't built in;
    - has an index, constraint, default, policy or statistic that depends on a function or operator that isn't built in. "Built in" means an OID below 16384, whatever the schema.
  - The refusal names the objects, reduced to safe text (at most 8, each at most 128 bytes). An index or statistic named there can be dropped from the restored copy, as the restore guide's step 7 says. A child table, a policy or row security can't.
  - Each batch's transaction, and the open's, holds each read table that exists in `ACCESS SHARE` mode from before its snapshot to its end, taken `NOWAIT`. A table another session holds in `ACCESS EXCLUSIVE` mode is refused as `source_not_quiescent`.
  - Every read names its table with `ONLY`.
  - Setup rule: the source must have no other sessions while it's read.
  - The open checks the catalog, the server's version and the role before that transaction begins.
  - The session sets `constraint_exclusion = off`.
  - The quiescence check reads locks through `pg_lock_status()`. It counts share and share-update-exclusive locks with the write locks.
  - PostgreSQL 17 or later, and 13 or earlier, is refused: the restore guide runs PostgreSQL 16.
  - **Role check.**
    - A session is refused (`superuser_role`) when the role it logged in as, or the role it acts as, holds membership in any other role, or is a member of `pg_execute_server_program`, `pg_read_server_files` or `pg_write_server_files`. A superuser is a member of every role, so it is refused too. The restore guide's reader role holds no memberships.
    - The check reads `pg_auth_members` and uses `pg_has_role`; it reads no view.
    - Runner refinement of the earlier ruling: the role check covers superuser and server-file membership; tables with row security or policies are refused by the structure check.
    - The restore guide's `reader-role.sql` revokes any role memberships an existing `bitmagnet_reader` holds.
    - The job fails with a message pointing at the read-only role in step 6 of the restore guide. An import that connected as `postgres` now fails with that message.
  - The restore guide says to use a dump or a copied data directory only from a database the user trusts, and to run the copy only in the guide's disposable container.
  - The importer's PostgreSQL tests connect as a non-superuser reader role, as the guide's role is.
- **Plugins parse within the node's parse pool.**
  - The pool lives in `lodestar_sources::parse`, and `lodestar_pipeline::parse` re-exports it. A plugin's kit carries the node's pool, which the pipeline sets on every plugin it runs.
  - **Torrent-cache plugin:** reserves room for a fetched file and parses it on a blocking thread. The parsed file holds the room until its last copy is dropped. No room, in time or at all, is a failure to try again.
  - **Download-client plugin:** parses an export on a blocking thread, within the pool. With no room in time, or a parse that fails outright, it uses the list's own claims.
  - `Verified::into_torrent`, which nothing called, is removed.
  - The main pool's floor is the reserve of the largest dict a source may hand over under the default limits; a test holds the largest upload's reserve under it.
  - The Sonarr and Radarr webhook body is read by its own bounded parser, not a torrent parser, and stays outside the pool.
