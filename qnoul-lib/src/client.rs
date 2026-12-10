use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::{Error, Result, RetryPolicy, Spec};

/// Default TypeSafe API base URL.
pub const DEFAULT_BASE_URL: &str = "https://api.typesafe.ai";
/// Default model name.
pub const DEFAULT_MODEL: &str = "jev-latest";
/// Default timeout of one HTTP attempt.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// One retry about to happen.
#[derive(Debug)]
pub struct RetryEvent<'a> {
    /// Index of the spec in `ask_all`, 0 for `ask`.
    pub spec: usize,
    /// Retry number, from 1.
    pub retry: u32,
    /// Wait before the retry.
    pub wait: Duration,
    /// Failure of the previous attempt.
    pub reason: &'a Error,
}

type RetryHook = Arc<dyn Fn(&RetryEvent) + Send + Sync>;

/// Answers to one spec.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    /// One object per row: the state, the row fields and the answer fields.
    pub results: Vec<Value>,
    /// Token usage the server reported, or null.
    pub usage: Value,
    /// Time from the first attempt to the parsed reply.
    pub elapsed: Duration,
    /// Retries made after the first attempt.
    pub retries: u32,
}

/// Configuration for [`Client`].
#[derive(Clone)]
pub struct ClientBuilder {
    api_key: String,
    base_url: String,
    model: String,
    timeout: Duration,
    retry: RetryPolicy,
    on_retry: Option<RetryHook>,
}

impl ClientBuilder {
    /// API base URL, without the systemone path.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// Model for every request.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Timeout of one HTTP attempt.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Backoff for retryable failures.
    pub fn retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry = policy;
        self
    }

    /// Called before each retry wait.
    pub fn on_retry(mut self, hook: impl Fn(&RetryEvent) + Send + Sync + 'static) -> Self {
        self.on_retry = Some(Arc::new(hook));
        self
    }

    /// Build the client.
    pub fn build(self) -> Client {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(self.timeout))
            .http_status_as_error(false)
            .build()
            .into();
        Client {
            agent,
            url: format!("{}{}", self.base_url.trim_end_matches('/'), crate::SYSTEM_ONE_PATH),
            api_key: self.api_key,
            model: self.model,
            retry: self.retry,
            on_retry: self.on_retry,
        }
    }
}

/// Blocking TypeSafe systemone client. Cheap to share across threads by reference.
#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    url: String,
    api_key: String,
    model: String,
    retry: RetryPolicy,
    on_retry: Option<RetryHook>,
}

impl Client {
    /// Builder with defaults for everything but the API key.
    pub fn builder(api_key: impl Into<String>) -> ClientBuilder {
        ClientBuilder {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.to_string(),
            model: DEFAULT_MODEL.to_string(),
            timeout: DEFAULT_TIMEOUT,
            retry: crate::RETRY_POLICY,
            on_retry: None,
        }
    }

    /// Model sent with every request.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Ask the questions of one spec.
    pub fn ask(&self, spec: &Spec) -> Result<Reply> {
        self.ask_indexed(0, spec)
    }

    /// Ask every spec in parallel; results keep the spec order.
    pub fn ask_all(&self, specs: &[Spec]) -> Vec<Result<Reply>> {
        std::thread::scope(|scope| {
            let handles: Vec<_> = specs
                .iter()
                .enumerate()
                .map(|(s, spec)| scope.spawn(move || self.ask_indexed(s, spec)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err(Error::Transport("request thread panicked".into()))))
                .collect()
        })
    }

    fn ask_indexed(&self, s: usize, spec: &Spec) -> Result<Reply> {
        let request = spec.request(&self.model)?;
        let start = Instant::now();
        let (reply, retries) = self.send(s, &request.body)?;
        Ok(Reply {
            results: crate::parse_response(&spec.rows, &request.state, &reply)?,
            usage: reply.get("usage").cloned().unwrap_or(Value::Null),
            elapsed: start.elapsed(),
            retries,
        })
    }

    fn send(&self, s: usize, body: &Value) -> Result<(Value, u32)> {
        let mut retry = 0;
        loop {
            match self.attempt(body) {
                Ok(value) => return Ok((value, retry)),
                Err((e, _)) if !e.is_retryable() => return Err(e),
                Err((e, _)) if retry >= self.retry.max_retries => {
                    return Err(Error::GaveUp { retries: retry, last: Box::new(e) });
                }
                Err((e, server)) => {
                    let wait = crate::retry_delay(&self.retry, retry, random_unit(), server);
                    retry += 1;
                    if let Some(hook) = &self.on_retry {
                        hook(&RetryEvent { spec: s, retry, wait, reason: &e });
                    }
                    std::thread::sleep(wait);
                }
            }
        }
    }

    fn attempt(&self, body: &Value) -> std::result::Result<Value, (Error, Option<Duration>)> {
        let transport = |e: String| (Error::Transport(e), None);
        let mut response = self
            .agent
            .post(&self.url)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .send_json(body)
            .map_err(|e| transport(format!("request failed: {e}")))?;
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        let server = crate::parse_retry_after(header("retry-after-ms").as_deref(), header("retry-after").as_deref());
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|e| transport(format!("reading response: {e}")))?;
        if !(200..300).contains(&status) {
            return Err((Error::Http { status, body: text }, server));
        }
        serde_json::from_str(&text).map_err(|e| (Error::Response(format!("invalid response JSON: {e}")), None))
    }
}

fn random_unit() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let bits = std::collections::hash_map::RandomState::new().build_hasher().finish();
    (bits >> 11) as f64 / (1u64 << 53) as f64
}
