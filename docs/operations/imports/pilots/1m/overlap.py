#!/usr/bin/env python3
"""The 1M pilot's removal-check source: a magneticod v3 SQLite file with
SHARED info hashes (taken from the pilot's first job) plus NEW made-up ones.

Every name, file and size is synthetic, from the smoke generator's
vocabulary (`../smoke/gen_magnetico.py`). The shared hashes are real, so the
file is written mode 600, stays in the pilot's work folder, and the run sheet
deletes it at clean-up. pilot.py calls `write()` directly; the command line
is for tests.

Usage: overlap.py OUT.sqlite3 HASHFILE NEW [SEED]
  HASHFILE holds one 40-hex-digit info hash a line (the shared ones).
"""
import hashlib
import os
import random
import sqlite3
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "smoke"))
import gen_magnetico as gen  # noqa: E402

SEED = 20261216


def new_hashes(count, seed=SEED):
    """`count` made-up info hashes, SHA-1 of a fixed prefix: never a real
    torrent's."""
    return [hashlib.sha1(b"lodestar-pilot-1m:%d:%d" % (seed, i)).digest() for i in range(count)]


def write(out, shared, new, seed=SEED):
    """Writes OUT (refusing an existing file) with the `shared` hashes (20-byte
    values) and `new` made-up ones, each with a synthetic name and files.
    Returns (torrents, files). The file is created mode 600 before any row
    is written."""
    if any(len(h) != 20 for h in shared):
        raise ValueError("a shared hash isn't 20 bytes")
    fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    os.close(fd)
    rng = random.Random(seed)
    lex = gen.make_lexicon(rng)
    hashes = list(shared) + new_hashes(new, seed)
    if len(set(hashes)) != len(hashes):
        raise ValueError("duplicate hashes")
    conn = sqlite3.connect(out)
    conn.executescript(gen.SCHEMA)
    # The schema turns WAL on; rows with real hashes go straight into the
    # file instead, with no -wal beside it.
    conn.execute("PRAGMA journal_mode = DELETE")
    t0, t1 = 1546300800, 1790812800
    files_total = 0
    with conn:
        for ih in hashes:
            n = gen.file_count(rng)
            name, ext = gen.name_for(rng, lex)
            if n == 1:
                files = [(name + "." + ext, gen.size(rng, 40 << 20))]
            else:
                files = [("%02d %s.%s" % (j + 1, " ".join(gen.title(rng, lex)), ext),
                          gen.size(rng, 4 << 20)) for j in range(n)]
            disc = rng.randint(t0, t1)
            cur = conn.execute(
                "INSERT INTO torrents (info_hash, name, total_size, discovered_on, modified_on)"
                " VALUES (?,?,?,?,?)",
                (ih, name, sum(s for _, s in files), disc, disc))
            conn.executemany("INSERT INTO files (torrent_id, size, path) VALUES (?,?,?)",
                             [(cur.lastrowid, s, p) for p, s in files])
            files_total += n
    conn.close()
    return len(hashes), files_total


def main():
    out, hashfile, new = sys.argv[1], sys.argv[2], int(sys.argv[3])
    seed = int(sys.argv[4]) if len(sys.argv) > 4 else SEED
    with open(hashfile) as f:
        shared = [bytes.fromhex(l.strip()) for l in f if l.strip()]
    t, n = write(out, shared, new, seed)
    print("torrents=%d files=%d" % (t, n))


if __name__ == "__main__":
    main()
