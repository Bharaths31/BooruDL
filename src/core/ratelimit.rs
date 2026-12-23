//! Polite networking: per-site token buckets and retry backoff.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::core::config::Config;
use crate::core::models::Site;

/// Longest `Retry-After` the app will honor.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);

/// A token bucket: `burst` requests at once, then `rate` per second.
#[derive(Debug)]
pub struct TokenBucket {
    rate: f64,
    burst: f64,
    state: Mutex<BucketState>,
}

#[derive(Debug)]
struct BucketState {
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    /// `rate` requests per second with bursts of up to `burst`. Values
    /// below the minimum are raised to 0.01/s and 1.
    pub fn new(rate: f64, burst: u32) -> Self {
        let burst = f64::from(burst.max(1));
        Self {
            rate: if rate.is_finite() {
                rate.max(0.01)
            } else {
                1.0
            },
            burst,
            state: Mutex::new(BucketState {
                tokens: burst,
                last: Instant::now(),
            }),
        }
    }

    /// Waits until a request may be sent, then takes a token.
    /// Cancel-safe: dropping the future takes nothing.
    pub async fn acquire(&self) {
        loop {
            let wait = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                let now = Instant::now();
                let elapsed = now.duration_since(state.last).as_secs_f64();
                state.tokens = (state.tokens + elapsed * self.rate).min(self.burst);
                state.last = now;
                if state.tokens >= 1.0 {
                    state.tokens -= 1.0;
                    return;
                }
                Duration::from_secs_f64((1.0 - state.tokens) / self.rate)
            };
            tokio::time::sleep(wait).await;
        }
    }
}

/// One bucket per site, built from the config. Clones share the buckets.
#[derive(Debug, Clone)]
pub struct RateLimiters {
    buckets: Arc<Mutex<HashMap<Site, Arc<TokenBucket>>>>,
    /// Rate and burst for sites the config did not list.
    fallback: (f64, u32),
}

impl RateLimiters {
    pub fn from_config(config: &Config) -> Self {
        let buckets = config
            .all_sites()
            .into_iter()
            .map(|site| {
                let bucket = TokenBucket::new(config.requests_per_second(site), config.burst(site));
                (site, Arc::new(bucket))
            })
            .collect();
        Self {
            buckets: Arc::new(Mutex::new(buckets)),
            fallback: (1.0, 2),
        }
    }

    /// Buckets that never make anyone wait in practice; for tests.
    pub fn unlimited() -> Self {
        Self {
            buckets: Arc::new(Mutex::new(HashMap::new())),
            fallback: (1_000_000.0, 1_000_000),
        }
    }

    /// The bucket for `site`, created with the fallback limits if needed.
    pub fn get(&self, site: Site) -> Arc<TokenBucket> {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        let (rate, burst) = self.fallback;
        Arc::clone(
            buckets
                .entry(site)
                .or_insert_with(|| Arc::new(TokenBucket::new(rate, burst))),
        )
    }
}

/// How often and how patiently a request is retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total tries, the first one included. 1 means no retries.
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(60),
        }
    }
}

impl RetryPolicy {
    /// No retries.
    pub const fn none() -> Self {
        Self {
            max_attempts: 1,
            base_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
        }
    }

    /// Wait before retry number `retry` (0 for the first retry):
    /// `base * 2^retry`, capped at `max_delay`, scaled by a random factor in
    /// [0.5, 1.0) so many clients do not retry in lockstep. A server's
    /// `Retry-After` wins when present (up to 5 minutes).
    pub fn delay(&self, retry: u32, retry_after: Option<Duration>) -> Duration {
        if let Some(after) = retry_after {
            return after.min(MAX_RETRY_AFTER);
        }
        let factor = 2u32.saturating_pow(retry.min(16));
        let exp = self.base_delay.saturating_mul(factor).min(self.max_delay);
        exp.mul_f64(0.5 + 0.5 * random_unit())
    }
}

/// A pseudo-random number in [0, 1). Good enough for jitter; not for secrets.
fn random_unit() -> f64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    // 53 random bits fill an f64 mantissa exactly.
    (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn bucket_allows_burst_then_rate() {
        let bucket = TokenBucket::new(2.0, 3);
        let start = Instant::now();
        for _ in 0..3 {
            bucket.acquire().await;
        }
        assert!(start.elapsed() < Duration::from_millis(1));

        // Two more at 2/s take about one second.
        bucket.acquire().await;
        bucket.acquire().await;
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(990), "{elapsed:?}");
        assert!(elapsed <= Duration::from_millis(1100), "{elapsed:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn bucket_refills_while_idle() {
        let bucket = TokenBucket::new(1.0, 2);
        bucket.acquire().await;
        bucket.acquire().await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        let start = Instant::now();
        bucket.acquire().await;
        bucket.acquire().await;
        // Refill is capped at the burst size of 2, so both are immediate.
        assert!(start.elapsed() < Duration::from_millis(1));
    }

    #[test]
    fn backoff_grows_with_jitter_and_caps() {
        let policy = RetryPolicy {
            max_attempts: 10,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(8),
        };
        for retry in 0..8 {
            let full = Duration::from_secs(1 << retry.min(3));
            let d = policy.delay(retry, None);
            assert!(d >= full / 2 && d < full, "retry {retry}: {d:?}");
        }
        assert_eq!(
            policy.delay(0, Some(Duration::from_secs(30))),
            Duration::from_secs(30)
        );
        assert_eq!(
            policy.delay(0, Some(Duration::from_secs(9999))),
            MAX_RETRY_AFTER
        );
    }

    #[test]
    fn random_unit_is_in_range_and_varies() {
        let values: Vec<f64> = (0..100).map(|_| random_unit()).collect();
        assert!(values.iter().all(|v| (0.0..1.0).contains(v)));
        assert!(values.windows(2).any(|w| w[0] != w[1]));
    }
}
