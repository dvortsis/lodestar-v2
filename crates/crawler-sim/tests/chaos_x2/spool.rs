//! M8-CHAOS-1's worker with a real spool: every results batch is written
//! to `lodestar_pipeline::spool` before it's sent, and a kill takes
//! everything the worker had in memory, so only what the spool gives back
//! is sent again.
//!
//! The binary's worker spools only while it has no session, and its replay
//! bookkeeping (`WorkerSpool`) is in the binary, which a test here can't
//! link: `crates/lodestar/tests/cluster_gate` covers it. This one spools
//! every batch, so a kill can land anywhere between the write, the send,
//! the answer and the segment's removal.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lodestar_cluster::proto::Payload;
use lodestar_integrations::SecretStore;
use lodestar_pipeline::spool::{Caps, Kind, Record, Spool};

use super::chaos::worker::{Pending, Worker};
use super::ledger::Hash;

/// A segment removed once all of it was answered, kept to be put back.
#[derive(Debug, Clone)]
pub struct Removed {
    path: PathBuf,
    bytes: Vec<u8>,
    batches: usize,
    seq: u64,
    torn: bool,
    pub leases: Vec<(Hash, u64)>,
}

/// What reading the spool back after a kill gave.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reloaded {
    pub batches: usize,
    pub records: usize,
    pub torn: u64,
}

impl Reloaded {
    /// Every whole batch comes back, and every torn frame is noticed.
    fn complete(&self, batches: usize, torn: usize) -> Result<(), String> {
        if (self.batches, self.torn) != (batches, torn as u64) {
            return Err(format!(
                "spool: {batches} whole batches and {torn} torn frames on disk: read {self:?}"
            ));
        }
        Ok(())
    }
}

pub struct Spooled {
    pub w: Worker,
    dir: PathBuf,
    spool: Option<Spool>,
    /// Batches on disk: the id each goes out under now, and the one it was
    /// written with (a replay sends under fresh ids).
    written: HashMap<u64, u64>,
    pub removed: Option<Removed>,
    /// Whole batches a kill left on disk.
    left: usize,
    /// Segments on disk whose last frame is torn: each says so whenever
    /// the spool is read back, until it's removed.
    torn: HashSet<u64>,
}

fn segment(dir: &Path, seq: u64) -> PathBuf {
    dir.join(format!("{seq:016x}.lsp"))
}

fn open(dir: &Path, w: &Worker) -> Result<Spool, String> {
    let sealer = Arc::new(SecretStore::from_key(&[w.index as u8 + 1; 32]));
    Spool::open(dir, w.id.0, Caps::default(), sealer).map_err(|e| format!("the spool: {e}"))
}

impl Spooled {
    pub fn new(w: Worker, scratch: &Path) -> Result<Spooled, String> {
        let dir = scratch.join(format!("spool-{}", w.index));
        let spool = Some(open(&dir, &w)?);
        Ok(Spooled {
            w,
            dir,
            spool,
            written: HashMap::new(),
            removed: None,
            left: 0,
            torn: HashSet::new(),
        })
    }

    fn spool(&mut self) -> &mut Spool {
        self.spool.as_mut().expect("an open spool")
    }

    /// Writes every batch not on disk yet, durably. Returns how many.
    pub fn write(&mut self, now: i64) -> Result<usize, String> {
        let new: Vec<(u64, Pending)> = (self.w.state().outbox.iter())
            .filter(|(b, _)| !self.written.contains_key(b))
            .map(|(&b, p)| (b, p.clone()))
            .collect();
        for (batch, p) in &new {
            let record = Record {
                kind: Kind::Results,
                batch: *batch,
                at: now,
                leases: p.leases.clone(),
                payload: p.payload.bytes.clone(),
            };
            (self.spool().append(&record, now)).map_err(|e| format!("a spool write: {e}"))?;
            self.written.insert(*batch, *batch);
        }
        (self.spool().sync()).map_err(|e| format!("a spool sync: {e}"))?;
        Ok(new.len())
    }

    /// Removes each segment whose every batch was answered.
    pub fn tidy(&mut self, now: i64) -> Result<(), String> {
        let answered: HashSet<u64> = {
            let s = self.w.state();
            (self.written.iter())
                .filter(|(out, _)| s.accepted.contains(out))
                .map(|(_, &b)| b)
                .collect()
        };
        let dir = self.dir.clone();
        let mut torn = std::mem::take(&mut self.torn);
        let spool = self.spool();
        spool.close_active().map_err(|e| e.to_string())?;
        let mut removed = None;
        let mut gone = HashSet::new();
        for seq in spool.segments() {
            let seg = spool.read(seq, now).map_err(|e| e.to_string())?;
            if !seg.records.iter().all(|r| answered.contains(&r.batch)) {
                continue;
            }
            let path = segment(&dir, seq);
            let bytes = fs::read(&path).map_err(|e| format!("a segment: {e}"))?;
            spool.remove(seq).map_err(|e| e.to_string())?;
            gone.extend(seg.records.iter().map(|r| r.batch));
            let batches = seg.records.len();
            let was_torn = torn.remove(&seq);
            let leases: Vec<_> = seg.records.into_iter().flat_map(|r| r.leases).collect();
            if !leases.is_empty() {
                removed = Some(Removed {
                    path,
                    bytes,
                    batches,
                    seq,
                    torn: was_torn,
                    leases,
                });
            }
        }
        self.torn = torn;
        self.written.retain(|_, b| !gone.contains(b));
        self.removed = removed.or(self.removed.take());
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.spool.as_ref().is_none_or(Spool::is_empty)
    }

    /// The process dies: its session, and everything it had in memory.
    pub fn kill(&mut self) {
        self.w.kill();
        self.spool = None;
        self.left = self.written.len();
        self.written.clear();
        let mut s = self.w.state();
        s.outbox.clear();
        s.reports.clear();
        s.last = None;
    }

    /// Cuts the last frame on disk short, as a kill during its write does.
    /// Call it after [`kill`](Self::kill).
    pub fn tear(&mut self) -> Result<(), String> {
        let last = (fs::read_dir(&self.dir).map_err(|e| e.to_string())?)
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "lsp"))
            .max()
            .ok_or("no segment to tear")?;
        let seq = (last.file_stem().and_then(|n| n.to_str()))
            .and_then(|n| u64::from_str_radix(n, 16).ok())
            .ok_or("a segment's name")?;
        let f = (fs::OpenOptions::new().write(true).open(last)).map_err(|e| e.to_string())?;
        let len = f.metadata().map_err(|e| e.to_string())?.len();
        self.left -= 1;
        self.torn.insert(seq);
        f.set_len(len - 5).map_err(|e| e.to_string())
    }

    /// Puts the last removed segment back on disk.
    pub fn put_back(&mut self) -> Result<(), String> {
        let r = self.removed.as_ref().ok_or("no segment was removed")?;
        self.left += r.batches;
        if r.torn {
            self.torn.insert(r.seq);
        }
        fs::write(&r.path, &r.bytes).map_err(|e| format!("a segment put back: {e}"))
    }

    /// The process starts again: everything the kill left in the spool is
    /// read back, each batch to go out under a fresh id.
    pub fn reload(&mut self, now: i64) -> Result<Reloaded, String> {
        let mut spool = open(&self.dir, &self.w)?;
        let mut out = Reloaded::default();
        for seq in spool.segments() {
            for r in (spool.read(seq, now).map_err(|e| e.to_string())?).records {
                let mut s = self.w.state();
                let batch = s.next_batch;
                s.next_batch += 1;
                out.batches += 1;
                out.records += r.leases.len();
                let payload = Payload {
                    batch,
                    bytes: r.payload,
                };
                s.outbox.insert(
                    batch,
                    Pending {
                        payload,
                        leases: r.leases,
                        sent: false,
                    },
                );
                self.written.insert(batch, r.batch);
            }
        }
        out.torn = (spool.stats().dropped_torn).load(std::sync::atomic::Ordering::Relaxed);
        out.complete(self.left, self.torn.len())?;
        self.spool = Some(spool);
        self.w.dead = false;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_missing_from_the_spool_fails() {
        let back = |batches, torn| Reloaded {
            batches,
            records: 0,
            torn,
        };
        assert!(back(3, 0).complete(3, 0).is_ok());
        assert!(back(2, 1).complete(2, 1).is_ok());
        assert!(back(2, 0).complete(3, 0).is_err(), "one lost");
        assert!(back(3, 0).complete(2, 1).is_err(), "a torn one sent");
        assert!(back(1, 1).complete(2, 1).is_err(), "one before it lost");
    }
}
