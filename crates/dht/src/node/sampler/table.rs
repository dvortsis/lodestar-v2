//! The sampler's memory: its records and its counts, packed, in tables
//! taken once.
//!
//! - **[`Table`]** holds one [`Record`] per node asked or cooling, found
//!   through an index of slot numbers and ordered by when each one ends.
//! - **[`Counts`]** holds how many addresses each IP and each block has.
//!
//! Both are open-addressed: a key's hash names the bucket where its search
//! starts, and the search goes on to the next buckets until it's found or
//! one is free. An entry that leaves closes its gap at once, so no marker
//! of it stays and a table that is always full never has to be rebuilt or
//! grow. They only grow past the size they were made for, which the
//! sampler's own bounds rule out in production.
//!
//! **Hostile input.** Addresses come from strangers, so each table hashes
//! with a random key of its own (SipHash): nobody outside can choose
//! addresses that share a bucket. A quarter of the buckets or more stay
//! free (half in the index), which keeps the searches short whatever the
//! addresses are.

use std::cmp::Ordering;
use std::hash::{BuildHasher, Hash, RandomState};
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::time::Duration;

use tokio::time::Instant;

use super::super::CoolingReason;
use super::super::limits::Network;
use super::{FIRST_FAILURE_BACKOFF, MAX_INTERVAL, State};

/// How many buckets [`Counts`] for `room` keys have: at most three in four
/// are taken. A search reads them in a row.
const fn count_buckets(room: usize) -> usize {
    room.div_ceil(3) * 4
}

/// How many buckets [`Table`]'s index for `room` records has: at most half
/// are taken, since each one a search looks at names a record to read.
const fn index_buckets(room: usize) -> usize {
    room * 2
}

/// The bucket a hash starts at, among `n`.
fn home(hash: u64, n: usize) -> usize {
    ((u128::from(hash) * n as u128) >> 64) as usize
}

/// The first bucket from `at` on, around the end, for which `stop` holds.
/// A table always has free buckets, and `stop` holds for those.
fn seek<T>(buckets: &[T], mut at: usize, stop: impl Fn(&T) -> bool) -> usize {
    while !stop(&buckets[at]) {
        at += 1;
        if at == buckets.len() {
            at = 0;
        }
    }
    at
}

/// Frees bucket `gap`, moving later entries back so that every one is still
/// found from its `home`. Returns the bucket that ends up free, which the
/// caller marks.
fn close<T: Copy>(
    buckets: &mut [T],
    mut gap: usize,
    free: impl Fn(&T) -> bool,
    home: impl Fn(&T) -> usize,
) -> usize {
    let n = buckets.len();
    let mut at = gap;
    loop {
        at = if at + 1 == n { 0 } else { at + 1 };
        let entry = buckets[at];
        if free(&entry) {
            return gap;
        }
        // How far the entry is from its home, and from the gap.
        let (from_home, from_gap) = ((at + n - home(&entry)) % n, (at + n - gap) % n);
        if from_home >= from_gap {
            buckets[gap] = entry;
            gap = at;
        }
    }
}

/// An address as the tables keep it. The flow label isn't part of who a
/// node is and is left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(super) struct Key {
    ip: [u8; 16],
    scope: u32,
    port: u16,
    v6: bool,
}

impl From<&SocketAddr> for Key {
    fn from(addr: &SocketAddr) -> Key {
        let (ip, scope, v6) = match addr {
            SocketAddr::V4(a) => (a.ip().to_ipv6_mapped(), 0, false),
            SocketAddr::V6(a) => (*a.ip(), a.scope_id(), true),
        };
        Key {
            ip: ip.octets(),
            scope,
            port: addr.port(),
            v6,
        }
    }
}

impl Key {
    fn addr(self) -> SocketAddr {
        let ip = Ipv6Addr::from(self.ip);
        match ip.to_ipv4_mapped() {
            Some(v4) if !self.v6 => SocketAddr::from((v4, self.port)),
            _ => SocketAddr::V6(SocketAddrV6::new(ip, self.port, 0, self.scope)),
        }
    }
}

/// An IP as [`Counts`] keeps it: a canonical one ([`IpAddr::to_canonical`]).
pub(super) type IpKey = [u8; 16];

pub(super) fn ip_key(ip: IpAddr) -> IpKey {
    match ip {
        IpAddr::V4(v4) => v4.to_ipv6_mapped().octets(),
        IpAddr::V6(v6) => v6.octets(),
    }
}

/// A block as [`Counts`] keeps it.
pub(super) type BlockKey = [u8; 9];

pub(super) fn block_key(Network(kind, block): Network) -> BlockKey {
    let mut key = [kind; 9];
    key[1..].copy_from_slice(&block.to_be_bytes());
    key
}

#[derive(Debug, Clone, Copy, Default)]
struct Count<K> {
    key: K,
    /// 0: the bucket is free.
    n: u32,
}

/// How often each key was added, for up to `room` keys at once. Nothing is
/// allocated until the first.
#[derive(Debug)]
pub(super) struct Counts<K> {
    buckets: Vec<Count<K>>,
    len: usize,
    room: usize,
    keys: RandomState,
}

impl<K: Copy + Eq + Hash + Default> Counts<K> {
    pub const fn bytes(room: usize) -> usize {
        count_buckets(room) * size_of::<Count<K>>()
    }

    pub fn new(room: usize) -> Self {
        Counts {
            buckets: Vec::new(),
            len: 0,
            room: room.max(1),
            keys: RandomState::new(),
        }
    }

    fn home(&self, key: &K) -> usize {
        home(self.keys.hash_one(key), self.buckets.len())
    }

    /// `key`'s bucket, or the free one where it would go.
    fn at(&self, key: &K) -> usize {
        seek(&self.buckets, self.home(key), |c| c.n == 0 || c.key == *key)
    }

    pub fn get(&self, key: &K) -> u32 {
        if self.len == 0 {
            return 0;
        }
        self.buckets[self.at(key)].n
    }

    pub fn add(&mut self, key: K) {
        if self.buckets.is_empty() {
            self.buckets = vec![Count::default(); count_buckets(self.room)];
        }
        let mut at = self.at(&key);
        if self.buckets[at].n == 0 {
            if self.len == self.room {
                self.grow();
                at = self.at(&key);
            }
            self.len += 1;
        }
        let c = &mut self.buckets[at];
        c.key = key;
        c.n += 1;
    }

    /// Takes one from `key`'s count; at zero the key leaves.
    pub fn sub(&mut self, key: &K) {
        if self.get(key) == 0 {
            debug_assert!(false, "a count released that was never taken");
            return;
        }
        let at = self.at(key);
        self.buckets[at].n -= 1;
        if self.buckets[at].n > 0 {
            return;
        }
        let (n, keys) = (self.buckets.len(), &self.keys);
        let free = close(
            &mut self.buckets,
            at,
            |c| c.n == 0,
            |c| home(keys.hash_one(c.key), n),
        );
        self.buckets[free].n = 0;
        self.len -= 1;
    }

    fn grow(&mut self) {
        self.room *= 2;
        let more = vec![Count::default(); count_buckets(self.room)];
        for c in std::mem::replace(&mut self.buckets, more) {
            if c.n > 0 {
                let at = self.at(&c.key);
                self.buckets[at] = c;
            }
        }
    }

    #[cfg(test)]
    pub fn iter(&self) -> impl Iterator<Item = (K, u32)> + '_ {
        self.buckets
            .iter()
            .filter(|c| c.n > 0)
            .map(|c| (c.key, c.n))
    }

    /// The most buckets a search for a counted key looks at.
    #[cfg(test)]
    pub fn longest_search(&self) -> usize {
        let n = self.buckets.len();
        self.iter()
            .map(|(key, _)| (self.at(&key) + n - self.home(&key)) % n + 1)
            .max()
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub fn heap_bytes(&self) -> usize {
        self.buckets.capacity() * size_of::<Count<K>>()
    }
}

/// What a [`Record`] is: [`State`], with where its streak is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Free,
    InFlight,
    /// In flight, carrying a streak.
    InFlightStreak,
    Cooling(CoolingReason),
    Struck,
}

/// The orders a [`Table`] keeps, each by when a record ends, then by its
/// token, then by its address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Order {
    /// Plain cooldowns, by their end.
    Ends,
    /// First failures' short cooldowns, by their end.
    Short,
    /// Streaks, cooling or not, by their `forget`.
    Streaks,
}

const NONE: u32 = u32::MAX;
/// From a short cooldown's end to its streak's (`super::forget_of`).
const STREAK_NANOS: i64 = (MAX_INTERVAL.as_nanos() - FIRST_FAILURE_BACKOFF.as_nanos()) as i64;

/// One node. 48 bytes.
#[derive(Debug, Clone, Copy)]
struct Record {
    ip: [u8; 16],
    /// A cooldown's end or a streak's `forget`, from [`Table::base`].
    at: i64,
    token: u64,
    /// Its place in the heap of [`Order::Ends`] or [`Order::Short`]; a free
    /// record's is the next free one.
    end_place: u32,
    /// Its place in the heap of [`Order::Streaks`].
    streak_place: u32,
    scope: u32,
    port: u16,
    kind: Kind,
    /// [`V6`] and [`SHORT`].
    flags: u8,
}

/// The record's address is written as IPv6.
const V6: u8 = 1;
/// Its cooldown is a first failure's short one.
const SHORT: u8 = 2;

const _: () = assert!(size_of::<Record>() == 48);

impl Record {
    fn key(&self) -> Key {
        Key {
            ip: self.ip,
            scope: self.scope,
            port: self.port,
            v6: self.flags & V6 != 0,
        }
    }

    fn place(&mut self, order: Order) -> &mut u32 {
        match order {
            Order::Ends | Order::Short => &mut self.end_place,
            Order::Streaks => &mut self.streak_place,
        }
    }
}

/// The records, by address and by [`Order`].
#[derive(Debug)]
pub(super) struct Table {
    /// Slot numbers, [`NONE`] in a free bucket.
    index: Vec<u32>,
    records: Vec<Record>,
    /// The first free slot in `records`, [`NONE`] when there's none.
    free: u32,
    len: usize,
    room: usize,
    /// Heaps of slot numbers, by [`Order`].
    heaps: [Vec<u32>; 3],
    /// What the records' times count from: the first one's.
    base: Option<Instant>,
    keys: RandomState,
}

impl Table {
    /// The heap a full table takes with escalation off (one order).
    pub const fn bytes(room: usize) -> usize {
        room * (size_of::<Record>() + size_of::<u32>()) + index_buckets(room) * size_of::<u32>()
    }

    /// A table for `room` records. Nothing is allocated until the first.
    pub fn new(room: usize) -> Table {
        Table {
            index: Vec::new(),
            records: Vec::new(),
            free: NONE,
            len: 0,
            room: room.max(1),
            heaps: [const { Vec::new() }; 3],
            base: None,
            keys: RandomState::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// How many records are in `order`.
    pub fn count(&self, order: Order) -> usize {
        self.heaps[order as usize].len()
    }

    /// `key`'s bucket, or the free one where it would go.
    fn bucket(&self, key: &Key) -> usize {
        let from = home(self.keys.hash_one(key), self.index.len());
        seek(&self.index, from, |&slot| {
            slot == NONE || self.records[slot as usize].key() == *key
        })
    }

    fn find(&self, addr: &SocketAddr) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        let slot = self.index[self.bucket(&addr.into())];
        (slot != NONE).then_some(slot)
    }

    pub fn contains(&self, addr: &SocketAddr) -> bool {
        self.find(addr).is_some()
    }

    pub fn get(&self, addr: &SocketAddr) -> Option<State> {
        self.find(addr)
            .map(|slot| self.state(&self.records[slot as usize]))
    }

    /// Sets `addr`'s record and its places in the orders; returns the one
    /// it replaces.
    pub fn put(&mut self, addr: SocketAddr, state: State) -> Option<State> {
        let old = match self.find(&addr) {
            Some(slot) => {
                self.unlink(slot);
                Some(slot)
            }
            None => None,
        };
        let was = old.map(|slot| self.state(&self.records[slot as usize]));
        let slot = old.unwrap_or_else(|| self.insert(&addr));
        let mut short = false;
        let (kind, token, at) = match state {
            State::InFlight {
                token,
                streak: None,
            } => (Kind::InFlight, token, None),
            State::InFlight {
                token,
                streak: Some(forget),
            } => (Kind::InFlightStreak, token, Some(forget)),
            State::Cooling {
                until,
                token,
                struck,
                reason,
            } => {
                short = struck;
                (Kind::Cooling(reason), token, Some(until))
            }
            State::Struck { forget, token } => (Kind::Struck, token, Some(forget)),
        };
        let at = at.map_or(0, |t| self.nanos(t));
        let r = &mut self.records[slot as usize];
        (r.kind, r.token, r.at) = (kind, token, at);
        r.flags = r.flags & V6 | if short { SHORT } else { 0 };
        self.link(slot);
        was
    }

    /// Removes `addr`'s record, from the orders too.
    pub fn take(&mut self, addr: &SocketAddr) -> Option<State> {
        let slot = self.find(addr)?;
        self.unlink(slot);
        let was = self.state(&self.records[slot as usize]);
        let gap = self.bucket(&addr.into());
        let (n, keys, records) = (self.index.len(), &self.keys, &self.records);
        let free = close(
            &mut self.index,
            gap,
            |&s| s == NONE,
            |&s| home(keys.hash_one(records[s as usize].key()), n),
        );
        self.index[free] = NONE;
        let r = &mut self.records[slot as usize];
        r.kind = Kind::Free;
        r.end_place = std::mem::replace(&mut self.free, slot);
        self.len -= 1;
        Some(was)
    }

    /// The first record in `order`: when it ends, its token and address.
    pub fn first(&self, order: Order) -> Option<(Instant, u64, SocketAddr)> {
        let &slot = self.heaps[order as usize].first()?;
        Some(self.entry(slot, order))
    }

    /// The first `n` records in `order`.
    pub fn soonest(&self, order: Order, n: usize) -> Vec<(Instant, u64, SocketAddr)> {
        let heap = &self.heaps[order as usize];
        // Places in the heap whose parent is out already.
        let mut open: Vec<usize> = (!heap.is_empty()).then_some(0).into_iter().collect();
        let mut out = Vec::new();
        while out.len() < n
            && let Some(i) =
                (0..open.len()).min_by(|&a, &b| self.compare(order, heap[open[a]], heap[open[b]]))
        {
            let place = open.swap_remove(i);
            out.push(self.entry(heap[place], order));
            open.extend(
                [2 * place + 1, 2 * place + 2]
                    .into_iter()
                    .filter(|&c| c < heap.len()),
            );
        }
        out
    }

    /// Every record, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (SocketAddr, State)> + '_ {
        self.records
            .iter()
            .filter(|r| r.kind != Kind::Free)
            .map(|r| (r.key().addr(), self.state(r)))
    }

    fn insert(&mut self, addr: &SocketAddr) -> u32 {
        if self.index.is_empty() {
            self.index = vec![NONE; index_buckets(self.room)];
            self.records.reserve_exact(self.room);
            self.heaps[Order::Ends as usize].reserve_exact(self.room);
        } else if self.len == self.room {
            self.grow();
        }
        let key = Key::from(addr);
        let record = Record {
            ip: key.ip,
            at: 0,
            token: 0,
            end_place: NONE,
            streak_place: NONE,
            scope: key.scope,
            port: key.port,
            kind: Kind::InFlight,
            flags: if key.v6 { V6 } else { 0 },
        };
        let bucket = self.bucket(&key);
        let slot = if self.free == NONE {
            self.records.push(record);
            u32::try_from(self.records.len() - 1).expect("fewer than 2^32 records")
        } else {
            let slot = self.free;
            let r = &mut self.records[slot as usize];
            self.free = r.end_place;
            *r = record;
            slot
        };
        self.index[bucket] = slot;
        self.len += 1;
        slot
    }

    fn grow(&mut self) {
        self.room *= 2;
        self.records.reserve_exact(self.room - self.records.len());
        self.index = vec![NONE; index_buckets(self.room)];
        for slot in 0..self.records.len() {
            if self.records[slot].kind != Kind::Free {
                let bucket = self.bucket(&self.records[slot].key());
                self.index[bucket] = slot as u32;
            }
        }
    }

    fn nanos(&mut self, t: Instant) -> i64 {
        let base = *self.base.get_or_insert(t);
        let ns = |d: Duration| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
        if t >= base {
            ns(t - base)
        } else {
            -ns(base - t)
        }
    }

    fn instant(&self, at: i64) -> Instant {
        let base = self.base.expect("set with the first time");
        let d = Duration::from_nanos(at.unsigned_abs());
        if at >= 0 { base + d } else { base - d }
    }

    fn state(&self, r: &Record) -> State {
        let token = r.token;
        match r.kind {
            Kind::InFlight => State::InFlight {
                token,
                streak: None,
            },
            Kind::InFlightStreak => State::InFlight {
                token,
                streak: Some(self.instant(r.at)),
            },
            Kind::Cooling(reason) => State::Cooling {
                until: self.instant(r.at),
                token,
                struck: r.flags & SHORT != 0,
                reason,
            },
            Kind::Struck => State::Struck {
                forget: self.instant(r.at),
                token,
            },
            Kind::Free => unreachable!("a free record is in no index"),
        }
    }

    /// When a record ends in `order`: a short cooldown's streak lasts to
    /// its `forget`.
    fn end(&self, slot: u32, order: Order) -> i64 {
        let r = &self.records[slot as usize];
        if order == Order::Streaks && r.kind != Kind::Struck {
            r.at.saturating_add(STREAK_NANOS)
        } else {
            r.at
        }
    }

    fn entry(&self, slot: u32, order: Order) -> (Instant, u64, SocketAddr) {
        let r = &self.records[slot as usize];
        let at = self.instant(self.end(slot, order));
        (at, r.token, r.key().addr())
    }

    fn compare(&self, order: Order, a: u32, b: u32) -> Ordering {
        let of = |slot: u32| (self.end(slot, order), self.records[slot as usize].token);
        of(a).cmp(&of(b)).then_with(|| {
            let addr = |slot: u32| self.records[slot as usize].key().addr();
            addr(a).cmp(&addr(b))
        })
    }

    /// The orders a record is in.
    fn orders(&self, slot: u32) -> &'static [Order] {
        let r = &self.records[slot as usize];
        match r.kind {
            Kind::Free | Kind::InFlight | Kind::InFlightStreak => &[],
            Kind::Cooling(_) if r.flags & SHORT != 0 => &[Order::Short, Order::Streaks],
            Kind::Cooling(_) => &[Order::Ends],
            Kind::Struck => &[Order::Streaks],
        }
    }

    fn link(&mut self, slot: u32) {
        for &order in self.orders(slot) {
            let heap = &mut self.heaps[order as usize];
            if heap.capacity() < self.room {
                heap.reserve_exact(self.room - heap.len());
            }
            heap.push(slot);
            let last = heap.len() - 1;
            self.rise(order, last);
        }
    }

    fn unlink(&mut self, slot: u32) {
        for &order in self.orders(slot) {
            let place = *self.records[slot as usize].place(order) as usize;
            let heap = &mut self.heaps[order as usize];
            heap.swap_remove(place);
            // The last one took its place: it goes up or down from there.
            if place < heap.len() {
                let place = self.rise(order, place);
                self.sink(order, place);
            }
        }
    }

    /// Moves the slot at `place` up to where it belongs; returns its place.
    fn rise(&mut self, order: Order, mut place: usize) -> usize {
        let slot = self.heaps[order as usize][place];
        while place > 0 {
            let parent = (place - 1) / 2;
            let above = self.heaps[order as usize][parent];
            if self.compare(order, slot, above) != Ordering::Less {
                break;
            }
            self.set(order, place, above);
            place = parent;
        }
        self.set(order, place, slot);
        place
    }

    /// Moves the slot at `place` down to where it belongs.
    fn sink(&mut self, order: Order, mut place: usize) {
        let slot = self.heaps[order as usize][place];
        loop {
            let heap = &self.heaps[order as usize];
            let Some(child) = [2 * place + 1, 2 * place + 2]
                .into_iter()
                .filter(|&c| c < heap.len())
                .min_by(|&a, &b| self.compare(order, heap[a], heap[b]))
            else {
                break;
            };
            let below = heap[child];
            if self.compare(order, below, slot) != Ordering::Less {
                break;
            }
            self.set(order, place, below);
            place = child;
        }
        self.set(order, place, slot);
    }

    fn set(&mut self, order: Order, place: usize, slot: u32) {
        self.heaps[order as usize][place] = slot;
        *self.records[slot as usize].place(order) = place as u32;
    }

    #[cfg(test)]
    pub fn heap_bytes(&self) -> usize {
        self.records.capacity() * size_of::<Record>()
            + (self.index.capacity() + self.heaps.iter().map(Vec::capacity).sum::<usize>())
                * size_of::<u32>()
    }

    /// The most buckets a search for a held address looks at.
    #[cfg(test)]
    pub fn longest_search(&self) -> usize {
        let n = self.index.len();
        self.records
            .iter()
            .filter(|r| r.kind != Kind::Free)
            .map(|r| {
                let from = home(self.keys.hash_one(r.key()), n);
                (self.bucket(&r.key()) + n - from) % n + 1
            })
            .max()
            .unwrap_or(0)
    }
}
