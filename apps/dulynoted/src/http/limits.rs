//! In-memory token buckets for the rates in the contract.
//!
//! The clock is injected so the tests can move time without sleeping. The map is capped: a public
//! service is flooded from unbounded addresses, and the least recently used key is evicted rather
//! than letting the map grow without limit.
//!
//! Every class gets its own bucket even for the same client address. Sharing one bucket between
//! the pairing and failed-authentication budgets let a handful of guessed pairing codes lock a
//! correctly paired device out of the API, so the class is part of the key.
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;

/// The most keys kept. Beyond this the least recently used one is dropped; a flood of addresses
/// then costs an eviction instead of memory.
pub const MAX_KEYS: usize = 4096;

/// Requests allowed per client address per minute, over every request including the static files.
const GENERAL: f64 = 600.0;
/// Pair attempts allowed per client address per minute.
const PAIR_PER_ADDRESS: f64 = 5.0;
/// Pair attempts allowed across all addresses per minute.
const PAIR_GLOBAL: f64 = 60.0;
/// Failed authentications allowed per client address per minute.
const FAILED_AUTH: f64 = 30.0;
/// Requests allowed per device per minute.
const DEVICE: f64 = 240.0;
/// The shortest gap between two summary lines for refusals that are not logged one by one.
const SUMMARY_MS: i64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Class {
    General,
    PairAddress,
    PairGlobal,
    FailedAuth,
    Device,
}

impl Class {
    fn per_minute(self) -> f64 {
        match self {
            Class::General => GENERAL,
            Class::PairAddress => PAIR_PER_ADDRESS,
            Class::PairGlobal => PAIR_GLOBAL,
            Class::FailedAuth => FAILED_AUTH,
            Class::Device => DEVICE,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    /// One class for one client address. The class is part of the key so a pairing attempt and a
    /// failed authentication from the same address are never the same budget.
    Address(Class, IpAddr),
    Global(Class),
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
    /// Refusals from the general bucket since the last summary line, for the log.
    rate_limited: u64,
    rate_addresses: HashSet<IpAddr>,
    /// Connections refused at a cap since the last summary line.
    dropped: u64,
    summary_ms: Option<i64>,
}

impl Limiter {
    pub fn new(clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self {
            buckets: HashMap::new(),
            clock,
            tick: 0,
            rate_limited: 0,
            rate_addresses: HashSet::new(),
            dropped: 0,
            summary_ms: None,
        }
    }

    /// One request from a client address, whatever the route. This is the first rate check for a
    /// request that needs nothing but the address.
    pub fn general(&mut self, address: IpAddr) -> Result<(), u64> {
        self.take(&Key::Address(Class::General, address), Class::General)
    }

    /// Whether a pairing attempt may be made: both the per-address and the global bucket must
    /// still hold a token. Read-only, so a successful redeem never spends the budget.
    pub fn pair_peek(&mut self, address: IpAddr) -> Result<(), u64> {
        self.peek(
            &Key::Address(Class::PairAddress, address),
            Class::PairAddress,
        )?;
        self.peek(&Key::Global(Class::PairGlobal), Class::PairGlobal)
    }

    /// Spend one pairing attempt from both buckets, for a redeem that failed.
    pub fn pair_spend(&mut self, address: IpAddr) {
        self.spend(
            &Key::Address(Class::PairAddress, address),
            Class::PairAddress,
        );
        self.spend(&Key::Global(Class::PairGlobal), Class::PairGlobal);
    }

    /// Whether this address has failed authentication so often that even a correct credential is
    /// refused for now. Read-only: only [`Limiter::failed_auth`] spends the bucket.
    pub fn failed_auth_blocked(&mut self, address: IpAddr) -> Result<(), u64> {
        self.peek(&Key::Address(Class::FailedAuth, address), Class::FailedAuth)
    }

    /// Record one failed authentication.
    pub fn failed_auth(&mut self, address: IpAddr) {
        self.spend(&Key::Address(Class::FailedAuth, address), Class::FailedAuth);
    }

    /// One authenticated request for a device.
    pub fn device_request(&mut self, device: &str) -> Result<(), u64> {
        self.take(&Key::Device(device.to_owned()), Class::Device)
    }

    /// Count a request refused by the general bucket. Returns the summary line when one is due:
    /// these refusals are not logged one by one, and a flood cannot fill the log.
    pub fn note_rate_limited(&mut self, address: IpAddr) -> Option<String> {
        self.rate_limited = self.rate_limited.saturating_add(1);
        // The count is bounded like the bucket map: a flood of distinct addresses must not turn
        // the summary itself into unbounded memory.
        if self.rate_addresses.len() < MAX_KEYS {
            self.rate_addresses.insert(address);
        }
        self.summary_line()
    }

    /// Count a connection refused at a cap. Returns the summary line when one is due.
    pub fn note_connection_dropped(&mut self) -> Option<String> {
        self.dropped = self.dropped.saturating_add(1);
        self.summary_line()
    }

    /// The number of live buckets, for the cap test.
    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    fn summary_line(&mut self) -> Option<String> {
        let now = (self.clock)();
        if let Some(last) = self.summary_ms
            && now.saturating_sub(last) < SUMMARY_MS
        {
            return None;
        }
        let limited = std::mem::take(&mut self.rate_limited);
        let addresses = self.rate_addresses.len();
        self.rate_addresses.clear();
        let dropped = std::mem::take(&mut self.dropped);
        if limited == 0 && dropped == 0 {
            return None;
        }
        self.summary_ms = Some(now);
        let mut parts = Vec::new();
        if limited > 0 {
            parts.push(format!(
                "rate-limited {limited} requests from {addresses} addresses"
            ));
        }
        if dropped > 0 {
            parts.push(format!("closed {dropped} connections at the cap"));
        }
        Some(parts.join("; "))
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

    fn spend(&mut self, key: &Key, class: Class) {
        let (tokens, _) = self.refill(key, class);
        if let Some(bucket) = self.buckets.get_mut(key) {
            bucket.tokens = (tokens - 1.0).max(0.0);
        }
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
            assert_eq!(limiter.pair_peek(address), Ok(()));
            limiter.pair_spend(address);
        }
        assert_eq!(limiter.pair_peek(address), Err(12));
        now.fetch_add(12_000, Ordering::Relaxed);
        assert_eq!(limiter.pair_peek(address), Ok(()));
    }

    #[test]
    fn a_successful_peek_never_spends_the_pair_budget() {
        let (clock, _) = fixed_clock();
        let mut limiter = Limiter::new(clock);
        let address = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
        for _ in 0..100 {
            assert_eq!(limiter.pair_peek(address), Ok(()));
        }
    }

    #[test]
    fn classes_never_share_a_bucket_for_one_address() {
        let (clock, now) = fixed_clock();
        let mut limiter = Limiter::new(clock);
        let address = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
        // Draining the pairing budget leaves the failed-auth budget untouched.
        for _ in 0..5 {
            limiter.pair_spend(address);
        }
        assert!(limiter.pair_peek(address).is_err());
        for _ in 0..30 {
            assert_eq!(limiter.failed_auth_blocked(address), Ok(()));
            limiter.failed_auth(address);
        }
        assert_eq!(
            limiter.failed_auth_blocked(address),
            Err(2),
            "the failed-auth budget refills at 30/min"
        );
        // Refilling the pairing budget shows it was never touched by those failures.
        now.fetch_add(60_000, Ordering::Relaxed);
        for _ in 0..5 {
            assert_eq!(
                limiter.pair_peek(address),
                Ok(()),
                "a pairing peek is bounded by its own bucket"
            );
            limiter.pair_spend(address);
        }
        assert!(limiter.pair_peek(address).is_err());
    }

    #[test]
    fn the_general_bucket_is_per_address_and_refills() {
        let (clock, now) = fixed_clock();
        let mut limiter = Limiter::new(clock);
        let one = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
        let two = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10));
        for _ in 0..600 {
            assert_eq!(limiter.general(one), Ok(()));
        }
        assert_eq!(limiter.general(one), Err(1));
        assert_eq!(
            limiter.general(two),
            Ok(()),
            "another address is unaffected"
        );
        now.fetch_add(1_000, Ordering::Relaxed);
        assert_eq!(limiter.general(one), Ok(()));
    }

    #[test]
    fn one_summary_line_per_window() {
        let (clock, now) = fixed_clock();
        let mut limiter = Limiter::new(clock);
        let one = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
        let two = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10));
        assert_eq!(
            limiter.note_rate_limited(one).as_deref(),
            Some("rate-limited 1 requests from 1 addresses")
        );
        assert_eq!(limiter.note_rate_limited(one), None);
        assert_eq!(limiter.note_rate_limited(two), None);
        now.fetch_add(10_000, Ordering::Relaxed);
        assert_eq!(
            limiter.note_rate_limited(two).as_deref(),
            Some("rate-limited 3 requests from 2 addresses")
        );
        now.fetch_add(5_000, Ordering::Relaxed);
        assert_eq!(
            limiter.note_connection_dropped().as_deref(),
            None,
            "the window is still closed"
        );
        now.fetch_add(5_000, Ordering::Relaxed);
        assert_eq!(
            limiter.note_connection_dropped().as_deref(),
            Some("closed 2 connections at the cap")
        );
    }

    #[test]
    fn the_map_is_capped() {
        let (clock, _) = fixed_clock();
        let mut limiter = Limiter::new(clock);
        for index in 0..(MAX_KEYS as u32 + 100) {
            let address = IpAddr::V4(Ipv4Addr::from(index.wrapping_mul(2_654_435_761)));
            if limiter.pair_peek(address).is_err() {
                // Refused by the global bucket: the key still exists, which is what is counted.
            }
        }
        assert!(limiter.len() <= MAX_KEYS);
    }
}
