//! X-notify-dispatch: what the notification dispatcher has claimed and
//! delivered, one row per event and channel (`notify_deliveries`, V24),
//! and where it has read the alerts table up to.
//!
//! A row is claimed `Pending` before its first send and marked once the
//! send ends, so:
//! - an event whose row is `Sent`, `Failed` or `Empty` is never sent
//!   again, across any restart;
//! - a send counts as begun ([`Store::notify_begin`]) before it starts,
//!   so a crash between a send and its mark leaves the row `Pending` with
//!   one send begun, and the next start sends it once more; a row with
//!   two begun is marked `Failed` instead (at most one re-send, however
//!   many crashes).
//!
//! A row's payload holds what a re-send needs to build the notification
//! again from the store: ids and kinds, never a torrent's name or hash,
//! so nothing here outlives a purge of what it names. Rows are kept for
//! [`RETENTION_SECS`] and at most [`MAX_ROWS`], pruned by the dispatcher
//! whatever their state: a row still `Pending` that old was given up at a
//! start long before (the dispatcher's stale limit is a day).

use rusqlite::{OptionalExtension, params};

use crate::{Result, Store};

/// How long a delivery row is kept, so a restart can still tell what was
/// sent.
pub const RETENTION_SECS: i64 = 30 * 86_400;
/// The most delivery rows kept, newest first.
pub const MAX_ROWS: u64 = 10_000;
/// The longest payload a row takes, in bytes; a longer one is refused.
pub const MAX_PAYLOAD: usize = 64 << 10;

/// The `settings` key of the last alert id the dispatcher handled.
const ALERTS_THROUGH: &str = "notify.alerts_through";
/// The prefix of the `settings` keys of the last version notified, one
/// per update kind (`notify.update.available`, …).
const UPDATE_LAST: &str = "notify.update.";

/// Where a delivery stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryState {
    /// Claimed; its send hasn't been recorded.
    Pending,
    /// The channel took it.
    Sent,
    /// Every attempt failed, or it went stale before it could be sent.
    Failed,
    /// Nothing was left to send when it was built again (every item had
    /// stopped being served), so nothing went out.
    Empty,
}

impl DeliveryState {
    fn code(self) -> i64 {
        match self {
            DeliveryState::Pending => 0,
            DeliveryState::Sent => 1,
            DeliveryState::Failed => 2,
            DeliveryState::Empty => 3,
        }
    }

    fn from_code(code: i64) -> Option<DeliveryState> {
        Some(match code {
            0 => DeliveryState::Pending,
            1 => DeliveryState::Sent,
            2 => DeliveryState::Failed,
            3 => DeliveryState::Empty,
            _ => return None,
        })
    }
}

/// A delivery claimed and never marked: a crash came between its send and
/// its record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDelivery {
    pub key: String,
    pub channel: u8,
    /// Sends begun so far.
    pub attempts: u32,
    pub created_at: i64,
    pub payload: Vec<u8>,
}

/// An alert the dispatcher hasn't handled yet, from a saved search that
/// notifies (`alert` on, not paused).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertToNotify {
    pub id: i64,
    pub saved_search_id: i64,
    pub saved_search_name: String,
    pub torrent_id: i64,
}

impl Store {
    /// Claims `(key, channel)` as `Pending` with `payload`. False when the
    /// row already exists, whatever its state: the event was claimed
    /// before and must not be sent again from here. A payload over
    /// [`MAX_PAYLOAD`] is refused (cut short, it wouldn't parse).
    pub fn notify_claim(
        &mut self,
        key: &str,
        channel: u8,
        payload: &[u8],
        now: i64,
    ) -> Result<bool> {
        claim(&self.conn, key, channel, payload, now)
    }

    /// Counts a send of `(key, channel)` as begun, before it starts, and
    /// returns how many have begun now.
    pub fn notify_begin(&mut self, key: &str, channel: u8) -> Result<u32> {
        let n: i64 = self.conn.query_row(
            "UPDATE notify_deliveries SET attempts = attempts + 1
             WHERE key = ?1 AND channel = ?2 RETURNING attempts",
            params![key, i64::from(channel)],
            |r| r.get(0),
        )?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }

    /// Records how the delivery of `(key, channel)` ended.
    pub fn notify_mark(
        &mut self,
        key: &str,
        channel: u8,
        state: DeliveryState,
        now: i64,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE notify_deliveries SET state = ?3, done_at = ?4 WHERE key = ?1 AND channel = ?2",
            params![key, i64::from(channel), state.code(), now],
        )?;
        Ok(())
    }

    /// The state of `(key, channel)`, if it was ever claimed.
    pub fn notify_state(&self, key: &str, channel: u8) -> Result<Option<DeliveryState>> {
        let code: Option<i64> = self
            .conn
            .query_row(
                "SELECT state FROM notify_deliveries WHERE key = ?1 AND channel = ?2",
                params![key, i64::from(channel)],
                |r| r.get(0),
            )
            .optional()?;
        Ok(code.and_then(DeliveryState::from_code))
    }

    /// Up to `limit` deliveries still `Pending`, oldest first.
    pub fn notify_pending(&self, limit: usize) -> Result<Vec<PendingDelivery>> {
        self.pending(limit, false, None)
    }

    /// Up to `limit` deliveries still `Pending` whose send never began,
    /// oldest first, for `channel` or every channel: what a running
    /// dispatcher sends. One begun and not recorded waits for the next
    /// start ([`Store::notify_pending`]).
    pub fn notify_unbegun(
        &self,
        channel: Option<u8>,
        limit: usize,
    ) -> Result<Vec<PendingDelivery>> {
        self.pending(limit, true, channel)
    }

    fn pending(
        &self,
        limit: usize,
        unbegun: bool,
        channel: Option<u8>,
    ) -> Result<Vec<PendingDelivery>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT key, channel, attempts, created_at, payload FROM notify_deliveries
             WHERE state = 0 AND (?2 = 0 OR attempts = 0) AND (?3 IS NULL OR channel = ?3)
             ORDER BY created_at, key, channel LIMIT ?1",
        )?;
        let limit = limit.min(i64::MAX as usize) as i64;
        let rows = stmt.query_map(params![limit, unbegun, channel.map(i64::from)], pending_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Deletes rows created before `before`, then the oldest finished
    /// rows beyond the newest `max_rows` finished ones. A `Pending` row is
    /// never taken by the count: it hasn't been sent yet. Nor is a
    /// digest's (`digest:…`): its key keeps a period from going out twice
    /// across restarts for the week it can come due again, however many
    /// alerts are sent meanwhile; there are a few a month. Returns how many
    /// went.
    pub fn notify_prune(&mut self, before: i64, max_rows: u64) -> Result<usize> {
        let tx = crate::begin_write(&mut self.conn)?;
        let mut deleted = tx.execute(
            "DELETE FROM notify_deliveries WHERE created_at < ?1",
            [before],
        )?;
        deleted += tx.execute(
            "DELETE FROM notify_deliveries WHERE state != 0 AND (key, channel) IN (
                 SELECT key, channel FROM notify_deliveries
                 WHERE state != 0 AND key NOT LIKE 'digest:%'
                 ORDER BY created_at DESC, key DESC, channel DESC LIMIT -1 OFFSET ?1)",
            [max_rows.min(i64::MAX as u64) as i64],
        )?;
        tx.commit()?;
        Ok(deleted)
    }

    /// At a start: gives up the `Pending` rows whose send began twice or
    /// that were created before `stale_before` (marked `Failed`), and
    /// returns how many, with up to `limit` of the rest whose send began
    /// once: those a stop or crash cut off, to send once more. Rows past
    /// `limit` wait for a later start.
    pub fn notify_recover(
        &mut self,
        stale_before: i64,
        limit: usize,
        now: i64,
    ) -> Result<(usize, Vec<PendingDelivery>)> {
        let tx = crate::begin_write(&mut self.conn)?;
        let stale = tx.execute(
            "UPDATE notify_deliveries SET state = 2, done_at = ?2
             WHERE state = 0 AND (attempts >= 2 OR created_at < ?1)",
            params![stale_before, now],
        )?;
        let resend = {
            let mut stmt = tx.prepare_cached(
                "SELECT key, channel, attempts, created_at, payload FROM notify_deliveries
                 WHERE state = 0 AND attempts = 1
                 ORDER BY created_at, key, channel LIMIT ?1",
            )?;
            let rows = stmt.query_map([limit.min(i64::MAX as usize) as i64], pending_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        tx.commit()?;
        Ok((stale, resend))
    }

    /// Claims an update event's deliveries, unless the last one claimed
    /// for `kind` named the same `version`: a `settings` key per kind
    /// remembers it, so a pruned row can't let "X is available" go out
    /// twice. With no `claims` (no channel routed) nothing is recorded, so
    /// a channel routed later still hears of the version. Returns whether
    /// it claimed.
    pub fn notify_claim_update(
        &mut self,
        kind: &str,
        version: &str,
        claims: &[(String, u8, Vec<u8>)],
        now: i64,
    ) -> Result<bool> {
        if claims.is_empty() {
            return Ok(false);
        }
        let key = format!("{UPDATE_LAST}{kind}");
        let tx = crate::begin_write(&mut self.conn)?;
        let last: Option<String> = tx
            .query_row("SELECT value FROM settings WHERE key = ?1", [&key], |r| {
                r.get(0)
            })
            .optional()?;
        if last.as_deref() == Some(version) {
            return Ok(false);
        }
        for (k, channel, payload) in claims {
            claim(&tx, k, *channel, payload, now)?;
        }
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, version],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// The last alert id the dispatcher handled; `None` before its first
    /// run.
    pub fn notify_alerts_through(&self) -> Result<Option<i64>> {
        self.setting_i64(ALERTS_THROUGH)
    }

    /// Records that every alert up to `id` has been handled.
    pub fn set_notify_alerts_through(&mut self, id: i64) -> Result<()> {
        self.set_setting_i64(ALERTS_THROUGH, id)
    }

    /// Reads the next batch of up to `limit` alerts past the cursor, claims
    /// what `claims` makes of them and moves the cursor past the batch, in
    /// one write transaction: a crash keeps all of it or none. Only alerts
    /// of saved searches that notify (`alert` on, not paused) reach
    /// `claims`; the cursor passes the others too. The first run only sets
    /// the cursor at the newest alert, so an upgrade doesn't send every
    /// alert ever found. Returns whether the cursor moved past alerts
    /// (there may be more).
    pub fn notify_claim_alerts(
        &mut self,
        limit: usize,
        now: i64,
        claims: impl FnOnce(&[AlertToNotify]) -> Vec<(String, u8, Vec<u8>)>,
    ) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let through: Option<i64> = tx
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [ALERTS_THROUGH],
                |r| r.get(0),
            )
            .optional()?;
        let Some(after) = through else {
            let max: i64 =
                tx.query_row("SELECT coalesce(max(id), 0) FROM alerts", [], |r| r.get(0))?;
            set_through(&tx, max)?;
            tx.commit()?;
            return Ok(false);
        };
        let upto: i64 = tx.query_row(
            "SELECT coalesce(max(id), ?1) FROM
                 (SELECT id FROM alerts WHERE id > ?1 ORDER BY id LIMIT ?2)",
            params![after, limit.min(i64::MAX as usize) as i64],
            |r| r.get(0),
        )?;
        if upto <= after {
            return Ok(false);
        }
        let alerts = {
            let mut stmt = tx.prepare_cached(
                "SELECT a.id, a.saved_search_id, s.name, a.torrent_id
                 FROM alerts a JOIN saved_searches s ON s.id = a.saved_search_id
                 WHERE a.id > ?1 AND a.id <= ?2 AND s.alert = 1 AND s.paused = 0
                 ORDER BY a.id",
            )?;
            let rows = stmt.query_map(params![after, upto], |r| {
                Ok(AlertToNotify {
                    id: r.get(0)?,
                    saved_search_id: r.get(1)?,
                    saved_search_name: r.get(2)?,
                    torrent_id: r.get(3)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (key, channel, payload) in claims(&alerts) {
            claim(&tx, &key, channel, &payload, now)?;
        }
        set_through(&tx, upto)?;
        tx.commit()?;
        Ok(true)
    }
}

fn pending_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PendingDelivery> {
    Ok(PendingDelivery {
        key: r.get(0)?,
        channel: u8::try_from(r.get::<_, i64>(1)?).unwrap_or(u8::MAX),
        attempts: u32::try_from(r.get::<_, i64>(2)?).unwrap_or(u32::MAX),
        created_at: r.get(3)?,
        payload: r.get(4)?,
    })
}

fn claim(
    conn: &rusqlite::Connection,
    key: &str,
    channel: u8,
    payload: &[u8],
    now: i64,
) -> Result<bool> {
    if payload.len() > MAX_PAYLOAD {
        return Err(crate::Error::Invalid("notification payload too long"));
    }
    let n = conn.execute(
        "INSERT INTO notify_deliveries (key, channel, state, created_at, done_at, payload)
         VALUES (?1, ?2, 0, ?3, NULL, ?4)
         ON CONFLICT (key, channel) DO NOTHING",
        params![key, i64::from(channel), now, payload],
    )?;
    Ok(n == 1)
}

fn set_through(conn: &rusqlite::Connection, id: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![ALERTS_THROUGH, id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StoreConfig;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join("s.db"), StoreConfig::default()).unwrap();
        (dir, s)
    }

    #[test]
    fn a_claim_is_taken_once_and_its_state_kept() {
        let (_d, mut s) = store();
        assert!(s.notify_claim("alert:1:5", 2, b"{}", 100).unwrap());
        assert!(
            !s.notify_claim("alert:1:5", 2, b"{}", 101).unwrap(),
            "claimed once"
        );
        assert!(
            s.notify_claim("alert:1:5", 4, b"{}", 101).unwrap(),
            "per channel"
        );
        assert_eq!(
            s.notify_state("alert:1:5", 2).unwrap(),
            Some(DeliveryState::Pending)
        );
        s.notify_mark("alert:1:5", 2, DeliveryState::Sent, 102)
            .unwrap();
        assert_eq!(
            s.notify_state("alert:1:5", 2).unwrap(),
            Some(DeliveryState::Sent)
        );
        assert!(
            !s.notify_claim("alert:1:5", 2, b"{}", 200).unwrap(),
            "never again"
        );
        assert_eq!(s.notify_state("nope", 2).unwrap(), None);
        let pending = s.notify_pending(10).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            (pending[0].key.as_str(), pending[0].channel),
            ("alert:1:5", 4)
        );
        assert_eq!(pending[0].attempts, 0);
        assert_eq!(s.notify_begin("alert:1:5", 4).unwrap(), 1);
        assert_eq!(s.notify_begin("alert:1:5", 4).unwrap(), 2);
        assert_eq!(s.notify_pending(10).unwrap()[0].attempts, 2);
    }

    /// The count prune never takes a row not yet sent.
    #[test]
    fn the_count_prune_spares_pending_rows() {
        let (_d, mut s) = store();
        for i in 0..6 {
            s.notify_claim(&format!("k{i}"), 1, b"", 100 + i).unwrap();
        }
        for i in 2..6 {
            s.notify_mark(&format!("k{i}"), 1, DeliveryState::Sent, 200)
                .unwrap();
        }
        assert_eq!(s.notify_prune(0, 1).unwrap(), 3, "the 3 oldest sent");
        let left: Vec<String> = (0..6)
            .filter(|i| s.notify_state(&format!("k{i}"), 1).unwrap().is_some())
            .map(|i| format!("k{i}"))
            .collect();
        assert_eq!(left, ["k0", "k1", "k5"]);
    }

    #[test]
    fn the_count_prune_spares_digests_and_the_age_prune_doesnt() {
        let (_d, mut s) = store();
        s.notify_claim("digest:weekly:100", 1, b"", 100).unwrap();
        s.notify_mark("digest:weekly:100", 1, DeliveryState::Sent, 101)
            .unwrap();
        for i in 0..3 {
            s.notify_claim(&format!("alert:{i}"), 1, b"", 200 + i)
                .unwrap();
            s.notify_mark(&format!("alert:{i}"), 1, DeliveryState::Sent, 300)
                .unwrap();
        }
        assert_eq!(s.notify_prune(0, 1).unwrap(), 2, "the 2 oldest alerts");
        assert!(s.notify_state("digest:weekly:100", 1).unwrap().is_some());
        assert!(s.notify_state("alert:2", 1).unwrap().is_some());
        assert_eq!(s.notify_prune(150, 1).unwrap(), 1, "the digest, by age");
        assert_eq!(s.notify_state("digest:weekly:100", 1).unwrap(), None);
    }

    #[test]
    fn recovery_gives_up_stale_rows_and_returns_those_begun_once() {
        let (_d, mut s) = store();
        for (key, created, begun) in [
            ("old", 10, 1),
            ("twice", 100, 2),
            ("once", 100, 1),
            ("fresh", 100, 0),
        ] {
            s.notify_claim(key, 1, b"", created).unwrap();
            for _ in 0..begun {
                s.notify_begin(key, 1).unwrap();
            }
        }
        let (stale, resend) = s.notify_recover(50, 10, 200).unwrap();
        assert_eq!(stale, 2, "too old, and begun twice");
        assert_eq!(
            resend.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(),
            ["once"]
        );
        assert_eq!(
            s.notify_state("old", 1).unwrap(),
            Some(DeliveryState::Failed)
        );
        assert_eq!(
            s.notify_state("fresh", 1).unwrap(),
            Some(DeliveryState::Pending)
        );
        assert!(
            s.notify_recover(50, 0, 200).unwrap().1.is_empty(),
            "bounded"
        );
    }

    /// An update is claimed once per version and kind, even after its rows
    /// are pruned.
    #[test]
    fn an_update_version_is_claimed_once_even_after_a_prune() {
        let (_d, mut s) = store();
        let claims = |v: &str| vec![(format!("update:available:{v}"), 2, b"{}".to_vec())];
        assert!(
            s.notify_claim_update("available", "2.0.0", &claims("2.0.0"), 100)
                .unwrap()
        );
        s.notify_mark("update:available:2.0.0", 2, DeliveryState::Sent, 101)
            .unwrap();
        s.notify_prune(i64::MAX, 0).unwrap();
        assert_eq!(
            s.notify_state("update:available:2.0.0", 2).unwrap(),
            None,
            "pruned"
        );
        assert!(
            !s.notify_claim_update("available", "2.0.0", &claims("2.0.0"), 200)
                .unwrap()
        );
        assert!(s.notify_pending(10).unwrap().is_empty());
        assert!(
            !s.notify_claim_update("installed", "2.0.0", &[], 200)
                .unwrap(),
            "nothing routed: nothing recorded"
        );
        let installed = vec![("update:installed:2.0.0".to_owned(), 2, b"{}".to_vec())];
        assert!(
            s.notify_claim_update("installed", "2.0.0", &installed, 200)
                .unwrap(),
            "per kind, and a route added later still hears of it"
        );
        assert!(
            s.notify_claim_update("available", "2.0.1", &claims("2.0.1"), 200)
                .unwrap()
        );
    }

    #[test]
    fn the_prune_keeps_the_newest_within_the_retention() {
        let (_d, mut s) = store();
        for i in 0..10 {
            s.notify_claim(&format!("k{i}"), 1, b"", 100 + i).unwrap();
            s.notify_mark(&format!("k{i}"), 1, DeliveryState::Sent, 200)
                .unwrap();
        }
        assert_eq!(s.notify_prune(103, 100).unwrap(), 3, "older than 103");
        assert_eq!(s.notify_prune(0, 4).unwrap(), 3, "beyond the newest 4");
        let left: Vec<String> = (0..10)
            .filter(|i| s.notify_state(&format!("k{i}"), 1).unwrap().is_some())
            .map(|i| format!("k{i}"))
            .collect();
        assert_eq!(left, ["k6", "k7", "k8", "k9"]);
    }

    #[test]
    fn a_payload_over_its_bound_is_refused() {
        let (_d, mut s) = store();
        assert!(
            s.notify_claim("big", 1, &vec![7u8; MAX_PAYLOAD + 1], 1)
                .is_err()
        );
        assert!(
            s.notify_claim("fits", 1, &vec![7u8; MAX_PAYLOAD], 1)
                .unwrap()
        );
        assert_eq!(s.notify_state("big", 1).unwrap(), None);
    }

    #[test]
    fn a_begun_delivery_waits_for_the_next_start() {
        let (_d, mut s) = store();
        s.notify_claim("a", 1, b"", 1).unwrap();
        s.notify_claim("b", 1, b"", 2).unwrap();
        s.notify_begin("a", 1).unwrap();
        let keys = |v: Vec<PendingDelivery>| v.into_iter().map(|p| p.key).collect::<Vec<_>>();
        assert_eq!(keys(s.notify_unbegun(None, 10).unwrap()), ["b"]);
        assert_eq!(keys(s.notify_unbegun(Some(1), 10).unwrap()), ["b"]);
        assert!(s.notify_unbegun(Some(2), 10).unwrap().is_empty());
        assert_eq!(keys(s.notify_pending(10).unwrap()), ["a", "b"]);
    }

    #[test]
    fn the_cursor_starts_at_the_newest_alert_and_moves() {
        let (_d, mut s) = store();
        assert_eq!(s.notify_alerts_through().unwrap(), None);
        let none = |_: &[AlertToNotify]| -> Vec<(String, u8, Vec<u8>)> {
            unreachable!("nothing to claim")
        };
        assert!(!s.notify_claim_alerts(10, 1, none).unwrap());
        assert_eq!(s.notify_alerts_through().unwrap(), Some(0), "set at start");
        assert!(
            !s.notify_claim_alerts(10, 1, none).unwrap(),
            "nothing after"
        );
        s.set_notify_alerts_through(42).unwrap();
        assert_eq!(s.notify_alerts_through().unwrap(), Some(42));
    }
}
