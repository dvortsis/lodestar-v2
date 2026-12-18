#!/usr/bin/env python3
"""Source A's dump, read straight out of its read-only zip (README, entry 1).

  dumpcheck.py check ZIP [MIGRATIONS]   what the dump is, as JSON: counts and labels only
  dumpcheck.py extract ZIP DEST    unpacks backup.sql to DEST (a new file)

`check` is the restore runbook's step 3 checks ("Checking the dump without
unpacking it", `docs/operations/imports/bitmagnet-restore.md`) in one pass,
with Python's own zip reader, so testerbox needs no `unzip` and no network:
- the format: plain SQL, or `PGDMP` (custom format, which `restore.sh`
  can't load);
- the `client_encoding` it sets;
- `CREATE TABLE` lines in its first 64 MiB (0: data-only, so the schema
  comes from Bitmagnet's migrations);
- whether its inserts say `ON CONFLICT DO NOTHING`;
- the tables it inserts into, with a statement count each;
- the psql commands (lines starting with a backslash), with a count each.
It prints the verdicts the runbook asks for (`stops`, which end the entry,
and `actions`, which R4 takes) and never a row's
content: a table name is printed only if it's a plain lower-case
identifier, and a table outside Bitmagnet 0.10.0's list is a stop to ask
about, as the runbook says. MIGRATIONS is the folder that should hold
Bitmagnet v0.10.0's migrations, for a data-only dump.

`extract` copies the member out in 1 MiB blocks into a new file (never
through a link, never over an existing file), mode 644 so the restore
container's postgres user can read it, and checks the size it wrote.
"""
import json
import os
import re
import sys
import zipfile

MEMBER = "backup.sql"
HEAD = 64 << 20
INSERT = re.compile(rb"^INSERT INTO public\.([a-z_][a-z0-9_]*)[ (]")
COMMAND = re.compile(rb"^\\([a-zA-Z!]+)")
ENCODING = re.compile(rb"^SET client_encoding = '([A-Za-z0-9_]+)';")
KNOWN_TABLES = {  # Bitmagnet 0.10.0's tables (its migrations), and goose's
    "content", "content_attributes", "content_collections", "content_collections_content",
    "metadata_sources", "torrent_contents", "torrent_files", "torrent_hints",
    "torrent_pieces", "torrent_sources", "torrent_tags", "torrents",
    "torrents_torrent_sources", "key_values", "queue_jobs", "bloom_filters",
    "goose_db_version",
}
ALLOWED_COMMANDS = {"restrict", "unrestrict"}
GIB = 1 << 30


READABLE = {zipfile.ZIP_STORED: "stored", zipfile.ZIP_DEFLATED: "deflate",
            zipfile.ZIP_BZIP2: "bzip2", zipfile.ZIP_LZMA: "lzma"}


def member(z):
    """The dump's entry, if Python's zip reader can read its compression.
    Deflate64 (method 9, which Windows writes for large files) it can't:
    that's a clear stop here rather than a traceback mid-pass."""
    names = z.namelist()
    if MEMBER not in names:
        raise SystemExit("STOP: the zip holds no %s" % MEMBER)
    info = z.getinfo(MEMBER)
    if info.compress_type not in READABLE:
        raise SystemExit("STOP: %s is compressed with zip method %d, which this check can't read"
                         % (MEMBER, info.compress_type))
    return info


def scan(lines, stop_data_only=False):
    """The checks over the dump's lines (bytes, each ending in a newline but
    the last). Returns the report without the verdicts. With
    `stop_data_only`, a dump with no `CREATE TABLE` in its first 64 MiB ends
    the pass there (`ended_early`): it's data-only, and the caller has no
    migrations to give it a schema, so the rest can't change the answer."""
    out = {"format": None, "client_encoding": None, "create_table_in_head": 0,
           "on_conflict_do_nothing": False, "inserts": {}, "commands": {}, "lines": 0,
           "unparsed_inserts": 0, "ended_early": False}
    seen = 0
    for line in lines:
        if out["format"] is None:
            out["format"] = "custom (PGDMP)" if line.startswith(b"PGDMP") else "plain SQL"
        out["lines"] += 1
        if seen < HEAD and line.startswith(b"CREATE TABLE"):
            out["create_table_in_head"] += 1
        seen += len(line)
        if stop_data_only and seen >= HEAD and out["create_table_in_head"] == 0:
            out["ended_early"] = True
            break
        if out["client_encoding"] is None:
            m = ENCODING.match(line)
            if m:
                out["client_encoding"] = m.group(1).decode()
        m = INSERT.match(line)
        if m:
            t = m.group(1).decode()
            out["inserts"][t] = out["inserts"].get(t, 0) + 1
        elif line.startswith(b"INSERT INTO "):
            out["unparsed_inserts"] += 1
        # pg_dump's multi-row inserts end on a later line than they start.
        if not out["on_conflict_do_nothing"] and b"ON CONFLICT DO NOTHING" in line:
            out["on_conflict_do_nothing"] = True
        m = COMMAND.match(line)
        if m:
            c = m.group(1).decode()
            c = c if c in ALLOWED_COMMANDS else "other"
            out["commands"][c] = out["commands"].get(c, 0) + 1
    return out


def verdicts(out, migrations_present):
    """The runbook's stop rules, in order; an empty list means go on."""
    stops = []
    if out["format"] != "plain SQL":
        stops.append("not plain SQL: restore.sh can't load it")
    if out["client_encoding"] != "SQL_ASCII":
        stops.append("client_encoding isn't SQL_ASCII")
    unknown = sorted(set(out["inserts"]) - KNOWN_TABLES)
    if unknown:
        stops.append("inserts into tables outside Bitmagnet 0.10.0's list: %s" % ", ".join(unknown))
    if out["unparsed_inserts"]:
        stops.append("inserts into a table this check can't name")
    if set(out["commands"]) - ALLOWED_COMMANDS:
        stops.append("a psql command other than \\restrict and \\unrestrict")
    if out["create_table_in_head"] == 0 and not migrations_present:
        stops.append("data-only, and Bitmagnet v0.10.0's migrations aren't on this machine")
    return stops


def actions(out):
    """Steps R4 takes, not stops: with no ON CONFLICT DO NOTHING but rows
    for the tables the migrations also fill, the runbook's DELETE runs
    between the schema and the restore."""
    if not out["on_conflict_do_nothing"] and \
            {"torrent_sources", "metadata_sources"} & set(out["inserts"]):
        return ["delete_migration_rows"]
    return []


def check(path, migrations):
    present = bool(migrations) and os.path.isfile(
        os.path.join(migrations, "00019_queue_fix_duplicate_key.sql"))
    with zipfile.ZipFile(path) as z:
        info = member(z)
        with z.open(info) as f:
            out = scan(f, stop_data_only=not present)
    out["member_gib"] = round(info.file_size / GIB, 1)
    out["data_only"] = out["create_table_in_head"] == 0
    out["migrations_present"] = present
    out["stops"] = verdicts(out, present)
    out["actions"] = [] if out["ended_early"] else actions(out)
    return out


def extract(path, dest):
    fd = os.open(dest, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644)
    n = 0
    with zipfile.ZipFile(path) as z, os.fdopen(fd, "wb") as o:
        info = member(z)
        with z.open(info) as f:
            while True:
                b = f.read(1 << 20)
                if not b:
                    break
                o.write(b)
                n += len(b)
        o.flush()
        os.fsync(o.fileno())
    os.chmod(dest, 0o644)  # whatever the umask was
    if n != info.file_size:
        raise SystemExit("STOP: wrote %d bytes of %d" % (n, info.file_size))
    return {"member_gib": round(n / GIB, 1), "size_matches": True}


def main(argv=None):
    a = sys.argv[1:] if argv is None else argv
    if len(a) >= 2 and a[0] == "check":
        out = check(a[1], a[2] if len(a) > 2 else None)
    elif len(a) == 3 and a[0] == "extract":
        out = extract(a[1], a[2])
    else:
        raise SystemExit(__doc__.split("\n\n")[1])
    print(json.dumps(out, indent=1, sort_keys=True))
    return out


if __name__ == "__main__":
    main()
