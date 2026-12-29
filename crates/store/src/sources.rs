//! Source provenance, the shared id sequence and the persisted fetch queue
//! (architecture §5, §18.5).

use lodestar_metainfo::InfoHash;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, Result, Store, queue_log};

/// `torrents.sources` is a u64 bitset, so there are at most 64 sources.
/// Ids are never reused, even after a purge.
pub const MAX_SOURCES: u8 = 64;

/// A registered source plugin (`sources.id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceId(u8);

impl SourceId {
    pub const fn new(id: u8) -> Option<SourceId> {
        if id < MAX_SOURCES {
            Some(SourceId(id))
        } else {
            None
        }
    }

    pub const fn get(self) -> u8 {
        self.0
    }

    /// This source's bit in `torrents.sources`, as SQLite stores it.
    pub(crate) fn bit(self) -> i64 {
        (1u64 << self.0) as i64
    }

    pub(crate) fn from_sql(v: i64) -> Result<SourceId> {
        u8::try_from(v)
            .ok()
            .and_then(SourceId::new)
            .ok_or(Error::Corrupt("source id out of range"))
    }
}

/// A source's lifecycle state (§18.1). Values are persisted: append only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceState {
    Enabled = 0,
    Paused = 1,
    /// Off, data kept.
    Disabled = 2,
    /// Off, and its exclusive items and claims removed.
    Purged = 3,
}

impl SourceState {
    fn from_sql(v: i64) -> Result<SourceState> {
        Ok(match v {
            0 => SourceState::Enabled,
            1 => SourceState::Paused,
            2 => SourceState::Disabled,
            3 => SourceState::Purged,
            _ => return Err(Error::Corrupt("unknown source state")),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRow {
    pub id: SourceId,
    pub plugin: String,
    pub version: String,
    pub state: SourceState,
    pub added_at: i64,
}

/// A key waiting for metadata. Peers aren't kept: addresses are transient
/// (§18.7) and stale after a restart anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuedKey {
    pub info_hash: InfoHash,
    pub source: SourceId,
    /// Discovery hour, for cohort attribution (§7).
    pub cohort: i64,
    pub strategy: u8,
    pub priority: u8,
    pub attempts: u16,
    /// Found only through a private source: never sent to public peer
    /// finding (§18.7, BEP 27).
    pub private_source: bool,
    /// The remote worker that held the key's lease when it was saved, and
    /// its token (X-cluster-reconcile-keys); `None` for the built-in
    /// worker's keys and keys waiting for a re-grant.
    pub held: Option<QueueHolder>,
}

/// A saved key's remote holder and lease token: a fencing number, not a
/// credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueHolder {
    pub worker: u32,
    pub token: u64,
}

const QUEUE_PRIVATE: i64 = 1;

/// Takes the next id from the shared sequence. Call inside the writer's
/// transaction so a rollback returns it.
pub(crate) fn next_id(conn: &Connection) -> Result<i64> {
    Ok(conn
        .prepare_cached("UPDATE id_seq SET next = next + 1 RETURNING next - 1")?
        .query_row([], |r| r.get(0))?)
}

/// The bits of every source that's disabled or purged: what [`Store::write`]
/// and [`Store::promote`] never write (SRC-14b). One query over at most 64
/// rows; call it inside the write's transaction, so a purge (which
/// disables first) and the write can't interleave.
pub(crate) fn stopped_mask(conn: &Connection) -> Result<u64> {
    let mut stmt = conn.prepare_cached("SELECT id FROM sources WHERE state IN (?1, ?2)")?;
    let ids = stmt.query_map(
        params![SourceState::Disabled as i64, SourceState::Purged as i64],
        |r| r.get::<_, i64>(0),
    )?;
    let mut mask = 0u64;
    for id in ids {
        mask |= SourceId::from_sql(id?)?.bit() as u64;
    }
    Ok(mask)
}

/// The bits of every purged source: nothing is counted or queued for one.
/// Call it inside the write's transaction, as [`stopped_mask`].
pub(crate) fn purged_mask(conn: &Connection) -> Result<u64> {
    let mut stmt = conn.prepare_cached("SELECT id FROM sources WHERE state = ?1")?;
    let ids = stmt.query_map([SourceState::Purged as i64], |r| r.get::<_, i64>(0))?;
    let mut mask = 0;
    for id in ids {
        mask |= 1u64 << SourceId::from_sql(id?)?.get();
    }
    Ok(mask)
}

/// Where a source's consent record lives in `settings`: this, then the
/// plugin's manifest id. Its text is the sources crate's to encode.
const CONSENT_KEY: &str = "sources.consent.";
/// Where a source's sealed credentials live in `settings`: this, the
/// plugin's manifest id, `/`, then the credential's name. The value is the
/// sealed blob; the key file that opens it is outside the database.
pub(crate) const SECRET_KEY: &str = "sources.secret.";

/// A source's own settings beyond its state and priority (§18.4), each
/// kept in `settings` under its prefix, then the plugin's manifest id.
/// Their text is the pipeline's to encode. A purge drops them with the
/// consent record and credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceSetting {
    /// How its traffic leaves (direct, or a SOCKS5 proxy).
    Egress,
    /// The daily windows it may run in.
    Schedule,
    /// Its concurrency, in the plugin's own unit.
    Agents,
    /// The plugin's own settings, as its settings form saves them (JSON
    /// under its `config_schema`), read when it's built at start.
    Config,
}

/// What [`Store::change_source`] writes to one source.
#[derive(Default)]
pub struct SourceWrites<'a> {
    /// Each set (`Some`) or reset to the plugin's default (`None`).
    pub settings: &'a [(SourceSetting, Option<&'a str>)],
    /// Sealed credentials to store, by name.
    pub secrets_set: &'a [(&'a str, &'a [u8])],
    /// The names of credentials to remove.
    pub secrets_remove: &'a [&'a str],
    /// The source's state from here. Turning one on is
    /// [`Store::enable_source`]'s, which checks for a purge under way.
    pub state: Option<SourceState>,
    /// A settings row outside the source's own (its key and value): who
    /// wrote its address, say.
    pub row: Option<(&'a str, &'a str)>,
}

// Settings and sealed credentials: neither is shown.
impl std::fmt::Debug for SourceWrites<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceWrites")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl SourceSetting {
    pub const ALL: [SourceSetting; 4] = [
        SourceSetting::Egress,
        SourceSetting::Schedule,
        SourceSetting::Agents,
        SourceSetting::Config,
    ];

    pub(crate) fn key(self, plugin: &str) -> String {
        let prefix = match self {
            SourceSetting::Egress => "sources.egress.",
            SourceSetting::Schedule => "sources.schedule.",
            SourceSetting::Agents => "sources.agents.",
            SourceSetting::Config => "sources.config.",
        };
        format!("{prefix}{plugin}")
    }
}

/// A purge that started and hasn't finished (SRC-14b): this, then the
/// plugin's manifest id; the value is when it started (Unix seconds). The
/// source stays disabled until [`Store::finish_source_purge`] removes it,
/// and a purge run again goes over everything from the start.
pub(crate) const PURGING_KEY: &str = "sources.purging.";
/// When a source was last purged (Unix seconds): this, then the plugin's
/// manifest id. The snapshot purge drops the source's records (consent,
/// credentials, settings) from every snapshot taken before it, so a
/// rollback can't bring them back (`snapshots.rs`). Kept until no
/// snapshot it could match is left (`JOURNAL_SECS`), and through a
/// rollback, which carries it into the restored store.
pub(crate) const PURGED_KEY: &str = "sources.purged.";

pub(crate) fn secret_prefix(plugin: &str) -> String {
    format!("{SECRET_KEY}{plugin}/")
}

fn plugin_of(conn: &Connection, id: SourceId) -> Result<String> {
    conn.query_row("SELECT plugin FROM sources WHERE id = ?1", [id.0], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or(Error::NotFound("source"))
}

/// Whether a source's purge has begun or ended: its plugin state is gone
/// or going, and no state write may land (X-crfix-enrich).
pub(crate) fn purging_or_purged(conn: &Connection, id: SourceId) -> Result<bool> {
    let Some((state, plugin)) = conn
        .query_row(
            "SELECT state, plugin FROM sources WHERE id = ?1",
            [id.0],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    else {
        return Ok(false);
    };
    if state == SourceState::Purged as i64 {
        return Ok(true);
    }
    Ok(conn
        .query_row(
            "SELECT 1 FROM settings WHERE key = ?1",
            [format!("{PURGING_KEY}{plugin}")],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The importers whose egress and proxy login the CLI saves
/// (`lodestar import egress`), by plugin id. An import registers its
/// importer in `sources`; no plugin of that id runs in the server, so
/// [`Store::set_plugin_egress`] is the one way either is saved.
const IMPORTERS: &[&str] = &["bitmagnet"];

/// The `settings` keys of a source's consent record and own settings: what
/// a purge drops besides its credentials (under [`secret_prefix`]).
pub(crate) fn record_keys(plugin: &str) -> Vec<String> {
    std::iter::once(format!("{CONSENT_KEY}{plugin}"))
        .chain(SourceSetting::ALL.iter().map(|s| s.key(plugin)))
        .collect()
}

/// Removes a source's consent record, credentials and own settings (on
/// purge, and from a snapshot taken before one). Generic over the
/// connection, so the snapshot purge applies it to a snapshot.
pub(crate) fn drop_records(conn: &Connection, plugin: &str) -> rusqlite::Result<()> {
    for key in record_keys(plugin) {
        conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    }
    let prefix = secret_prefix(plugin);
    conn.execute(
        "DELETE FROM settings WHERE substr(key, 1, ?2) = ?1",
        params![prefix, prefix.chars().count() as i64],
    )?;
    Ok(())
}

/// The saved fetch queue's rows that come and go with a batch's counts:
/// `ended` first, then `added`, which replace any row of the same key.
#[derive(Debug, Clone, Copy, Default)]
pub struct QueueDelta<'a> {
    /// Each with the source its row names.
    pub ended: &'a [(InfoHash, SourceId)],
    /// New rows, naming no holder yet ([`Store::refresh_fetch_queue`]).
    pub added: &'a [QueuedKey],
}

impl QueueDelta<'_> {
    pub fn is_empty(&self) -> bool {
        self.ended.is_empty() && self.added.is_empty()
    }
}

impl Store {
    /// Returns `plugin`'s id, registering it as enabled on first sight, and
    /// records the running version. For importers and tests: the
    /// pipeline registers plugins with [`Store::register_source_as`], so a
    /// plugin that needs consent is never enabled, even for a moment.
    pub fn register_source(&mut self, plugin: &str, version: &str, now: i64) -> Result<SourceId> {
        self.register_source_as(plugin, version, SourceState::Enabled, now)
    }

    /// Returns `plugin`'s id and records the running version. A plugin
    /// seen for the first time is registered in state `first`, in the
    /// same write, so a crash can't leave it in any other state (§18.7).
    /// A known plugin keeps its stored state.
    pub fn register_source_as(
        &mut self,
        plugin: &str,
        version: &str,
        first: SourceState,
        now: i64,
    ) -> Result<SourceId> {
        // `/` ends the plugin's part of a credential key: an id holding one
        // could reach another plugin's credentials.
        if plugin.is_empty() || plugin.contains('/') {
            return Err(Error::Invalid("source plugin id"));
        }
        let tx = crate::begin_write(&mut self.conn)?;
        let existing: Option<i64> = tx
            .query_row("SELECT id FROM sources WHERE plugin = ?1", [plugin], |r| {
                r.get(0)
            })
            .optional()?;
        let id = match existing {
            Some(id) => {
                tx.execute(
                    "UPDATE sources SET version = ?2 WHERE id = ?1 AND version != ?2",
                    params![id, version],
                )?;
                id
            }
            None => {
                let id: i64 =
                    tx.query_row("SELECT coalesce(max(id) + 1, 0) FROM sources", [], |r| {
                        r.get(0)
                    })?;
                if id >= i64::from(MAX_SOURCES) {
                    return Err(Error::TooManySources);
                }
                tx.execute(
                    "INSERT INTO sources (id, plugin, version, state, added_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id, plugin, version, first as i64, now],
                )?;
                id
            }
        };
        tx.commit()?;
        SourceId::from_sql(id)
    }

    /// Sets a source's state to anything but enabled. Purging also drops
    /// its consent record and its credentials, in the same transaction.
    /// Enabling goes only through [`Store::enable_source`], which the
    /// consent check (§18.7) sits in front of.
    pub fn set_source_state(&mut self, id: SourceId, state: SourceState) -> Result<()> {
        if state == SourceState::Enabled {
            return Err(Error::Invalid("enable a source with enable_source"));
        }
        let tx = crate::begin_write(&mut self.conn)?;
        tx.execute(
            "UPDATE sources SET state = ?2 WHERE id = ?1",
            params![id.0, state as i64],
        )?;
        if state == SourceState::Purged {
            let plugin = plugin_of(&tx, id)?;
            drop_records(&tx, &plugin)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Starts purging source `id` (SRC-14b): disables it, unless it's
    /// already purged, and records that a purge is under way, in one
    /// transaction. From here nothing it finds is written
    /// ([`Store::write`] refuses its fetches), and [`Store::purge_source`]
    /// may run. Starting again, after a crash or a cancel, is the same.
    pub fn begin_source_purge(&mut self, id: SourceId, now: i64) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        let plugin = plugin_of(&tx, id)?;
        tx.execute(
            "UPDATE sources SET state = ?2 WHERE id = ?1 AND state != ?3",
            params![
                id.0,
                SourceState::Disabled as i64,
                SourceState::Purged as i64
            ],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO NOTHING",
            params![format!("{PURGING_KEY}{plugin}"), now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Ends a purge that [`Store::purge_source`] has finished: sets the
    /// source Purged, drops its consent record, credentials and own
    /// settings, clears the purge under way and records when it ended,
    /// all in one transaction. A credential or setting written while the
    /// purge ran goes with them, and so does any plugin state left (a
    /// plugin's write queued before it was stopped).
    pub fn finish_source_purge(&mut self, id: SourceId, now: i64) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        let plugin = plugin_of(&tx, id)?;
        tx.execute(
            "UPDATE sources SET state = ?2 WHERE id = ?1",
            params![id.0, SourceState::Purged as i64],
        )?;
        drop_records(&tx, &plugin)?;
        tx.execute("DELETE FROM source_state WHERE source_id = ?1", [id.0])?;
        // And keys of its that ended or were found while it ran.
        queue_log::fold(&tx)?;
        tx.execute("DELETE FROM fetch_queue WHERE source = ?1", [id.0])?;
        // And counts flushed since the purge deleted its others. From here
        // [`Store::write`] writes none.
        crate::unverified::drop_counts(&tx, id)?;
        tx.execute(
            "DELETE FROM settings WHERE key = ?1",
            [format!("{PURGING_KEY}{plugin}")],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![format!("{PURGED_KEY}{plugin}"), now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// When `plugin`'s unfinished purge started, if one is under way.
    pub fn source_purge_started(&self, plugin: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [format!("{PURGING_KEY}{plugin}")],
                |r| r.get::<_, i64>(0),
            )
            .optional()?)
    }

    /// Enables a source and, when given, stores its new consent record,
    /// in one transaction: the record and the state agree after a crash.
    ///
    /// Refused (`Error::Invalid`) while a purge is under way
    /// ([`Store::begin_source_purge`]): the purge finishes first.
    pub fn enable_source(&mut self, id: SourceId, consent: Option<&str>) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        let plugin = plugin_of(&tx, id)?;
        let purging = tx
            .query_row(
                "SELECT 1 FROM settings WHERE key = ?1",
                [format!("{PURGING_KEY}{plugin}")],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if purging {
            return Err(Error::Invalid("a purge of this source is under way"));
        }
        if let Some(record) = consent {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![format!("{CONSENT_KEY}{plugin}"), record],
            )?;
        }
        tx.execute(
            "UPDATE sources SET state = ?2 WHERE id = ?1",
            params![id.0, SourceState::Enabled as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// `plugin`'s consent record, as [`Store::enable_source`] stored it.
    pub fn source_consent(&self, plugin: &str) -> Result<Option<String>> {
        consent_of(&self.conn, plugin)
    }

    /// The names of the credentials stored for `plugin`, sorted.
    pub fn source_secret_names(&self, plugin: &str) -> Result<Vec<String>> {
        secret_names_of(&self.conn, plugin)
    }

    /// One sealed credential of `plugin`'s.
    pub fn source_secret(&self, plugin: &str, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [format!("{}{name}", secret_prefix(plugin))],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()?)
    }

    /// Stores the sealed credentials in `set`, removes those named in
    /// `remove` and, when given, sets the source's state, all in one
    /// transaction (removing what an enabled source needs disables it in
    /// the same write).
    pub fn update_source_secrets(
        &mut self,
        id: SourceId,
        set: &[(&str, &[u8])],
        remove: &[&str],
        state: Option<SourceState>,
    ) -> Result<()> {
        self.change_source(
            id,
            &SourceWrites {
                secrets_set: set,
                secrets_remove: remove,
                state,
                ..SourceWrites::default()
            },
        )
    }

    /// One of `plugin`'s own settings, as [`Store::set_source_settings`]
    /// stored it; `None` when it keeps the plugin's default.
    pub fn source_setting(&self, plugin: &str, setting: SourceSetting) -> Result<Option<String>> {
        self.setting_text(&setting.key(plugin))
    }

    /// Sets (`Some`) or resets to the plugin's default (`None`) each of a
    /// source's settings in `changes`, in one transaction.
    pub fn set_source_settings(
        &mut self,
        id: SourceId,
        changes: &[(SourceSetting, Option<&str>)],
    ) -> Result<()> {
        self.change_source(
            id,
            &SourceWrites {
                settings: changes,
                ..SourceWrites::default()
            },
        )
    }

    /// Makes every write of `w` to source `id` in one transaction: all of
    /// them land, or none does.
    pub fn change_source(&mut self, id: SourceId, w: &SourceWrites<'_>) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        let plugin = plugin_of(&tx, id)?;
        let prefix = secret_prefix(&plugin);
        {
            let mut upsert = tx.prepare_cached(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            )?;
            let mut delete = tx.prepare_cached("DELETE FROM settings WHERE key = ?1")?;
            for (setting, value) in w.settings {
                match value {
                    Some(v) => upsert.execute(params![setting.key(&plugin), v])?,
                    None => delete.execute([setting.key(&plugin)])?,
                };
            }
            for (name, sealed) in w.secrets_set {
                upsert.execute(params![format!("{prefix}{name}"), sealed])?;
            }
            for name in w.secrets_remove {
                delete.execute([format!("{prefix}{name}")])?;
            }
            if let Some((key, value)) = w.row {
                upsert.execute(params![key, value])?;
            }
        }
        if let Some(state) = w.state {
            tx.execute(
                "UPDATE sources SET state = ?2 WHERE id = ?1",
                params![id.0, state as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Saves the egress of `plugin`, an importer that runs only from the
    /// CLI, with the login for its proxy, in one transaction: `egress` sets
    /// (`Some`) or removes (`None`) `sources.egress.<plugin>`, then each of
    /// `secrets_set` is stored under `plugin`'s credential name and each of
    /// `secrets_remove` deleted, as [`Store::update_source_secrets`] keeps
    /// a source's. The caller has already checked the egress text decodes,
    /// and the secrets are sealed bytes: nothing here reads or echoes them.
    ///
    /// An importer ([`IMPORTERS`]) is saved for whether or not it has a row
    /// in `sources`: its first import gives it one, which nothing in the
    /// app edits. Refused ([`Error::Invalid`]) for any other plugin that has a row: a
    /// registered source's settings and credentials go through its own
    /// checks.
    pub fn set_plugin_egress(
        &mut self,
        plugin: &str,
        egress: Option<&str>,
        secrets_set: &[(&str, &[u8])],
        secrets_remove: &[&str],
    ) -> Result<()> {
        // `/` ends the plugin's part of a credential key: a name holding
        // one could reach another plugin's credentials.
        if plugin.is_empty() || plugin.contains('/') {
            return Err(Error::Invalid("source plugin id"));
        }
        // A cheap shape check; the caller's decoder is the real one.
        if egress.is_some_and(|e| e != "direct" && !e.starts_with("socks5 ")) {
            return Err(Error::Invalid(
                "an egress setting is `direct` or `socks5 …`",
            ));
        }
        let tx = crate::begin_write(&mut self.conn)?;
        let registered: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM sources WHERE plugin = ?1)",
            [plugin],
            |r| r.get(0),
        )?;
        if registered && !IMPORTERS.contains(&plugin) {
            return Err(Error::Invalid(
                "a registered source's egress and login are saved through its own settings",
            ));
        }
        let key = SourceSetting::Egress.key(plugin);
        match egress {
            Some(v) => tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, v],
            )?,
            None => tx.execute("DELETE FROM settings WHERE key = ?1", [key])?,
        };
        let prefix = secret_prefix(plugin);
        {
            let mut upsert = tx.prepare_cached(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            )?;
            for (name, sealed) in secrets_set {
                upsert.execute(params![format!("{prefix}{name}"), sealed])?;
            }
            let mut delete = tx.prepare_cached("DELETE FROM settings WHERE key = ?1")?;
            for name in secrets_remove {
                delete.execute([format!("{prefix}{name}")])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn sources(&self) -> Result<Vec<SourceRow>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, plugin, version, state, added_at FROM sources ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        rows.map(|row| {
            let (id, plugin, version, state, added_at) = row?;
            Ok(SourceRow {
                id: SourceId::from_sql(id)?,
                plugin,
                version,
                state: SourceState::from_sql(state)?,
                added_at,
            })
        })
        .collect()
    }

    /// Replaces the persisted fetch queue, for tools and tests: the
    /// pipeline's own rows come and go with the counts
    /// ([`WriteBatch::queue`](crate::WriteBatch::queue)). Keys of a
    /// disabled or purged source are left out.
    /// Durable once it returns, a power loss included.
    pub fn save_fetch_queue(&mut self, keys: &[QueuedKey]) -> Result<()> {
        self.durably(|s| s.replace_fetch_queue(keys))
    }

    /// Updates the saved rows of `keys`: who holds each, its priority,
    /// attempts and whether it's private. Every other row names no holder
    /// from then on. It adds and removes none: a row comes and goes in the
    /// transaction that counts its key's find and end
    /// ([`WriteBatch::queue`](crate::WriteBatch::queue)). Only where those
    /// changes were dropped since the start are `keys` the whole queue. A key
    /// in `keys` twice is saved as its first entry says.
    /// Durable once it returns, a power loss included.
    pub fn refresh_fetch_queue(&mut self, keys: &[QueuedKey]) -> Result<()> {
        self.durably(|s| {
            let tx = crate::begin_write(&mut s.conn)?;
            queue_log::refresh(&tx, keys)?;
            queue_log::written(&tx)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Counts the end of every saved key that's stored, and removes its row:
    /// a start's first step with the queue. How many, or `None` for a queue
    /// an earlier build kept, where none is counted. `stage` is
    /// `cohort_hour.stage` for "stored".
    pub fn settle_fetch_queue(&mut self, stage: u8) -> Result<Option<u64>> {
        let tx = crate::begin_write(&mut self.conn)?;
        let settled = queue_log::settle(&tx, stage)?;
        tx.commit()?;
        Ok(settled)
    }

    /// Makes the saved queue this run's, in one transaction: the rows of
    /// `left_out` go, `cohorts` and `counters` count the ends of those that
    /// had one, and each of `settings` is set (the run's epoch, and the mark
    /// that says this run keeps the rows with the counts).
    /// Durable once it returns, a power loss included.
    pub fn start_fetch_queue(
        &mut self,
        left_out: &[InfoHash],
        cohorts: &[crate::CohortCount],
        counters: &[crate::Counter],
        settings: &[(&str, i64)],
    ) -> Result<()> {
        self.durably(|s| {
            let tx = crate::begin_write(&mut s.conn)?;
            queue_log::fold(&tx)?;
            queue_log::end_rows(&tx, left_out)?;
            crate::insights::write(&tx, counters, cohorts, &[])?;
            for (key, value) in settings {
                tx.prepare_cached(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                )?
                .execute(params![key, value])?;
            }
            queue_log::written(&tx)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Takes the holder, whoever it is, off the saved rows of `keys`, in one
    /// transaction: they go to the built-in worker at the next start.
    /// Durable once it returns, a power loss included.
    pub fn clear_queue_holders(&mut self, keys: &[InfoHash]) -> Result<()> {
        self.durably(|s| {
            let tx = crate::begin_write(&mut s.conn)?;
            {
                let mut stmt = tx.prepare_cached(
                    "UPDATE fetch_queue SET holder = NULL, token = NULL
                     WHERE info_hash = ?1",
                )?;
                for key in keys {
                    stmt.execute([&key.0[..]])?;
                }
            }
            queue_log::written(&tx)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// [`set_setting_i64`](Self::set_setting_i64), durable once it returns,
    /// a power loss included. For a value the store doesn't hold yet: one
    /// that changes nothing may have nothing to sync.
    pub fn set_setting_i64_durably(&mut self, key: &str, value: i64) -> Result<()> {
        self.durably(|s| s.set_setting_i64(key, value))
    }

    /// Runs `write` with its commit synced to the disk (`synchronous=FULL`),
    /// which the store's other commits aren't. `write` changes a row, by
    /// [`queue_log::written`] if nothing else does.
    pub(crate) fn durably<T>(&mut self, write: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.conn.pragma_update(None, "synchronous", "FULL")?;
        let done = write(self);
        // Left at FULL, the next commits are slower, not wrong.
        let _ = self.conn.pragma_update(None, "synchronous", "NORMAL");
        done
    }

    fn replace_fetch_queue(&mut self, keys: &[QueuedKey]) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        tx.execute("DELETE FROM fetch_queue", [])?;
        queue_log::clear(&tx)?;
        // A disabled or purged source's keys aren't saved (SRC-14b): a
        // pool snapshot taken before its purge dropped them, or a key
        // still on its way to the pool then, mustn't outlive the purge.
        let stopped = stopped_mask(&tx)?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO fetch_queue
                     (info_hash, source, cohort, strategy, priority, attempts, flags,
                      holder, token)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (info_hash) DO NOTHING",
            )?;
            for k in keys.iter().filter(|k| stopped & k.source.bit() as u64 == 0) {
                let flags = if k.private_source { QUEUE_PRIVATE } else { 0 };
                stmt.execute(params![
                    &k.info_hash.0[..],
                    k.source.0,
                    k.cohort,
                    k.strategy,
                    k.priority,
                    k.attempts,
                    flags,
                    k.held.map(|h| h.worker),
                    // The token's 64-bit pattern: SQLite integers are signed.
                    k.held.map(|h| h.token as i64)
                ])?;
            }
        }
        queue_log::written(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// The saved queue, highest priority first.
    pub fn load_fetch_queue(&self) -> Result<Vec<QueuedKey>> {
        queue_log::load(&self.conn)
    }
}

/// [`Store::source_consent`] on `conn`, so a write can read it inside its
/// own transaction.
pub(crate) fn consent_of(conn: &Connection, plugin: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [format!("{CONSENT_KEY}{plugin}")],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
}

/// [`Store::source_secret_names`] on `conn`.
pub(crate) fn secret_names_of(conn: &Connection, plugin: &str) -> Result<Vec<String>> {
    let prefix = secret_prefix(plugin);
    let mut stmt = conn.prepare_cached(
        "SELECT substr(key, ?2 + 1) FROM settings
         WHERE substr(key, 1, ?2) = ?1 ORDER BY key",
    )?;
    // `substr` counts characters, not bytes.
    let rows = stmt.query_map(params![prefix, prefix.chars().count() as i64], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StoreConfig;

    /// A plugin's state write that lands late, after its source's purge
    /// began (one queued before the plugin was stopped), writes nothing,
    /// and the purge's end drops any state left: a purged source keeps no
    /// state (§18.1, X-crfix-enrich).
    #[test]
    fn a_purge_leaves_no_plugin_state() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = s.register_source("feed", "1", 0).unwrap();
        let b = s.register_source("feed2", "1", 0).unwrap();
        s.set_plugin_state(a, "cursor", Some(b"1")).unwrap();
        s.set_plugin_state(b, "cursor", Some(b"1")).unwrap();
        s.begin_source_purge(a, 10).unwrap();
        // A late write: refused, as a compare-and-set is.
        s.set_plugin_state(a, "late", Some(b"x")).unwrap();
        assert_eq!(s.plugin_state(a, "late").unwrap(), None);
        assert!(
            !s.compare_and_set_plugin_state(a, "cursor", Some(b"1"), Some(b"2"))
                .unwrap()
        );
        assert_eq!(
            s.plugin_state(a, "cursor").unwrap().as_deref(),
            Some(&b"1"[..])
        );
        // One that landed past the purge's state step.
        s.connection()
            .execute(
                "INSERT INTO source_state (source_id, key, value) VALUES (?1, 'stray', x'00')",
                [a.0],
            )
            .unwrap();
        s.finish_source_purge(a, 20).unwrap();
        let left: i64 = s
            .connection()
            .query_row(
                "SELECT count(*) FROM source_state WHERE source_id = ?1",
                [a.0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0, "none left");
        // Purged: still refused.
        s.set_plugin_state(a, "after", Some(b"x")).unwrap();
        assert_eq!(s.plugin_state(a, "after").unwrap(), None);
        // Another source's state is untouched.
        assert_eq!(
            s.plugin_state(b, "cursor").unwrap().as_deref(),
            Some(&b"1"[..])
        );
        s.set_plugin_state(b, "more", Some(b"y")).unwrap();
        assert!(s.plugin_state(b, "more").unwrap().is_some());
    }

    /// A saved row with only one of holder and token (written by hand, or
    /// half-damaged) loads with no holder: the built-in worker takes the
    /// key, as before V25.
    #[test]
    fn a_holder_without_its_token_loads_as_none() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let held = Some(QueueHolder {
            worker: 3,
            token: 9,
        });
        let key = QueuedKey {
            info_hash: InfoHash([1; 20]),
            source: SourceId(0),
            cohort: 470_000,
            strategy: 2,
            priority: 0,
            attempts: 0,
            private_source: false,
            held,
        };
        s.save_fetch_queue(&[key]).unwrap();
        assert_eq!(s.load_fetch_queue().unwrap()[0].held, held);
        for half in ["holder", "token"] {
            s.save_fetch_queue(&[key]).unwrap();
            s.connection()
                .execute(&format!("UPDATE fetch_queue SET {half} = NULL"), [])
                .unwrap();
            assert_eq!(s.load_fetch_queue().unwrap()[0].held, None, "{half}");
        }
    }

    /// Only the rows named lose their holder. Both writes to the queue are
    /// synced, whether or not they change a row of it, and the store's other
    /// commits keep their own setting.
    #[test]
    fn queue_writes_are_durable_and_clear_only_their_keys() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("s.db"), StoreConfig::default()).unwrap();
        let row = |n: u8| QueuedKey {
            info_hash: InfoHash([n; 20]),
            source: SourceId(0),
            cohort: 470_000,
            strategy: 2,
            priority: 0,
            attempts: 0,
            private_source: false,
            held: Some(QueueHolder {
                worker: 3,
                token: u64::MAX - u64::from(n),
            }),
        };
        let sync = |s: &Store| -> i64 {
            s.connection()
                .query_row("PRAGMA synchronous", [], |r| r.get(0))
                .unwrap()
        };
        let changes = |s: &Store| -> i64 {
            s.connection()
                .query_row("SELECT total_changes()", [], |r| r.get(0))
                .unwrap()
        };
        s.save_fetch_queue(&[row(1), row(2), row(3)]).unwrap();
        s.clear_queue_holders(&[InfoHash([1; 20]), InfoHash([9; 20])])
            .unwrap();
        let mut left = s.load_fetch_queue().unwrap();
        left.sort_by_key(|q| q.info_hash.0);
        let held: Vec<bool> = left.iter().map(|q| q.held.is_some()).collect();
        assert_eq!(held, [false, true, true]);
        // Each write, as it runs, sees its commit set to sync.
        s.connection()
            .execute_batch(
                "CREATE TEMP TABLE seen (sync INTEGER);
                 CREATE TEMP TRIGGER t1 AFTER INSERT ON main.settings
                     WHEN new.key = 'fetch_queue_writes'
                     BEGIN INSERT INTO seen SELECT synchronous FROM pragma_synchronous; END;
                 CREATE TEMP TRIGGER t2 AFTER UPDATE ON main.settings
                     WHEN new.key = 'fetch_queue_writes'
                     BEGIN INSERT INTO seen SELECT synchronous FROM pragma_synchronous; END;",
            )
            .unwrap();
        // Nothing of the queue to change: the commit still writes.
        s.save_fetch_queue(&[]).unwrap();
        for write in [
            |s: &mut Store| s.save_fetch_queue(&[]),
            |s: &mut Store| s.clear_queue_holders(&[InfoHash([9; 20])]),
        ] {
            let before = changes(&s);
            write(&mut s).unwrap();
            assert!(changes(&s) > before);
        }
        let seen: String = s
            .connection()
            .query_row("SELECT group_concat(sync) FROM seen", [], |r| r.get(0))
            .unwrap();
        assert_eq!(seen, "2,2,2", "FULL");
        assert_eq!(sync(&s), 1, "NORMAL");
    }

    /// The setting's commit is synced, and the store's other commits keep
    /// their own setting.
    #[test]
    fn a_setting_can_be_written_durably() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("s.db"), StoreConfig::default()).unwrap();
        s.connection()
            .execute_batch(
                "CREATE TEMP TABLE seen (key TEXT, sync INTEGER);
                 CREATE TEMP TRIGGER t1 AFTER INSERT ON main.settings
                     BEGIN INSERT INTO seen SELECT new.key, synchronous FROM pragma_synchronous; END;
                 CREATE TEMP TRIGGER t2 AFTER UPDATE ON main.settings
                     BEGIN INSERT INTO seen SELECT new.key, synchronous FROM pragma_synchronous; END;",
            )
            .unwrap();
        s.set_setting_i64_durably("a", 1).unwrap();
        s.set_setting_i64_durably("a", 2).unwrap();
        s.set_setting_i64("b", 1).unwrap();
        assert_eq!(s.setting_i64("a").unwrap(), Some(2));
        let seen: String = s
            .connection()
            .query_row("SELECT group_concat(key || sync) FROM seen", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(seen, "a2,a2,b1", "FULL, FULL, NORMAL");
    }

    #[test]
    fn source_settings_set_reset_and_purge() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = s
            .register_source_as("feed", "1", SourceState::Disabled, 0)
            .unwrap();
        let b = s
            .register_source_as("feed2", "1", SourceState::Disabled, 0)
            .unwrap();
        s.set_source_settings(
            a,
            &[
                (SourceSetting::Egress, Some("e")),
                (SourceSetting::Schedule, Some("s")),
                (SourceSetting::Agents, Some("2")),
                (SourceSetting::Config, Some("{}")),
            ],
        )
        .unwrap();
        s.set_source_settings(b, &[(SourceSetting::Egress, Some("other"))])
            .unwrap();
        assert_eq!(
            s.source_setting("feed", SourceSetting::Egress).unwrap(),
            Some("e".into())
        );
        // `feed2` doesn't share `feed`'s key, though one id prefixes the other.
        assert_eq!(
            s.source_setting("feed2", SourceSetting::Egress).unwrap(),
            Some("other".into())
        );
        s.set_source_settings(a, &[(SourceSetting::Agents, None)])
            .unwrap();
        assert_eq!(
            s.source_setting("feed", SourceSetting::Agents).unwrap(),
            None
        );
        // A purge drops them, and only the purged source's.
        s.set_source_state(a, SourceState::Purged).unwrap();
        for setting in SourceSetting::ALL {
            assert_eq!(s.source_setting("feed", setting).unwrap(), None);
        }
        assert!(
            s.source_setting("feed2", SourceSetting::Egress)
                .unwrap()
                .is_some()
        );
        let unknown = SourceId::new(9).unwrap();
        assert!(matches!(
            s.set_source_settings(unknown, &[(SourceSetting::Egress, Some("e"))]),
            Err(Error::NotFound(_))
        ));
    }

    /// An importer's egress and proxy login are saved together, by plugin
    /// name, and read back as a source's are.
    #[test]
    fn an_importers_egress_and_login_are_saved_together() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.set_plugin_egress(
            "imp",
            Some("socks5 10.0.0.1 1080 proxy"),
            &[("u", b"sealed-u"), ("p", b"sealed-p")],
            &[],
        )
        .unwrap();
        assert_eq!(
            s.source_setting("imp", SourceSetting::Egress)
                .unwrap()
                .as_deref(),
            Some("socks5 10.0.0.1 1080 proxy")
        );
        assert_eq!(
            s.source_secret("imp", "u").unwrap().as_deref(),
            Some(&b"sealed-u"[..])
        );
        assert_eq!(s.source_secret_names("imp").unwrap(), ["p", "u"]);
        // A new route keeps what it doesn't name; removals go.
        s.set_plugin_egress("imp", Some("direct"), &[], &["u", "p"])
            .unwrap();
        assert_eq!(
            s.source_setting("imp", SourceSetting::Egress)
                .unwrap()
                .as_deref(),
            Some("direct")
        );
        assert!(s.source_secret_names("imp").unwrap().is_empty());
        s.set_plugin_egress("imp", None, &[], &[]).unwrap();
        assert_eq!(
            s.source_setting("imp", SourceSetting::Egress).unwrap(),
            None
        );
    }

    /// An importer's are saved after its first import has registered it as
    /// they were before, in whatever state its row is.
    #[test]
    fn a_registered_importers_egress_and_login_are_saved() {
        for importer in IMPORTERS {
            let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
            let id = s.register_source(importer, "0.5.1", 0).unwrap();
            let route = |s: &Store| s.source_setting(importer, SourceSetting::Egress).unwrap();
            for state in [None, Some(SourceState::Disabled), Some(SourceState::Purged)] {
                if let Some(state) = state {
                    s.set_source_state(id, state).unwrap();
                }
                s.set_plugin_egress(importer, Some("direct"), &[("u", b"x")], &[])
                    .unwrap();
                assert_eq!(route(&s).as_deref(), Some("direct"));
                assert_eq!(s.source_secret_names(importer).unwrap(), ["u"]);
                s.set_plugin_egress(importer, None, &[], &["u"]).unwrap();
                assert_eq!(route(&s), None);
                assert!(s.source_secret_names(importer).unwrap().is_empty());
            }
        }
        // Only the exact id: one that starts like it is any other plugin.
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.register_source("bitmagnet2", "1", 0).unwrap();
        assert!(matches!(
            s.set_plugin_egress("bitmagnet2", Some("direct"), &[], &[]),
            Err(Error::Invalid(_))
        ));
    }

    /// Any other registered source's egress and login aren't written this
    /// way.
    #[test]
    fn a_registered_source_is_refused() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.register_source_as("feed", "1", SourceState::Disabled, 0)
            .unwrap();
        assert!(matches!(
            s.set_plugin_egress("feed", Some("direct"), &[("u", b"x")], &[]),
            Err(Error::Invalid(_))
        ));
        assert_eq!(
            s.source_setting("feed", SourceSetting::Egress).unwrap(),
            None
        );
        assert!(s.source_secret_names("feed").unwrap().is_empty());
        assert!(matches!(
            s.set_plugin_egress("imp", Some("anything"), &[], &[]),
            Err(Error::Invalid(_))
        ));
        assert_eq!(
            s.source_setting("imp", SourceSetting::Egress).unwrap(),
            None
        );
        for bad in ["", "feed/x"] {
            assert!(matches!(
                s.set_plugin_egress(bad, Some("direct"), &[("u", b"x")], &[]),
                Err(Error::Invalid(_))
            ));
        }
        assert!(s.source_secret_names("feed").unwrap().is_empty());
    }

    /// A write that fails part-way leaves the route and login as they were.
    #[test]
    fn a_failed_save_changes_nothing() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.set_plugin_egress("imp", Some("direct"), &[("u", b"old")], &[])
            .unwrap();
        // The route is written first; the login's write then fails.
        s.connection()
            .execute_batch(
                "CREATE TEMP TRIGGER fail BEFORE INSERT ON settings
                 WHEN NEW.key LIKE 'sources.secret.%'
                 BEGIN SELECT RAISE(ABORT, 'test'); END",
            )
            .unwrap();
        assert!(
            s.set_plugin_egress(
                "imp",
                Some("socks5 10.0.0.1 1080 proxy"),
                &[("p", b"new")],
                &[]
            )
            .is_err()
        );
        s.connection().execute_batch("DROP TRIGGER fail").unwrap();
        assert_eq!(
            s.source_setting("imp", SourceSetting::Egress)
                .unwrap()
                .as_deref(),
            Some("direct")
        );
        assert_eq!(s.source_secret_names("imp").unwrap(), ["u"]);
        assert_eq!(
            s.source_secret("imp", "u").unwrap().as_deref(),
            Some(&b"old"[..])
        );
    }
}
