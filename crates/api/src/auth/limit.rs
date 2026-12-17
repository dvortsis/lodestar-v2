//! Token buckets keyed by client IP or key id, bounded in memory.
//!
//! Each key gets `burst` tokens, regaining `refill` a second. An IPv6
//! client is keyed by its /64, since one host usually holds a whole /64;
//! IPv4 by its address. A map never holds more than `max` keys: when it's
//! full, keys whose bucket has fully recovered are forgotten, and if it's
//! still full a newcomer shares one of [`OVERFLOW`] overflow buckets,
//! picked by a seeded hash of its wider network (IPv6 /48, IPv4 /24).
//! Newcomers from one network can then cost each other attempts, but
//! rarely anyone else's, and never memory.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Overflow buckets per map.
const OVERFLOW: usize = 64;

/// A limiter key: what a bucket is kept under, and the wider network that
/// picks its overflow bucket.
pub(crate) trait LimitKey: Eq + Hash + Copy {
    fn bucket(self) -> Self {
        self
    }
    fn network(self) -> u128;
}

impl LimitKey for i64 {
    fn network(self) -> u128 {
        u128::from(self as u64)
    }
}

impl LimitKey for u32 {
    fn network(self) -> u128 {
        u128::from(self)
    }
}

impl LimitKey for IpAddr {
    fn bucket(self) -> IpAddr {
        subnet(self)
    }
    fn network(self) -> u128 {
        match super::proxy::canonical(self) {
            IpAddr::V4(v4) => u128::from(u32::from(v4) & 0xffff_ff00),
            IpAddr::V6(v6) => (1 << 127) | (u128::from(v6) & !((1u128 << 80) - 1)),
        }
    }
}

/// The address a client's limits are kept under: IPv4 as is, IPv6 its /64.
pub(crate) fn subnet(ip: IpAddr) -> IpAddr {
    match super::proxy::canonical(ip) {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !((1u128 << 64) - 1)).into()),
        v4 => v4,
    }
}

#[derive(Debug)]
pub(crate) struct Buckets<K> {
    inner: Mutex<Inner<K>>,
    seed: RandomState,
    burst: f64,
    /// Tokens regained per second (tests set 0, so slow hashing on a busy
    /// runner can't refill a bucket).
    pub(crate) refill: f64,
    max: usize,
}

#[derive(Debug)]
struct Inner<K> {
    map: HashMap<K, Bucket>,
    overflow: [Bucket; OVERFLOW],
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

impl<K: LimitKey> Buckets<K> {
    pub(crate) fn new(burst: f64, refill: f64, max: usize) -> Buckets<K> {
        Buckets {
            inner: Mutex::new(Inner {
                map: HashMap::new(),
                overflow: [Bucket {
                    tokens: burst,
                    at: Instant::now(),
                }; OVERFLOW],
            }),
            seed: RandomState::new(),
            burst,
            refill,
            max,
        }
    }

    /// Takes a token, or says how long until one is back.
    pub(crate) fn take(&self, key: K) -> Result<(), Duration> {
        self.with(key.bucket(), true)
    }

    /// Whether a token is there, without taking it. A key with no bucket
    /// yet passes without getting one, so only keys that have spent
    /// tokens can be refused: a flood of new addresses filling the map
    /// can't make a stranger share the overflow bucket on a check.
    pub(crate) fn check(&self, key: K) -> Result<(), Duration> {
        let key = key.bucket();
        let inner = self.inner.lock().expect("limiter lock");
        let Some(bucket) = inner.map.get(&key) else {
            return Ok(());
        };
        let tokens = self.refilled(bucket, Instant::now());
        if tokens < 1.0 {
            return Err(self.wait(tokens));
        }
        Ok(())
    }

    /// How many keys are tracked (tests).
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().expect("limiter lock").map.len()
    }

    fn with(&self, key: K, take: bool) -> Result<(), Duration> {
        let mut inner = self.inner.lock().expect("limiter lock");
        let now = Instant::now();
        let Inner { map, overflow } = &mut *inner;
        if !map.contains_key(&key) && map.len() >= self.max {
            // Forget keys that have fully recovered.
            map.retain(|_, b| self.refilled(b, now) < self.burst);
        }
        let bucket = if map.contains_key(&key) || map.len() < self.max {
            map.entry(key).or_insert(Bucket {
                tokens: self.burst,
                at: now,
            })
        } else {
            let shard = self.seed.hash_one(key.network()) as usize % OVERFLOW;
            &mut overflow[shard]
        };
        bucket.tokens = self.refilled(bucket, now);
        bucket.at = now;
        if bucket.tokens < 1.0 {
            return Err(self.wait(bucket.tokens));
        }
        if take {
            bucket.tokens -= 1.0;
        }
        Ok(())
    }

    fn refilled(&self, b: &Bucket, now: Instant) -> f64 {
        (b.tokens + now.duration_since(b.at).as_secs_f64() * self.refill).min(self.burst)
    }

    /// Until the bucket holds one token again, rounded up to a second.
    fn wait(&self, tokens: f64) -> Duration {
        if self.refill <= 0.0 {
            return Duration::from_secs(3600);
        }
        Duration::from_secs(((1.0 - tokens) / self.refill).ceil().clamp(1.0, 3600.0) as u64)
    }
}

/// A `Retry-After` value: whole seconds.
pub(crate) fn retry_after(wait: Duration) -> String {
    wait.as_secs().max(1).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_empties_and_says_how_long() {
        let b = Buckets::new(3.0, 0.5, 10);
        for _ in 0..3 {
            assert!(b.take(1u32).is_ok());
        }
        assert_eq!(b.take(1), Err(Duration::from_secs(2)));
        assert_eq!(b.check(1), Err(Duration::from_secs(2)));
        assert!(b.take(2).is_ok(), "keys are separate");
    }

    #[test]
    fn check_takes_nothing() {
        let b = Buckets::new(1.0, 0.0, 10);
        for _ in 0..5 {
            assert!(b.check(1u32).is_ok());
        }
        assert!(b.take(1).is_ok());
        assert_eq!(b.check(1), Err(Duration::from_secs(3600)));
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn the_map_is_bounded() {
        let b = Buckets::new(2.0, 0.0, 4);
        for k in 0..4u32 {
            b.take(ip(&format!("10.0.0.{k}"))).unwrap();
        }
        assert_eq!(b.len(), 4);
        // Full of buckets that haven't recovered: newcomers from one
        // network share an overflow bucket.
        assert!(b.take(ip("192.0.2.1")).is_ok());
        assert!(b.take(ip("192.0.2.2")).is_ok());
        assert!(b.take(ip("192.0.2.3")).is_err(), "one network shares");
        assert_eq!(b.len(), 4);
        // Known keys keep their own.
        assert!(b.take(ip("10.0.0.0")).is_ok());
        assert!(b.take(ip("10.0.0.0")).is_err());
        // A check from a newcomer passes and adds nothing, though its
        // overflow bucket is empty.
        assert!(b.check(ip("192.0.2.4")).is_ok());
        assert_eq!(b.len(), 4);
    }

    #[test]
    fn one_v6_subnet_shares_a_bucket() {
        let b = Buckets::new(2.0, 0.0, 100);
        assert!(b.take(ip("2001:db8::1")).is_ok());
        assert!(b.take(ip("2001:db8::ffff:2")).is_ok());
        assert!(b.take(ip("2001:db8::3")).is_err(), "same /64");
        assert!(b.check(ip("2001:db8::4")).is_err());
        assert!(b.take(ip("2001:db8:0:1::1")).is_ok(), "the next /64");
        assert!(b.take(ip("10.0.0.1")).is_ok());
        assert!(b.take(ip("10.0.0.1")).is_ok());
        assert!(b.take(ip("10.0.0.2")).is_ok(), "IPv4 is per address");
        assert!(
            b.take(ip("::ffff:10.0.0.1")).is_err(),
            "mapped addresses are IPv4"
        );
    }

    #[test]
    fn a_full_map_leaves_other_networks_their_attempts() {
        let b = Buckets::new(2.0, 0.0, 4);
        for k in 0..4u32 {
            b.take(ip(&format!("2001:db8:ffff:{k}::1"))).unwrap();
        }
        // One /48's newcomers, each its own /64, empty their overflow
        // bucket.
        assert!(b.take(ip("2001:db8:1:1::1")).is_ok());
        assert!(b.take(ip("2001:db8:1:2::1")).is_ok());
        assert!(b.take(ip("2001:db8:1:3::1")).is_err());
        // Newcomers from elsewhere land in other buckets. Each of these
        // shares the emptied one by chance at 1 in 64; all of them never.
        let passed = (100..120)
            .filter(|n| b.take(ip(&format!("2001:db8:{n}::1"))).is_ok())
            .count();
        assert!(passed > 0, "every other network was refused");
        assert_eq!(b.len(), 4);
    }

    #[test]
    fn recovered_keys_are_forgotten() {
        // Instant refill: every bucket has recovered by the next call.
        let b = Buckets::new(2.0, 1e9, 4);
        for k in 0..4u32 {
            b.take(k).unwrap();
        }
        std::thread::sleep(Duration::from_millis(2));
        for k in 10..14u32 {
            b.take(k).unwrap();
        }
        assert_eq!(b.len(), 4);
    }

    #[test]
    fn retry_after_is_whole_seconds() {
        assert_eq!(retry_after(Duration::from_millis(10)), "1");
        assert_eq!(retry_after(Duration::from_secs(12)), "12");
    }
}
