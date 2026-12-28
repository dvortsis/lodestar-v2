//! Schema migrations and connection setup (architecture §7).
//!
//! Each milestone adds the tables it writes as a new migration; migrations
//! are append-only and never edited once released.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension};

use crate::{Error, Result};

/// `(version, sql)`, applied in order, each in its own transaction.
pub(crate) const MIGRATIONS: &[(i64, &str)] = &[
    (1, V1),
    (2, V2),
    (3, V3),
    (4, V4),
    (5, V5),
    (6, V6),
    (7, V7),
    (8, V8),
    (9, V9),
    (10, V10),
    (11, V11),
    (12, V12),
    (13, V13),
    (14, V14),
    (15, V15),
    (16, V16),
    (17, V17),
    (18, V18),
    (19, V19),
    (20, V20),
    (21, V21),
    (22, V22),
    (23, V23),
    (24, V24),
    (25, V25),
    (26, V26),
    (27, V27),
    (28, V28),
    (29, V29),
    (30, V30),
];

/// X-cluster-reconcile-keys (`docs/decisions/2026-12-19-X-cluster-reconcile-keys.md`):
/// a saved key a remote worker held keeps its holder and lease token, so
/// a restarted coordinator gives the lease back to that worker under the
/// same token instead of fetching the key itself. Both or neither are set.
/// The token is a fencing number (`epoch << 32 | seq`, stored as its
/// 64-bit pattern), not a credential. Additive only: an older build
/// refuses the newer store, and a rollback to a copy from before V25 only
/// hands those keys to the built-in worker, as before.
const V25: &str = "
ALTER TABLE fetch_queue ADD COLUMN holder INTEGER
    CHECK (holder IS NULL OR holder BETWEEN 1 AND 4294967295);
ALTER TABLE fetch_queue ADD COLUMN token INTEGER;
";

/// X-filter06-07-09-fix (`docs/decisions/2026-12-22-X-filter06-07-09-fix.md`):
/// what reading each version of a list came to: its lines (comments and
/// blank ones left out), those that didn't read, and the entries past the
/// most a list keeps. A table of its own, so reading them doesn't read the
/// list. All or none are set: a row of NULLs is a version whose counts
/// can't be had any more. A version without a row was read before this
/// migration, and its list is fetched whole at its next refresh. And
/// whether a list's last refresh was cut off before it finished. Additive
/// only: an older build refuses the newer store, and a rollback to a copy
/// from before V27 only forgets the counts.
const V27: &str = "
CREATE TABLE subscription_reads (
    sub_id    INTEGER NOT NULL REFERENCES subscriptions (id) ON DELETE CASCADE,
    pending   INTEGER NOT NULL,
    lines     INTEGER,
    invalid   INTEGER,
    truncated INTEGER,
    PRIMARY KEY (sub_id, pending)
) STRICT, WITHOUT ROWID;
ALTER TABLE subscriptions ADD COLUMN unfinished INTEGER NOT NULL DEFAULT 0;
";

/// X-claims-index (`docs/decisions/2026-12-24-X-claims-index.md`): the
/// payload signature of each file list a claim gives
/// ([`crate::claim_sigs`]), by signature. The triggers keep it with every
/// claim written, changed or deleted from now on, through `claim_sig`,
/// which every store connection has. The claims stored before are filled
/// in by the writer. A row that's there already stays: `NOT EXISTS`, as
/// the conflict rule of the statement that fires a trigger replaces an
/// `OR IGNORE` in it. `LIMIT 1` keeps SQLite from working the signature
/// out twice. An older build refuses the newer store, and a
/// rollback to a copy from before V28 has no table.
const V28: &str = "
CREATE TABLE claim_sigs (
    sig        INTEGER NOT NULL,
    torrent_id INTEGER NOT NULL,
    source_id  INTEGER NOT NULL,
    PRIMARY KEY (sig, torrent_id, source_id)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER claim_sig_added AFTER INSERT ON torrent_claims BEGIN
    INSERT INTO claim_sigs (sig, torrent_id, source_id)
        SELECT s, new.torrent_id, new.source_id
        FROM (SELECT claim_sig(new.data) AS s LIMIT 1)
        WHERE s IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM claim_sigs
            WHERE sig = s AND torrent_id = new.torrent_id AND source_id = new.source_id);
END;
CREATE TRIGGER claim_sig_changed AFTER UPDATE OF torrent_id, source_id, data ON torrent_claims
WHEN new.data IS NOT old.data OR new.torrent_id IS NOT old.torrent_id
    OR new.source_id IS NOT old.source_id
BEGIN
    DELETE FROM claim_sigs WHERE sig = claim_sig(old.data)
        AND torrent_id = old.torrent_id AND source_id = old.source_id;
    INSERT INTO claim_sigs (sig, torrent_id, source_id)
        SELECT s, new.torrent_id, new.source_id
        FROM (SELECT claim_sig(new.data) AS s LIMIT 1)
        WHERE s IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM claim_sigs
            WHERE sig = s AND torrent_id = new.torrent_id AND source_id = new.source_id);
END;
CREATE TRIGGER claim_sig_removed AFTER DELETE ON torrent_claims BEGIN
    DELETE FROM claim_sigs WHERE sig = claim_sig(old.data)
        AND torrent_id = old.torrent_id AND source_id = old.source_id;
END;
";

/// X-claim-origin-shown (`docs/decisions/2026-12-27-X-claim-origin-shown.md`):
/// whether what a hold's rule read, and the name sealed with it, came from
/// a source's listing (1) or the torrent's own metadata (0). NULL for a
/// hold from before this. `tombstones_listed` lists the core's drops that
/// read a listing, newest first ([`crate::filter`]).
///
/// Additive only: an older build refuses the newer store, and a rollback
/// to a copy from before V30 only forgets which it was.
const V30: &str = "
ALTER TABLE quarantine ADD COLUMN listed INTEGER;
ALTER TABLE tombstones ADD COLUMN listed INTEGER;
CREATE INDEX tombstones_listed ON tombstones (at DESC, hash, rule)
    WHERE listed = 1 AND substr(rule, 1, 3) = 'CS-';
";

/// X-filter17-fix (`docs/decisions/2026-12-26-X-filter17-fix.md`): what
/// taking a confirmation back needs (§20.5.2, [`crate::size_drops`]).
///
/// - `cs_sig_drops` links a hash CS-8a dropped to each payload signature
///   that matched it. A drop written before this has none, so it stays
///   until it's released by its hash, or no signature is left.
/// - `cs_drop_reports` keeps a worker's floor report, with its time, that a
///   drop by CS-8a or your own entry's row has taken the place of.
/// - `files` and `bytes` are how many content files a signature's payload
///   has and their size together: on a hold beside its `sig`, and on the
///   floor's signature. NULL for those kept before this.
/// - `imported` on `cs_hashes` marks your own entry that an import gives
///   too: taking yours back leaves the import's.
/// - `cs_hashes_own` lists your own entries by time, without the imported
///   ones.
///
/// Additive only: an older build refuses the newer store, and a rollback
/// to a copy from before V29 only forgets the causes and the sizes.
const V29: &str = "
CREATE TABLE cs_sig_drops (
    hash BLOB NOT NULL CHECK (length(hash) = 20),
    sig  INTEGER NOT NULL,
    PRIMARY KEY (hash, sig)
) STRICT, WITHOUT ROWID;
CREATE INDEX cs_sig_drops_sig ON cs_sig_drops (sig);
CREATE TABLE cs_drop_reports (
    hash BLOB PRIMARY KEY CHECK (length(hash) = 20),
    rule TEXT NOT NULL,
    at   INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
ALTER TABLE quarantine ADD COLUMN files INTEGER;
ALTER TABLE quarantine ADD COLUMN bytes INTEGER;
ALTER TABLE cs_sigs ADD COLUMN files INTEGER;
ALTER TABLE cs_sigs ADD COLUMN bytes INTEGER;
ALTER TABLE cs_hashes ADD COLUMN imported INTEGER NOT NULL DEFAULT 0;
CREATE INDEX cs_hashes_own ON cs_hashes (added_at, hash) WHERE origin < 2;
";

/// X-pair-keys (`docs/decisions/2026-12-19-X-pair-keys.md`): the hybrid
/// swarm pairs ([`crate::pairs`]) in a keyed format, `swarm_pair_keys`,
/// two rows a pair: one per hash, its lookup value and its partner sealed
/// under its own pad ([`crate::pair_key`]), under the install's key. The
/// triggers that clear the unverified items and import candidates under a
/// held hash's partner look it up the same way. `swarm_pairs` and its
/// index go once their rows are converted. Needs the pair functions on
/// the migrating connection (every store connection has them). An older
/// build refuses the newer store (its schema version is too new).
const V26: &str = "
CREATE TABLE swarm_pair_keys (
    k      BLOB NOT NULL CHECK (length(k) = 20),
    sealed BLOB NOT NULL CHECK (length(sealed) = 20),
    PRIMARY KEY (k, sealed)
) STRICT, WITHOUT ROWID;
INSERT OR IGNORE INTO swarm_pair_keys (k, sealed)
    SELECT pair_k(v1), pair_open(v1, v2) FROM swarm_pairs
    UNION ALL SELECT pair_k(v2), pair_open(v2, v1) FROM swarm_pairs;
INSERT INTO settings (key, value)
    SELECT 'pairs.key_check', pair_check() WHERE EXISTS (SELECT 1 FROM swarm_pair_keys)
    ON CONFLICT (key) DO NOTHING;
DROP TRIGGER paired_tombstoned;
DROP TRIGGER paired_quarantined;
DROP TRIGGER paired_floored;
DROP INDEX swarm_pairs_v2;
DROP TABLE swarm_pairs;
CREATE TRIGGER paired_tombstoned AFTER INSERT ON tombstones BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT key, unixepoch() FROM unverified_items
        WHERE network = 0 AND key IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash))
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM unverified_items
        WHERE network = 0 AND key IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash));
    INSERT INTO snapshot_deletions (hash, at)
        SELECT hash, unixepoch() FROM import_candidates
        WHERE hash IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash))
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash)))
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM import_candidates
        WHERE hash IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash))
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash)));
END;
CREATE TRIGGER paired_quarantined AFTER INSERT ON quarantine BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT key, unixepoch() FROM unverified_items
        WHERE network = 0 AND key IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash))
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM unverified_items
        WHERE network = 0 AND key IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash));
    INSERT INTO snapshot_deletions (hash, at)
        SELECT hash, unixepoch() FROM import_candidates
        WHERE hash IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash))
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash)))
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM import_candidates
        WHERE hash IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash))
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash)));
END;
CREATE TRIGGER paired_floored AFTER INSERT ON cs_hashes BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT key, unixepoch() FROM unverified_items
        WHERE network = 0 AND key IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash))
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM unverified_items
        WHERE network = 0 AND key IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash));
    INSERT INTO snapshot_deletions (hash, at)
        SELECT hash, unixepoch() FROM import_candidates
        WHERE hash IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash))
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash)))
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM import_candidates
        WHERE hash IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash))
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT pair_open(new.hash, sealed) FROM swarm_pair_keys
                       WHERE k = pair_k(new.hash)));
END;
";

/// X-notify-dispatch (`docs/decisions/2026-12-18-X-notify-dispatch.md`):
/// one row per notification event and channel, claimed before its first
/// send and marked when the send ends, so a restart never sends an event
/// again and a crash between a send and its mark sends it once more at
/// most (`crate::notify_log`). `payload` holds what that one re-send
/// needs to build the notification again from the store (ids and kinds,
/// never a name or a hash).
/// Pruned by age and count. Additive only: an older build refuses the
/// newer store, and a rollback to a copy from before V24 only forgets
/// what was sent.
const V24: &str = "
CREATE TABLE notify_deliveries (
    key        TEXT    NOT NULL CHECK (length(key) BETWEEN 1 AND 200),
    channel    INTEGER NOT NULL CHECK (channel BETWEEN 0 AND 255),
    -- 0 pending, 1 sent, 2 failed, 3 nothing left to send.
    state      INTEGER NOT NULL CHECK (state BETWEEN 0 AND 3),
    -- Sends begun; a pending row is sent again after a crash only while
    -- this is below 2.
    attempts   INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    created_at INTEGER NOT NULL,
    done_at    INTEGER,
    payload    BLOB    NOT NULL CHECK (length(payload) <= 65536),
    PRIMARY KEY (key, channel)
) STRICT, WITHOUT ROWID;
CREATE INDEX notify_deliveries_created ON notify_deliveries (created_at);
CREATE INDEX notify_deliveries_pending ON notify_deliveries (state) WHERE state = 0;
";

/// X-sec-S4-lists-api (`docs/decisions/2026-12-17-X-sec-S4-lists-api.md`):
/// each blocklist subscription keeps its sanity gate's window (§20.13) as
/// an opaque blob the filter engine writes and reads
/// (`lodestar_filter::lists::gate::State`). NULL opens a new window at the
/// applied version on the next refresh. Additive only: an older build
/// refuses the newer store, and a rollback to a copy from before V22 only
/// opens each list's window again.
const V22: &str = "
ALTER TABLE subscriptions ADD COLUMN gate BLOB;
";

/// X-sec-S1-46b (`docs/decisions/2026-12-17-X-sec-S1-46b.md`): each
/// torrent's legacy encoding, which its other readings are read in.
/// Additive only.
///
/// - `torrents.legacy_enc` holds the legacy encoding's id, UTF-8
///   included; NULL in every row this migration finds, whose legacy
///   encoding is read from its raw name's or its file tree's where either
///   gives one (`crate::legacy_of`).
/// - The store's check of its side tables checks every archive copy by
///   [`crate::raw_fits_row`] (`store.blob_check`, its `recheck` stage),
///   then goes on from where it was; one part-way through a pass checks
///   every torrent from the first.
const V23: &str = "
ALTER TABLE torrents ADD COLUMN legacy_enc INTEGER;
UPDATE settings
    SET value = 'recheck:' || (SELECT coalesce(max(id), 0) FROM torrents) || ':0:'
        || substr(value, 6)
    WHERE key = 'store.blob_check' AND value LIKE 'done:%';
UPDATE settings SET value = 'done:0'
    WHERE key = 'store.blob_check' AND value NOT LIKE 'done:%'
      AND value NOT LIKE 'recheck:%';
";

/// X-sec-cr-sources-r3 (`docs/decisions/2026-12-05-X-sec-cr-sources-r3.md`):
/// each source's unverified items counted, and the indexes the caps and the
/// age-out read through. Additive only.
///
/// - `unverified_source_counts` keeps each network's items per `source_id`.
///   Its triggers keep it in the same transaction as every insert, delete
///   (the content-safety triggers' and the snapshot purge's included) and
///   change of network or source, as V16's do for the network counts. No
///   CHECK on `n`: a bookkeeping check must never fail a content-safety
///   delete.
/// - `unverified_items_source` reads a source's lowest ids in order;
///   `unverified_items_last` a network's least recently seen.
/// - The backfill counts the rows already stored.
const V21: &str = "
CREATE INDEX unverified_items_source ON unverified_items (network, source_id, id);
CREATE INDEX unverified_items_last ON unverified_items (network, last_at);
CREATE TABLE unverified_source_counts (
    network   INTEGER NOT NULL CHECK (network BETWEEN 0 AND 15),
    source_id INTEGER NOT NULL,
    n         INTEGER NOT NULL,
    PRIMARY KEY (network, source_id)
) STRICT, WITHOUT ROWID;
INSERT INTO unverified_source_counts (network, source_id, n)
    SELECT network, source_id, count(*) FROM unverified_items GROUP BY network, source_id;
CREATE TRIGGER unverified_source_counted AFTER INSERT ON unverified_items BEGIN
    INSERT INTO unverified_source_counts (network, source_id, n)
        VALUES (new.network, new.source_id, 1)
        ON CONFLICT (network, source_id) DO UPDATE SET n = n + 1;
END;
CREATE TRIGGER unverified_source_uncounted AFTER DELETE ON unverified_items BEGIN
    UPDATE unverified_source_counts SET n = n - 1
        WHERE network = old.network AND source_id = old.source_id;
END;
CREATE TRIGGER unverified_source_recounted AFTER UPDATE OF network, source_id ON unverified_items
    WHEN old.network != new.network OR old.source_id != new.source_id BEGIN
    UPDATE unverified_source_counts SET n = n - 1
        WHERE network = old.network AND source_id = old.source_id;
    INSERT INTO unverified_source_counts (network, source_id, n)
        VALUES (new.network, new.source_id, 1)
        ON CONFLICT (network, source_id) DO UPDATE SET n = n + 1;
END;
";

/// X-filter02-fix (`docs/decisions/2026-12-04-X-filter02-fix.md`): a
/// quarantine row keeps its torrent's payload signature (`sig`, CS-8a's
/// key; a hash of file sizes, no names) until its name is purged, so
/// confirming it can add the signature to the floor (§20.5.2).
/// `cs_sig_hashes` records which CS-1 entry each CS-8 signature came
/// from: removing the entry removes a signature no other entry still
/// gives. Holds written before this have no `sig`, and signatures stored
/// before it have no entry, so nothing removes them with one. A rollback
/// to a copy from before V20 keeps each link as a `settings` row keyed
/// `filter.cs8.link.<hex hash>.<sig>` ([`crate::snapshots`]); migrating
/// that copy again moves back the ones whose entry and signature it still
/// holds. Additive
/// only: an older build refuses the newer store (its schema version is
/// too new) rather than ignore the column and table.
const V20: &str = "
ALTER TABLE quarantine ADD COLUMN sig INTEGER;
CREATE TABLE cs_sig_hashes (
    hash BLOB NOT NULL CHECK (length(hash) = 20),
    sig  INTEGER NOT NULL,
    PRIMARY KEY (hash, sig)
) STRICT, WITHOUT ROWID;
CREATE INDEX cs_sig_hashes_sig ON cs_sig_hashes (sig);
INSERT OR IGNORE INTO cs_sig_hashes (hash, sig)
    SELECT unhex(substr(key, 17, 40)), value FROM settings
    WHERE key LIKE 'filter.cs8.link.%' AND typeof(value) = 'integer'
      AND length(unhex(substr(key, 17, 40))) = 20
      AND value IN (SELECT sig FROM cs_sigs)
      AND unhex(substr(key, 17, 40)) IN (SELECT hash FROM cs_hashes);
DELETE FROM settings WHERE key LIKE 'filter.cs8.link.%';
";

/// X-filter03-fix-c (`docs/decisions/2026-11-29-X-filter03-fix-c.md`):
/// `swarm_pairs` records which v1 hash and (truncated) v2 hash an info
/// dict verified on this node proved to be one hybrid swarm
/// ([`crate::pairs`]): a hold under either covers the other. It starts
/// with the stored hybrids this node fetched and verified itself (no
/// import, no partial file list, no remote worker's row). A hold row
/// written under either hash clears the unverified items and import
/// candidates under the other, as the hold tables' own triggers do under
/// the hash itself. `floor_lists_delta` holds, per change to what
/// floor-marked lists hold that only adds, the hashes it added
/// ([`crate::floor::sync_lists`]). Hashes only, no names. Additive only:
/// an older build refuses the newer store (its schema version is too
/// new) rather than ignore the tables.
const V19: &str = "
CREATE TABLE swarm_pairs (
    v1 BLOB NOT NULL CHECK (length(v1) = 20),
    v2 BLOB NOT NULL CHECK (length(v2) = 20),
    PRIMARY KEY (v1, v2)
) STRICT, WITHOUT ROWID;
CREATE INDEX swarm_pairs_v2 ON swarm_pairs (v2);
INSERT OR IGNORE INTO swarm_pairs (v1, v2)
    SELECT info_hash, substr(info_hash_v2, 1, 20) FROM torrents
    WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) != info_hash
      AND flags & 16544 = 0;
CREATE TRIGGER paired_tombstoned AFTER INSERT ON tombstones BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT key, unixepoch() FROM unverified_items
        WHERE network = 0 AND key IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                      UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash)
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM unverified_items
        WHERE network = 0 AND key IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                      UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash);
    INSERT INTO snapshot_deletions (hash, at)
        SELECT hash, unixepoch() FROM import_candidates
        WHERE hash IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                       UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash)
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                              UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash))
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM import_candidates
        WHERE hash IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                       UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash)
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                              UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash));
END;
CREATE TRIGGER paired_quarantined AFTER INSERT ON quarantine BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT key, unixepoch() FROM unverified_items
        WHERE network = 0 AND key IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                      UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash)
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM unverified_items
        WHERE network = 0 AND key IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                      UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash);
    INSERT INTO snapshot_deletions (hash, at)
        SELECT hash, unixepoch() FROM import_candidates
        WHERE hash IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                       UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash)
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                              UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash))
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM import_candidates
        WHERE hash IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                       UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash)
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                              UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash));
END;
CREATE TRIGGER paired_floored AFTER INSERT ON cs_hashes BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT key, unixepoch() FROM unverified_items
        WHERE network = 0 AND key IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                      UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash)
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM unverified_items
        WHERE network = 0 AND key IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                      UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash);
    INSERT INTO snapshot_deletions (hash, at)
        SELECT hash, unixepoch() FROM import_candidates
        WHERE hash IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                       UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash)
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                              UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash))
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM import_candidates
        WHERE hash IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                       UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash)
           OR (hash_v2 IS NOT NULL
               AND substr(hash_v2, 1, 20) IN (SELECT v2 FROM swarm_pairs WHERE v1 = new.hash
                                              UNION SELECT v1 FROM swarm_pairs WHERE v2 = new.hash));
END;
CREATE TABLE floor_lists_delta (
    gen  INTEGER PRIMARY KEY,
    data BLOB NOT NULL
) STRICT;
";

/// X-filter03-fix-b (`docs/decisions/2026-11-29-X-filter03-fix-b.md`):
/// the stored torrents under a dropping list's new hashes, or written by an
/// engine older than the store's lists, waiting to be judged by today's
/// filter ([`crate::flags::LIST_PENDING`]). Ids only, no names. A row goes
/// with its torrent. A torrent that has the bit already (a rollback's copy
/// from before this table, put aside as it was restored) gets its row.
/// `filter.lists.through` ([`crate::list_pending::LISTS_THROUGH_KEY`])
/// starts at the highest id stored, which this build's writes move on.
/// A torrent with a filter mark already keeps it
/// ([`crate::flags::MARKS_KEPT`]): which rule gave it isn't recorded, so
/// the re-judge only adds to it.
/// Additive only: an older build refuses the newer store (its schema
/// version is too new) rather than ignore the table.
const V18: &str = "
CREATE TABLE list_pending (
    id INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE
) STRICT;
INSERT INTO list_pending (id) SELECT id FROM torrents WHERE flags & 32768 != 0;
INSERT INTO settings (key, value)
    SELECT 'filter.lists.through', coalesce(max(id), 0) FROM torrents WHERE true
    ON CONFLICT (key) DO UPDATE SET value = max(value, excluded.value);
UPDATE torrents SET flags = flags | 65536 WHERE flags & 14336 != 0;
";

/// WK-12 (`docs/decisions/2026-11-28-WK-12.md`, architecture §19.4, plan
/// Q10): which remote worker prepared a torrent, so purge-by-worker and
/// quarantine can find its rows. Additive only, and holds no names.
///
/// - A row only for a torrent whose info-derived columns a **remote**
///   worker's record wrote (a new row, or the partial import it
///   upgraded), in the commit's own transaction. No row means the
///   built-in worker, an import or a row from before V17, so a
///   single-machine install writes nothing; the CHECK refuses 0.
/// - `worker` is the authenticated session's id (`WorkerId`, a `u32`
///   the coordinator never reuses), never a value a worker sends.
/// - Rows go with their torrent (`ON DELETE CASCADE`): every deletion
///   path, the snapshot purge's included, needs nothing new.
/// - The index serves the purge's steps and the per-worker counts; its
///   entries end in the rowid, so a worker's rows read in id order.
/// - No backfill: nothing before V17 recorded the worker.
const V17: &str = "
CREATE TABLE torrent_worker (
    torrent_id INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    worker     INTEGER NOT NULL CHECK (worker BETWEEN 1 AND 4294967295)
) STRICT;
CREATE INDEX torrent_worker_worker ON torrent_worker (worker);
";

/// X-unverified-cap-index (`docs/decisions/2026-11-23-X-unverified-cap-index.md`):
/// the usenet cap's eviction and count without scanning the tier. Additive
/// only.
///
/// - `unverified_items_network` serves the cap's eviction and the tier
///   purge: a network's lowest ids are read in order, with no sort.
/// - `unverified_counts` keeps each network's item count, so the cap
///   reads one row instead of counting the tier. The triggers keep it in
///   the same transaction as every insert, delete (the content-safety
///   triggers' and the snapshot purge's included) and network change, so
///   it's exact and crash-safe. Nothing writes `unverified_items` with
///   `REPLACE`, whose deletes would bypass the delete trigger. No CHECK
///   on `n`: a bookkeeping check must never fail a content-safety delete.
/// - The backfill counts the rows already stored, through the new index.
const V16: &str = "
CREATE INDEX unverified_items_network ON unverified_items (network, id);
CREATE TABLE unverified_counts (
    network INTEGER PRIMARY KEY CHECK (network BETWEEN 0 AND 15),
    n       INTEGER NOT NULL
) STRICT;
INSERT INTO unverified_counts (network, n)
    SELECT network, count(*) FROM unverified_items GROUP BY network;
CREATE TRIGGER unverified_counted AFTER INSERT ON unverified_items BEGIN
    INSERT INTO unverified_counts (network, n) VALUES (new.network, 1)
        ON CONFLICT (network) DO UPDATE SET n = n + 1;
END;
CREATE TRIGGER unverified_uncounted AFTER DELETE ON unverified_items BEGIN
    UPDATE unverified_counts SET n = n - 1 WHERE network = old.network;
END;
CREATE TRIGGER unverified_recounted AFTER UPDATE OF network ON unverified_items
    WHEN old.network != new.network BEGIN
    UPDATE unverified_counts SET n = n - 1 WHERE network = old.network;
    INSERT INTO unverified_counts (network, n) VALUES (new.network, 1)
        ON CONFLICT (network) DO UPDATE SET n = n + 1;
END;
";

/// ENR-terms (`docs/decisions/2026-11-16-ENR-terms.md`): when each
/// source's claims on a torrent were last written (Unix seconds), so a
/// lookup plugin's claims can be refreshed and dropped within its terms'
/// retention. Rows written before this get 0: no identify plugin has run
/// on any store yet, and every other source's claims are never dropped by
/// age. The index serves the identify runtime's sweep, which deletes one
/// source's oldest rows a bounded batch at a time. Additive only.
const V15: &str = "
ALTER TABLE torrent_claims ADD COLUMN stored_at INTEGER NOT NULL DEFAULT 0;
CREATE INDEX torrent_claims_stored ON torrent_claims (source_id, stored_at);
";

/// Sources (SRC-1, `docs/decisions/2026-11-02-SRC-1.md`, architecture
/// §18.5): keys sources found that have claims but no metadata yet, the
/// claims of stored torrents, and each source plugin's own state.
/// Additive only.
///
/// - `unverified_items` ids come from `id_seq` and are kept when the item
///   becomes a torrent (`unverified::promote`). `network` 0 is clearnet
///   BitTorrent, whose key is a 20-byte swarm hash. `source_id` is the
///   source whose claims `claims` holds (or, once those are purged, one
///   that found it); `sources` is every source that found it.
/// - `claims` and `torrent_claims.data` are `claims::encode` blobs; the
///   length cap is `claims::MAX_STORED`.
/// - A hash entering `tombstones`, `quarantine` or `cs_hashes` deletes its
///   unverified item, journalling the hash so snapshots lose it too, and
///   the claims of a torrent under that hash. There's no trigger on
///   `torrents` inserts: the writer promotes (SRC-2), keeping the
///   crawler's insert free of extra probes.
/// - `source_state` is the plugin key-value store (`PluginState`).
const V14: &str = "
CREATE TABLE unverified_items (
    id        INTEGER PRIMARY KEY,
    network   INTEGER NOT NULL CHECK (network BETWEEN 0 AND 15),
    key       BLOB NOT NULL CHECK (length(key) BETWEEN 1 AND 64
        AND (network != 0 OR length(key) = 20)),
    source_id INTEGER NOT NULL REFERENCES sources (id),
    sources   INTEGER NOT NULL CHECK ((sources >> source_id) & 1 = 1),
    -- 1: found only through private sources; 2: its claims came
    -- through one.
    flags     INTEGER NOT NULL CHECK (flags BETWEEN 0 AND 3),
    claims    BLOB CHECK (claims IS NULL OR length(claims) BETWEEN 7 AND 1184722),
    first_at  INTEGER NOT NULL,
    last_at   INTEGER NOT NULL,
    UNIQUE (network, key)
) STRICT;

-- A rowid table: claims run to a megabyte, too big for WITHOUT ROWID.
CREATE TABLE torrent_claims (
    torrent_id INTEGER NOT NULL REFERENCES torrents (id) ON DELETE CASCADE,
    source_id  INTEGER NOT NULL REFERENCES sources (id),
    -- 1: the claims came through a private source (never exported).
    flags      INTEGER NOT NULL CHECK (flags BETWEEN 0 AND 1),
    data       BLOB NOT NULL CHECK (length(data) BETWEEN 7 AND 1184722),
    PRIMARY KEY (torrent_id, source_id)
) STRICT;
CREATE INDEX torrent_claims_source ON torrent_claims (source_id, torrent_id);

CREATE TABLE source_state (
    source_id INTEGER NOT NULL REFERENCES sources (id),
    key       TEXT NOT NULL CHECK (length(CAST(key AS BLOB)) BETWEEN 1 AND 128),
    value     BLOB NOT NULL CHECK (length(value) <= 65536),
    PRIMARY KEY (source_id, key)
) STRICT;

CREATE TRIGGER unverified_tombstoned AFTER INSERT ON tombstones BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT key, unixepoch() FROM unverified_items WHERE network = 0 AND key = new.hash
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM unverified_items WHERE network = 0 AND key = new.hash;
    DELETE FROM torrent_claims WHERE torrent_id IN (
        SELECT id FROM torrents WHERE info_hash = new.hash
        UNION ALL
        SELECT id FROM torrents
        WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = new.hash);
END;
CREATE TRIGGER unverified_quarantined AFTER INSERT ON quarantine BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT key, unixepoch() FROM unverified_items WHERE network = 0 AND key = new.hash
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM unverified_items WHERE network = 0 AND key = new.hash;
    DELETE FROM torrent_claims WHERE torrent_id IN (
        SELECT id FROM torrents WHERE info_hash = new.hash
        UNION ALL
        SELECT id FROM torrents
        WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = new.hash);
END;
CREATE TRIGGER unverified_floored AFTER INSERT ON cs_hashes BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT key, unixepoch() FROM unverified_items WHERE network = 0 AND key = new.hash
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM unverified_items WHERE network = 0 AND key = new.hash;
    DELETE FROM torrent_claims WHERE torrent_id IN (
        SELECT id FROM torrents WHERE info_hash = new.hash
        UNION ALL
        SELECT id FROM torrents
        WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = new.hash);
END;
";

/// Imports (IMP-1, `docs/decisions/2026-10-30-IMP-1.md`): durable jobs
/// bound to a source identity, their cursors, which torrents each job
/// touched, valid hashes too incomplete to be torrents, and the quality
/// of imported rows. Additive only.
///
/// - `import_quality` holds what an import or a verified upgrade decided.
///   Without a row, the state is read from `flags` and `info_size`
///   (`import::Quality`): existing imports read as unknown with no
///   migration pass, and nothing is scheduled for them.
/// - Candidates never hold an empty name or a zero size. One whose hash is
///   tombstoned, quarantined or added to the floor's hash list is deleted,
///   and its hash journalled so snapshots lose it too; one whose hash
///   becomes a torrent is deleted.
const V13: &str = "
CREATE TABLE import_sources (
    id         INTEGER PRIMARY KEY,
    adapter    TEXT NOT NULL
        CHECK (length(adapter) BETWEEN 1 AND 32 AND adapter NOT GLOB '*[^a-z0-9_]*'),
    dataset    BLOB NOT NULL CHECK (length(dataset) BETWEEN 1 AND 64),
    schema_sig BLOB NOT NULL CHECK (length(schema_sig) BETWEEN 1 AND 64),
    UNIQUE (adapter, dataset, schema_sig)
) STRICT;

CREATE TABLE import_jobs (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    source        INTEGER NOT NULL REFERENCES import_sources (id),
    adapter_ver   INTEGER NOT NULL,
    contract_ver  INTEGER NOT NULL,
    -- inspecting, ready, reading, committing, indexing, complete,
    -- complete with issues.
    phase         INTEGER NOT NULL CHECK (phase BETWEEN 0 AND 6),
    -- none, paused, blocked, cancelled, failed.
    control       INTEGER NOT NULL CHECK (control BETWEEN 0 AND 4),
    reason        INTEGER CHECK (reason IS NULL OR reason BETWEEN 0 AND 5),
    options       BLOB NOT NULL CHECK (length(options) <= 4096),
    -- A sealed secret's name, never the secret.
    credential    TEXT CHECK (credential IS NULL OR (length(credential) BETWEEN 1 AND 64
        AND credential NOT GLOB '*[^a-z0-9_-]*')),
    read          INTEGER NOT NULL DEFAULT 0,
    new           INTEGER NOT NULL DEFAULT 0,
    merged        INTEGER NOT NULL DEFAULT 0,
    candidates    INTEGER NOT NULL DEFAULT 0,
    filtered      INTEGER NOT NULL DEFAULT 0,
    quarantined   INTEGER NOT NULL DEFAULT 0,
    invalid       INTEGER NOT NULL DEFAULT 0,
    files_dropped INTEGER NOT NULL DEFAULT 0,
    partial       INTEGER NOT NULL DEFAULT 0,
    source_bytes  INTEGER NOT NULL DEFAULT 0,
    max_new_id    INTEGER NOT NULL DEFAULT 0,
    revision      INTEGER NOT NULL DEFAULT 1,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    finished_at   INTEGER
) STRICT;
-- At most one unfinished job per source identity.
CREATE UNIQUE INDEX import_jobs_open ON import_jobs (source) WHERE control < 3 AND phase < 5;

CREATE TABLE import_cursors (
    job      INTEGER PRIMARY KEY REFERENCES import_jobs (id) ON DELETE CASCADE,
    seq      INTEGER NOT NULL CHECK (seq >= 0),
    position BLOB NOT NULL CHECK (length(position) <= 512),
    at       INTEGER NOT NULL
) STRICT;

CREATE TABLE import_membership (
    torrent_id INTEGER NOT NULL REFERENCES torrents (id) ON DELETE CASCADE,
    job        INTEGER NOT NULL REFERENCES import_jobs (id) ON DELETE CASCADE,
    created    INTEGER NOT NULL CHECK (created IN (0, 1)),
    PRIMARY KEY (torrent_id, job)
) STRICT, WITHOUT ROWID;
CREATE INDEX import_membership_job ON import_membership (job);

-- A rowid table: names run to 4 KiB, too big for WITHOUT ROWID. One row
-- per torrent identity, as in `torrents`: the primary hash, and the
-- truncated v2 hash unique too.
CREATE TABLE import_candidates (
    id        INTEGER PRIMARY KEY,
    hash      BLOB NOT NULL UNIQUE CHECK (length(hash) = 20),
    hash_v2   BLOB CHECK (hash_v2 IS NULL OR length(hash_v2) = 32),
    job       INTEGER NOT NULL REFERENCES import_jobs (id) ON DELETE CASCADE,
    name      BLOB CHECK (name IS NULL OR length(name) BETWEEN 1 AND 4096),
    size      INTEGER CHECK (size IS NULL OR size > 0),
    missing   INTEGER NOT NULL CHECK (missing > 0),
    privacy   INTEGER NOT NULL CHECK (privacy BETWEEN 0 AND 2),
    source_at INTEGER,
    at        INTEGER NOT NULL
) STRICT;
CREATE INDEX import_candidates_job ON import_candidates (job);
CREATE UNIQUE INDEX import_candidates_v2 ON import_candidates (substr(hash_v2, 1, 20))
    WHERE hash_v2 IS NOT NULL;

CREATE TABLE import_quality (
    torrent_id   INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    -- unknown, partial, reported complete.
    completeness INTEGER NOT NULL CHECK (completeness BETWEEN 0 AND 2),
    -- unknown, unverified, verified, conflicting.
    verification INTEGER NOT NULL CHECK (verification BETWEEN 0 AND 3),
    -- unknown, public, private.
    privacy      INTEGER NOT NULL CHECK (privacy BETWEEN 0 AND 2),
    repair       INTEGER NOT NULL CHECK (repair >= 0),
    source_at    INTEGER,
    -- NULL when the row was written by something other than an import.
    imported_at  INTEGER
) STRICT;

CREATE TRIGGER import_candidate_tombstoned AFTER INSERT ON tombstones BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT hash, unixepoch() FROM import_candidates WHERE hash = new.hash
        UNION ALL
        SELECT hash, unixepoch() FROM import_candidates
        WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = new.hash
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM import_candidates WHERE hash = new.hash;
    DELETE FROM import_candidates
        WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = new.hash;
END;
CREATE TRIGGER import_candidate_quarantined AFTER INSERT ON quarantine BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT hash, unixepoch() FROM import_candidates WHERE hash = new.hash
        UNION ALL
        SELECT hash, unixepoch() FROM import_candidates
        WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = new.hash
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM import_candidates WHERE hash = new.hash;
    DELETE FROM import_candidates
        WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = new.hash;
END;
CREATE TRIGGER import_candidate_floored AFTER INSERT ON cs_hashes BEGIN
    INSERT INTO snapshot_deletions (hash, at)
        SELECT hash, unixepoch() FROM import_candidates WHERE hash = new.hash
        UNION ALL
        SELECT hash, unixepoch() FROM import_candidates
        WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = new.hash
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    DELETE FROM import_candidates WHERE hash = new.hash;
    DELETE FROM import_candidates
        WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = new.hash;
END;
CREATE TRIGGER import_candidate_stored AFTER INSERT ON torrents BEGIN
    DELETE FROM import_candidates WHERE hash = new.info_hash;
    DELETE FROM import_candidates
        WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = new.info_hash;
    DELETE FROM import_candidates
        WHERE new.info_hash_v2 IS NOT NULL AND hash = substr(new.info_hash_v2, 1, 20);
    DELETE FROM import_candidates
        WHERE new.info_hash_v2 IS NOT NULL AND hash_v2 IS NOT NULL
          AND substr(hash_v2, 1, 20) = substr(new.info_hash_v2, 1, 20);
END;
";

/// The snapshot purge's deletion journal (`snapshots`): the hash of every
/// torrent the store deletes, with when, so snapshots lose it even after
/// the fetch hold that also recorded it expires or is released. Hashes,
/// not ids: a snapshot from another rollback history numbers torrents
/// differently. A hybrid's truncated v2 hash goes in as well, as
/// `find_any` matches either.
///
/// `at` bounds the journal: a row is matched only in snapshots taken up
/// to a day after it, and dropped once every such snapshot has expired
/// (`RETAIN_SECS` plus that day). Deleting a hash again moves its time
/// forward. The backfill keeps the holds that may stand for a deletion
/// this version didn't see, at their own time, unless the torrent is live
/// again: a snapshot copy of a live torrent isn't purged.
const V12: &str = "
CREATE TABLE snapshot_deletions (
    hash BLOB PRIMARY KEY CHECK (length(hash) = 20),
    at   INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
INSERT INTO snapshot_deletions (hash, at)
    SELECT hash, max(at) FROM (
        SELECT hash, at FROM quarantine UNION ALL SELECT hash, at FROM tombstones
    )
    WHERE hash NOT IN (SELECT info_hash FROM torrents)
      AND hash NOT IN (
          SELECT substr(info_hash_v2, 1, 20) FROM torrents WHERE info_hash_v2 IS NOT NULL
      )
    GROUP BY hash;
CREATE TRIGGER snapshot_torrent_deleted AFTER DELETE ON torrents BEGIN
    INSERT INTO snapshot_deletions (hash, at) VALUES (old.info_hash, unixepoch())
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    INSERT INTO snapshot_deletions (hash, at)
        SELECT substr(old.info_hash_v2, 1, 20), unixepoch() WHERE old.info_hash_v2 IS NOT NULL
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
END;
";

/// The journal table and trigger as V12's pre-release builds (from
/// `a7c6d5c8` up to the build that added `at`) created them: the one shape
/// [`V12_REPAIR`] repairs, and the only one the schema check accepts in
/// place of V12's.
pub(crate) const V12_PRE_RELEASE: &str = "
CREATE TABLE snapshot_deletions (
    hash BLOB PRIMARY KEY CHECK (length(hash) = 20)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER snapshot_torrent_deleted AFTER DELETE ON torrents BEGIN
    INSERT OR IGNORE INTO snapshot_deletions (hash) VALUES (old.info_hash);
    INSERT OR IGNORE INTO snapshot_deletions (hash)
        SELECT substr(old.info_hash_v2, 1, 20) WHERE old.info_hash_v2 IS NOT NULL;
END;
";

/// V12's pre-release shape repair. Builds from `a7c6d5c8` up to the build
/// that added `at` created `snapshot_deletions (hash)` with no time and a
/// trigger that wrote none, and recorded V12 as applied, so V12 doesn't
/// run again there. This brings such a store to V12's final shape, once:
/// rows are dated now (the safe direction: they keep scrubbing snapshots
/// for the journal's full 91 days rather than being dropped as old), a
/// hash that's live again is dropped as V12's backfill skips it, and the
/// trigger is replaced.
pub(crate) const V12_REPAIR: &str = "
ALTER TABLE snapshot_deletions ADD COLUMN at INTEGER NOT NULL DEFAULT 0;
UPDATE snapshot_deletions SET at = unixepoch() WHERE at = 0;
DELETE FROM snapshot_deletions
    WHERE hash IN (SELECT info_hash FROM torrents)
       OR hash IN (
           SELECT substr(info_hash_v2, 1, 20) FROM torrents WHERE info_hash_v2 IS NOT NULL
       );
DROP TRIGGER snapshot_torrent_deleted;
CREATE TRIGGER snapshot_torrent_deleted AFTER DELETE ON torrents BEGIN
    INSERT INTO snapshot_deletions (hash, at) VALUES (old.info_hash, unixepoch())
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
    INSERT INTO snapshot_deletions (hash, at)
        SELECT substr(old.info_hash_v2, 1, 20), unixepoch() WHERE old.info_hash_v2 IS NOT NULL
        ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at);
END;
";

/// M0: the canonical torrent tables plus settings and zstd dictionaries.
///
/// Ids are `AUTOINCREMENT` so a deleted id is never reused: hot-column
/// slots, index documents and the percolator watermark all key on it.
/// Child tables use `torrent_id INTEGER PRIMARY KEY`, i.e. they are keyed by
/// rowid with no separate index.
const V1: &str = "
CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value ANY NOT NULL
) STRICT;

CREATE TABLE zstd_dicts (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    kind       TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    samples    INTEGER NOT NULL,
    data       BLOB NOT NULL
) STRICT;

CREATE TABLE torrents (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    -- v1 hash, or the truncated v2 hash for pure v2 torrents.
    info_hash     BLOB NOT NULL UNIQUE CHECK (length(info_hash) = 20),
    info_hash_v2  BLOB CHECK (info_hash_v2 IS NULL OR length(info_hash_v2) = 32),
    -- Decoded name; the raw bytes and their encoding are kept only when
    -- they aren't plain UTF-8, so decoding can be redone.
    name          TEXT NOT NULL,
    name_raw      BLOB,
    name_enc      INTEGER,
    size          INTEGER NOT NULL,
    piece_len     INTEGER NOT NULL,
    piece_count   INTEGER NOT NULL,
    file_count    INTEGER NOT NULL,
    info_size     INTEGER NOT NULL,
    flags         INTEGER NOT NULL,
    discovered_at INTEGER NOT NULL,
    metadata_at   INTEGER NOT NULL,
    last_seen_at  INTEGER NOT NULL,
    -- Derived in M3; recomputable at any time.
    content_type  INTEGER,
    junk_score    INTEGER,
    group_key     INTEGER,
    comp          BLOB
) STRICT;

-- Hybrid and v2 torrents are also announced under the truncated v2 hash.
CREATE UNIQUE INDEX torrents_v2 ON torrents (substr(info_hash_v2, 1, 20))
    WHERE info_hash_v2 IS NOT NULL;

CREATE TABLE torrent_files (
    torrent_id INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    codec      INTEGER NOT NULL,
    dict_id    INTEGER REFERENCES zstd_dicts (id),
    data       BLOB NOT NULL
) STRICT;

CREATE TABLE torrent_extra (
    torrent_id INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    data       BLOB NOT NULL
) STRICT;

CREATE TABLE torrent_raw (
    torrent_id INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    data       BLOB NOT NULL
) STRICT;

CREATE TABLE torrent_parsed (
    torrent_id INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    parser_ver INTEGER NOT NULL,
    data       BLOB NOT NULL
) STRICT;
";

/// M1: provenance, the shared id sequence, Insights counters and the
/// persisted fetch queue (architecture §5, §7, §18.5).
///
/// - `id_seq` is the one id space for every item table. Rows insert
///   explicit ids from it inside the writer's transaction, so an item keeps
///   its id across tables (unverified → torrents, overlay networks).
///   `torrents.id` stays `AUTOINCREMENT` as a second guard against reuse.
/// - `torrents.sources` is a bitset over `sources.id` (0..=63);
///   `first_source` is the source that found it first. Pre-M1 rows have
///   neither.
/// - The rollup and cohort tables hold additive counters keyed by hour.
///   Cohorts also carry the source, so the funnel can be split by it.
/// - `fetch_queue` holds keys still waiting for metadata across restarts.
///   No peers are stored with them: peer addresses are transient (§18.7)
///   and stale by the time we restart anyway.
const V2: &str = "
CREATE TABLE id_seq (
    one  INTEGER PRIMARY KEY CHECK (one = 1),
    next INTEGER NOT NULL CHECK (next > 0)
) STRICT;

INSERT INTO id_seq (one, next) SELECT 1, max(
    coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'torrents'), 0),
    coalesce((SELECT max(id) FROM torrents), 0)
) + 1;

CREATE TABLE sources (
    id       INTEGER PRIMARY KEY CHECK (id BETWEEN 0 AND 63),
    plugin   TEXT NOT NULL UNIQUE,
    version  TEXT NOT NULL,
    state    INTEGER NOT NULL,
    added_at INTEGER NOT NULL
) STRICT;

ALTER TABLE torrents ADD COLUMN sources INTEGER NOT NULL DEFAULT 0;
ALTER TABLE torrents ADD COLUMN first_source INTEGER
    CHECK (first_source IS NULL OR first_source BETWEEN 0 AND 63);

CREATE TABLE rollup_hour (
    hour   INTEGER NOT NULL,
    metric INTEGER NOT NULL,
    dim    INTEGER NOT NULL,
    key    INTEGER NOT NULL,
    value  INTEGER NOT NULL,
    PRIMARY KEY (hour, metric, dim, key)
) STRICT, WITHOUT ROWID;

CREATE TABLE cohort_hour (
    cohort INTEGER NOT NULL,
    source INTEGER NOT NULL,
    stage  INTEGER NOT NULL,
    reason INTEGER NOT NULL,
    count  INTEGER NOT NULL,
    PRIMARY KEY (cohort, source, stage, reason)
) STRICT, WITHOUT ROWID;

CREATE TABLE events (
    id     INTEGER PRIMARY KEY,
    at     INTEGER NOT NULL,
    kind   INTEGER NOT NULL,
    detail TEXT NOT NULL
) STRICT;
CREATE INDEX events_at ON events (at);

CREATE TABLE fetch_queue (
    info_hash BLOB PRIMARY KEY CHECK (length(info_hash) = 20),
    source    INTEGER NOT NULL CHECK (source BETWEEN 0 AND 63),
    cohort    INTEGER NOT NULL,
    strategy  INTEGER NOT NULL,
    priority  INTEGER NOT NULL,
    attempts  INTEGER NOT NULL,
    flags     INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
";

/// M2: torrents changed after they were stored (a partial import upgraded
/// by a fetched info dict, a new source, enrichment), for the search
/// indexer to re-index. The indexer follows `seq` with its own watermark.
/// Entries at or below every reader's committed watermark are pruned
/// (X-reindex-log-prune, `reindex_prune`); `seq` is `AUTOINCREMENT`, so it
/// never goes back.
const V3: &str = "
CREATE TABLE reindex_log (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    torrent_id INTEGER NOT NULL
) STRICT;
";

/// M4 add-on: content filtering (§20.7). Only what filtering needs to work
/// is kept: no table records who changed a filter, when, or why (§20.11).
const V4: &str = "
-- CS-1 entries (§20.5.2), every hash form. origin: 0 confirmed,
-- 1 reported, 2 imported.
CREATE TABLE cs_hashes (
    hash     BLOB PRIMARY KEY CHECK (length(hash) = 20),
    origin   INTEGER NOT NULL,
    added_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- CS-8 payload signatures.
CREATE TABLE cs_sigs (
    sig      INTEGER PRIMARY KEY,
    added_at INTEGER NOT NULL
) STRICT;

-- Core rules you switched off. Every rule is on unless listed here; the
-- floor is never listed (§20.5.3).
CREATE TABLE core_membership (
    rule    TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Dropped torrents, so they aren't fetched again (§20.3).
CREATE TABLE tombstones (
    hash BLOB PRIMARY KEY CHECK (length(hash) = 20),
    rule TEXT NOT NULL,
    at   INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Held torrents: hash, rule and a sealed name only (§20.3).
CREATE TABLE quarantine (
    hash       BLOB PRIMARY KEY CHECK (length(hash) = 20),
    rule       TEXT NOT NULL,
    sealed     BLOB,
    at         INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX quarantine_expiry ON quarantine (expires_at);

-- Filter decisions for the review queue and the 30-day replay: no names
-- (§20.11).
CREATE TABLE filter_hits (
    id       INTEGER PRIMARY KEY,
    hash     BLOB NOT NULL,
    rule     TEXT NOT NULL,
    action   INTEGER NOT NULL,
    at       INTEGER NOT NULL,
    evidence BLOB NOT NULL
) STRICT;
CREATE INDEX filter_hits_at ON filter_hits (at);
";

/// M4: swarm health (architecture §7, §16 M4).
///
/// - `trackers` is the scrape list. Ids are `AUTOINCREMENT` within u16 and
///   never reused, because `swarm_trackers` packs them: a reused id would
///   credit old counts to a new tracker.
/// - `swarm` has one row per scraped torrent; a torrent with no row has
///   never been scraped. `dht_*` are NULL without a DHT estimate.
///   `next_scrape_at` is indexed for the scheduler's "due" lane.
/// - `swarm_trackers` holds per-tracker counts, only for trackers that
///   report the hash (s+l+c > 0).
/// - `swarm_history` is a fixed-size ring (`history` module), kept only
///   for swarms that were ever non-zero or that a user looked at.
const V5: &str = "
CREATE TABLE trackers (
    id       INTEGER PRIMARY KEY AUTOINCREMENT CHECK (id BETWEEN 1 AND 65535),
    url      TEXT NOT NULL UNIQUE,
    added_at INTEGER NOT NULL,
    enabled  INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    state    INTEGER NOT NULL DEFAULT 0,
    state_at INTEGER,
    message  TEXT
) STRICT;

CREATE TABLE swarm (
    torrent_id         INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    seeders            INTEGER NOT NULL,
    leechers           INTEGER NOT NULL,
    completed          INTEGER NOT NULL,
    trackers_reporting INTEGER NOT NULL,
    trackers_checked   INTEGER NOT NULL,
    dht_seeds          INTEGER,
    dht_peers          INTEGER,
    last_scrape_at     INTEGER NOT NULL,
    next_scrape_at     INTEGER NOT NULL,
    flags              INTEGER NOT NULL
) STRICT;
CREATE INDEX swarm_due ON swarm (next_scrape_at);

CREATE TABLE swarm_trackers (
    torrent_id INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    data       BLOB NOT NULL
) STRICT;

CREATE TABLE swarm_history (
    torrent_id INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    data       BLOB NOT NULL
) STRICT;
";

/// Blocklist subscriptions (§20.13): what to fetch, how it went, and the
/// parsed list (hashes, 20 bytes each, or encoded IP ranges). A version
/// held back by the sanity gates waits as `pending = 1`.
const V6: &str = "
CREATE TABLE subscriptions (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    url           TEXT NOT NULL UNIQUE,
    name          TEXT NOT NULL,
    -- 0 content (hashes), 1 IP ranges.
    kind          INTEGER NOT NULL,
    -- NULL: detected on each fetch.
    format        TEXT,
    -- The filter action code, for content lists.
    action        INTEGER NOT NULL,
    -- A child-abuse hash list you marked as CS-1b.
    floor         INTEGER NOT NULL DEFAULT 0,
    enabled       INTEGER NOT NULL DEFAULT 1,
    interval_secs INTEGER NOT NULL,
    etag          TEXT,
    last_modified TEXT,
    checked_at    INTEGER,
    updated_at    INTEGER,
    entries       INTEGER NOT NULL DEFAULT 0,
    status        TEXT NOT NULL DEFAULT 'new',
    error         TEXT
) STRICT;

CREATE TABLE subscription_data (
    sub_id  INTEGER NOT NULL REFERENCES subscriptions (id) ON DELETE CASCADE,
    pending INTEGER NOT NULL,
    entries INTEGER NOT NULL,
    data    BLOB NOT NULL,
    PRIMARY KEY (sub_id, pending)
) STRICT, WITHOUT ROWID;
";

/// Your rules, pack switches, the CSX-5 override list, exceptions and
/// *Always allow* (§20.7). Each row holds only what filtering needs: no
/// author, reason or history (§20.11). `rule_set_prev` keeps the one
/// previous rule set for Undo.
const V7: &str = "
CREATE TABLE filter_rules (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    position     INTEGER NOT NULL,
    query        TEXT NOT NULL,
    action       INTEGER NOT NULL,
    enabled      INTEGER NOT NULL DEFAULT 1,
    shadow_until INTEGER,
    unless_query TEXT
) STRICT;

-- Packs (by name) and pack rules (by id) whose switch was set.
CREATE TABLE pack_switches (
    id      TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- kind: 0 exact torrents (20-byte hashes), 1 keyword, 2 query.
-- strength: 0 override, 1 neutralize.
CREATE TABLE override_list (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    kind         INTEGER NOT NULL,
    value        BLOB NOT NULL,
    strength     INTEGER NOT NULL,
    scope        TEXT,
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER,
    shadow_until INTEGER,
    hits         INTEGER NOT NULL DEFAULT 0
) STRICT;

-- kind: 0 exact torrents, 2 query, 3 payload signature (8 bytes).
CREATE TABLE filter_exceptions (
    id    INTEGER PRIMARY KEY AUTOINCREMENT,
    rule  TEXT NOT NULL,
    kind  INTEGER NOT NULL,
    value BLOB NOT NULL
) STRICT;

CREATE TABLE filter_allow (
    id    INTEGER PRIMARY KEY AUTOINCREMENT,
    query TEXT NOT NULL
) STRICT;

-- Must-match (1) and must-not-match (0) examples as hashed tokens.
CREATE TABLE filter_fixtures (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    rule       TEXT NOT NULL,
    must_match INTEGER NOT NULL,
    tokens     BLOB NOT NULL
) STRICT;

CREATE TABLE rule_set_prev (
    id   INTEGER PRIMARY KEY CHECK (id = 1),
    data BLOB NOT NULL
) STRICT;
";

/// M4 add-on: your corrections to classification (§20.7, §20.9): Is
/// adult / Not adult and Not junk, re-applied whenever the torrent is
/// classified again.
const V8: &str = "
CREATE TABLE class_corrections (
    torrent_id INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    -- 1 Is adult, 0 Not adult, NULL no correction.
    adult      INTEGER CHECK (adult IN (0, 1)),
    not_junk   INTEGER NOT NULL CHECK (not_junk IN (0, 1))
) STRICT;
";

/// M4 add-on: classification rules (§20.9): corrections that apply to
/// every torrent a query matches, the way a per-torrent correction applies
/// to one.
const V9: &str = "
CREATE TABLE class_rules (
    id    INTEGER PRIMARY KEY AUTOINCREMENT,
    query TEXT NOT NULL,
    -- 1 Is adult, 0 Not adult.
    adult INTEGER NOT NULL CHECK (adult IN (0, 1))
) STRICT;
";

/// M5: your data (saved searches and their alerts, per-torrent marks,
/// collections), API keys and feed tokens, and reporting (searchable time
/// per hour, the opt-in query log, resolution time). Architecture §7,
/// §10.8, §10.9.5, §12, §12.1; decisions in `docs/decisions/2026-10-22-B8.md`.
///
/// - Ids that anything outside the row refers to (an alert in an SSE
///   cursor or RSS guid, a key in a log reference, a collection in a URL)
///   are `AUTOINCREMENT`, so a deleted id never comes back meaning
///   something else. `query_log` rows are referred to by nothing.
/// - Every child of `torrents` cascades and is indexed on `torrent_id`,
///   so deleting a torrent (retention, a filter relabel) takes its alerts,
///   marks and collection entries with it without scanning.
/// - `api_keys` holds only a SHA-256 of each secret, never the secret.
/// - `query_log` has no column for an address, key or token.
const V10: &str = "
CREATE TABLE saved_searches (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    -- The text as typed, and the parsed AST (serde JSON, the API's and
    -- the percolator's form).
    query      TEXT NOT NULL CHECK (length(CAST(query AS BLOB)) <= 2048),
    ast        TEXT NOT NULL CHECK (json_valid(ast) AND length(ast) <= 65536),
    sort       TEXT CHECK (sort IS NULL OR length(sort) BETWEEN 1 AND 32),
    -- Notify in the app; serve an RSS feed; other channels (webhook, ntfy,
    -- Discord, email: bits defined by the notifier, append only). Pausing
    -- keeps them, so resuming restores them.
    alert      INTEGER NOT NULL CHECK (alert IN (0, 1)),
    rss        INTEGER NOT NULL CHECK (rss IN (0, 1)),
    channels   INTEGER NOT NULL DEFAULT 0 CHECK (channels BETWEEN 0 AND 4294967295),
    paused     INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0, 1)),
    -- The highest torrent id evaluated against this search.
    watermark  INTEGER NOT NULL CHECK (watermark >= 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE alerts (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    saved_search_id INTEGER NOT NULL REFERENCES saved_searches (id) ON DELETE CASCADE,
    torrent_id      INTEGER NOT NULL REFERENCES torrents (id) ON DELETE CASCADE,
    created_at      INTEGER NOT NULL,
    read_at         INTEGER,
    -- A torrent alerts once per search; also the per-search listing.
    UNIQUE (saved_search_id, torrent_id)
) STRICT;
CREATE INDEX alerts_torrent ON alerts (torrent_id);
-- Unread counts and the \"New since\" divider (§10.8).
CREATE INDEX alerts_unread ON alerts (saved_search_id) WHERE read_at IS NULL;

-- One row per torrent you marked; a row with no mark left is deleted.
-- labels: canonical encoding (`user_items` module), NULL for none.
CREATE TABLE user_items (
    torrent_id INTEGER PRIMARY KEY REFERENCES torrents (id) ON DELETE CASCADE,
    favourite  INTEGER NOT NULL CHECK (favourite IN (0, 1)),
    hidden     INTEGER NOT NULL CHECK (hidden IN (0, 1)),
    labels     TEXT CHECK (labels IS NULL OR length(labels) BETWEEN 1 AND 4096),
    note       TEXT CHECK (note IS NULL OR length(note) BETWEEN 1 AND 4000),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    CHECK (favourite = 1 OR hidden = 1 OR labels IS NOT NULL OR note IS NOT NULL)
) STRICT;

CREATE TABLE collections (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    note       TEXT CHECK (note IS NULL OR length(note) BETWEEN 1 AND 4000),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE collection_items (
    collection_id INTEGER NOT NULL REFERENCES collections (id) ON DELETE CASCADE,
    torrent_id    INTEGER NOT NULL REFERENCES torrents (id) ON DELETE CASCADE,
    position      INTEGER NOT NULL,
    added_at      INTEGER NOT NULL,
    PRIMARY KEY (collection_id, torrent_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX collection_items_order ON collection_items (collection_id, position);
CREATE INDEX collection_items_torrent ON collection_items (torrent_id);

-- kind: 0 API key, 1 feed token (read-only RSS; for one saved search, or
-- every feed when saved_search_id is NULL). scopes: bits defined by the
-- auth code, persisted, append only.
CREATE TABLE api_keys (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    kind            INTEGER NOT NULL CHECK (kind IN (0, 1)),
    name            TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    -- Public, shown to tell keys apart; the lookup key.
    prefix          TEXT NOT NULL UNIQUE CHECK (
        length(prefix) BETWEEN 8 AND 32 AND prefix NOT GLOB '*[^A-Za-z0-9_-]*'),
    hash            BLOB NOT NULL CHECK (length(hash) = 32),
    scopes          INTEGER NOT NULL CHECK (scopes BETWEEN 0 AND 4294967295),
    saved_search_id INTEGER REFERENCES saved_searches (id) ON DELETE CASCADE,
    created_at      INTEGER NOT NULL,
    last_used_at    INTEGER,
    expires_at      INTEGER,
    revoked_at      INTEGER,
    CHECK (kind = 1 OR saved_search_id IS NULL)
) STRICT;
CREATE INDEX api_keys_feed ON api_keys (saved_search_id) WHERE saved_search_id IS NOT NULL;

-- The highest torrent id searchable by the end of each hour (§7). Both
-- columns only grow. Hour 0 holds what was indexed before this table
-- existed, whose hour is unknown.
CREATE TABLE index_watermark_hour (
    hour    INTEGER PRIMARY KEY CHECK (hour >= 0),
    last_id INTEGER NOT NULL CHECK (last_id >= 0)
) STRICT;
CREATE INDEX index_watermark_last_id ON index_watermark_hour (last_id);
INSERT INTO index_watermark_hour (hour, last_id)
    SELECT 0, coalesce(max(id), 0) FROM torrents;

-- Opt-in (off by default), local, pruned to its retention (§10.9.5).
CREATE TABLE query_log (
    id         INTEGER PRIMARY KEY,
    at         INTEGER NOT NULL,
    query      TEXT NOT NULL CHECK (length(CAST(query AS BLOB)) <= 2048),
    results    INTEGER CHECK (results IS NULL OR results >= 0),
    latency_us INTEGER NOT NULL CHECK (latency_us >= 0)
) STRICT;
CREATE INDEX query_log_at ON query_log (at);

-- When enrichment first resolved a torrent's identity, for Discover's
-- \"Recently resolved\" (B13).
ALTER TABLE torrent_parsed ADD COLUMN resolved_at INTEGER;
CREATE INDEX torrent_parsed_resolved ON torrent_parsed (resolved_at, torrent_id)
    WHERE resolved_at IS NOT NULL;

-- Releasing a rule's holds finds them by rule (§20.7), which scanned
-- both tables once per rule.
CREATE INDEX quarantine_rule ON quarantine (rule);
CREATE INDEX tombstones_rule ON tombstones (rule);
";

/// B11b: Insights at daily grain, its state, and removals (architecture §7
/// "Insights rollups", §10.9.3; decisions in
/// `docs/decisions/2026-10-23-B11b.md`).
///
/// - `rollup_day` and `cohort_day` are `rollup_hour` and `cohort_hour` at
///   UTC-day grain (`day` = Unix time / 86,400, `docs/metrics.md` §2),
///   same keys. The nightly compaction folds whole hourly days older than
///   30 days into them, one day per transaction.
/// - `insights_state` holds four integers: `compacted_before_day` (days
///   below it are daily; read in the same snapshot as the rows, so a
///   compaction running beside a read never double-counts or drops a
///   day), `last_compaction_at` (unix seconds, 0 = never),
///   `funnel_events_since_hour` (the first hour fetches are counted by
///   event time, metric 14: earlier buckets are unknown, not 0; 0 on a
///   store with no history yet) and
///   `imported` (searchable imported torrents, kept exact from here on).
/// - `imported` is seeded with the same count `count_flagged_searchable`
///   makes (flag 32 = `flags::IMPORTED`, up to the highest searchable
///   id), once, here. `record_searchable` then adds each range's imports
///   in its own transaction, and the trigger below subtracts.
/// - **The trigger** runs for every torrent deleted by any path (a filter
///   relabel, `delete_torrents`, retention later, the snapshot purge on a
///   migration snapshot) that was searchable (its id at or below the
///   highest `index_watermark_hour.last_id`, hour 0 included). It counts
///   a removal at the current hour under metric 15 (`REMOVED`; dim = its
///   content type, or 255 = `UNCLASSIFIED`), and takes an import off
///   `imported`. The codes are the pipeline's, persisted: a test in
///   `crates/lodestar` holds `metric::REMOVED` to this literal.
const V11: &str = "
CREATE TABLE rollup_day (
    day    INTEGER NOT NULL,
    metric INTEGER NOT NULL,
    dim    INTEGER NOT NULL,
    key    INTEGER NOT NULL,
    value  INTEGER NOT NULL,
    PRIMARY KEY (day, metric, dim, key)
) STRICT, WITHOUT ROWID;

CREATE TABLE cohort_day (
    day    INTEGER NOT NULL,
    source INTEGER NOT NULL,
    stage  INTEGER NOT NULL,
    reason INTEGER NOT NULL,
    count  INTEGER NOT NULL,
    PRIMARY KEY (day, source, stage, reason)
) STRICT, WITHOUT ROWID;

CREATE TABLE insights_state (
    key   TEXT PRIMARY KEY,
    value INTEGER NOT NULL
) STRICT;
INSERT INTO insights_state (key, value) VALUES
    ('compacted_before_day', 0),
    ('last_compaction_at', 0),
    -- The first whole hour after the upgrade (the current one is
    -- partial); on a new store, from the start.
    ('funnel_events_since_hour', CASE
        WHEN EXISTS (SELECT 1 FROM torrents) OR EXISTS (SELECT 1 FROM cohort_hour)
            OR EXISTS (SELECT 1 FROM rollup_hour)
        THEN unixepoch() / 3600 + 1 ELSE 0 END),
    ('imported', (SELECT count(*) FROM torrents WHERE flags & 32 != 0
        AND id <= (SELECT coalesce(max(last_id), 0) FROM index_watermark_hour)));

CREATE TRIGGER torrents_removed AFTER DELETE ON torrents
WHEN old.id <= (SELECT coalesce(max(last_id), 0) FROM index_watermark_hour)
BEGIN
    INSERT INTO rollup_hour (hour, metric, dim, key, value)
    VALUES (unixepoch() / 3600, 15,
            CASE WHEN old.content_type BETWEEN 0 AND 254 THEN old.content_type ELSE 255 END,
            0, 1)
    ON CONFLICT DO UPDATE SET value = value + 1;
    UPDATE insights_state SET value = value - 1
    WHERE key = 'imported' AND old.flags & 32 != 0;
END;
";

/// How long a connection waits for a lock another connection holds.
pub(crate) const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Pragmas that persist in the file and can only be set before the first
/// table exists, then the per-connection ones.
pub(crate) fn configure(conn: &Connection, mmap_size: u64) -> Result<()> {
    // First, so switching a new file to WAL waits for a connection opening
    // it at the same time instead of failing at once.
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let page_count: i64 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    if page_count == 0 {
        conn.pragma_update(None, "page_size", 16384)?;
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    }
    use_wal(conn)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "mmap_size", mmap_size as i64)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    // Deleted rows are zeroed, not left in free pages: a copy of the data
    // folder (which also holds seal.key) mustn't yield purged quarantine
    // names or deleted torrents (owner, 2026-10-22).
    conn.pragma_update(None, "secure_delete", true)?;
    Ok(())
}

/// Switches the file to WAL, honouring the busy timeout
/// (X-flake-store-migrate-race).
///
/// `PRAGMA journal_mode=WAL` reads the file's header, then needs the
/// exclusive lock to change it: a read upgraded to a write, which SQLite
/// refuses at once with `SQLITE_BUSY` rather than call the busy handler. So
/// a connection opening a new store while another held the write lock
/// before the file was in WAL (its own WAL switch, or the `auto_vacuum`
/// setup on a new file) failed with "database is locked" though its busy
/// timeout was set. Here a file already in WAL is left alone (the mode
/// lives in the file), and a busy switch first waits for the lock as a
/// write transaction from scratch does, through the busy timeout, then
/// looks again. A lock still held when the timeout runs out is that busy
/// error, as before.
///
/// SQLite keeps the old mode, without an error, on a VFS without shared
/// memory (macOS's network-share locking, or `unix-none`): the mode the
/// switch reports is checked, and anything but WAL is refused (in memory,
/// `memory`; X-store-wal-nits). On Linux the switch always reports WAL,
/// and a filesystem that can't hold it fails later, with I/O errors.
fn use_wal(conn: &Connection) -> Result<()> {
    let wal = |mode: String| mode.eq_ignore_ascii_case("wal");
    for _ in 0..3 {
        if wal(conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?) {
            return Ok(());
        }
        match conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0)) {
            Ok(mode) => return wal_took(conn, mode),
            Err(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                // Waits up to the busy timeout for whoever holds the lock.
                conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    let mode = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
    wal_took(conn, mode)
}

/// Whether the switch to WAL took: `wal`, or `memory` for a store in
/// memory, where WAL doesn't apply.
fn wal_took(conn: &Connection, mode: String) -> Result<()> {
    let in_memory = conn.path().is_none_or(str::is_empty);
    if mode.eq_ignore_ascii_case("wal") || (in_memory && mode.eq_ignore_ascii_case("memory")) {
        return Ok(());
    }
    Err(Error::WalUnavailable)
}

/// Brings the schema up to date. Refuses to touch a database written by a
/// newer version, and snapshots an existing database before changing it
/// (architecture §12).
pub(crate) fn migrate(conn: &mut Connection, path: Option<&Path>) -> Result<()> {
    let plain_pairs = has_table(conn, "swarm_pairs")?;
    migrate_creating(
        conn,
        path,
        MIGRATIONS,
        Some(CREATED),
        &crate::space::free_bytes,
    )?;
    // V26 converted the `swarm_pairs` rows: a checkpoint folds the
    // conversion into the file at once. One a reader keeps busy is tried
    // once more, then said: a later checkpoint completes it.
    if plain_pairs && !has_table(conn, "swarm_pairs")? {
        let busy = || -> Result<bool> {
            Ok(conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                r.get::<_, i64>(0)
            })? != 0)
        };
        if busy()? && busy()? {
            eprintln!(
                "warning: the store's checkpoint after its pair-record migration was busy; \
                 a later checkpoint completes it"
            );
        }
    }
    repair_v12(conn)
}

fn has_table(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
        [name],
        |r| r.get(0),
    )?)
}

/// Applies [`V12_REPAIR`] to a store with V12's pre-release journal (no
/// `at` column); does nothing otherwise. [`crate::schema_check::verify`]
/// runs it, once the rest of the schema has matched, before a store is
/// migrated.
pub(crate) fn repair_v12(conn: &mut Connection) -> Result<()> {
    let tx = crate::begin_write(conn)?;
    let has = |column: &str| -> rusqlite::Result<bool> {
        tx.query_row(
            "SELECT count(*) FROM pragma_table_info('snapshot_deletions') WHERE name = ?1",
            [column],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
    };
    if has("hash")? && !has("at")? {
        tx.execute_batch(V12_REPAIR)?;
        tx.commit()?;
    }
    Ok(())
}

/// For read-only connections: the schema must be exactly this build's.
pub(crate) fn check_current(conn: &Connection) -> Result<()> {
    check_current_with(conn, MIGRATIONS.last().map_or(0, |(v, _)| *v))
}

fn check_current_with(conn: &Connection, latest: i64) -> Result<()> {
    let current: i64 = conn
        .query_row("SELECT max(version) FROM schema_migrations", [], |r| {
            r.get::<_, Option<i64>>(0)
        })
        .optional()?
        .flatten()
        .unwrap_or(0);
    if current > latest {
        return Err(Error::SchemaTooNew {
            found: current,
            supported: latest,
        });
    }
    if current < latest {
        return Err(Error::Corrupt(
            "schema not migrated yet; open it for writing first",
        ));
    }
    Ok(())
}

/// The `settings` row recording that this store was created on this
/// start, with no prior schema (RP-DEF, `docs/decisions/2026-11-05-RP-DEF.md`):
/// rule packs are then seeded on by default. `lodestar_filter`'s
/// `packs::upgrade::ensure_seeded` consumes it.
pub const PACKS_FRESH_KEY: &str = "packs.fresh";
/// The `settings` row recording that this build's pack defaults were
/// applied: every pack on for a fresh store, an explicit off row for
/// every pack without one on a store that existed before.
pub const PACKS_DEFAULTS_KEY: &str = "packs.defaults";

/// Run in the transaction of the first migration from schema version 0,
/// the one that creates the store (and its `settings` table), so the
/// store's freshness is never lost to a crash part-way through creating
/// it, and an existing store never gains it.
const CREATED: &str = "INSERT OR IGNORE INTO settings (key, value) VALUES ('packs.fresh', '1');";

/// Applies `migrations` (a prefix of [`MIGRATIONS`]) to `conn`, through
/// the same code that migrates a store, with no snapshot: how
/// [`crate::schema_check`] builds the schema each version defines.
pub(crate) fn migrate_to(conn: &mut Connection, migrations: &[(i64, &str)]) -> Result<()> {
    migrate_creating(conn, None, migrations, None, &|_| None)
}

#[cfg(test)]
fn migrate_with(
    conn: &mut Connection,
    path: Option<&Path>,
    migrations: &[(i64, &str)],
) -> Result<()> {
    // The free space is the tests' own (`migrate_reading`), so these
    // tests don't depend on the disk they run on.
    migrate_creating(conn, path, migrations, None, &|_| None)
}

/// Kept free on the store's disk beyond a pre-migration snapshot's size
/// before the snapshot is taken (X-aud-snapshot-space): room for the
/// migration's own writes to the WAL and the hours of writes after it.
/// Four times the 64 MiB below which a start reads an I/O error as a
/// full disk.
pub const SNAPSHOT_MARGIN: u64 = 256 << 20;

/// A directory's free bytes, if known: [`crate::space::free_bytes`], or
/// the tests' reading.
type FreeSpace<'a> = &'a dyn Fn(&Path) -> Option<u64>;

/// [`migrate_with`], running `created` in the first migration's
/// transaction when the store had no schema, and reading the store's free
/// space with `free`.
///
/// One `BEGIN IMMEDIATE` transaction holds the write lock from reading the
/// version to the last migration (X-store-migrate-race): connections that
/// open the same store at once wait for it, with their busy timeout, then
/// find the schema current. Reading the version outside the lock let two of
/// them both apply the same migration, and the second failed.
fn migrate_creating(
    conn: &mut Connection,
    path: Option<&Path>,
    migrations: &[(i64, &str)],
    created: Option<&str>,
    free: FreeSpace<'_>,
) -> Result<()> {
    crate::pair_key::ensure_registered(conn)?;
    let tx = crate::begin_write(conn)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version    INTEGER PRIMARY KEY,
             applied_at INTEGER NOT NULL
         ) STRICT;",
    )?;
    let current: i64 = tx
        .query_row("SELECT max(version) FROM schema_migrations", [], |r| {
            r.get::<_, Option<i64>>(0)
        })
        .optional()?
        .flatten()
        .unwrap_or(0);
    let latest = migrations.last().map_or(0, |(v, _)| *v);
    if current > latest {
        return Err(Error::SchemaTooNew {
            found: current,
            supported: latest,
        });
    }
    if current == latest {
        tx.commit()?;
        return Ok(());
    }
    // `VACUUM INTO` can't run inside a transaction, so the snapshot is read
    // through a second connection while this one holds the lock: nothing
    // has been written yet, and nobody else can write. Without room for
    // it the store isn't opened (nothing is written), rather than fill
    // the disk. A crashed snapshot's `.tmp` goes first, so the space it
    // held counts as free.
    let mut taken = None;
    if current > 0
        && let Some(path) = path
    {
        let reader = crate::open::open_beside(path, BUSY_TIMEOUT)?;
        remove_stale_tmp(path);
        room_for_snapshot(&reader, path, free)?;
        taken = Some(take_snapshot(&reader, path, current + 1)?);
    }
    let mut first = current == 0;
    for (version, sql) in migrations.iter().filter(|(v, _)| *v > current) {
        tx.execute_batch(sql)?;
        if std::mem::take(&mut first)
            && let Some(created) = created
        {
            tx.execute_batch(created)?;
        }
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, unixepoch())",
            [version],
        )?;
    }
    tx.commit()?;
    // Only once the migration has committed, so a failed one never costs
    // an older snapshot. Best effort: the next migration tries again.
    if let (Some(path), Some(taken)) = (path, taken)
        && let Some(name) = taken.file_name().and_then(|n| n.to_str())
    {
        let _ =
            crate::snapshots::cap_pre_migration(path, name, crate::snapshots::KEEP_PRE_MIGRATION);
    }
    Ok(())
}

/// Refuses a pre-migration snapshot of the store at `db` (read through
/// `conn`) without room for it: its size, the store's pages less its free
/// pages (what `VACUUM INTO` copies, and no more), plus
/// [`SNAPSHOT_MARGIN`], free on the disk that holds `db`. A free space
/// that can't be read doesn't refuse.
fn room_for_snapshot(conn: &Connection, db: &Path, free: FreeSpace<'_>) -> Result<()> {
    let pragma = |name: &str| -> Result<u64> {
        let n: i64 = conn.pragma_query_value(None, name, |r| r.get(0))?;
        Ok(u64::try_from(n).unwrap_or(0))
    };
    let pages = pragma("page_count")?.saturating_sub(pragma("freelist_count")?);
    let needed = pages
        .saturating_mul(pragma("page_size")?)
        .saturating_add(SNAPSHOT_MARGIN);
    let dir = match db.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    match free(dir) {
        Some(free) if free < needed => Err(Error::NoSpaceForSnapshot {
            dir: dir.to_path_buf(),
            needed,
            free,
        }),
        _ => Ok(()),
    }
}

/// The newest schema version this build reads and writes.
pub fn latest_schema_version() -> i64 {
    MIGRATIONS.last().map_or(0, |(v, _)| *v)
}

/// The pre-migration snapshot, crash-safe (architecture §12.2): `VACUUM
/// INTO <snapshot>.tmp`, fsync it, rename it to its `pre-v<N>[.<k>].db`
/// name, fsync the directory. A crash leaves only a `.tmp`, which the next
/// migration removes, never a partial snapshot under a snapshot's name:
/// B-update's rollback restores whatever a `pre-v` name holds. The
/// caller has removed those `.tmp` files ([`remove_stale_tmp`]).
fn take_snapshot(conn: &Connection, db: &Path, version: i64) -> Result<std::path::PathBuf> {
    let backup = snapshot_path(db, version);
    let mut name = backup.clone().into_os_string();
    name.push(".tmp");
    let tmp = std::path::PathBuf::from(name);
    let io = |what: &str, e: std::io::Error| {
        Error::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
            Some(format!("{what} {}: {e}", tmp.display())),
        ))
    };
    let _ = std::fs::remove_file(&tmp);
    let written = conn
        .execute("VACUUM INTO ?1", [tmp.to_string_lossy()])
        .map_err(Error::from)
        .and_then(|_| {
            // Windows' FlushFileBuffers needs write access.
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&tmp)
                .and_then(|f| f.sync_all())
                .map_err(|e| io("syncing", e))
        })
        .and_then(|()| std::fs::rename(&tmp, &backup).map_err(|e| io("renaming", e)));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    sync_dir(&backup);
    Ok(backup)
}

/// Removes `<stem>.pre-v….db.tmp` files a crash mid-snapshot left.
fn remove_stale_tmp(db: &Path) {
    let (Some(dir), Some(stem)) = (db.parent(), db.file_stem().and_then(|s| s.to_str())) else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("{stem}.pre-v");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(&prefix)
            && name.ends_with(".db.tmp")
            && entry.file_type().is_ok_and(|t| t.is_file())
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Makes a rename in `file`'s directory durable. Windows can't open a
/// directory for this; NTFS journals the rename itself.
fn sync_dir(file: &Path) {
    #[cfg(unix)]
    if let Some(dir) = file.parent() {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if let Ok(f) = std::fs::File::open(dir) {
            let _ = f.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = file;
}

/// `<db>.pre-v<N>.db`, or `<db>.pre-v<N>.<k>.db` if that exists already:
/// `VACUUM INTO` refuses existing files, and an earlier snapshot (say, from
/// a migration that failed and is being retried) must never be lost.
pub(crate) fn snapshot_path(db: &Path, version: i64) -> std::path::PathBuf {
    let candidate = |k: u32| match k {
        0 => db.with_extension(format!("pre-v{version}.db")),
        k => db.with_extension(format!("pre-v{version}.{k}.db")),
    };
    (0..)
        .map(candidate)
        .find(|p| !p.exists())
        .expect("unbounded search")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE: &[(i64, &str)] = &[
        (1, "CREATE TABLE a (x INTEGER) STRICT;"),
        (2, "CREATE TABLE b (x INTEGER) STRICT;"),
    ];

    fn version(conn: &Connection) -> i64 {
        conn.query_row("SELECT max(version) FROM schema_migrations", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    fn fresh_marker(conn: &Connection) -> Option<String> {
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [PACKS_FRESH_KEY],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
    }

    /// RP-DEF: the migration that creates the store writes `packs.fresh`
    /// in its own transaction; an existing store never gains it.
    #[test]
    fn only_the_creating_migration_marks_the_store_fresh() {
        let mut fresh = Connection::open_in_memory().unwrap();
        migrate(&mut fresh, None).unwrap();
        assert_eq!(fresh_marker(&fresh).as_deref(), Some("1"));
        assert!(CREATED.contains(PACKS_FRESH_KEY), "the SQL names the key");
        // A store from an earlier build, upgraded: no marker.
        let mut old = Connection::open_in_memory().unwrap();
        migrate_with(&mut old, None, &MIGRATIONS[..13]).unwrap();
        migrate(&mut old, None).unwrap();
        assert_eq!(fresh_marker(&old), None);
        // A crash after the first migration committed: the marker is
        // already there, so the next start still sees a fresh store.
        let mut crashed = Connection::open_in_memory().unwrap();
        migrate_creating(&mut crashed, None, &MIGRATIONS[..1], Some(CREATED), &|_| {
            None
        })
        .unwrap();
        assert_eq!(fresh_marker(&crashed).as_deref(), Some("1"));
        migrate(&mut crashed, None).unwrap();
        assert_eq!(fresh_marker(&crashed).as_deref(), Some("1"));
        // Opening a current store again writes nothing.
        crashed
            .execute("DELETE FROM settings WHERE key = ?1", [PACKS_FRESH_KEY])
            .unwrap();
        migrate(&mut crashed, None).unwrap();
        assert_eq!(fresh_marker(&crashed), None);
        // A failed creating migration leaves neither schema nor marker.
        let mut failed = Connection::open_in_memory().unwrap();
        let bad: &[(i64, &str)] = &[(
            1,
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value ANY NOT NULL) STRICT; SELECT nope();",
        )];
        assert!(migrate_creating(&mut failed, None, bad, Some(CREATED), &|_| None).is_err());
        let tables: i64 = failed
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'settings'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
    }

    /// Migrations apply above the newest recorded one, so a gap (a
    /// number merged out of order) would be skipped forever.
    #[test]
    fn versions_are_contiguous() {
        for (i, (v, _)) in MIGRATIONS.iter().enumerate() {
            assert_eq!(*v, i as i64 + 1);
        }
    }

    /// The id sequence starts after every id torrents has ever used,
    /// including deleted ones.
    #[test]
    fn v2_seeds_the_id_sequence_from_existing_ids() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..1]).unwrap();
        let insert = |conn: &Connection, id: i64| {
            conn.execute(
                "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                 VALUES (?1, ?2, 'x', 0, 0, 0, 0, 0, 0, 0, 0, 0)",
                rusqlite::params![id, vec![id as u8; 20]],
            )
            .unwrap();
        };
        insert(&conn, 7);
        insert(&conn, 41);
        conn.execute("DELETE FROM torrents WHERE id = 41", [])
            .unwrap();
        migrate_with(&mut conn, None, MIGRATIONS).unwrap();
        let next: i64 = conn
            .query_row("SELECT next FROM id_seq", [], |r| r.get(0))
            .unwrap();
        assert_eq!(next, 42);
        let (sources, first): (i64, Option<i64>) = conn
            .query_row("SELECT sources, first_source FROM torrents", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((sources, first), (0, None), "pre-provenance rows");
    }

    #[test]
    fn applies_pending_migrations_and_snapshots_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate_with(&mut conn, Some(&path), &FAKE[..1]).unwrap();
        assert_eq!(version(&conn), 1);
        // A fresh database has nothing to protect: no snapshot.
        assert!(!dir.path().join("t.pre-v1.db").exists());

        migrate_with(&mut conn, Some(&path), FAKE).unwrap();
        assert_eq!(version(&conn), 2);
        let backup = Connection::open(dir.path().join("t.pre-v2.db")).unwrap();
        assert_eq!(version(&backup), 1);

        // Idempotent.
        migrate_with(&mut conn, Some(&path), FAKE).unwrap();
        assert_eq!(version(&conn), 2);
    }

    #[test]
    fn refuses_newer_schema() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate_with(&mut conn, None, FAKE).unwrap();
        let err = migrate_with(&mut conn, None, &FAKE[..1]).unwrap_err();
        assert!(matches!(
            err,
            Error::SchemaTooNew {
                found: 2,
                supported: 1
            }
        ));
    }

    #[test]
    fn failed_migration_rolls_back() {
        let mut conn = Connection::open_in_memory().unwrap();
        let broken: &[(i64, &str)] = &[(1, "CREATE TABLE ok (x INTEGER); CREATE TABLE ok (y);")];
        assert!(migrate_with(&mut conn, None, broken).is_err());
        let tables: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = 'ok'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
    }

    /// M5 (V10) on a database at V9 with data in M4's tables: the data
    /// survives, the version advances once, foreign keys hold, the
    /// snapshot is taken, and reopening changes nothing.
    #[test]
    fn v10_upgrades_a_v9_database_with_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..9]).unwrap();
        assert_eq!(version(&conn), 9);
        conn.execute_batch(
            "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
             VALUES (3, zeroblob(20), 'a', 1, 1, 1, 1, 1, 0, 0, 0, 0),
                    (8, x'0101010101010101010101010101010101010101', 'b', 1, 1, 1, 1, 1,
                     0, 0, 0, 0);
             DELETE FROM torrents WHERE id = 8;
             INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
             VALUES (5, x'0202020202020202020202020202020202020202', 'c', 1, 1, 1, 1, 1,
                     0, 0, 0, 0);
             INSERT INTO torrent_parsed (torrent_id, parser_ver, data) VALUES (3, 4, x'aa');
             INSERT INTO swarm VALUES (3, 1, 2, 3, 1, 1, NULL, NULL, 10, 20, 0);
             INSERT INTO trackers (url, added_at) VALUES ('udp://t:80', 0);
             INSERT INTO filter_rules (position, query, action) VALUES (0, 'cam', 1);
             INSERT INTO class_corrections VALUES (5, 1, 0);
             INSERT INTO subscriptions (url, name, kind, action, interval_secs)
                 VALUES ('https://l', 'L', 0, 1, 86400);
             INSERT INTO settings VALUES ('crawler.intensity', '\"normal\"');",
        )
        .unwrap();
        let before = |conn: &Connection| -> i64 {
            conn.query_row(
                "SELECT (SELECT count(*) FROM torrents) + (SELECT count(*) FROM torrent_parsed)
                     + (SELECT count(*) FROM swarm) + (SELECT count(*) FROM trackers)
                     + (SELECT count(*) FROM filter_rules)
                     + (SELECT count(*) FROM class_corrections)
                     + (SELECT count(*) FROM subscriptions) + (SELECT count(*) FROM settings)",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let rows = before(&conn);

        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..10]).unwrap();
        assert_eq!(version(&conn), 10);
        assert_eq!(before(&conn), rows, "no data lost");
        let applied: i64 = conn
            .query_row(
                "SELECT count(*) FROM schema_migrations WHERE version = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(applied, 1);
        let violations: i64 = conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(violations, 0);
        // Hour 0 holds what was stored before: those torrents' hour is
        // unknown.
        let seeded: (i64, i64) = conn
            .query_row("SELECT hour, last_id FROM index_watermark_hour", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(seeded, (0, 5));
        let resolved: Option<i64> = conn
            .query_row("SELECT resolved_at FROM torrent_parsed", [], |r| r.get(0))
            .unwrap();
        assert_eq!(resolved, None);
        let backup = Connection::open(dir.path().join("t.pre-v10.db")).unwrap();
        assert_eq!(version(&backup), 9);

        // Foreign keys are enforced on the new tables.
        let err = conn
            .execute(
                "INSERT INTO user_items (torrent_id, favourite, hidden, created_at, updated_at)
                 VALUES (8, 1, 0, 0, 0)",
                [],
            )
            .unwrap_err();
        assert_eq!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::ConstraintViolation)
        );

        // A second open is a no-op: no new version, no new snapshot.
        drop(conn);
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..10]).unwrap();
        let versions: i64 = conn
            .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(versions, 10);
        assert!(!dir.path().join("t.pre-v10.1.db").exists());
        assert!(!dir.path().join("t.pre-v11.db").exists());
    }

    #[test]
    fn v10_on_a_fresh_database() {
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, None, MIGRATIONS).unwrap();
        let seeded: (i64, i64) = conn
            .query_row("SELECT hour, last_id FROM index_watermark_hour", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(seeded, (0, 0));
        for table in [
            "saved_searches",
            "alerts",
            "user_items",
            "collections",
            "collection_items",
            "api_keys",
            "query_log",
        ] {
            let strict: i64 = conn
                .query_row(
                    "SELECT strict FROM pragma_table_list WHERE name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(strict, 1, "{table} is STRICT");
        }
        // Releasing a rule's holds finds them by index, not a scan.
        for (table, index) in [
            ("quarantine", "quarantine_rule"),
            ("tombstones", "tombstones_rule"),
        ] {
            let plan: Vec<String> = conn
                .prepare(&format!(
                    "EXPLAIN QUERY PLAN SELECT hash FROM {table} WHERE rule IN ('a', 'b') LIMIT 10"
                ))
                .unwrap()
                .query_map([], |r| r.get(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let plan = plan.join(" | ");
            assert!(plan.contains(index), "{table}: {plan}");
        }
    }

    /// V11 on a V10 database: `imported` is seeded with the searchable
    /// imports, compaction starts from nothing, fetch counting from the
    /// next hour, and deletes are counted from then on.
    #[test]
    fn v11_seeds_insights_state_from_a_v10_database() {
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..10]).unwrap();
        conn.execute_batch(
            "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count, file_count,
                 info_size, flags, discovered_at, metadata_at, last_seen_at, content_type)
             VALUES (1, zeroblob(20), 'a', 0, 0, 0, 0, 0, 32, 0, 0, 0, 3),
                    (2, randomblob(20), 'b', 0, 0, 0, 0, 0, 32, 0, 0, 0, NULL),
                    (3, randomblob(20), 'c', 0, 0, 0, 0, 0, 32, 0, 0, 0, 1),
                    (4, randomblob(20), 'd', 0, 0, 0, 0, 0, 0, 0, 0, 0, 1);
             UPDATE index_watermark_hour SET last_id = 2 WHERE hour = 0;",
        )
        .unwrap();
        migrate_with(&mut conn, None, MIGRATIONS).unwrap();
        let state = |k: &str| -> i64 {
            conn.query_row(
                "SELECT value FROM insights_state WHERE key = ?1",
                [k],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(state("imported"), 2, "ids 1 and 2: searchable imports");
        assert_eq!(state("compacted_before_day"), 0);
        assert_eq!(state("last_compaction_at"), 0);
        let now_h: i64 = conn
            .query_row("SELECT unixepoch() / 3600", [], |r| r.get(0))
            .unwrap();
        assert!((now_h..=now_h + 2).contains(&state("funnel_events_since_hour")));
        // A new store has nothing uncounted: fetches count from the start.
        let mut fresh = Connection::open_in_memory().unwrap();
        configure(&fresh, 0).unwrap();
        migrate_with(&mut fresh, None, MIGRATIONS).unwrap();
        let since: i64 = fresh
            .query_row(
                "SELECT value FROM insights_state WHERE key = 'funnel_events_since_hour'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(since, 0);
        // Id 3 isn't searchable: no removal. Id 1 is, and imported.
        conn.execute_batch("DELETE FROM torrents WHERE id IN (1, 3)")
            .unwrap();
        let removed: Vec<(i64, i64)> = conn
            .prepare("SELECT dim, value FROM rollup_hour WHERE metric = 15")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(removed, [(3, 1)]);
        assert_eq!(state("imported"), 1);
        for table in ["rollup_day", "cohort_day", "insights_state"] {
            let strict: i64 = conn
                .query_row(
                    "SELECT strict FROM pragma_table_list WHERE name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(strict, 1, "{table} is STRICT");
        }
    }

    /// V13 on a V12 store writes no quality rows (no pass over
    /// `torrents`): each existing import reads as unknown (partial only
    /// where its file list was flagged partial, private only where its
    /// info dict said so), one whose info dict was fetched and verified
    /// since (`info_size` > 0) reads as verified, the crawler's rows read
    /// as verified, and nothing is queued or re-indexed.
    #[test]
    fn v13_reads_existing_imports_as_unknown_and_schedules_nothing() {
        use crate::import::{Completeness as C, Privacy as P, Verification as V, quality};
        let mut conn = Connection::open_in_memory().unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..12]).unwrap();
        for (id, flags, info_size) in [(1, 1, 90), (2, 32 | 128 | 1, 0), (3, 32, 0), (4, 32, 90)] {
            conn.execute(
                "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                 VALUES (?1, ?2, 'x', 1, 1, 1, 1, ?4, ?3, 0, 0, 0)",
                rusqlite::params![id, vec![id as u8; 20], flags, info_size],
            )
            .unwrap();
        }
        migrate_with(&mut conn, None, MIGRATIONS).unwrap();
        let read = |id| {
            let q = quality(&conn, id).unwrap().unwrap();
            (q.completeness, q.verification, q.privacy)
        };
        assert_eq!(read(1), (C::ReportedComplete, V::Verified, P::Private));
        assert_eq!(read(2), (C::Partial, V::Unknown, P::Private));
        assert_eq!(read(3), (C::Unknown, V::Unknown, P::Unknown));
        assert_eq!(read(4), (C::ReportedComplete, V::Verified, P::Public));
        for table in [
            "import_quality",
            "fetch_queue",
            "reindex_log",
            "import_jobs",
        ] {
            let n: i64 = conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "{table}");
        }
    }

    /// Older builds opening this build's store refuse it as newer and
    /// change nothing: no migration, no snapshot, the file as it was. The
    /// v0.5.1 code path (migrations through V12) and V13–V29 builds all
    /// refuse a V30 store, and so do their read-only connections.
    #[test]
    fn older_builds_refuse_a_newer_store_untouched() {
        let latest = latest_schema_version();
        assert_eq!(latest, 30);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        drop(crate::Store::open(&path, crate::StoreConfig::default()).unwrap());
        let listing = || {
            let mut names: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        let (files, bytes) = (listing(), std::fs::read(&path).unwrap());

        for older in [12, 13, 14, 15, 16, 17, 18, 19, 20, 21] {
            let mut conn = Connection::open(&path).unwrap();
            configure(&conn, 0).unwrap();
            let err =
                migrate_with(&mut conn, Some(&path), &MIGRATIONS[..older as usize]).unwrap_err();
            assert!(
                matches!(err, Error::SchemaTooNew { found, supported }
                    if found == latest && supported == older),
                "{err:?}"
            );
            assert!(err.to_string().contains("newer than this build supports"));
            assert_eq!(version(&conn), latest);
            drop(conn);
            assert_eq!(listing(), files, "no snapshot or side file left");
            assert!(
                std::fs::read(&path).unwrap() == bytes,
                "the file is unchanged"
            );
            let reader =
                Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .unwrap();
            assert!(matches!(
                check_current_with(&reader, older),
                Err(Error::SchemaTooNew { found, supported })
                    if found == latest && supported == older
            ));
            drop(reader);
        }
    }

    /// V16 on a V15 store with BitTorrent and usenet items, then down and
    /// up again (X-unverified-cap-index):
    /// - up: it runs once, keeps every row, takes the pre-V16 snapshot and
    ///   backfills each network's count; its triggers count from then on
    ///   (an insert, a content-safety hold's delete, a network change);
    /// - down: the update rollback restores the snapshot, a V15 store,
    ///   which a V15 build opens and writes without the triggers;
    /// - up again: V16 counts what that left.
    #[test]
    fn v16_counts_a_v15_store_and_comes_back_after_a_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..15]).unwrap();
        conn.execute_batch(
            "INSERT INTO sources (id, plugin, version, state, added_at) VALUES
                 (0, 'dht', '1', 0, 0), (1, 'prowlarr', '1', 0, 0);
             UPDATE id_seq SET next = 100;",
        )
        .unwrap();
        let insert = |conn: &Connection, id: i64, network: i64, key: &[u8]| {
            conn.execute(
                "INSERT INTO unverified_items (id, network, key, source_id, sources, flags,
                     claims, first_at, last_at)
                 VALUES (?1, ?2, ?3, 1, 2, 3, x'01000000000000', 0, 0)",
                rusqlite::params![id, network, key],
            )
            .unwrap();
        };
        for (id, network, key) in [
            (1, 0, vec![0x11; 20]),
            (2, 0, vec![0x22; 20]),
            (3, 0, vec![0x33; 20]),
            (4, 4, vec![0x44; 32]),
            (5, 4, vec![0x55; 32]),
        ] {
            insert(&conn, id, network, &key);
        }
        let counts = |conn: &Connection| -> Vec<(i64, i64)> {
            let mut stmt = conn
                .prepare("SELECT network, n FROM unverified_counts ORDER BY network")
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let rows = |conn: &Connection| -> i64 {
            conn.query_row("SELECT count(*) FROM unverified_items", [], |r| r.get(0))
                .unwrap()
        };

        // Up.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..16]).unwrap();
        assert_eq!(version(&conn), 16);
        let snapshot = dir.path().join("lodestar.pre-v16.db");
        assert!(snapshot.exists(), "pre-V16 snapshot");
        assert_eq!(rows(&conn), 5);
        assert_eq!(counts(&conn), vec![(0, 3), (4, 2)]);
        insert(&conn, 6, 4, &[0x66; 32]);
        conn.execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-2', 0)",
            [&[0x11u8; 20][..]],
        )
        .unwrap();
        conn.execute("UPDATE unverified_items SET network = 4 WHERE id = 2", [])
            .unwrap();
        assert_eq!(rows(&conn), 5);
        assert_eq!(counts(&conn), vec![(0, 1), (4, 4)]);
        // Once only: a second open finds it current and takes no snapshot.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..16]).unwrap();
        assert_eq!(version(&conn), 16);
        assert!(!dir.path().join("lodestar.pre-v16.1.db").exists());
        drop(conn);

        // Down: the snapshot replaces the store, as the update rollback
        // restores it, and a V15 build runs on it.
        for side in ["lodestar.db-wal", "lodestar.db-shm"] {
            let _ = std::fs::remove_file(dir.path().join(side));
        }
        std::fs::copy(&snapshot, &path).unwrap();
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..15]).unwrap();
        assert_eq!(version(&conn), 15);
        assert_eq!(rows(&conn), 5, "the snapshot's rows");
        let objects: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name IN ('unverified_counts',
                     'unverified_items_network', 'unverified_counted')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(objects, 0, "no V16 object in a V15 store");
        conn.execute("DELETE FROM unverified_items WHERE id = 1", [])
            .unwrap();
        insert(&conn, 7, 4, &[0x77; 32]);

        // Up again: the backfill counts what the V15 build left.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..16]).unwrap();
        assert_eq!(version(&conn), 16);
        assert!(dir.path().join("lodestar.pre-v16.1.db").exists());
        assert_eq!(counts(&conn), vec![(0, 2), (4, 3)]);
        assert_eq!(count_check(&conn), 0);
    }

    /// V23 on a V22 store with a torrent: the row is kept, with no legacy
    /// encoding recorded, and the check of the side tables checks the
    /// archive copies (its `recheck` stage), then goes on from its mark; one
    /// part-way through a pass checks every torrent from the first. A
    /// rollback is the pre-V23 snapshot, which a V22 build opens as it was.
    #[test]
    fn v23_checks_every_archive_copy_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..22]).unwrap();
        let setting = |conn: &Connection, key: &str| -> Option<String> {
            conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()
            .unwrap()
        };
        conn.execute_batch(
            "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count, file_count,
                 info_size, flags, discovered_at, metadata_at, last_seen_at)
             VALUES (zeroblob(20), 'one', 1, 16384, 1, 1, 1, 0, 0, 0, 0);
             INSERT INTO settings (key, value) VALUES ('store.blob_check', 'done:9');",
        )
        .unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..23]).unwrap();
        assert_eq!(version(&conn), 23);
        assert!(
            dir.path().join("lodestar.pre-v23.db").exists(),
            "pre-V23 snapshot"
        );
        let legacy: Option<i64> = conn
            .query_row("SELECT legacy_enc FROM torrents", [], |r| r.get(0))
            .unwrap();
        assert_eq!(legacy, None);
        assert_eq!(
            setting(&conn, "store.blob_check").as_deref(),
            Some("recheck:1:0:9")
        );
        drop(conn);
        // Part-way through a pass: every torrent from the first.
        let mut mid = Connection::open_in_memory().unwrap();
        configure(&mid, 0).unwrap();
        migrate_with(&mut mid, None, &MIGRATIONS[..22]).unwrap();
        mid.execute(
            "INSERT INTO settings (key, value) VALUES ('store.blob_check', 'names:0:5:3')",
            [],
        )
        .unwrap();
        migrate_with(&mut mid, None, &MIGRATIONS[..23]).unwrap();
        assert_eq!(setting(&mid, "store.blob_check").as_deref(), Some("done:0"));

        // Down: the snapshot is a V22 store a V22 build opens as it was.
        let mut old = Connection::open(dir.path().join("lodestar.pre-v23.db")).unwrap();
        configure(&old, 0).unwrap();
        migrate_with(&mut old, None, &MIGRATIONS[..22]).unwrap();
        assert_eq!(version(&old), 22);
        assert_eq!(setting(&old, "store.blob_check").as_deref(), Some("done:9"));
    }

    /// V25 on a V24 store: a saved fetch-queue row keeps its fields and
    /// has no holder; a holder must be a remote worker's id.
    #[test]
    fn v25_adds_a_holder_to_saved_keys() {
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..24]).unwrap();
        conn.execute_batch(
            "INSERT INTO fetch_queue
                 (info_hash, source, cohort, strategy, priority, attempts, flags)
             VALUES (zeroblob(20), 1, 470000, 2, 0, 0, 0);",
        )
        .unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..25]).unwrap();
        assert_eq!(version(&conn), 25);
        let held: (Option<i64>, Option<i64>, i64) = conn
            .query_row("SELECT holder, token, cohort FROM fetch_queue", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(held, (None, None, 470_000));
        for bad in ["0", "4294967296", "-1"] {
            assert!(
                conn.execute(&format!("UPDATE fetch_queue SET holder = {bad}"), [])
                    .is_err(),
                "{bad}"
            );
        }
        conn.execute("UPDATE fetch_queue SET holder = 7", [])
            .unwrap();
    }

    /// V27 on a V26 store: a list keeps its versions, with no counts.
    #[test]
    fn v27_adds_counts_to_list_versions() {
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..26]).unwrap();
        conn.execute_batch(
            "INSERT INTO subscriptions (id, url, name, kind, action, interval_secs, etag)
                 VALUES (1, 'https://a.example/l', 'a', 0, 5, 3600, 'v1');
             INSERT INTO subscription_data (sub_id, pending, entries, data)
                 VALUES (1, 0, 1, zeroblob(20));",
        )
        .unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..27]).unwrap();
        assert_eq!(version(&conn), 27);
        let row: (i64, i64) = conn
            .query_row(
                "SELECT entries, (SELECT count(*) FROM subscription_reads)
                 FROM subscription_data",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, (1, 0));
    }

    /// V28 on a V27 store with a claim: its signature isn't in the table
    /// yet, and one written from then on is.
    #[test]
    fn v28_keeps_the_signatures_of_claims() {
        const V: usize = 28;
        let count = |conn: &Connection| -> i64 {
            conn.query_row("SELECT count(*) FROM claim_sigs", [], |r| r.get(0))
                .unwrap()
        };
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn, 0).unwrap();
        crate::claim_sigs::register(&conn).unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..V - 1]).unwrap();
        conn.execute_batch(
            "INSERT INTO sources (id, plugin, version, state, added_at)
                 VALUES (1, 'feed', '1', 0, 0), (2, 'other', '1', 0, 0);
             INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count, file_count,
                 info_size, flags, discovered_at, metadata_at, last_seen_at)
                 VALUES (1, zeroblob(20), 'x', 1, 1, 1, 1, 1, 0, 0, 0, 0);
             INSERT INTO torrent_claims (torrent_id, source_id, flags, data)
                 VALUES (1, 1, 0, x'ffffffffffffffff');",
        )
        .unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..V]).unwrap();
        assert_eq!(version(&conn), V as i64);
        assert_eq!(count(&conn), 0);
        conn.execute_batch(
            "INSERT INTO torrent_claims (torrent_id, source_id, flags, data)
                 VALUES (1, 2, 0, x'ffffffffffffffff')",
        )
        .unwrap();
        assert_eq!(count(&conn), 1);
        conn.execute_batch("DELETE FROM torrents").unwrap();
        assert_eq!(count(&conn), 0);
    }

    /// V30 on a V29 store: its holds stay, and don't say what they read.
    #[test]
    fn v30_leaves_older_holds_unmarked() {
        const V: usize = 30;
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn, 0).unwrap();
        crate::claim_sigs::register(&conn).unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..V - 1]).unwrap();
        conn.execute_batch(
            "INSERT INTO tombstones (hash, rule, at) VALUES (randomblob(20), 'CS-3a', 7);
             INSERT INTO quarantine (hash, rule, at, expires_at)
                 VALUES (randomblob(20), 'CS-3a', 7, 9);",
        )
        .unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..V]).unwrap();
        assert_eq!(version(&conn), V as i64);
        for table in ["tombstones", "quarantine"] {
            let n: i64 = conn
                .query_row(
                    &format!("SELECT count(*) FROM {table} WHERE listed IS NULL"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "{table}");
        }
    }

    /// V29 on a V28 store with a hold, a floor signature and a drop by
    /// sizes: all three stay, with no sizes and no cause.
    #[test]
    fn v29_adds_causes_and_sizes_to_what_is_there() {
        const V: usize = 29;
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn, 0).unwrap();
        crate::claim_sigs::register(&conn).unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..V - 1]).unwrap();
        conn.execute_batch(
            "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (zeroblob(20), 0, 7);
             INSERT INTO cs_sigs (sig, added_at) VALUES (5, 7);
             INSERT INTO tombstones (hash, rule, at) VALUES (randomblob(20), 'CS-8a', 7);
             INSERT INTO quarantine (hash, rule, at, expires_at, sig)
                 VALUES (randomblob(20), 'CS-3', 7, 9, 6);",
        )
        .unwrap();
        migrate_with(&mut conn, None, &MIGRATIONS[..V]).unwrap();
        assert_eq!(version(&conn), V as i64);
        let one = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(one("SELECT count(*) FROM cs_hashes"), 1);
        assert_eq!(one("SELECT count(*) FROM tombstones"), 1);
        assert_eq!(one("SELECT count(*) FROM cs_sig_drops"), 0);
        for table in ["cs_sigs", "quarantine"] {
            assert_eq!(
                one(&format!(
                    "SELECT count(*) FROM {table}
                     WHERE sig IS NOT NULL AND files IS NULL AND bytes IS NULL"
                )),
                1,
                "{table}"
            );
        }
        let plan: String = conn
            .query_row(
                "EXPLAIN QUERY PLAN SELECT hash FROM cs_hashes WHERE origin < 2
                 ORDER BY added_at DESC, hash LIMIT 1",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(plan.contains("cs_hashes_own"), "{plan}");
    }

    /// V21 on a V20 store with items from two sources on two networks,
    /// then down and up again:
    /// - up: it keeps every row and backfills each source's count; its
    ///   triggers count from then on (an insert, a content-safety hold's
    ///   delete, a change of source and of network);
    /// - down: the update rollback restores the snapshot, a V20 store with
    ///   no V21 object, which a V20 build writes without the triggers;
    /// - up again: V21 counts what that left.
    #[test]
    fn v21_counts_each_source_and_comes_back_after_a_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..20]).unwrap();
        conn.execute_batch(
            "INSERT INTO sources (id, plugin, version, state, added_at) VALUES
                 (1, 'feed', '1', 0, 0), (2, 'prowlarr', '1', 0, 0);
             UPDATE id_seq SET next = 100;",
        )
        .unwrap();
        let insert = |conn: &Connection, id: i64, network: i64, source: i64, key: &[u8]| {
            conn.execute(
                "INSERT INTO unverified_items (id, network, key, source_id, sources, flags,
                     claims, first_at, last_at)
                 VALUES (?1, ?2, ?3, ?4, 1 << ?4, 3, x'01000000000000', 0, 0)",
                rusqlite::params![id, network, key, source],
            )
            .unwrap();
        };
        for (id, network, source, key) in [
            (1, 0, 1, vec![0x11; 20]),
            (2, 0, 1, vec![0x22; 20]),
            (3, 0, 2, vec![0x33; 20]),
            (4, 4, 2, vec![0x44; 32]),
        ] {
            insert(&conn, id, network, source, &key);
        }
        let counts = |conn: &Connection| -> Vec<(i64, i64, i64)> {
            let mut stmt = conn
                .prepare(
                    "SELECT network, source_id, n FROM unverified_source_counts
                     WHERE n != 0 ORDER BY network, source_id",
                )
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };

        // Up.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..21]).unwrap();
        assert_eq!(version(&conn), 21);
        let snapshot = dir.path().join("lodestar.pre-v21.db");
        assert!(snapshot.exists(), "pre-V21 snapshot");
        assert_eq!(counts(&conn), vec![(0, 1, 2), (0, 2, 1), (4, 2, 1)]);
        insert(&conn, 5, 0, 2, &[0x55; 20]);
        conn.execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-2', 0)",
            [&[0x11u8; 20][..]],
        )
        .unwrap();
        conn.execute(
            "UPDATE unverified_items SET source_id = 2, sources = sources | 4 WHERE id = 2",
            [],
        )
        .unwrap();
        conn.execute("UPDATE unverified_items SET network = 4 WHERE id = 3", [])
            .unwrap();
        assert_eq!(counts(&conn), vec![(0, 2, 2), (4, 2, 2)]);
        assert_eq!(source_count_check(&conn), 0);
        drop(conn);

        // Down.
        for side in ["lodestar.db-wal", "lodestar.db-shm"] {
            let _ = std::fs::remove_file(dir.path().join(side));
        }
        std::fs::copy(&snapshot, &path).unwrap();
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..20]).unwrap();
        assert_eq!(version(&conn), 20);
        let objects: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name IN ('unverified_source_counts',
                     'unverified_items_source', 'unverified_items_last',
                     'unverified_source_counted')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(objects, 0, "no V21 object in a V20 store");
        conn.execute("DELETE FROM unverified_items WHERE id = 3", [])
            .unwrap();
        insert(&conn, 6, 0, 1, &[0x66; 20]);

        // Up again.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..21]).unwrap();
        assert_eq!(version(&conn), 21);
        assert_eq!(counts(&conn), vec![(0, 1, 3), (4, 2, 1)]);
        assert_eq!(source_count_check(&conn), 0);
    }

    /// Sources whose kept count isn't their `count(*)`, either way round.
    fn source_count_check(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT (SELECT count(*) FROM unverified_source_counts c WHERE n != (
                         SELECT count(*) FROM unverified_items u
                         WHERE u.network = c.network AND u.source_id = c.source_id))
                  + (SELECT count(*) FROM (
                         SELECT network, source_id FROM unverified_items
                         GROUP BY network, source_id) g
                     WHERE NOT EXISTS (SELECT 1 FROM unverified_source_counts c
                         WHERE c.network = g.network AND c.source_id = g.source_id))",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// Networks whose kept count isn't their `count(*)`.
    fn count_check(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT count(*) FROM unverified_counts c WHERE n != (
                 SELECT count(*) FROM unverified_items u WHERE u.network = c.network)",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// V16's cost on a big store (X-unverified-cap-index): a V15 store of
    /// 1M BitTorrent and 1M usenet unverified items, with and without the
    /// pre-migration snapshot. Run with `cargo test --release -p
    /// lodestar-store --lib v16_migration_time -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement; writes a ~500 MB store"]
    fn v16_migration_time_on_a_2m_item_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..15]).unwrap();
        conn.execute_batch(
            "BEGIN;
             INSERT INTO sources (id, plugin, version, state, added_at)
                 VALUES (1, 'prowlarr', '1', 0, 0);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000000)
             INSERT INTO unverified_items (id, network, key, source_id, sources, flags, claims,
                 first_at, last_at)
             SELECT i, CASE WHEN i <= 1000000 THEN 0 ELSE 4 END,
                 randomblob(CASE WHEN i <= 1000000 THEN 20 ELSE 32 END), 1, 2, 3,
                 randomblob(150), 0, 0 FROM n;
             UPDATE id_seq SET next = 2000001;
             COMMIT;",
        )
        .unwrap();
        let bytes = std::fs::metadata(&path).unwrap().len();
        let t = std::time::Instant::now();
        migrate_with(&mut conn, Some(&path), MIGRATIONS).unwrap();
        let with_snapshot = t.elapsed();
        assert_eq!(count_check(&conn), 0);
        let mut bare = Connection::open(dir.path().join("lodestar.pre-v16.db")).unwrap();
        configure(&bare, 0).unwrap();
        let t = std::time::Instant::now();
        migrate_with(&mut bare, None, MIGRATIONS).unwrap();
        let alone = t.elapsed();
        eprintln!(
            "2M unverified items, {} MB: V16 with snapshot {with_snapshot:?}, migration alone {alone:?}",
            bytes / 1_000_000
        );
    }

    /// `n` torrents with a file list each, ids 1..=n, as a crawl stores
    /// them (V14+ stores).
    fn fill_torrents(conn: &Connection, n: i64) {
        conn.execute_batch(&format!(
            "BEGIN;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {n})
             INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at, sources)
             SELECT i, randomblob(20), 'Some.Release.Name.2024.1080p.WEB-DL.x264-GROUP.' || i,
                 i, 16384, 1, 1, 100, 0, 0, 0, 0, 1 FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {n})
             INSERT INTO torrent_files (torrent_id, codec, data) SELECT i, 0, randomblob(150) FROM n;
             UPDATE id_seq SET next = {n} + 1;
             COMMIT;"
        ))
        .unwrap();
    }

    fn schema_of(conn: &Connection) -> Vec<(String, String)> {
        let mut stmt = conn
            .prepare(
                "SELECT name, sql FROM sqlite_schema WHERE sql IS NOT NULL
                 AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// V17 on a V16 store with data, then down and up again (WK-12):
    /// - up: it runs once, keeps every row, takes the pre-V17 snapshot,
    ///   and leaves `torrent_worker` empty (no backfill); a fresh store
    ///   ends with the same schema;
    /// - down: the update rollback restores the snapshot, a V16 store,
    ///   which a V16 build opens and writes;
    /// - up again: V17 runs on what that left, with a second snapshot.
    #[test]
    fn v17_upgrades_a_v16_store_and_comes_back_after_a_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..16]).unwrap();
        fill_torrents(&conn, 50);
        let count = |conn: &Connection, table: &str| -> i64 {
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };

        // Up.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..17]).unwrap();
        assert_eq!(version(&conn), 17);
        let snapshot = dir.path().join("lodestar.pre-v17.db");
        assert!(snapshot.exists(), "pre-V17 snapshot");
        assert_eq!(count(&conn, "torrents"), 50);
        assert_eq!(count(&conn, "torrent_files"), 50);
        assert_eq!(count(&conn, "torrent_worker"), 0, "no backfill");
        let mut fresh = Connection::open_in_memory().unwrap();
        migrate_with(&mut fresh, None, &MIGRATIONS[..17]).unwrap();
        assert_eq!(schema_of(&fresh), schema_of(&conn));
        conn.execute(
            "INSERT INTO torrent_worker (torrent_id, worker) VALUES (1, 7), (2, 9)",
            [],
        )
        .unwrap();
        // Rows go with their torrent.
        conn.execute("DELETE FROM torrents WHERE id = 2", [])
            .unwrap();
        assert_eq!(count(&conn, "torrent_worker"), 1);
        // Once only.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..17]).unwrap();
        assert!(!dir.path().join("lodestar.pre-v17.1.db").exists());
        drop(conn);

        // Down: the snapshot replaces the store, and a V16 build runs on it.
        for side in ["lodestar.db-wal", "lodestar.db-shm"] {
            let _ = std::fs::remove_file(dir.path().join(side));
        }
        std::fs::copy(&snapshot, &path).unwrap();
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..16]).unwrap();
        assert_eq!(version(&conn), 16);
        assert_eq!(count(&conn, "torrents"), 50, "the snapshot's rows");
        let objects: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'torrent_worker%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(objects, 0, "no V17 object in a V16 store");
        conn.execute("DELETE FROM torrents WHERE id = 3", [])
            .unwrap();

        // Up again.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..17]).unwrap();
        assert_eq!(version(&conn), 17);
        assert!(dir.path().join("lodestar.pre-v17.1.db").exists());
        assert_eq!(count(&conn, "torrents"), 49);
        assert_eq!(count(&conn, "torrent_worker"), 0);
    }

    /// V18 on a V17 store with data, then down and up again
    /// (X-filter03-fix-b):
    /// - up: it runs once, keeps every row, takes the pre-V18 snapshot,
    ///   gives a row to each torrent already waiting to be judged, and a
    ///   fresh store ends with the same schema; rows go with their torrent;
    /// - down: the update rollback restores the snapshot, a V17 store,
    ///   which a V17 build opens and writes;
    /// - up again: V18 runs on what that left, with a second snapshot.
    #[test]
    fn v18_upgrades_a_v17_store_and_comes_back_after_a_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..17]).unwrap();
        fill_torrents(&conn, 50);
        conn.execute(
            "UPDATE torrents SET flags = flags | ?1 WHERE id IN (4, 9)",
            [crate::flags::LIST_PENDING],
        )
        .unwrap();
        conn.execute(
            "UPDATE torrents SET flags = flags | ?1 WHERE id = 5",
            [crate::flags::HIDDEN],
        )
        .unwrap();
        let count = |conn: &Connection, table: &str| -> i64 {
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };

        // Up.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..18]).unwrap();
        assert_eq!(version(&conn), 18);
        let snapshot = dir.path().join("lodestar.pre-v18.db");
        assert!(snapshot.exists(), "pre-V18 snapshot");
        assert_eq!(count(&conn, "torrents"), 50);
        assert_eq!(count(&conn, "torrent_files"), 50);
        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM list_pending ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(ids, [4, 9], "the torrents already waiting");
        let kept: Vec<i64> = conn
            .prepare("SELECT id FROM torrents WHERE flags & ?1 != 0 ORDER BY id")
            .unwrap()
            .query_map([crate::flags::MARKS_KEPT], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(kept, [5], "a mark from before keeps");
        let mut fresh = Connection::open_in_memory().unwrap();
        migrate_with(&mut fresh, None, &MIGRATIONS[..18]).unwrap();
        assert_eq!(schema_of(&fresh), schema_of(&conn));
        conn.execute("DELETE FROM torrents WHERE id = 4", [])
            .unwrap();
        assert_eq!(
            count(&conn, "list_pending"),
            1,
            "a row goes with its torrent"
        );
        // Once only.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..18]).unwrap();
        assert!(!dir.path().join("lodestar.pre-v18.1.db").exists());
        drop(conn);

        // Down: the snapshot replaces the store, and a V17 build runs on it.
        for side in ["lodestar.db-wal", "lodestar.db-shm"] {
            let _ = std::fs::remove_file(dir.path().join(side));
        }
        std::fs::copy(&snapshot, &path).unwrap();
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..17]).unwrap();
        assert_eq!(version(&conn), 17);
        assert_eq!(count(&conn, "torrents"), 50, "the snapshot's rows");
        let objects: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'list_pending%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(objects, 0, "no V18 object in a V17 store");
        conn.execute("DELETE FROM torrents WHERE id = 3", [])
            .unwrap();

        // Up again.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..18]).unwrap();
        assert_eq!(version(&conn), 18);
        assert!(dir.path().join("lodestar.pre-v18.1.db").exists());
        assert_eq!(count(&conn, "torrents"), 49);
        assert_eq!(count(&conn, "list_pending"), 2);
    }

    /// V19 on a V18 store with data, then down and up again
    /// (X-filter03-fix-c):
    /// - up: it runs once, keeps every row, takes the pre-V19 snapshot and
    ///   records the pairs of the stored hybrids this node fetched and
    ///   verified (no import, partial file list or remote worker's row),
    ///   and a fresh store ends with the same schema;
    /// - down: the update rollback restores the snapshot, a V18 store,
    ///   which a V18 build opens and writes;
    /// - up again: the snapshot opens as a store of this build, with a
    ///   second snapshot.
    #[test]
    fn v19_upgrades_a_v18_store_and_comes_back_after_a_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..18]).unwrap();
        fill_torrents(&conn, 50);
        // Hybrids: a fetched one, an imported one, a partial one and a
        // remote worker's; and a pure v2 one, whose two forms are one.
        for (id, fl) in [
            (1, 0),
            (2, crate::flags::IMPORTED),
            (3, crate::flags::FILES_PARTIAL),
            (4, crate::flags::REMOTE_UNVERIFIED),
        ] {
            conn.execute(
                "UPDATE torrents SET info_hash_v2 = randomblob(32), flags = ?2 WHERE id = ?1",
                [id, fl],
            )
            .unwrap();
        }
        conn.execute(
            "UPDATE torrents SET info_hash_v2 = CAST(info_hash || randomblob(12) AS BLOB) WHERE id = 5",
            [],
        )
        .unwrap();
        let count = |conn: &Connection, table: &str| -> i64 {
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };

        // Up.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..19]).unwrap();
        assert_eq!(version(&conn), 19);
        let snapshot = dir.path().join("lodestar.pre-v19.db");
        assert!(snapshot.exists(), "pre-V19 snapshot");
        assert_eq!(count(&conn, "torrents"), 50);
        let paired: Vec<i64> = conn
            .prepare(
                "SELECT t.id FROM swarm_pairs p
                 JOIN torrents t ON t.info_hash = p.v1 AND substr(t.info_hash_v2, 1, 20) = p.v2",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(paired, [1], "only the hybrid fetched and verified here");
        assert_eq!(count(&conn, "floor_lists_delta"), 0);
        let mut fresh = Connection::open_in_memory().unwrap();
        migrate_with(&mut fresh, None, &MIGRATIONS[..19]).unwrap();
        assert_eq!(schema_of(&fresh), schema_of(&conn));
        // Once only.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..19]).unwrap();
        assert!(!dir.path().join("lodestar.pre-v19.1.db").exists());
        drop(conn);

        // Down: the snapshot replaces the store, and a V18 build runs on it.
        for side in ["lodestar.db-wal", "lodestar.db-shm"] {
            let _ = std::fs::remove_file(dir.path().join(side));
        }
        std::fs::copy(&snapshot, &path).unwrap();
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..18]).unwrap();
        assert_eq!(version(&conn), 18);
        assert_eq!(count(&conn, "torrents"), 50, "the snapshot's rows");
        let objects: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema
                 WHERE name LIKE 'swarm_pairs%' OR name LIKE 'paired_%'
                    OR name LIKE 'floor_lists_delta%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(objects, 0, "no V19 object in a V18 store");
        conn.execute("DELETE FROM torrents WHERE id = 3", [])
            .unwrap();
        drop(conn);
        // The V18 snapshot opens as a store of this build too.
        drop(crate::Store::open(&path, crate::StoreConfig::default()).unwrap());
        let conn = Connection::open(&path).unwrap();

        // Up again: on that open, to this build's latest.
        assert_eq!(version(&conn), MIGRATIONS.last().unwrap().0);
        assert!(dir.path().join("lodestar.pre-v19.1.db").exists());
        assert_eq!(count(&conn, "torrents"), 49);
        assert_eq!(count(&conn, "swarm_pair_keys"), 2, "one pair, keyed");
    }

    #[test]
    fn v20_upgrades_a_v19_store_and_comes_back_after_a_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..19]).unwrap();
        fill_torrents(&conn, 20);
        conn.execute_batch(
            "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                 VALUES (zeroblob(20), 'CS-2a', x'01', 1, 99);
             INSERT INTO cs_hashes (hash, origin, added_at) VALUES (randomblob(20), 0, 1);
             INSERT INTO cs_sigs (sig, added_at) VALUES (7, 1);",
        )
        .unwrap();
        let count = |conn: &Connection, sql: &str| -> i64 {
            conn.query_row(sql, [], |r| r.get(0)).unwrap()
        };

        // Up: every row kept; a hold from before has no signature, and a
        // signature from before no CS-1 entry.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..20]).unwrap();
        assert_eq!(version(&conn), 20);
        let snapshot = dir.path().join("lodestar.pre-v20.db");
        assert!(snapshot.exists(), "pre-V20 snapshot");
        assert_eq!(count(&conn, "SELECT count(*) FROM torrents"), 20);
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM quarantine WHERE sig IS NULL AND sealed = x'01'"
            ),
            1
        );
        assert_eq!(count(&conn, "SELECT count(*) FROM cs_sigs"), 1);
        assert_eq!(count(&conn, "SELECT count(*) FROM cs_sig_hashes"), 0);
        let mut fresh = Connection::open_in_memory().unwrap();
        migrate_with(&mut fresh, None, &MIGRATIONS[..20]).unwrap();
        assert_eq!(schema_of(&fresh), schema_of(&conn));
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..20]).unwrap();
        assert!(!dir.path().join("lodestar.pre-v20.1.db").exists());
        drop(conn);

        // Down: the snapshot replaces the store, and a V19 build runs on it.
        for side in ["lodestar.db-wal", "lodestar.db-shm"] {
            let _ = std::fs::remove_file(dir.path().join(side));
        }
        std::fs::copy(&snapshot, &path).unwrap();
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..19]).unwrap();
        assert_eq!(version(&conn), 19);
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'cs_sig_hashes%'"
            ),
            0,
            "no V20 object in a V19 store"
        );
        conn.execute(
            "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                 VALUES (randomblob(20), 'CS-3a', NULL, 2, 99)",
            [],
        )
        .unwrap();
        drop(conn);
        // The V19 snapshot opens as a store of this build too.
        drop(crate::Store::open(&path, crate::StoreConfig::default()).unwrap());
        let conn = Connection::open(&path).unwrap();

        // Up again: on that open, through the latest.
        assert_eq!(version(&conn), latest_schema_version());
        assert!(dir.path().join("lodestar.pre-v20.1.db").exists());
        assert_eq!(
            count(&conn, "SELECT count(*) FROM quarantine WHERE sig IS NULL"),
            2
        );
    }

    /// V17's cost (WK-12) on V16 stores of 1M and 2M torrents with file
    /// lists, with and without the pre-migration snapshot. Run with
    /// `cargo test --release -p lodestar-store --lib v17_migration_time --
    /// --ignored --nocapture`.
    #[test]
    #[ignore = "measurement; writes ~300 and ~600 MB stores"]
    fn v17_migration_time_on_1m_and_2m_stores() {
        for n in [1_000_000, 2_000_000] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("lodestar.db");
            let mut conn = Connection::open(&path).unwrap();
            configure(&conn, 0).unwrap();
            migrate_with(&mut conn, Some(&path), &MIGRATIONS[..16]).unwrap();
            fill_torrents(&conn, n);
            let bytes = std::fs::metadata(&path).unwrap().len();
            let t = std::time::Instant::now();
            migrate_with(&mut conn, Some(&path), MIGRATIONS).unwrap();
            let with_snapshot = t.elapsed();
            let mut bare = Connection::open(dir.path().join("lodestar.pre-v17.db")).unwrap();
            configure(&bare, 0).unwrap();
            let t = std::time::Instant::now();
            migrate_with(&mut bare, None, MIGRATIONS).unwrap();
            let alone = t.elapsed();
            eprintln!(
                "{n} torrents, {} MB: V17 with snapshot {with_snapshot:?}, migration alone {alone:?}",
                bytes / 1_000_000
            );
        }
    }

    /// V15 on a V14 store with claims from an identify source and two
    /// others: it runs once, every row is kept and stamped 0, the pre-V15
    /// snapshot is taken, and the retention sweep then deletes only the
    /// rows of the source it's given (ENR-terms).
    #[test]
    fn v15_stamps_claims_and_the_sweep_takes_only_its_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..14]).unwrap();
        let blob = "01000000000000";
        conn.execute_batch(&format!(
            "INSERT INTO sources (id, plugin, version, state, added_at) VALUES
                 (0, 'dht', '1', 0, 0), (1, 'wikidata', '1', 0, 0), (2, 'feed', '1', 0, 0);
             INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count, file_count,
                 info_size, flags, discovered_at, metadata_at, last_seen_at, sources, first_source)
                 VALUES (7, x'{a}', 'a', 1, 1, 1, 1, 1, 0, 0, 0, 0, 1, 0),
                        (8, x'{b}', 'b', 1, 1, 1, 1, 1, 0, 0, 0, 0, 5, 0);
             UPDATE id_seq SET next = 9;
             INSERT INTO torrent_claims (torrent_id, source_id, flags, data) VALUES
                 (7, 0, 0, x'{blob}'), (7, 1, 0, x'{blob}'), (7, 2, 0, x'{blob}'),
                 (8, 1, 0, x'{blob}'), (8, 2, 1, x'{blob}');",
            a = "11".repeat(20),
            b = "33".repeat(20),
        ))
        .unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..15]).unwrap();
        assert_eq!(version(&conn), 15);
        assert!(dir.path().join("lodestar.pre-v15.db").exists());
        let count = |conn: &Connection, sql: &str| -> i64 {
            conn.query_row(sql, [], |r| r.get(0)).unwrap()
        };
        assert_eq!(count(&conn, "SELECT count(*) FROM torrent_claims"), 5);
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM torrent_claims WHERE stored_at = 0"
            ),
            5
        );
        // Once only: a second open finds it current and takes no snapshot.
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..15]).unwrap();
        assert_eq!(version(&conn), 15);
        assert!(!dir.path().join("lodestar.pre-v15.1.db").exists());
        drop(conn);

        let mut store = crate::Store::open(&path, crate::StoreConfig::default()).unwrap();
        let wikidata = crate::SourceId::new(1).unwrap();
        let mut gone = store
            .drop_claims_outside(wikidata, 1, i64::MAX, 100)
            .unwrap();
        gone.sort_unstable();
        assert_eq!(gone, vec![7, 8]);
        assert_eq!(store.claims_stored_at(7, wikidata).unwrap(), None);
        for (t, s) in [(7, 0), (7, 2), (8, 2)] {
            let s = crate::SourceId::new(s).unwrap();
            assert_eq!(store.claims_stored_at(t, s).unwrap(), Some(0), "{t}/{s:?}");
        }
        assert!(
            store
                .drop_claims_outside(wikidata, 1, i64::MAX, 100)
                .unwrap()
                .is_empty()
        );
    }

    /// V14 on a V13 store with data: every V13 row is kept, the pre-V14
    /// snapshot is taken, the new tables start empty, the id sequence is
    /// untouched, and V13's triggers still work beside V14's.
    #[test]
    fn v14_upgrades_a_v13_store_with_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..13]).unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO sources (id, plugin, version, state, added_at) VALUES (0, 'dht', '1', 0, 0);
             INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count, file_count,
                 info_size, flags, discovered_at, metadata_at, last_seen_at, sources, first_source)
                 VALUES (7, x'{t}', 'kept', 1, 1, 1, 1, 1, 0, 0, 0, 0, 1, 0);
             UPDATE id_seq SET next = 8;
             INSERT INTO import_sources (id, adapter, dataset, schema_sig)
                 VALUES (1, 'magnetico', x'01', x'02');
             INSERT INTO import_jobs (id, source, adapter_ver, contract_ver, phase, control,
                 options, created_at, updated_at) VALUES (1, 1, 1, 1, 2, 0, x'', 0, 0);
             INSERT INTO import_candidates (hash, job, name, missing, privacy, at)
                 VALUES (x'{c}', 1, CAST('cand' AS BLOB), 6, 0, 0);",
            t = "11".repeat(20),
            c = "22".repeat(20),
        ))
        .unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..14]).unwrap();
        assert_eq!(version(&conn), 14);
        assert!(
            dir.path().join("lodestar.pre-v14.db").exists(),
            "pre-V14 snapshot"
        );
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(count("SELECT count(*) FROM torrents"), 1);
        assert_eq!(count("SELECT count(*) FROM import_candidates"), 1);
        assert_eq!(count("SELECT next FROM id_seq"), 8);
        for table in ["unverified_items", "torrent_claims", "source_state"] {
            assert_eq!(
                count(&format!("SELECT count(*) FROM {table}")),
                0,
                "{table}"
            );
            let strict: i64 = conn
                .query_row(
                    "SELECT strict FROM pragma_table_list WHERE name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(strict, 1, "{table} is STRICT");
        }
        // V13's trigger and V14's fire on the same hold.
        conn.execute(
            "INSERT INTO unverified_items (id, network, key, source_id, sources, flags, claims,
                 first_at, last_at) VALUES (8, 0, ?1, 0, 1, 0, x'01000000000000', 0, 0)",
            [&[0x22u8; 20][..]],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-2', 0)",
            [&[0x22u8; 20][..]],
        )
        .unwrap();
        assert_eq!(count("SELECT count(*) FROM import_candidates"), 0);
        assert_eq!(count("SELECT count(*) FROM unverified_items"), 0);
        assert_eq!(count("SELECT count(*) FROM snapshot_deletions"), 1);
        assert_eq!(count("SELECT count(*) FROM pragma_foreign_key_check"), 0);
    }

    /// A fresh install of this build ends with the same schema as an
    /// upgrade from V14 or V15: the claims stamp, the unverified tier's
    /// network index, its kept counts and their triggers included.
    #[test]
    fn the_latest_schema_on_a_fresh_store_matches_an_upgraded_one() {
        let schema = |conn: &Connection| -> Vec<(String, String)> {
            let mut stmt = conn
                .prepare(
                    "SELECT name, sql FROM sqlite_schema WHERE sql IS NOT NULL
                     AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let mut fresh = Connection::open_in_memory().unwrap();
        migrate_with(&mut fresh, None, MIGRATIONS).unwrap();
        assert_eq!(version(&fresh), latest_schema_version());
        for from in [14, 15] {
            let mut upgraded = Connection::open_in_memory().unwrap();
            migrate_with(&mut upgraded, None, &MIGRATIONS[..from]).unwrap();
            migrate_with(&mut upgraded, None, MIGRATIONS).unwrap();
            assert_eq!(schema(&fresh), schema(&upgraded), "from V{from}");
        }
        for want in [
            "torrent_claims_stored",
            "unverified_items_network",
            "unverified_counts",
            "unverified_counted",
            "unverified_uncounted",
            "unverified_recounted",
            "unverified_source_counts",
            "unverified_items_source",
            "unverified_items_last",
            "unverified_source_counted",
            "unverified_source_uncounted",
            "unverified_source_recounted",
        ] {
            assert!(schema(&fresh).iter().any(|(n, _)| n == want), "{want}");
        }
    }

    /// A fresh install runs V1–V14 in order and ends with the same schema
    /// as an upgrade from V13.
    #[test]
    fn v14_on_a_fresh_store_matches_an_upgraded_one() {
        let schema = |conn: &Connection| -> Vec<(String, String)> {
            let mut stmt = conn
                .prepare(
                    "SELECT name, sql FROM sqlite_schema WHERE sql IS NOT NULL
                     AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let mut fresh = Connection::open_in_memory().unwrap();
        migrate_with(&mut fresh, None, &MIGRATIONS[..14]).unwrap();
        let mut upgraded = Connection::open_in_memory().unwrap();
        migrate_with(&mut upgraded, None, &MIGRATIONS[..13]).unwrap();
        migrate_with(&mut upgraded, None, &MIGRATIONS[..14]).unwrap();
        assert_eq!(version(&fresh), 14);
        assert_eq!(schema(&fresh), schema(&upgraded));
        let names: Vec<String> = schema(&fresh).into_iter().map(|(n, _)| n).collect();
        for want in [
            "unverified_items",
            "torrent_claims",
            "torrent_claims_source",
            "source_state",
            "unverified_tombstoned",
            "unverified_quarantined",
            "unverified_floored",
        ] {
            assert!(names.iter().any(|n| n == want), "{want}");
        }
        // No trigger on torrent inserts beyond V13's.
        let on_insert: i64 = fresh
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE type = 'trigger'
                 AND sql LIKE '%AFTER INSERT ON torrents%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(on_insert, 1, "only V13's import_candidate_stored");
    }

    /// SRC-1's measurement (`docs/decisions/2026-11-02-SRC-1.md`): V14 on
    /// a V13 store of 1M torrents, with and without the pre-migration
    /// snapshot. Run with `cargo test --release -p lodestar-store --lib
    /// v14_migration_time -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement; writes a ~300 MB store"]
    fn v14_migration_time_on_a_1m_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn, 0).unwrap();
        migrate_with(&mut conn, Some(&path), &MIGRATIONS[..13]).unwrap();
        conn.execute_batch(
            "BEGIN;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000000)
             INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at, sources)
             SELECT i, randomblob(20), 'Some.Release.Name.2024.1080p.WEB-DL.x264-GROUP.' || i,
                 i, 16384, 1, 1, 100, 0, 0, 0, 0, 1 FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000000)
             INSERT INTO torrent_files (torrent_id, codec, data) SELECT i, 0, randomblob(150) FROM n;
             UPDATE id_seq SET next = 1000001;
             COMMIT;",
        )
        .unwrap();
        let bytes = std::fs::metadata(&path).unwrap().len();
        let t = std::time::Instant::now();
        migrate_with(&mut conn, Some(&path), MIGRATIONS).unwrap();
        let with_snapshot = t.elapsed();
        // The migration alone, without the snapshot.
        let mut bare = Connection::open(dir.path().join("lodestar.pre-v14.db")).unwrap();
        configure(&bare, 0).unwrap();
        let t = std::time::Instant::now();
        migrate_with(&mut bare, None, MIGRATIONS).unwrap();
        let alone = t.elapsed();
        eprintln!(
            "1M torrents, {} MB: V14 with snapshot {with_snapshot:?}, migration alone {alone:?}",
            bytes / 1_000_000
        );
    }

    /// The stored-claims caps in V14's SQL are `claims`' own numbers.
    #[test]
    fn v14_claim_caps_match_the_encoding() {
        let caps = format!(
            "BETWEEN {} AND {}",
            crate::claims::encode(&Default::default(), 3).unwrap().len(),
            crate::claims::MAX_STORED
        );
        assert_eq!(V14.matches(&caps).count(), 2, "{caps}");
    }

    /// A crash mid-`VACUUM INTO` leaves only a `.tmp`, never a file under
    /// a snapshot's name; the next migration removes it and takes a whole
    /// snapshot. A snapshot that can't be written stops the migration.
    #[test]
    fn the_snapshot_is_written_aside_then_renamed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate_with(&mut conn, Some(&path), &FAKE[..1]).unwrap();
        let stale = dir.path().join("t.pre-v2.db.tmp");
        std::fs::write(&stale, b"half a snapshot").unwrap();
        migrate_with(&mut conn, Some(&path), FAKE).unwrap();
        assert!(!stale.exists());
        let snap = Connection::open(dir.path().join("t.pre-v2.db")).unwrap();
        assert_eq!(version(&snap), 1);
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
        assert_eq!(latest_schema_version(), MIGRATIONS.len() as i64);

        // The .tmp can't be written (a folder stands in its way): no
        // snapshot appears and nothing migrates.
        let path = dir.path().join("u.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate_with(&mut conn, Some(&path), &FAKE[..1]).unwrap();
        std::fs::create_dir(dir.path().join("u.pre-v2.db.tmp")).unwrap();
        std::fs::write(dir.path().join("u.pre-v2.db.tmp").join("x"), b"x").unwrap();
        assert!(migrate_with(&mut conn, Some(&path), FAKE).is_err());
        assert!(!dir.path().join("u.pre-v2.db").exists());
        assert_eq!(version(&conn), 1);
    }

    #[test]
    fn existing_snapshot_does_not_block_migration() {
        // A migration that failed after its snapshot leaves the file behind;
        // the retry must still be able to snapshot and migrate.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate_with(&mut conn, Some(&path), &FAKE[..1]).unwrap();
        std::fs::write(dir.path().join("t.pre-v2.db"), b"older snapshot").unwrap();
        migrate_with(&mut conn, Some(&path), FAKE).unwrap();
        assert_eq!(version(&conn), 2);
        assert_eq!(
            std::fs::read(dir.path().join("t.pre-v2.db")).unwrap(),
            b"older snapshot",
            "existing snapshots are never overwritten"
        );
        let backup = Connection::open(dir.path().join("t.pre-v2.1.db")).unwrap();
        assert_eq!(version(&backup), 1);
    }

    /// [`migrate_with`] with the free space read by `free`.
    fn migrate_reading(
        conn: &mut Connection,
        path: &Path,
        migrations: &[(i64, &str)],
        free: impl Fn(&Path) -> Option<u64>,
    ) -> Result<()> {
        migrate_creating(conn, Some(path), migrations, None, &free)
    }

    /// The bytes `VACUUM INTO` copies from `conn`'s store.
    fn snapshot_size(conn: &Connection) -> u64 {
        let pragma = |name: &str| -> u64 {
            conn.pragma_query_value(None, name, |r| r.get::<_, i64>(0))
                .unwrap()
                .try_into()
                .unwrap()
        };
        (pragma("page_count") - pragma("freelist_count")) * pragma("page_size")
    }

    fn snapshot_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains(".pre-v"))
            .collect();
        names.sort();
        names
    }

    fn set_time(path: &Path, secs: u64) {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }

    /// X-aud-snapshot-space: with less free than the snapshot and the
    /// margin, the migration refuses with both figures and writes nothing;
    /// with exactly that much, or a free space that can't be read, it
    /// migrates. The reading is of the store's own folder.
    #[test]
    fn a_migration_without_room_for_its_snapshot_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate_with(&mut conn, Some(&path), &FAKE[..1]).unwrap();
        conn.execute_batch("INSERT INTO a (x) VALUES (1), (2), (3);")
            .unwrap();
        let needed = snapshot_size(&conn) + SNAPSHOT_MARGIN;
        assert!(needed > SNAPSHOT_MARGIN);

        let asked = std::sync::Mutex::new(Vec::new());
        let err = migrate_reading(&mut conn, &path, FAKE, |d| {
            asked.lock().unwrap().push(d.to_path_buf());
            Some(needed - 1)
        })
        .unwrap_err();
        assert_eq!(*asked.lock().unwrap(), [dir.path().to_path_buf()]);
        match &err {
            Error::NoSpaceForSnapshot {
                dir: d,
                needed: n,
                free,
            } => {
                assert_eq!(d, dir.path());
                assert_eq!((*n, *free), (needed, needed - 1));
            }
            other => panic!("{other:?}"),
        }
        let text = err.to_string();
        assert!(
            text.contains(&format!("{} MiB free", needed.div_ceil(1 << 20)))
                && text.contains(&format!("which has {} MiB", (needed - 1) >> 20))
                && text.contains(&dir.path().display().to_string()),
            "{text}"
        );
        assert_eq!(version(&conn), 1, "nothing migrated");
        assert!(
            snapshot_names(dir.path()).is_empty(),
            "no snapshot, no .tmp"
        );

        migrate_reading(&mut conn, &path, FAKE, |_| Some(needed)).unwrap();
        assert_eq!(version(&conn), 2);
        assert_eq!(snapshot_names(dir.path()), ["t.pre-v2.db"]);

        // A crashed snapshot's `.tmp` is gone before the free space is
        // read, so the space it held counts.
        let path = dir.path().join("w.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate_with(&mut conn, Some(&path), &FAKE[..1]).unwrap();
        let stale = dir.path().join("w.pre-v2.db.tmp");
        std::fs::write(&stale, b"half a snapshot").unwrap();
        let seen = std::sync::Mutex::new(None);
        migrate_reading(&mut conn, &path, FAKE, |_| {
            *seen.lock().unwrap() = Some(stale.exists());
            None
        })
        .unwrap();
        assert_eq!(*seen.lock().unwrap(), Some(false));
        assert_eq!(version(&conn), 2);

        // A free space that can't be read makes no check.
        let other = dir.path().join("u.db");
        let mut conn = Connection::open(&other).unwrap();
        migrate_with(&mut conn, Some(&other), &FAKE[..1]).unwrap();
        migrate_reading(&mut conn, &other, FAKE, |_| None).unwrap();
        assert_eq!(version(&conn), 2);
    }

    /// The store's free pages aren't copied by `VACUUM INTO`, so they
    /// aren't counted.
    #[test]
    fn a_snapshot_needs_room_for_the_pages_in_use_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate_with(&mut conn, Some(&path), &FAKE[..1]).unwrap();
        conn.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
             INSERT INTO a (x) SELECT i FROM n;
             DELETE FROM a;",
        )
        .unwrap();
        let free_pages: i64 = conn
            .pragma_query_value(None, "freelist_count", |r| r.get(0))
            .unwrap();
        assert!(free_pages > 10, "{free_pages}");
        let needed = snapshot_size(&conn) + SNAPSHOT_MARGIN;
        migrate_reading(&mut conn, &path, FAKE, |_| Some(needed)).unwrap();
        assert_eq!(version(&conn), 2);
    }

    /// X-aud-snapshot-space: once a migration commits, it leaves at most
    /// [`crate::snapshots::KEEP_PRE_MIGRATION`] pre-migration snapshots,
    /// superseded repeats and then the oldest going first, and the one it
    /// took kept; a migration that fails removes none.
    #[test]
    fn a_migration_keeps_only_the_newest_snapshots() {
        assert_eq!(crate::snapshots::KEEP_PRE_MIGRATION, 3);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate_with(&mut conn, Some(&path), &FAKE[..1]).unwrap();
        // Earlier migrations' snapshots.
        let older = [
            ("t.pre-v1.db", 100),
            ("t.pre-v1.1.db", 200),
            ("t.pre-v2.db", 300),
        ];
        for (name, at) in older {
            std::fs::write(dir.path().join(name), b"older snapshot").unwrap();
            set_time(&dir.path().join(name), at);
        }
        std::fs::write(dir.path().join("t.pre-v1.db-wal"), b"side").unwrap();

        let broken: &[(i64, &str)] = &[FAKE[0], (2, "CREATE TABLE a (x);")];
        assert!(migrate_with(&mut conn, Some(&path), broken).is_err());
        assert_eq!(version(&conn), 1);
        assert_eq!(
            snapshot_names(dir.path()),
            [
                "t.pre-v1.1.db",
                "t.pre-v1.db",
                "t.pre-v1.db-wal",
                "t.pre-v2.1.db",
                "t.pre-v2.db"
            ],
            "a failed migration removes nothing"
        );

        migrate_with(&mut conn, Some(&path), FAKE).unwrap();
        assert_eq!(version(&conn), 2);
        // Four older, the new one: two go. All but `t.pre-v1.1.db` are
        // superseded by a later repeat of their migration, so the two
        // oldest of those go, side file and all; `t.pre-v2.1.db`, the
        // failed try's, was taken just now, so it's newer than the rest.
        assert_eq!(
            snapshot_names(dir.path()),
            ["t.pre-v1.1.db", "t.pre-v2.1.db", "t.pre-v2.2.db"]
        );
        let taken = Connection::open(dir.path().join("t.pre-v2.2.db")).unwrap();
        assert_eq!(version(&taken), 1);
    }

    /// Opens `path` from `n` threads at once (a barrier lines them up),
    /// returning each open's result.
    fn open_at_once(path: &Path, n: usize) -> Vec<Result<()>> {
        let start = std::sync::Arc::new(std::sync::Barrier::new(n));
        let opens: Vec<_> = (0..n)
            .map(|_| {
                let (path, start) = (path.to_path_buf(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    crate::Store::open(&path, crate::StoreConfig::default()).map(drop)
                })
            })
            .collect();
        opens.into_iter().map(|t| t.join().unwrap()).collect()
    }

    /// Every table, index, trigger and view, by kind and name.
    fn objects(conn: &Connection) -> Vec<(String, String)> {
        let mut stmt = conn
            .prepare(
                "SELECT type, name FROM sqlite_master
                 WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn versions(conn: &Connection) -> Vec<i64> {
        let mut stmt = conn
            .prepare("SELECT version FROM schema_migrations ORDER BY version")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The schema a single open creates, to compare a raced one with.
    fn reference() -> Vec<(String, String)> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ref.db");
        drop(crate::Store::open(&path, crate::StoreConfig::default()).unwrap());
        objects(&Connection::open(&path).unwrap())
    }

    /// X-store-migrate-race: connections that open a new database at once
    /// all succeed. One creates the schema; the others wait for its lock,
    /// then find it current. Every migration ran once.
    #[test]
    fn a_new_store_opened_at_once_is_created_once() {
        let want = reference();
        let all: Vec<i64> = MIGRATIONS.iter().map(|(v, _)| *v).collect();
        for _ in 0..12 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            for open in open_at_once(&path, 8) {
                open.unwrap();
            }
            let conn = Connection::open(&path).unwrap();
            assert_eq!(version(&conn), latest_schema_version());
            assert_eq!(versions(&conn), all);
            assert_eq!(objects(&conn), want);
            assert_eq!(fresh_marker(&conn).as_deref(), Some("1"));
        }
    }

    /// The same for an upgrade: connections that open an older store at
    /// once all succeed, the migrations run once, and one snapshot is
    /// taken, not one per connection.
    #[test]
    fn an_older_store_opened_at_once_is_upgraded_once() {
        let want = reference();
        let all: Vec<i64> = MIGRATIONS.iter().map(|(v, _)| *v).collect();
        for _ in 0..6 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            {
                let mut old = Connection::open(&path).unwrap();
                configure(&old, 0).unwrap();
                migrate_with(&mut old, Some(&path), &MIGRATIONS[..13]).unwrap();
            }
            for open in open_at_once(&path, 8) {
                open.unwrap();
            }
            let conn = Connection::open(&path).unwrap();
            assert_eq!(versions(&conn), all);
            assert_eq!(objects(&conn), want);
            assert_eq!(fresh_marker(&conn), None, "an upgraded store isn't fresh");
            let snapshots: Vec<String> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n.contains(".pre-v"))
                .collect();
            assert_eq!(snapshots, ["t.pre-v14.db"]);
            assert_eq!(
                version(&Connection::open(dir.path().join("t.pre-v14.db")).unwrap()),
                13
            );
        }
    }

    /// A connection that waits past its busy timeout for another's lock
    /// gets SQLite's busy error, not a corrupt store or a failed migration,
    /// and changes nothing; once the lock is free it migrates. Both
    /// connections are set up as the store sets one up (`configure`, so in
    /// WAL; X-store-busy-nits).
    #[test]
    fn a_migration_that_cant_get_the_lock_says_busy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut holder = Connection::open(&path).unwrap();
        configure(&holder, 0).unwrap();
        migrate_with(&mut holder, Some(&path), &FAKE[..1]).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();

        let mut waiter = Connection::open(&path).unwrap();
        configure(&waiter, 0).unwrap();
        let mode: String = waiter
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal", "as the store runs");
        // Shorter than the store's own, so the test doesn't wait 5 s.
        waiter
            .busy_timeout(std::time::Duration::from_millis(50))
            .unwrap();
        let e = migrate_with(&mut waiter, Some(&path), FAKE).unwrap_err();
        assert!(e.is_busy(), "{e:?}");
        match e {
            Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)) => {
                assert_eq!(e.code, rusqlite::ErrorCode::DatabaseBusy, "{e}");
            }
            other => panic!("expected SQLite's busy error, got {other:?}"),
        }
        assert!(!dir.path().join("t.pre-v2.db").exists(), "no snapshot");

        holder.execute_batch("ROLLBACK").unwrap();
        assert_eq!(version(&holder), 1, "nothing migrated");
        migrate_with(&mut waiter, Some(&path), FAKE).unwrap();
        assert_eq!(version(&waiter), 2);
    }

    /// X-flake-store-migrate-race: switching to WAL waits for another
    /// connection's lock through the busy timeout, where the bare pragma
    /// failed at once (a read upgraded to a write), and says busy only once
    /// the timeout has run out. A store already in WAL isn't switched
    /// again, so a writer elsewhere doesn't hold it up.
    #[test]
    fn switching_to_wal_honours_the_busy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let holder = Connection::open(&path).unwrap();
        holder
            .execute_batch("CREATE TABLE t (x INTEGER); BEGIN IMMEDIATE;")
            .unwrap();
        let waiter = Connection::open(&path).unwrap();
        let timeout = std::time::Duration::from_millis(200);
        waiter.busy_timeout(timeout).unwrap();
        let started = std::time::Instant::now();
        let e = use_wal(&waiter).unwrap_err();
        assert!(e.is_busy(), "{e}");
        // Half: Windows can wake a little early, and the bare pragma
        // failed after microseconds.
        assert!(
            started.elapsed() >= timeout / 2,
            "waited {:?}",
            started.elapsed()
        );

        holder.execute_batch("ROLLBACK").unwrap();
        use_wal(&waiter).unwrap();
        let mode = |c: &Connection| -> String {
            c.pragma_query_value(None, "journal_mode", |r| r.get(0))
                .unwrap()
        };
        assert_eq!(mode(&waiter), "wal");

        // In WAL now: a write transaction elsewhere doesn't stop a new
        // connection's switch, which has nothing left to do.
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let late = Connection::open(&path).unwrap();
        late.busy_timeout(timeout).unwrap();
        use_wal(&late).unwrap();
        assert_eq!(mode(&late), "wal");
        holder.execute_batch("ROLLBACK").unwrap();
    }

    /// X-store-wal-nits: where SQLite can't use WAL it keeps the old mode
    /// without an error; the store refuses to open rather than run without
    /// WAL. A store in memory reports `memory`, and opens.
    #[test]
    fn a_folder_that_cant_use_wal_is_refused() {
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let uri = format!("file:{}?vfs=unix-none", dir.path().join("t.db").display());
            let conn = Connection::open_with_flags(
                &uri,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                    | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                    | rusqlite::OpenFlags::SQLITE_OPEN_URI,
            )
            .unwrap();
            match use_wal(&conn) {
                Err(e @ Error::WalUnavailable) => assert!(e.to_string().contains("WAL"), "{e}"),
                other => panic!("expected a refusal, got {other:?}"),
            }
        }
        let memory = Connection::open_in_memory().unwrap();
        use_wal(&memory).unwrap();
        crate::Store::open_in_memory(crate::StoreConfig::default()).unwrap();
    }

    /// The other platforms' side of `a_folder_that_cant_use_wal_is_refused`
    /// (whose refusal runs on Unix only): a store in an ordinary local
    /// folder passes the check and is in WAL, so the check never refuses a
    /// normal install. Windows has no VFS that keeps another mode.
    #[test]
    fn an_ordinary_folder_passes_the_wal_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let conn = Connection::open(&path).unwrap();
        use_wal(&conn).unwrap();
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        drop(conn);
        drop(crate::Store::open(&path, crate::StoreConfig::default()).unwrap());
    }
}
