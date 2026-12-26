\set ON_ERROR_STOP on
SET log_min_error_statement = panic;
SET log_statement = 'none';
\set pw `cat /run/secrets/server_pw`
SELECT NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'bitmagnet_owner') AS owner_new \gset
\if :owner_new
  CREATE ROLE bitmagnet_owner NOLOGIN;
\endif
ALTER ROLE bitmagnet_owner NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS NOLOGIN;
BEGIN;
DO $$
DECLARE o record;
BEGIN
  FOR o IN
    SELECT format('ALTER %s %s OWNER TO bitmagnet_owner',
             CASE c.relkind WHEN 'v' THEN 'VIEW' WHEN 'm' THEN 'MATERIALIZED VIEW'
               WHEN 'S' THEN 'SEQUENCE' WHEN 'f' THEN 'FOREIGN TABLE' ELSE 'TABLE' END,
             c.oid::regclass) AS stmt
      FROM pg_class c
     WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
       AND c.relowner <> 'bitmagnet_owner'::regrole
       AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid
             AND (d.deptype = 'e' OR (c.relkind = 'S' AND d.deptype IN ('a', 'i'))))  -- a column's sequence moves with its table
    UNION ALL
    SELECT format('ALTER %s %s OWNER TO bitmagnet_owner',
             CASE p.prokind WHEN 'a' THEN 'AGGREGATE' WHEN 'p' THEN 'PROCEDURE' ELSE 'FUNCTION' END,
             p.oid::regprocedure)
      FROM pg_proc p
     WHERE p.pronamespace = 'public'::regnamespace AND p.proowner <> 'bitmagnet_owner'::regrole
       AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e')
    UNION ALL
    SELECT format('ALTER %s %s OWNER TO bitmagnet_owner',
             CASE t.typtype WHEN 'd' THEN 'DOMAIN' ELSE 'TYPE' END, t.oid::regtype)
      FROM pg_type t
     WHERE t.typnamespace = 'public'::regnamespace AND t.typowner <> 'bitmagnet_owner'::regrole
       AND t.typtype IN ('e', 'd', 'r', 'c')
       AND (t.typrelid = 0 OR (SELECT relkind FROM pg_class WHERE oid = t.typrelid) = 'c')  -- a table's row type moves with it
       AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_type'::regclass AND d.objid = t.oid AND d.deptype = 'e')
  LOOP
    EXECUTE o.stmt;
  END LOOP;
END $$;
GRANT USAGE, CREATE ON SCHEMA public TO bitmagnet_owner;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO bitmagnet_owner;
-- v0.10.1 keeps a filter as a large object, and its migration 20 makes one. reader-role.sql took
-- these functions from everyone.
GRANT EXECUTE ON FUNCTION
  pg_catalog.lo_create(oid), pg_catalog.lo_creat(integer),
  pg_catalog.lo_from_bytea(oid, bytea), pg_catalog.lo_open(oid, integer),
  pg_catalog.lowrite(integer, bytea), pg_catalog.lo_put(oid, bigint, bytea),
  pg_catalog.lo_truncate(integer, integer), pg_catalog.lo_truncate64(integer, bigint),
  pg_catalog.lo_unlink(oid)
  TO bitmagnet_owner;
COMMIT;
SELECT NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'bitmagnet_server') AS role_new \gset
\if :role_new
  CREATE ROLE bitmagnet_server LOGIN;
\endif
ALTER ROLE bitmagnet_server NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS
  INHERIT LOGIN PASSWORD :'pw';
\unset pw
SELECT format('REVOKE %I FROM bitmagnet_server', r.rolname)
  FROM pg_auth_members m JOIN pg_roles r ON r.oid = m.roleid
  WHERE m.member = 'bitmagnet_server'::regrole AND r.rolname <> 'bitmagnet_owner' \gexec
GRANT bitmagnet_owner TO bitmagnet_server WITH INHERIT TRUE, SET FALSE;
GRANT CONNECT, TEMPORARY ON DATABASE bitmagnet TO bitmagnet_server;
SELECT coalesce(string_agg(r.rolname, ',' ORDER BY r.rolname), '') = 'bitmagnet_owner' AS member_ok
  FROM pg_roles r
  WHERE r.rolname <> 'bitmagnet_server' AND pg_has_role('bitmagnet_server', r.oid, 'MEMBER') \gset
SELECT (SELECT count(*) FROM pg_class c
         WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
           AND c.relowner <> 'bitmagnet_owner'::regrole
           AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'e'))
     + (SELECT count(*) FROM pg_proc p
         WHERE p.pronamespace = 'public'::regnamespace AND p.proowner <> 'bitmagnet_owner'::regrole
           AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e'))
     = 0 AS moved_ok \gset
\if :member_ok
\else
  \echo 'STOP: bitmagnet_server is a member of a role other than bitmagnet_owner'
  \quit
\endif
\if :moved_ok
\else
  \echo 'STOP: something in the public schema is still owned by another role'
  \quit
\endif
\echo 'bitmagnet_server is ready'
