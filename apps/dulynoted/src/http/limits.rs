//! In-memory token buckets for the rates in the contract.
//!
//! The clock is injected so the tests can move time without sleeping. The map is capped: a public
//! service is flooded from unbounded addresses, and the least recently used key is evicted rather
//! than letting the map grow without limit.
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

/// The most keys kept. Beyond this the least recently used one is dropped; a flood of addresses
/// then costs an eviction instead of memory.
pub const MAX_KEYS: usize = 4096;

/// Pair attempts allowed per client address per minute.
const PAIR_PER_ADDRESS: f64 = 5.0;
/// Pair attempts allowed across all addresses per minute.
const PAIR_GLOBAL: f64 = 20.0;
/// Failed authentications allowed per client address per minute.
const FAILED_AUTH: f64 = 30.0;
/// Requests allowed per device per minute.
const DEVICE: f64 = 240.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    PairAddress,
    PairGlobal,
    FailedAuth,
    Device,
}

impl Class {
    fn per_minute(self) -> f64 {
        match self {
            Class::PairAddress => PAIR_PER_ADDRESS,
            Class::PairGlobal => PAIR_GLOBAL,
            Class::FailedAuth => FAILED_AUTH,
            Class::Device => DEVICE,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Address(IpAddr),
    Global,
    Device(String),
}

struct Bucket {
    tokens: f64,
    last_ms: i64,
    used: u64,
}

/// The whole rate table. One mutex around it is enough: every operation is a few arithmetic
/// instructions, and no handler holds it across an await.
pub struct Limiter {
    buckets: HashMap<Key, Bucket>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    tick: u64,
}

impl Limiter {
    pub fn new(clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self {
            buckets: HashMap::new(),
            clock,
            tick: 0,
        }
    }

    /// One pairing attempt: the per-address bucket first, then the global one. `Err` carries the
    /// seconds to wait, for `Retry-After`.
    pub fn pair_attempt(&mut self, address: IpAddr) -> Result<(), u64> {
        self.take(&Key::Address(address), Class::PairAddress)?;
        self.take(&Key::Global, Class::PairGlobal)
    }

    /// Whether this address has failed authentication so often that even a correct credential is
    /// refused for now. Read-only: only [`Limiter::failed_auth`] spends the bucket.
    pub fn failed_auth_blocked(&mut self, address: IpAddr) -> Result<(), u64> {
        self.peek(&Key::Address(address), Class::FailedAuth)
    }

    /// Record one failed authentication.
    pub fn failed_auth(&mut self, address: IpAddr) {
        let key = Key::Address(address);
        let (tokens, _) = self.refill(&key, Class::FailedAuth);
        if let Some(bucket) = self.buckets.get_mut(&key) {
            bucket.tokens = (tokens - 1.0).max(0.0);
        }
    }

    /// One authenticated request for a device.
    pub fn device_request(&mut self, device: &str) -> Result<(), u64> {
        self.take(&Key::Device(device.to_owned()), Class::Device)
    }

    /// The number of live buckets, for the cap test.
    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    fn take(&mut self, key: &Key, class: Class) -> Result<(), u64> {
        let (tokens, retry) = self.refill(key, class);
        if tokens >= 1.0 {
            if let Some(bucket) = self.buckets.get_mut(key) {
                bucket.tokens -= 1.0;
            }
            Ok(())
        } else {
            Err(retry)
        }
    }

    fn peek(&mut self, key: &Key, class: Class) -> Result<(), u64> {
        let (tokens, retry) = self.refill(key, class);
        if tokens >= 1.0 { Ok(()) } else { Err(retry) }
    }

    /// Refill on demand and return the current token count plus the seconds until one token.
    fn refill(&mut self, key: &Key, class: Class) -> (f64, u64) {
        let per_minute = class.per_minute();
        let now = (self.clock)();
        self.tick = self.tick.wrapping_add(1);
        let used = self.tick;
        if !self.buckets.contains_key(key) {
            if self.buckets.len() >= MAX_KEYS {
                self.evict_least_recent();
            }
            self.buckets.insert(
                key.clone(),
                Bucket {
                    tokens: per_minute,
                    last_ms: now,
                    used,
                },
            );
        }
        let Some(bucket) = self.buckets.get_mut(key) else {
            return (0.0, 1);
        };
        bucket.used = used;
        if now > bucket.last_ms {
            let elapsed = (now - bucket.last_ms) as f64;
            bucket.tokens = (bucket.tokens + elapsed * per_minute / 60_000.0).min(per_minute);
            bucket.last_ms = now;
        }
        let missing = (1.0 - bucket.tokens).max(0.0);
        let retry = (missing * 60_000.0 / per_minute / 1_000.0).ceil().max(1.0) as u64;
        (bucket.tokens, retry)
    }

    fn evict_least_recent(&mut self) {
        let Some(oldest) = self
            .buckets
            .iter()
            .min_by_key(|(_, bucket)| bucket.used)
            .map(|(key, _)| key.clone())
        else {
            return;
        };
        self.buckets.remove(&oldest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicI64, Ordering};

    fn fixed_clock() -> (Arc<dyn Fn() -> i64 + Send + Sync>, Arc<AtomicI64>) {
        let now = Arc::new(AtomicI64::new(1_767_000_000_000));
        let clock: Arc<dyn Fn() -> i64 + Send + Sync> = {
            let now = now.clone();
            Arc::new(move || now.load(Ordering::Relaxed))
        };
        (clock, now)
    }

    #[test]
    fn pair_address_bucket_spends_and_refills() {
        let (clock, now) = fixed_clock();
        let mut limiter = Limiter::new(clock);
        let address = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
        for _ in 0..5 {
            assert_eq!(limiter.pair_attempt(address), Ok(()));
        }
        assert_eq!(limiter.pair_attempt(address), Err(12));
        now.fetch_add(12_000, Ordering::Relaxed);
        assert_eq!(limiter.pair_attempt(address), Ok(()));
    }

    #[test]
    fn the_map_is_capped() {
        let (clock, _) = fixed_clock();
        let mut limiter = Limiter::new(clock);
        for index in 0..(MAX_KEYS as u32 + 100) {
            let address = IpAddr::V4(Ipv4Addr::from(index.wrapping_mul(2_654_435_761)));
            if limiter.pair_attempt(address).is_err() {
                // Refused by the global bucket: the key still exists, which is what is counted.
            }
        }
        assert!(limiter.len() <= MAX_KEYS);
    }
}
