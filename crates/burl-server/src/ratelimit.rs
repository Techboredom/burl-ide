use axum::http::HeaderMap;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct RateLimitDecision {
    pub allowed: bool,
    pub remaining: u32,
    pub retry_after_secs: u64,
}

#[derive(Debug, Clone)]
struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

/// Lightweight per-IP token-bucket rate limiter.
/// Disabled when `rps <= 0.0`. Honors `X-Forwarded-For` / `X-Real-IP` only when the immediate
/// socket peer is listed in `trusted_proxies`.
pub struct IpRateLimiter {
    rps: f64,
    burst: f64,
    trusted_proxies: Vec<IpAddr>,
    buckets: Mutex<HashMap<IpAddr, TokenBucket>>,
}

impl IpRateLimiter {
    pub fn new(rps: f64, burst: u32, trusted_proxies: Vec<IpAddr>) -> Self {
        let effective_burst = (burst.max(1)) as f64;
        Self {
            rps: if rps.is_finite() && rps > 0.0 {
                rps
            } else {
                0.0
            },
            burst: effective_burst,
            trusted_proxies,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.rps > 0.0
    }

    pub fn rps(&self) -> f64 {
        self.rps
    }

    pub fn extract_client_ip(&self, peer_ip: IpAddr, headers: &HeaderMap) -> IpAddr {
        if !self.trusted_proxies.contains(&peer_ip) {
            return peer_ip;
        }

        if let Some(xff) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
        {
            let parsed: Vec<IpAddr> = xff
                .split(',')
                .filter_map(|part| part.trim().parse::<IpAddr>().ok())
                .collect();
            if !parsed.is_empty() {
                // Walk from the right (closest proxy) and pick the first non-trusted client IP.
                if let Some(client) = parsed
                    .iter()
                    .rev()
                    .find(|ip| !self.trusted_proxies.contains(ip))
                {
                    return *client;
                }
                return parsed[0];
            }
        }

        if let Some(real_ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<IpAddr>().ok())
        {
            return real_ip;
        }

        peer_ip
    }

    pub fn check(&self, ip: IpAddr) -> RateLimitDecision {
        self.check_at(ip, Instant::now())
    }

    fn check_at(&self, ip: IpAddr, now: Instant) -> RateLimitDecision {
        if !self.is_enabled() {
            return RateLimitDecision {
                allowed: true,
                remaining: self.burst as u32,
                retry_after_secs: 0,
            };
        }

        let Ok(mut map) = self.buckets.lock() else {
            return RateLimitDecision {
                allowed: true,
                remaining: 0,
                retry_after_secs: 0,
            };
        };

        // Opportunistic eviction to keep memory bounded under high IP churn.
        if map.len() > 4096 {
            let stale_cutoff = Duration::from_secs(600);
            map.retain(|_, b| now.saturating_duration_since(b.last_refill) < stale_cutoff);
        }

        let bucket = map.entry(ip).or_insert_with(|| TokenBucket {
            tokens: self.burst,
            last_refill: now,
        });

        let elapsed = now
            .saturating_duration_since(bucket.last_refill)
            .as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.rps).min(self.burst);
        bucket.last_refill = now;

        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            RateLimitDecision {
                allowed: true,
                remaining: bucket.tokens.floor() as u32,
                retry_after_secs: 0,
            }
        } else {
            let deficit = 1.0 - bucket.tokens;
            let retry_after = (deficit / self.rps).ceil().max(1.0) as u64;
            RateLimitDecision {
                allowed: false,
                remaining: 0,
                retry_after_secs: retry_after,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::net::Ipv4Addr;

    #[test]
    fn disabled_limiter_always_allows() {
        let limiter = IpRateLimiter::new(0.0, 10, Vec::new());
        assert!(!limiter.is_enabled());
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        for _ in 0..100 {
            assert!(limiter.check(ip).allowed);
        }
    }

    #[test]
    fn enforces_burst_and_refills_over_time() {
        let limiter = IpRateLimiter::new(2.0, 2, Vec::new());
        let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5));
        let t0 = Instant::now();

        assert!(limiter.check_at(ip, t0).allowed);
        assert!(limiter.check_at(ip, t0).allowed);
        let denied = limiter.check_at(ip, t0);
        assert!(!denied.allowed);
        assert!(denied.retry_after_secs >= 1);

        // After 600ms at 2 rps => +1.2 tokens => 1 request allowed again
        let t1 = t0 + Duration::from_millis(600);
        assert!(limiter.check_at(ip, t1).allowed);
        assert!(!limiter.check_at(ip, t1).allowed);
    }

    #[test]
    fn respects_x_forwarded_for_only_from_trusted_proxies() {
        let proxy = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
        let untrusted = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
        let limiter = IpRateLimiter::new(5.0, 10, vec![proxy]);

        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 127.0.0.1"),
        );

        assert_eq!(
            limiter.extract_client_ip(proxy, &headers),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9))
        );
        // Untrusted peer cannot spoof client IP
        assert_eq!(limiter.extract_client_ip(untrusted, &headers), untrusted);
    }
}
