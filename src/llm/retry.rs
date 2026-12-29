//! Retry decorator for providers: handles the failures that are worth
//! retrying (rate limits, transient 5xx, network hiccups) with exponential
//! backoff, and never retries what would produce the same result again
//! (auth errors, malformed bodies, mid-stream aborts).
//!
//! Streaming retry safety: never replay assistant output. A preparation
//! count carries no tool arguments and dispatches nothing, so the same
//! pre-output retry policy applies when only that metadata was delivered.
//!
//! Cooldown: after two consecutive *exhausted* retryable
//! failures the endpoint is remembered process-wide and calls fail fast (no
//! request, no retry ladder) for a short, capped window, so concurrent tasks
//! do not all hammer a provider that is already down. A successful round
//! clears the streak.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;

use super::{LlmError, LlmRequest, LlmResponse, Provider, StreamEvent};

const BASE_DELAY: Duration = Duration::from_millis(800);
const MAX_DELAY: Duration = Duration::from_secs(30);

/// Marker prefix on the `LlmError::Api` body handed out while a provider is
/// cooling down: callers can name the reason without parsing provider text.
pub const COOLDOWN_TAG: &str = "provider cooldown";

/// Consecutive *exhausted* retryable failures before a provider cools down.
/// One failed task is a blip; the second means a provider is really down.
const COOLDOWN_AFTER: u32 = 2;
/// Cap on one cooldown window: a transient outage must not sideline a provider
/// for the whole session.
const MAX_COOLDOWN: Duration = Duration::from_secs(60);
/// Failure memory is bounded: at most this many provider endpoints tracked.
const MAX_TRACKED: usize = 64;

#[derive(Debug)]
struct Circuit {
    failures: u32,
    until: Option<tokio::time::Instant>,
    touched: u64,
}

static CIRCUITS: LazyLock<Mutex<HashMap<String, Circuit>>> = LazyLock::new(Default::default);

fn circuits() -> &'static Mutex<HashMap<String, Circuit>> {
    &CIRCUITS
}

fn touch() -> u64 {
    static TICKS: AtomicU64 = AtomicU64::new(1);
    TICKS.fetch_add(1, Ordering::Relaxed)
}

/// Process-wide, time-bounded failure memory per provider endpoint.
///
/// Shared by every agent and task in the process, so concurrent work does not
/// hammer a provider that just failed for all of them. Only transient failures
/// count: auth/format/stream errors repeat identically and are already never
/// retried, so cooling down for them would only delay the same rejection.
pub(crate) struct ProviderCircuit;

impl ProviderCircuit {
    /// Cooldown for a failure streak: 2nd failure → 5s, then 10, 20, 40,
    /// capped at [`MAX_COOLDOWN`].
    pub(crate) fn window(streak: u32) -> Duration {
        let doublings = streak.saturating_sub(COOLDOWN_AFTER).min(5);
        (Duration::from_secs(5) * (1u32 << doublings)).min(MAX_COOLDOWN)
    }

    /// Time left on `key`'s cooldown, or `None` when it is usable.
    pub(crate) fn remaining(key: &str) -> Option<Duration> {
        let now = tokio::time::Instant::now();
        let map = circuits()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let until = map.get(key)?.until?;
        (until > now).then(|| until - now)
    }

    /// A round succeeded: the endpoint is healthy again, forget its streak.
    pub(crate) fn note_success(key: &str) {
        circuits()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(key);
    }

    /// One exhausted retryable failure. Returns the freshly applied cooldown
    /// when the streak crossed the threshold.
    pub(crate) fn note_failure(key: &str, error: &LlmError) -> Option<Duration> {
        if !retryable(error) {
            return None;
        }
        let now = tokio::time::Instant::now();
        let mut map = circuits()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if !map.contains_key(key) && map.len() >= MAX_TRACKED {
            map.retain(|_, circuit| circuit.until.is_none_or(|until| until > now));
            if map.len() >= MAX_TRACKED {
                if let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, circuit)| circuit.touched)
                    .map(|(key, _)| key.clone())
                {
                    map.remove(&oldest);
                }
            }
        }
        let circuit = map.entry(key.to_string()).or_insert(Circuit {
            failures: 0,
            until: None,
            touched: 0,
        });
        circuit.failures = circuit.failures.saturating_add(1);
        circuit.touched = touch();
        if circuit.failures < COOLDOWN_AFTER {
            return None;
        }
        let window = Self::window(circuit.failures);
        circuit.until = Some(now + window);
        Some(window)
    }

    /// Fail-fast error for a provider inside its cooldown window. Shaped as a
    /// 5xx so the agent's fallback policy treats it as transient; the body
    /// carries the tag and the remaining wait.
    pub(crate) fn error(key: &str, remaining: Duration) -> LlmError {
        LlmError::Api {
            status: 503,
            body: format!(
                "{COOLDOWN_TAG}: `{key}` failed repeatedly, not calling it for another {:.1}s",
                remaining.as_secs_f64()
            ),
        }
    }

    #[cfg(test)]
    pub(crate) fn failures(key: &str) -> u32 {
        circuits()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(key)
            .map(|circuit| circuit.failures)
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn reset(key: &str) {
        circuits()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(key);
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RetryWait {
    pub attempt: u32,
    pub limit: u32,
    pub until: tokio::time::Instant,
    pub rate_limited: bool,
}

tokio::task_local! {
    pub(crate) static RETRY_STATUS: tokio::sync::watch::Sender<Option<RetryWait>>;
}

pub struct RetryProvider {
    inner: Arc<dyn Provider>,
    max_retries: u32,
    /// Cooldown key: the wrapped endpoint's own description (wire, model,
    /// base URL), with no retry suffix — rebuilt agents of the same endpoint
    /// must share one circuit.
    key: String,
}

impl RetryProvider {
    pub fn new(inner: Arc<dyn Provider>, max_retries: u32) -> Self {
        let key = inner.describe();
        Self {
            inner,
            max_retries,
            key,
        }
    }

    fn delay(attempt: u32, server_hint_ms: Option<u64>) -> Duration {
        // the server's own Retry-After beats any guess we could make
        if let Some(ms) = server_hint_ms {
            return Duration::from_millis(ms);
        }
        // 800ms, 1.6s, 3.2s ... capped at 30s
        let ms = BASE_DELAY.as_millis() as u64 * (1u64 << attempt.min(8));
        Duration::from_millis(ms).min(MAX_DELAY)
    }
}

fn retryable(err: &LlmError) -> bool {
    match err {
        LlmError::RateLimited { .. } => true,
        LlmError::Api { status, .. } => *status >= 500,
        // Network already covers reqwest transport errors
        LlmError::Network(_) => true,
        // auth / parse / mid-stream failures: retrying repeats the failure
        LlmError::Auth(_) | LlmError::Format(_) | LlmError::Stream(_) => false,
    }
}

#[async_trait]
impl Provider for RetryProvider {
    fn describe(&self) -> String {
        format!("{} (retry×{})", self.inner.describe(), self.max_retries)
    }

    /// Forwarded, never parsed: a wrapper that re-derived the model from its
    /// own description string would break the moment the suffix changed.
    fn model_hint(&self) -> String {
        self.inner.model_hint()
    }

    fn set_max_tokens(&self, limit: Option<u32>) {
        self.inner.set_max_tokens(limit);
    }

    fn reasoning_effort(&self) -> Option<&str> {
        self.inner.reasoning_effort()
    }

    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let mut attempt = 0u32;
        loop {
            // fail fast while the endpoint is cooling down: no request, no
            // retry ladder, so concurrent tasks stop hitting a dead provider
            if let Some(remaining) = ProviderCircuit::remaining(&self.key) {
                return Err(ProviderCircuit::error(&self.key, remaining));
            }
            match self.inner.complete(req.clone()).await {
                Ok(resp) => {
                    ProviderCircuit::note_success(&self.key);
                    return Ok(resp);
                }
                Err(e) if retryable(&e) && attempt < self.max_retries => {
                    attempt += 1;
                    tokio::time::sleep(Self::delay(attempt - 1, e.wait_hint_ms())).await;
                }
                Err(e) => {
                    ProviderCircuit::note_failure(&self.key, &e);
                    return Err(e);
                }
            }
        }
    }

    async fn complete_stream(
        &self,
        req: LlmRequest,
        tx: mpsc::Sender<StreamEvent>,
    ) -> Result<LlmResponse, LlmError> {
        let mut attempt = 0u32;
        loop {
            // same gate as `complete`: a cooling provider is not touched at all
            if let Some(remaining) = ProviderCircuit::remaining(&self.key) {
                return Err(ProviderCircuit::error(&self.key, remaining));
            }
            // inner channel → forward to the caller, counting forwarded events
            let (inner_tx, mut inner_rx) = mpsc::channel::<StreamEvent>(64);
            let external_tx = tx.clone();
            let sent_any = Arc::new(AtomicBool::new(false));
            let forwarder_sent = sent_any.clone();
            let forwarder = tokio::spawn(async move {
                while let Some(ev) = inner_rx.recv().await {
                    if matches!(&ev, StreamEvent::TextDelta(t) if !t.is_empty())
                        || matches!(&ev, StreamEvent::SummaryDelta(t) if !t.trim().is_empty())
                    {
                        forwarder_sent.store(true, Ordering::Relaxed);
                    }
                    // a dropped consumer also stops the provider stream
                    if external_tx.send(ev).await.is_err() {
                        break;
                    }
                }
            });

            let result = self.inner.complete_stream(req.clone(), inner_tx).await;

            match result {
                Ok(resp) => {
                    // inner sender dropped by the provider: drain-then-join so
                    // every remaining event reached the caller before we return
                    let _ = forwarder.await;
                    ProviderCircuit::note_success(&self.key);
                    return Ok(resp);
                }
                Err(e) => {
                    // provider dropped its sender on failure: the forwarder
                    // finishes on its own
                    let _ = forwarder.await;
                    if retryable(&e)
                        && !sent_any.load(Ordering::Relaxed)
                        && attempt < self.max_retries
                    {
                        attempt += 1;
                        let wait = RetryWait {
                            attempt,
                            limit: self.max_retries,
                            until: tokio::time::Instant::now()
                                + Self::delay(attempt - 1, e.wait_hint_ms()),
                            rate_limited: matches!(e, LlmError::RateLimited { .. }),
                        };
                        let _ = RETRY_STATUS.try_with(|status| status.send_replace(Some(wait)));
                        tokio::time::sleep_until(wait.until).await;
                        let _ = RETRY_STATUS.try_with(|status| status.send_replace(None));
                        continue;
                    }
                    ProviderCircuit::note_failure(&self.key, &e);
                    return Err(e);
                }
            }
        }
    }

    /// Discovery is a single cheap GET: forward it straight through (no retry
    /// accounting; the picker tolerates an error by falling back to config).
    async fn model_info(&self) -> Result<Vec<super::ModelInfo>, LlmError> {
        self.inner.model_info().await
    }

    async fn list_models(&self) -> Result<Vec<String>, LlmError> {
        self.inner.list_models().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::types::Message;
    use std::sync::atomic::AtomicUsize;

    fn req() -> LlmRequest {
        LlmRequest {
            messages: vec![Message::user("x")],
            tools: vec![],
        }
    }

    /// Fails the first N calls with `RateLimited`, then succeeds.
    struct FlakyOnce {
        fail_times: AtomicUsize,
        name: &'static str,
    }

    impl FlakyOnce {
        /// Named per test: the circuit memory is process-wide, and tests run
        /// in parallel — sharing one key would leak cooldowns across them.
        fn named(fail_times: usize, name: &'static str) -> Self {
            Self {
                fail_times: AtomicUsize::new(fail_times),
                name,
            }
        }
    }

    #[async_trait]
    impl Provider for FlakyOnce {
        fn describe(&self) -> String {
            self.name.into()
        }
        async fn complete(&self, _req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let left = self.fail_times.fetch_sub(1, Ordering::Relaxed);
            if left > 0 {
                Err(LlmError::RateLimited {
                    retry_after_ms: None,
                })
            } else {
                Ok(LlmResponse {
                    content: Some("ok".into()),
                    ..Default::default()
                })
            }
        }
        async fn complete_stream(
            &self,
            req: LlmRequest,
            tx: mpsc::Sender<StreamEvent>,
        ) -> Result<LlmResponse, LlmError> {
            let resp = self.complete(req).await?;
            let _ = tx.send(StreamEvent::TextDelta("ok".into())).await;
            Ok(resp)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retries_until_success() {
        // fail twice, then succeed; retries must hide both rate limits
        let p: Arc<dyn Provider> = Arc::new(RetryProvider::new(
            Arc::new(FlakyOnce::named(2, "flaky-retry")),
            3,
        ));
        let r = p.complete(req()).await.expect("retry should recover");
        assert_eq!(r.content.as_deref(), Some("ok"));
    }

    #[tokio::test(start_paused = true)]
    async fn budget_exhausted_returns_error() {
        let p: Arc<dyn Provider> = Arc::new(RetryProvider::new(
            Arc::new(FlakyOnce::named(10, "flaky-exhausted")), // fails forever
            2,
        ));
        let err = p.complete(req()).await.expect_err("still failing");
        assert!(matches!(err, LlmError::RateLimited { .. }));
    }

    #[test]
    fn server_hint_beats_exponential_backoff() {
        // the server said wait 5s → exactly that, at any attempt index
        assert_eq!(
            RetryProvider::delay(0, Some(5_000)),
            std::time::Duration::from_secs(5)
        );
        assert_eq!(
            RetryProvider::delay(7, Some(5_000)),
            std::time::Duration::from_secs(5),
            "a later attempt does not inflate the server's own number"
        );
        // no hint → the old exponential ladder, capped at 30s
        assert_eq!(
            RetryProvider::delay(0, None),
            std::time::Duration::from_millis(800)
        );
        assert_eq!(RetryProvider::delay(30, None), MAX_DELAY);
    }

    #[tokio::test(start_paused = true)]
    async fn auth_failures_never_retry() {
        struct AuthFail;
        #[async_trait]
        impl Provider for AuthFail {
            fn describe(&self) -> String {
                "auth".into()
            }
            async fn complete(&self, _r: LlmRequest) -> Result<LlmResponse, LlmError> {
                Err(LlmError::Auth("401".into()))
            }
            async fn complete_stream(
                &self,
                _r: LlmRequest,
                _tx: mpsc::Sender<StreamEvent>,
            ) -> Result<LlmResponse, LlmError> {
                Err(LlmError::Auth("401".into()))
            }
        }
        let p: Arc<dyn Provider> = Arc::new(RetryProvider::new(Arc::new(AuthFail), 3));
        let err = p.complete(req()).await.expect_err("auth never recovers");
        assert!(matches!(err, LlmError::Auth(_)));
    }

    #[tokio::test(start_paused = true)]
    async fn streamed_retry_only_before_first_delta() {
        // emits one delta then fails → that failure is "mid-stream" and must
        // NOT be retried (a retry would duplicate the printed text)
        struct DeltaThenFail {
            calls: AtomicUsize,
        }
        #[async_trait]
        impl Provider for DeltaThenFail {
            fn describe(&self) -> String {
                "mid".into()
            }
            async fn complete(&self, _r: LlmRequest) -> Result<LlmResponse, LlmError> {
                panic!("not used in this test")
            }
            async fn complete_stream(
                &self,
                _r: LlmRequest,
                tx: mpsc::Sender<StreamEvent>,
            ) -> Result<LlmResponse, LlmError> {
                let _ = self.calls.fetch_add(1, Ordering::Relaxed);
                tx.send(StreamEvent::TextDelta("partial".into())).await.ok();
                Err(LlmError::RateLimited {
                    retry_after_ms: None,
                }) // after the delta → never retried
            }
        }
        let inner = Arc::new(DeltaThenFail {
            calls: AtomicUsize::new(0),
        });
        let p: Arc<dyn Provider> =
            Arc::new(RetryProvider::new(inner.clone() as Arc<dyn Provider>, 5));
        let (tx, mut rx) = mpsc::channel(16);
        let err = p
            .complete_stream(req(), tx)
            .await
            .expect_err("mid-stream fails");
        assert!(matches!(err, LlmError::RateLimited { .. }));
        while let Some(StreamEvent::TextDelta(_)) = rx.recv().await {}
        assert_eq!(
            inner.calls.load(Ordering::Relaxed),
            1,
            "no retry after a delta went out"
        );
    }

    #[test]
    fn cooldown_windows_grow_but_stay_bounded() {
        assert_eq!(ProviderCircuit::window(0), Duration::from_secs(5));
        assert_eq!(ProviderCircuit::window(2), Duration::from_secs(5));
        assert_eq!(ProviderCircuit::window(3), Duration::from_secs(10));
        assert_eq!(ProviderCircuit::window(4), Duration::from_secs(20));
        assert_eq!(ProviderCircuit::window(6), MAX_COOLDOWN);
        assert_eq!(ProviderCircuit::window(7), MAX_COOLDOWN);
        assert_eq!(
            ProviderCircuit::window(9_999),
            MAX_COOLDOWN,
            "a long streak never exceeds the cap"
        );
    }

    /// Counts how often the inner provider was actually called.
    struct Broken {
        calls: AtomicUsize,
        name: &'static str,
    }

    #[async_trait]
    impl Provider for Broken {
        fn describe(&self) -> String {
            self.name.into()
        }
        async fn complete(&self, _r: LlmRequest) -> Result<LlmResponse, LlmError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Err(LlmError::http(503, "down"))
        }
        async fn complete_stream(
            &self,
            _r: LlmRequest,
            _tx: mpsc::Sender<StreamEvent>,
        ) -> Result<LlmResponse, LlmError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Err(LlmError::http(503, "down"))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn consecutive_failures_cool_the_provider_down_without_calling_it() {
        const KEY: &str = "circuit-broken";
        ProviderCircuit::reset(KEY);
        let inner = Arc::new(Broken {
            calls: AtomicUsize::new(0),
            name: KEY,
        });
        let p = RetryProvider::new(inner.clone() as Arc<dyn Provider>, 0);

        assert!(p.complete(req()).await.is_err());
        assert_eq!(inner.calls.load(Ordering::Relaxed), 1);
        assert_eq!(ProviderCircuit::failures(KEY), 1);
        assert!(
            ProviderCircuit::remaining(KEY).is_none(),
            "one failed task is still just a blip"
        );

        assert!(p.complete(req()).await.is_err());
        assert_eq!(inner.calls.load(Ordering::Relaxed), 2);
        assert!(
            ProviderCircuit::remaining(KEY).is_some(),
            "the second consecutive failure trips the cooldown"
        );

        let err = p.complete(req()).await.expect_err("fail fast");
        assert!(
            err.to_string().contains(COOLDOWN_TAG),
            "the gate names itself: {err}"
        );
        let (tx, _rx) = mpsc::channel(4);
        let stream_err = p
            .complete_stream(req(), tx)
            .await
            .expect_err("stream shares the gate");
        assert!(
            stream_err.to_string().contains(COOLDOWN_TAG),
            "{stream_err}"
        );
        assert_eq!(
            inner.calls.load(Ordering::Relaxed),
            2,
            "a cooled provider gets no requests at all"
        );
        ProviderCircuit::reset(KEY);
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "local cooldown timing"]
    async fn benchmark_provider_cooldown() {
        let inner = Arc::new(Broken {
            calls: AtomicUsize::new(0),
            name: "bench-cooldown",
        });
        let provider = RetryProvider::new(inner.clone(), 0);
        for _ in 0..2 {
            provider.complete(req()).await.unwrap_err();
        }
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            let error = provider.complete(req()).await.unwrap_err();
            assert!(
                matches!(error, LlmError::Api { status: 503, ref body } if body.starts_with(COOLDOWN_TAG))
            );
        }
        println!(
            "cooldown rejected=1000 forwarded={} elapsed={:?}",
            inner.calls.load(Ordering::Relaxed) - 2,
            start.elapsed()
        );
        assert_eq!(inner.calls.load(Ordering::Relaxed), 2);
        tokio::time::advance(Duration::from_secs(5)).await;
        provider.complete(req()).await.unwrap_err();
        assert_eq!(inner.calls.load(Ordering::Relaxed), 3);
        ProviderCircuit::reset(inner.name);
    }

    #[tokio::test(start_paused = true)]
    async fn a_success_clears_the_failure_streak() {
        const KEY: &str = "circuit-toggle";
        struct Toggle {
            calls: AtomicUsize,
        }
        #[async_trait]
        impl Provider for Toggle {
            fn describe(&self) -> String {
                "circuit-toggle".into()
            }
            async fn complete(&self, _r: LlmRequest) -> Result<LlmResponse, LlmError> {
                let n = self.calls.fetch_add(1, Ordering::Relaxed);
                if n % 2 == 0 {
                    Err(LlmError::http(503, "down"))
                } else {
                    Ok(LlmResponse {
                        content: Some("ok".into()),
                        ..Default::default()
                    })
                }
            }
            async fn complete_stream(
                &self,
                r: LlmRequest,
                _tx: mpsc::Sender<StreamEvent>,
            ) -> Result<LlmResponse, LlmError> {
                self.complete(r).await
            }
        }
        ProviderCircuit::reset(KEY);
        let p = RetryProvider::new(
            Arc::new(Toggle {
                calls: AtomicUsize::new(0),
            }) as Arc<dyn Provider>,
            0,
        );
        assert!(p.complete(req()).await.is_err());
        assert_eq!(ProviderCircuit::failures(KEY), 1);
        p.complete(req()).await.expect("success");
        assert_eq!(
            ProviderCircuit::failures(KEY),
            0,
            "success resets the streak"
        );
        assert!(p.complete(req()).await.is_err());
        assert_eq!(
            ProviderCircuit::failures(KEY),
            1,
            "failures do not pile up across a healthy round"
        );
        assert!(ProviderCircuit::remaining(KEY).is_none());
        ProviderCircuit::reset(KEY);
    }

    #[tokio::test(start_paused = true)]
    async fn streamed_retry_after_preparation_but_before_any_output() {
        struct FailThenEmit {
            calls: AtomicUsize,
        }
        #[async_trait]
        impl Provider for FailThenEmit {
            fn describe(&self) -> String {
                "flaky-stream".into()
            }
            async fn complete(&self, _r: LlmRequest) -> Result<LlmResponse, LlmError> {
                panic!("not used")
            }
            async fn complete_stream(
                &self,
                _r: LlmRequest,
                tx: mpsc::Sender<StreamEvent>,
            ) -> Result<LlmResponse, LlmError> {
                let n = self.calls.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    tx.send(StreamEvent::PreparingAgents(1)).await.unwrap();
                    return Err(LlmError::RateLimited {
                        retry_after_ms: None,
                    });
                }
                tx.send(StreamEvent::TextDelta("ok".into())).await.ok();
                Ok(LlmResponse {
                    content: Some("ok".into()),
                    ..Default::default()
                })
            }
        }
        let inner = Arc::new(FailThenEmit {
            calls: AtomicUsize::new(0),
        });
        let p: Arc<dyn Provider> =
            Arc::new(RetryProvider::new(inner.clone() as Arc<dyn Provider>, 3));
        let (tx, mut rx) = mpsc::channel(16);
        let (status, mut observer) = tokio::sync::watch::channel::<Option<RetryWait>>(None);
        let progress = async {
            observer.changed().await.unwrap();
            let wait = observer.borrow_and_update().unwrap();
            assert_eq!((wait.attempt, wait.limit), (1, 3));
            assert!(wait.rate_limited);
            assert_eq!(wait.until - tokio::time::Instant::now(), BASE_DELAY);
            observer.changed().await.unwrap();
            assert!(observer.borrow().is_none());
        };
        let (result, ()) = tokio::join!(
            RETRY_STATUS.scope(status, p.complete_stream(req(), tx)),
            progress
        );
        let resp = result.expect("pre-delta retry recovers");
        assert_eq!(resp.content.as_deref(), Some("ok"));
        assert_eq!(rx.recv().await, Some(StreamEvent::PreparingAgents(1)));
        let mut got = String::new();
        while let Some(StreamEvent::TextDelta(t)) = rx.recv().await {
            got.push_str(&t);
        }
        assert_eq!(got, "ok", "exactly one delta must reach the consumer");
        assert_eq!(inner.calls.load(Ordering::Relaxed), 2);
    }
}
