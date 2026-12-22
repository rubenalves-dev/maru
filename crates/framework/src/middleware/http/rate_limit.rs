use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderName, HeaderValue};

use crate::{
    context::Context,
    error::{FrameworkError, FrameworkResult},
    middleware::{Middleware, middleware},
    operation::OperationInfo,
};

#[derive(Debug, Clone)]
pub struct RateLimitDecision {
    pub allowed: bool,
    pub limit: u64,
    pub remaining: u64,
    pub retry_after: Option<Duration>,
    pub reset_after: Option<Duration>,
}

#[async_trait]
pub trait RateLimiter: Send + Sync + 'static {
    async fn check(&self, key: &str, now: Instant) -> FrameworkResult<RateLimitDecision>;
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

pub struct TokenBucketLimiter {
    burst: u64,
    refill: u64,
    period: Duration,
    max_buckets: usize,
    buckets: Mutex<HashMap<String, Bucket>>,
}

impl TokenBucketLimiter {
    pub fn new(burst: u64, refill: u64, period: Duration) -> Self {
        Self {
            burst,
            refill,
            period,
            max_buckets: 10_000,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_max_buckets(mut self, max_buckets: usize) -> Self {
        self.max_buckets = max_buckets.max(1);
        self
    }

    fn rate_per_second(&self) -> f64 {
        if self.refill == 0 || self.period.is_zero() {
            return 0.0;
        }
        self.refill as f64 / self.period.as_secs_f64()
    }

    fn full_refill_duration(&self) -> Option<Duration> {
        let rate = self.rate_per_second();
        if rate <= 0.0 {
            return None;
        }
        Some(Duration::from_secs_f64(self.burst as f64 / rate))
    }
}

#[async_trait]
impl RateLimiter for TokenBucketLimiter {
    async fn check(&self, key: &str, now: Instant) -> FrameworkResult<RateLimitDecision> {
        if self.burst == 0 {
            return Ok(RateLimitDecision {
                allowed: false,
                limit: 0,
                remaining: 0,
                retry_after: None,
                reset_after: None,
            });
        }
        let rate = self.rate_per_second();
        let limit = self.burst as f64;
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if buckets.len() > self.max_buckets
            && let Some(full_after) = self.full_refill_duration()
        {
            buckets.retain(|_, bucket| now.saturating_duration_since(bucket.last) < full_after);
        }
        let bucket = buckets.entry(key.to_owned()).or_insert(Bucket {
            tokens: limit,
            last: now,
        });
        let elapsed = now.saturating_duration_since(bucket.last).as_secs_f64();
        if rate > 0.0 {
            bucket.tokens = (bucket.tokens + elapsed * rate).min(limit);
        }
        bucket.last = now;
        let allowed = bucket.tokens >= 1.0;
        if allowed {
            bucket.tokens -= 1.0;
        }
        let remaining = bucket.tokens.floor().clamp(0.0, limit) as u64;
        let retry_after = if allowed || rate <= 0.0 {
            None
        } else {
            Some(Duration::from_secs_f64(
                (1.0 - bucket.tokens).max(0.0) / rate,
            ))
        };
        let reset_after = if rate <= 0.0 {
            None
        } else {
            Some(Duration::from_secs_f64(
                (limit - bucket.tokens).max(0.0) / rate,
            ))
        };
        Ok(RateLimitDecision {
            allowed,
            limit: self.burst,
            remaining,
            retry_after,
            reset_after,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CookieFallback {
    #[default]
    Ip,
    Shared,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MissingKey {
    #[default]
    Operation,
    Skip,
}

pub type RateLimitKeyFn = Arc<dyn Fn(&OperationInfo, &Context) -> Option<String> + Send + Sync>;

pub enum RateLimitKey {
    Ip,
    IpAndUserAgent,
    Cookie {
        name: String,
        fallback: CookieFallback,
    },
    Custom(RateLimitKeyFn),
}

impl RateLimitKey {
    pub fn ip() -> Self {
        Self::Ip
    }

    pub fn ip_and_user_agent() -> Self {
        Self::IpAndUserAgent
    }

    pub fn cookie(name: impl Into<String>) -> Self {
        Self::Cookie {
            name: name.into(),
            fallback: CookieFallback::Ip,
        }
    }

    pub fn cookie_with_fallback(name: impl Into<String>, fallback: CookieFallback) -> Self {
        Self::Cookie {
            name: name.into(),
            fallback,
        }
    }

    pub fn custom(
        f: impl Fn(&OperationInfo, &Context) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self::Custom(Arc::new(f))
    }
}

pub struct RateLimitConfig {
    key: RateLimitKey,
    burst: u64,
    refill: u64,
    period: Duration,
    custom_limiter: Option<Arc<dyn RateLimiter>>,
    emit_headers: bool,
    trust_forwarded_for: bool,
    missing_key: MissingKey,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            key: RateLimitKey::Ip,
            burst: 60,
            refill: 60,
            period: Duration::from_secs(60),
            custom_limiter: None,
            emit_headers: true,
            trust_forwarded_for: false,
            missing_key: MissingKey::Operation,
        }
    }
}

impl RateLimitConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn key(mut self, key: RateLimitKey) -> Self {
        self.key = key;
        self
    }

    pub fn burst(mut self, burst: u64) -> Self {
        self.burst = burst;
        self
    }

    pub fn refill(mut self, refill: u64) -> Self {
        self.refill = refill;
        self
    }

    pub fn period(mut self, period: Duration) -> Self {
        self.period = period;
        self
    }

    pub fn limiter(mut self, limiter: Arc<dyn RateLimiter>) -> Self {
        self.custom_limiter = Some(limiter);
        self
    }

    pub fn emit_headers(mut self, emit: bool) -> Self {
        self.emit_headers = emit;
        self
    }

    pub fn trust_forwarded_for(mut self, trust: bool) -> Self {
        self.trust_forwarded_for = trust;
        self
    }

    pub fn on_missing_key(mut self, behavior: MissingKey) -> Self {
        self.missing_key = behavior;
        self
    }
}

#[derive(Debug)]
pub struct LimitOutcome {
    pub allowed: bool,
    pub headers: Vec<(String, String)>,
    pub error: Option<FrameworkError>,
}

impl LimitOutcome {
    pub fn allow(headers: Vec<(String, String)>) -> Self {
        Self {
            allowed: true,
            headers,
            error: None,
        }
    }

    pub fn deny(error: FrameworkError, headers: Vec<(String, String)>) -> Self {
        Self {
            allowed: false,
            headers,
            error: Some(error),
        }
    }
}

#[async_trait]
pub trait RateLimitPolicy: Send + Sync + 'static {
    async fn check(&self, info: &OperationInfo, ctx: &Context) -> FrameworkResult<LimitOutcome>;
}

struct ConfiguredRateLimit {
    config: RateLimitConfig,
    limiter: Arc<dyn RateLimiter>,
}

#[async_trait]
impl RateLimitPolicy for ConfiguredRateLimit {
    async fn check(&self, info: &OperationInfo, ctx: &Context) -> FrameworkResult<LimitOutcome> {
        let Some(key) = resolve_key(&self.config, info, ctx) else {
            return Ok(LimitOutcome::allow(Vec::new()));
        };
        let decision = self.limiter.check(&key, Instant::now()).await?;
        let mut headers = Vec::new();
        if self.config.emit_headers {
            headers.push(("X-RateLimit-Limit".into(), decision.limit.to_string()));
            headers.push((
                "X-RateLimit-Remaining".into(),
                decision.remaining.to_string(),
            ));
            if let Some(reset) = decision.reset_after {
                headers.push(("X-RateLimit-Reset".into(), ceil_secs(reset).to_string()));
            }
        }
        if !decision.allowed {
            if let Some(retry) = decision.retry_after {
                headers.push(("Retry-After".into(), ceil_secs(retry).max(1).to_string()));
            }
            let error = FrameworkError::too_many_requests("rate_limited", "Too many requests");
            return Ok(LimitOutcome::deny(error, headers));
        }
        Ok(LimitOutcome::allow(headers))
    }
}

pub fn rate_limit(config: RateLimitConfig) -> Middleware {
    let limiter = config.custom_limiter.clone().unwrap_or_else(|| {
        Arc::new(TokenBucketLimiter::new(
            config.burst,
            config.refill,
            config.period,
        ))
    });
    rate_limit_with(ConfiguredRateLimit { config, limiter })
}

pub fn rate_limit_with<P>(policy: P) -> Middleware
where
    P: RateLimitPolicy,
{
    let policy: Arc<dyn RateLimitPolicy> = Arc::new(policy);
    middleware(move |info, ctx, next| {
        let policy = Arc::clone(&policy);
        Box::pin(async move {
            let outcome = policy.check(info, &ctx).await?;
            let headers = parse_headers(outcome.headers);
            if !outcome.allowed {
                let mut error = outcome.error.unwrap_or_else(|| {
                    FrameworkError::too_many_requests("rate_limited", "Too many requests")
                });
                apply_error_headers(&mut error, headers);
                return Err(error);
            }
            let mut result = next(ctx).await;
            match &mut result {
                Ok(response) => apply_response_headers(&mut response.headers, headers),
                Err(error) => apply_error_headers(error, headers),
            }
            result
        })
    })
}

fn resolve_key(config: &RateLimitConfig, info: &OperationInfo, ctx: &Context) -> Option<String> {
    let key = match &config.key {
        RateLimitKey::Ip => {
            effective_ip(ctx, config.trust_forwarded_for).map(|ip| format!("ip:{ip}"))
        }
        RateLimitKey::IpAndUserAgent => effective_ip(ctx, config.trust_forwarded_for).map(|ip| {
            let user_agent = ctx.header("user-agent").unwrap_or("");
            format!("ip:{ip}|ua:{user_agent}")
        }),
        RateLimitKey::Cookie { name, fallback } => match cookie_value(ctx, name) {
            Some(value) => Some(format!("cookie:{name}:{value}")),
            None => match fallback {
                CookieFallback::Ip => {
                    effective_ip(ctx, config.trust_forwarded_for).map(|ip| format!("ip:{ip}"))
                }
                CookieFallback::Shared => Some(format!("cookie:{name}:<missing>")),
                CookieFallback::Skip => return None,
            },
        },
        RateLimitKey::Custom(f) => f(info, ctx),
    };
    match key {
        Some(key) => Some(key),
        None => match config.missing_key {
            MissingKey::Skip => None,
            MissingKey::Operation => Some(format!("operation:{}", info.id)),
        },
    }
}

fn effective_ip(ctx: &Context, trust_forwarded_for: bool) -> Option<IpAddr> {
    if trust_forwarded_for {
        for value in ctx.headers().get_all("x-forwarded-for") {
            if let Ok(header) = value.to_str() {
                for part in header.split(',') {
                    if let Ok(ip) = part.trim().parse::<IpAddr>() {
                        return Some(ip);
                    }
                }
            }
        }
    }
    ctx.client_ip()
}

fn cookie_value(ctx: &Context, name: &str) -> Option<String> {
    for value in ctx.headers().get_all("cookie") {
        let Ok(header) = value.to_str() else {
            continue;
        };
        for part in header.split(';') {
            let part = part.trim();
            if let Some((key, value)) = part.split_once('=')
                && key.trim() == name
            {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

fn parse_headers(headers: Vec<(String, String)>) -> Vec<(HeaderName, HeaderValue)> {
    let mut out = Vec::new();
    for (name, value) in headers {
        let name = match name.parse::<HeaderName>() {
            Ok(name) => name,
            Err(error) => {
                tracing::warn!(%error, header = %name, "ignoring invalid rate-limit header name");
                continue;
            }
        };
        let value = match HeaderValue::from_str(&value) {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(%error, header = %name, "ignoring invalid rate-limit header value");
                continue;
            }
        };
        out.push((name, value));
    }
    out
}

fn apply_response_headers(map: &mut HeaderMap, headers: Vec<(HeaderName, HeaderValue)>) {
    for (name, value) in headers {
        map.insert(name, value);
    }
}

fn apply_error_headers(error: &mut FrameworkError, headers: Vec<(HeaderName, HeaderValue)>) {
    for (name, value) in headers {
        error
            .headers
            .retain(|(existing, _)| existing.as_str() != name.as_str());
        error.headers.push((name, value));
    }
}

fn ceil_secs(duration: Duration) -> u64 {
    let secs = duration.as_secs_f64().ceil();
    if secs <= 0.0 { 0 } else { secs as u64 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        context::{ClientIp, Principal, Tenant},
        operation::OperationInfo,
        transports::http::response::OperationResponse,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn info() -> OperationInfo {
        OperationInfo::new("items.list")
    }

    fn ctx(ip: Option<IpAddr>, headers: &[(&str, &str)]) -> Context {
        let mut builder = Context::builder("items.list")
            .method(axum::http::Method::GET)
            .path("/items")
            .tenant(Tenant::new("acme"))
            .principal(Principal::new("alice"));
        if let Some(ip) = ip {
            builder = builder.extension(ClientIp(ip));
        }
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
        builder.build()
    }

    fn ip() -> IpAddr {
        "203.0.113.7".parse().unwrap()
    }

    async fn run(
        mw: &Middleware,
        info: &OperationInfo,
        ctx: Context,
    ) -> FrameworkResult<OperationResponse> {
        mw(
            info,
            ctx,
            Box::new(|_ctx| {
                Box::pin(async { Ok(OperationResponse::new(axum::http::StatusCode::OK, None)) })
            }),
        )
        .await
    }

    #[tokio::test]
    async fn token_bucket_allows_burst_then_denies_with_retry_after() {
        let limiter = TokenBucketLimiter::new(2, 2, Duration::from_secs(10));
        let t0 = Instant::now();
        let first = limiter.check("k", t0).await.unwrap();
        let second = limiter.check("k", t0).await.unwrap();
        let third = limiter.check("k", t0).await.unwrap();
        assert!(first.allowed);
        assert!(second.allowed);
        assert!(!third.allowed);
        assert_eq!(third.remaining, 0);
        assert!(third.retry_after.unwrap() > Duration::from_secs(4));
        let later = limiter
            .check("k", t0 + Duration::from_secs(5))
            .await
            .unwrap();
        assert!(later.allowed);
    }

    #[tokio::test]
    async fn middleware_sets_headers_and_429_with_retry_after() {
        let mw = rate_limit(
            RateLimitConfig::new()
                .key(RateLimitKey::ip())
                .burst(1)
                .refill(1)
                .period(Duration::from_secs(30)),
        );
        let info = info();
        let ok = run(&mw, &info, ctx(Some(ip()), &[])).await.unwrap();
        assert_eq!(ok.headers["x-ratelimit-limit"], "1");
        assert_eq!(ok.headers["x-ratelimit-remaining"], "0");

        let error = run(&mw, &info, ctx(Some(ip()), &[])).await.unwrap_err();
        assert_eq!(error.status, 429);
        assert_eq!(error.code, "rate_limited");
        let retry = error
            .headers
            .iter()
            .find(|(name, _)| name == "retry-after")
            .map(|(_, value)| value.to_str().unwrap().parse::<u64>().unwrap())
            .unwrap();
        assert!(retry >= 29);
        assert!(
            error
                .headers
                .iter()
                .any(|(name, _)| name == "x-ratelimit-limit")
        );
    }

    #[tokio::test]
    async fn ip_user_agent_and_cookie_keys_are_separate() {
        let mw = rate_limit(
            RateLimitConfig::new()
                .key(RateLimitKey::ip_and_user_agent())
                .burst(1)
                .refill(1)
                .period(Duration::from_secs(60)),
        );
        let info = info();
        assert!(
            run(&mw, &info, ctx(Some(ip()), &[("user-agent", "a")]))
                .await
                .is_ok()
        );
        assert!(
            run(&mw, &info, ctx(Some(ip()), &[("user-agent", "a")]))
                .await
                .is_err()
        );
        assert!(
            run(&mw, &info, ctx(Some(ip()), &[("user-agent", "b")]))
                .await
                .is_ok()
        );

        let mw = rate_limit(
            RateLimitConfig::new()
                .key(RateLimitKey::cookie("session"))
                .burst(1)
                .refill(1)
                .period(Duration::from_secs(60)),
        );
        assert!(
            run(&mw, &info, ctx(Some(ip()), &[("cookie", "session=a")]))
                .await
                .is_ok()
        );
        assert!(
            run(&mw, &info, ctx(Some(ip()), &[("cookie", "session=a")]))
                .await
                .is_err()
        );
        assert!(
            run(&mw, &info, ctx(Some(ip()), &[("cookie", "session=b")]))
                .await
                .is_ok()
        );
        // Missing cookie falls back to IP.
        assert!(run(&mw, &info, ctx(Some(ip()), &[])).await.is_ok());
        assert!(run(&mw, &info, ctx(Some(ip()), &[])).await.is_err());
    }

    #[tokio::test]
    async fn forwarded_for_is_ignored_unless_trusted() {
        let headers = [("x-forwarded-for", "198.51.100.4")];
        let mw = rate_limit(
            RateLimitConfig::new()
                .key(RateLimitKey::ip())
                .burst(1)
                .refill(1)
                .period(Duration::from_secs(60)),
        );
        let info = info();
        // Even though XFF differs, the untrusted policy keys by peer IP.
        assert!(run(&mw, &info, ctx(Some(ip()), &headers)).await.is_ok());
        assert!(run(&mw, &info, ctx(Some(ip()), &headers)).await.is_err());

        let mw = rate_limit(
            RateLimitConfig::new()
                .key(RateLimitKey::ip())
                .trust_forwarded_for(true)
                .burst(1)
                .refill(1)
                .period(Duration::from_secs(60)),
        );
        assert!(run(&mw, &info, ctx(Some(ip()), &headers)).await.is_ok());
        assert!(run(&mw, &info, ctx(Some(ip()), &headers)).await.is_err());
        let other = [("x-forwarded-for", "198.51.100.5")];
        assert!(run(&mw, &info, ctx(Some(ip()), &other)).await.is_ok());
    }

    struct CountingPolicy {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl RateLimitPolicy for CountingPolicy {
        async fn check(
            &self,
            _info: &OperationInfo,
            _ctx: &Context,
        ) -> FrameworkResult<LimitOutcome> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(LimitOutcome::allow(vec![("X-Custom".into(), "yes".into())]))
            } else {
                Ok(LimitOutcome::deny(
                    FrameworkError::too_many_requests("slow_down", "slow down"),
                    vec![("Retry-After".into(), "5".into())],
                ))
            }
        }
    }

    #[tokio::test]
    async fn custom_policy_can_allow_and_deny() {
        let mw = rate_limit_with(CountingPolicy {
            calls: AtomicUsize::new(0),
        });
        let info = info();
        let ok = run(&mw, &info, ctx(Some(ip()), &[])).await.unwrap();
        assert_eq!(ok.headers["x-custom"], "yes");
        let error = run(&mw, &info, ctx(Some(ip()), &[])).await.unwrap_err();
        assert_eq!(error.status, 429);
        assert_eq!(error.code, "slow_down");
        assert!(
            error
                .headers
                .iter()
                .any(|(name, value)| name == "retry-after" && value == "5")
        );
    }
}
