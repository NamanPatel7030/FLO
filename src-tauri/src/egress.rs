//! Egress guard: the ONLY way Flo talks to the network.
//!
//! * localhost (Ollama / LM Studio) — always allowed
//! * known BYOK providers — only when the calling feature is allowed to use cloud
//! * model hub (Hugging Face) — only for model downloads
//! * anything else — denied
//!
//! Every attempt (allowed or not) is recorded in an in-memory log shown in Settings → Privacy.
use crate::model::NetworkLogEntry;
use anyhow::{bail, Result};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostClass {
    Local,
    Provider,
    ModelHub,
    Weather,
    /// track artwork images (YouTube / Spotify thumbnail CDNs)
    Artwork,
    /// Google Calendar / Gmail APIs and token revocation (Connect with Google)
    Google,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Purpose {
    Stt,
    Cleanup,
    Assistant,
    Meeting,
    Attention,
    ModelDownload,
    Test,
    Slack,
    Weather,
    /// a user-added MCP server (only the hosts the user configured)
    Mcp,
    Account,
    /// the thumbnail of what's playing (Now Playing card)
    Artwork,
    /// end-to-end encrypted sync (ciphertext only, to the account host)
    Sync,
    /// Google Calendar + Gmail, straight to googleapis.com with the user's own token
    Google,
}

impl Purpose {
    pub fn as_str(&self) -> &'static str {
        match self {
            Purpose::Stt => "speech-to-text",
            Purpose::Cleanup => "dictation cleanup",
            Purpose::Assistant => "assistant",
            Purpose::Meeting => "meeting notes",
            Purpose::Attention => "attention",
            Purpose::ModelDownload => "model download",
            Purpose::Test => "connection test",
            Purpose::Slack => "slack",
            Purpose::Weather => "weather",
            Purpose::Mcp => "mcp server",
            Purpose::Account => "account sign-in",
            Purpose::Artwork => "now playing artwork",
            Purpose::Sync => "encrypted sync",
            Purpose::Google => "google calendar and gmail",
        }
    }
}

const PROVIDER_HOSTS: &[&str] = &[
    "api.openai.com",
    "api.anthropic.com",
    "generativelanguage.googleapis.com",
    "api.groq.com",
    "openrouter.ai",
    "slack.com",
    "api.minimax.io",
    "api.minimaxi.com",
    "dashscope-intl.aliyuncs.com",
    "dashscope.aliyuncs.com",
    "ollama.com",
    "api.sarvam.ai",
];

/// Calendar (www.googleapis.com/calendar/v3), Gmail, and token revocation. Reachable only for
/// Purpose::Google, with the user's own OAuth token.
const GOOGLE_HOSTS: &[&str] = &["www.googleapis.com", "gmail.googleapis.com", "oauth2.googleapis.com"];

pub fn classify_host(host: &str) -> HostClass {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h == "localhost" || h == "127.0.0.1" || h == "::1" || h == "[::1]" {
        return HostClass::Local;
    }
    if PROVIDER_HOSTS.contains(&h.as_str()) {
        return HostClass::Provider;
    }
    if h == "huggingface.co" || h.ends_with(".huggingface.co") || h == "hf.co" || h.ends_with(".hf.co") {
        return HostClass::ModelHub;
    }
    // weather: key-less, privacy-friendly endpoints (approximate IP location + open-meteo forecast)
    if h == "api.open-meteo.com" || h == "ipapi.co" {
        return HostClass::Weather;
    }
    // now-playing thumbnails: YouTube and Spotify image CDNs only
    if h == "i.ytimg.com" || h == "i.scdn.co" {
        return HostClass::Artwork;
    }
    // Connect with Google: exact API hosts only (generativelanguage.googleapis.com stays a provider)
    if GOOGLE_HOSTS.contains(&h.as_str()) {
        return HostClass::Google;
    }
    HostClass::Unknown
}

pub fn is_allowed(host: &str, purpose: Purpose, cloud_allowed: bool) -> bool {
    match classify_host(host) {
        HostClass::Local => true,
        HostClass::Provider => cloud_allowed && purpose != Purpose::ModelDownload,
        HostClass::ModelHub => purpose == Purpose::ModelDownload,
        HostClass::Weather => purpose == Purpose::Weather,
        HostClass::Artwork => purpose == Purpose::Artwork,
        HostClass::Google => purpose == Purpose::Google,
        HostClass::Unknown => false,
    }
}

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_string()))
        .unwrap_or_default()
}

const LOG_CAP: usize = 500;

#[derive(Clone)]
pub struct Egress {
    log: Arc<Mutex<VecDeque<NetworkLogEntry>>>,
    /// the one account server host (Purpose::Account only)
    account_host: Arc<Mutex<Option<String>>>,
    /// hosts of MCP servers the user added (Purpose::Mcp only)
    mcp_hosts: Arc<Mutex<std::collections::HashSet<String>>>,
    /// one HTTP client per (purpose, cloud allowed), kept for the life of the app so its
    /// connections are reused: a new client per request paid DNS + TCP + TLS every time
    clients: Arc<Mutex<std::collections::HashMap<(Purpose, bool), reqwest::Client>>>,
    /// when each origin last carried a request (a warm-up is skipped while its connection is fresh)
    last_used: Arc<Mutex<std::collections::HashMap<String, std::time::Instant>>>,
}

/// A connection used this recently is still open: no warm-up needed.
pub const WARM_FOR: std::time::Duration = std::time::Duration::from_secs(45);
/// Idle connections are kept this long (most providers close theirs after about a minute).
const POOL_IDLE: std::time::Duration = std::time::Duration::from_secs(75);

/// scheme://host[:port] of a URL ("" when it isn't one).
fn origin_of(url: &str) -> String {
    url::Url::parse(url).ok().filter(|u| u.has_host()).map(|u| u.origin().ascii_serialization()).unwrap_or_default()
}

impl Default for Egress {
    fn default() -> Self {
        Self::new()
    }
}

impl Egress {
    pub fn new() -> Self {
        Self {
            log: Arc::new(Mutex::new(VecDeque::new())),
            account_host: Arc::new(Mutex::new(None)),
            mcp_hosts: Arc::new(Mutex::new(Default::default())),
            clients: Arc::new(Mutex::new(Default::default())),
            last_used: Arc::new(Mutex::new(Default::default())),
        }
    }

    fn push(&self, host: &str, purpose: Purpose, allowed: bool, bytes: u64) {
        self.push_full(host, purpose, allowed, bytes, None, None);
    }

    fn push_full(&self, host: &str, purpose: Purpose, allowed: bool, bytes: u64, tokens_in: Option<u64>, tokens_out: Option<u64>) {
        let mut log = self.log.lock();
        if log.len() >= LOG_CAP {
            log.pop_front();
        }
        log.push_back(NetworkLogEntry {
            at: chrono::Local::now().to_rfc3339(),
            host: host.to_string(),
            purpose: purpose.as_str().to_string(),
            allowed,
            bytes,
            tokens_in,
            tokens_out,
        });
    }

    /// Record a completed AI call with its token usage.
    pub fn record_usage(&self, url: &str, purpose: Purpose, bytes: u64, tokens_in: Option<u64>, tokens_out: Option<u64>) {
        self.touch(url);
        self.push_full(&host_of(url), purpose, true, bytes, tokens_in, tokens_out);
    }

    pub fn allow_account_host(&self, host: &str) {
        *self.account_host.lock() = Some(host.to_ascii_lowercase());
    }

    fn is_account_host(&self, host: &str, purpose: Purpose) -> bool {
        ((purpose == Purpose::Account || purpose == Purpose::Sync) && self.account_host.lock().as_deref() == Some(host.to_ascii_lowercase().as_str()))
            || (purpose == Purpose::Mcp && self.mcp_hosts.lock().contains(&host.to_ascii_lowercase()))
    }

    /// Replace the set of user-configured MCP hosts (reachable for Purpose::Mcp only).
    pub fn set_mcp_hosts(&self, hosts: impl IntoIterator<Item = String>) {
        *self.mcp_hosts.lock() = hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect();
    }

    /// Validate a URL before a request. Logs denials.
    pub fn check(&self, url: &str, purpose: Purpose, cloud_allowed: bool) -> Result<()> {
        let host = host_of(url);
        if self.is_account_host(&host, purpose) {
            return Ok(());
        }
        if host.is_empty() {
            self.push(url, purpose, false, 0);
            bail!("Blocked: invalid URL");
        }
        if !is_allowed(&host, purpose, cloud_allowed) {
            self.push(&host, purpose, false, 0);
            match classify_host(&host) {
                HostClass::Provider => bail!(
                    "Blocked by privacy settings: {} may not use cloud providers. Enable it in Settings → Privacy, or use a local model.",
                    purpose.as_str()
                ),
                _ => bail!("Blocked: {host} is not an allowed host"),
            }
        }
        Ok(())
    }

    /// Record a completed request (bytes sent+received).
    pub fn record(&self, url: &str, purpose: Purpose, bytes: u64) {
        self.touch(url);
        self.push(&host_of(url), purpose, true, bytes);
    }

    pub fn entries(&self) -> Vec<NetworkLogEntry> {
        self.log.lock().iter().rev().cloned().collect()
    }

    /// Note that `url`'s origin just carried a request (its connection is open in the pool).
    fn touch(&self, url: &str) {
        let o = origin_of(url);
        if !o.is_empty() {
            self.last_used.lock().insert(o, std::time::Instant::now());
        }
    }

    /// Is a connection to `url`'s origin likely still open (used within `WARM_FOR`)?
    pub fn is_warm(&self, url: &str) -> bool {
        self.last_used.lock().get(&origin_of(url)).is_some_and(|t| t.elapsed() < WARM_FOR)
    }

    /// Open the connection to `url`'s host ahead of the real request (DNS, TCP and TLS take
    /// 150-600 ms on a cold start), so the request that follows goes out at once. Sends an empty
    /// HEAD to the origin: no key, no user data. Follows the same policy as any request (a host
    /// the purpose may not reach is not contacted, silently) and is skipped while the connection
    /// is still fresh. Returns whether a warm-up went out.
    pub async fn prewarm(&self, url: &str, purpose: Purpose, cloud_allowed: bool) -> bool {
        let host = host_of(url);
        let origin = origin_of(url);
        if host.is_empty() || origin.is_empty() || self.is_warm(url) {
            return false;
        }
        if !(is_allowed(&host, purpose, cloud_allowed) || self.is_account_host(&host, purpose)) {
            return false;
        }
        // mark first, so two key presses in a row don't both warm up
        self.touch(url);
        let t0 = std::time::Instant::now();
        let sent = self.client(purpose, cloud_allowed).head(&origin).timeout(std::time::Duration::from_secs(4)).send().await;
        match sent {
            Ok(_) => {
                self.push(&host, purpose, true, 0);
                log::debug!("warm-up: connection to {host} ready in {} ms", t0.elapsed().as_millis());
                true
            }
            Err(_) => {
                self.last_used.lock().remove(&origin);
                false
            }
        }
    }

    /// HTTP client whose redirects are re-checked against the policy. One client per
    /// (purpose, cloud allowed) for the life of the app: its pooled keep-alive connections are
    /// what make the second request to a provider skip the TLS handshake.
    pub fn client(&self, purpose: Purpose, cloud_allowed: bool) -> reqwest::Client {
        if let Some(c) = self.clients.lock().get(&(purpose, cloud_allowed)) {
            return c.clone();
        }
        // the policy sees the live allow-lists and the log, not the client pool (no cycle)
        let me = Egress { clients: Default::default(), last_used: Default::default(), ..self.clone() };
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            let host = attempt.url().host_str().unwrap_or_default().to_string();
            if attempt.previous().len() > 8 {
                attempt.error("too many redirects")
            } else if is_allowed(&host, purpose, cloud_allowed) || me.is_account_host(&host, purpose) {
                attempt.follow()
            } else {
                me.push(&host, purpose, false, 0);
                attempt.stop()
            }
        });
        let c = reqwest::Client::builder()
            .redirect(policy)
            .user_agent("Flo/0.1")
            .connect_timeout(std::time::Duration::from_secs(10))
            .pool_idle_timeout(POOL_IDLE)
            .tcp_keepalive(std::time::Duration::from_secs(30))
            .tcp_nodelay(true)
            .build()
            .expect("http client");
        self.clients.lock().entry((purpose, cloud_allowed)).or_insert(c).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_hosts_only_for_mcp() {
        let e = Egress::new();
        e.set_mcp_hosts(["mcp.example.com".to_string()]);
        assert!(e.check("https://mcp.example.com/mcp", Purpose::Mcp, false).is_ok());
        assert!(e.check("https://mcp.example.com/mcp", Purpose::Assistant, true).is_err());
        assert!(e.check("https://other.example.com/mcp", Purpose::Mcp, false).is_err());
    }

    #[test]
    fn localhost_always_allowed() {
        assert!(is_allowed("127.0.0.1", Purpose::Attention, false));
        assert!(is_allowed("localhost", Purpose::Assistant, false));
    }

    #[test]
    fn providers_need_cloud_opt_in() {
        assert!(!is_allowed("api.openai.com", Purpose::Assistant, false));
        assert!(is_allowed("api.openai.com", Purpose::Assistant, true));
        assert!(!is_allowed("api.anthropic.com", Purpose::ModelDownload, true));
    }

    #[test]
    fn model_hub_only_for_downloads() {
        assert!(is_allowed("huggingface.co", Purpose::ModelDownload, false));
        assert!(is_allowed("cdn-lfs-us-1.hf.co", Purpose::ModelDownload, false));
        assert!(!is_allowed("huggingface.co", Purpose::Assistant, true));
    }

    #[test]
    fn unknown_hosts_denied_and_logged() {
        let e = Egress::new();
        assert!(e.check("https://api.segment.io/v1/track", Purpose::Test, true).is_err());
        assert!(e.check("https://evil.example.com", Purpose::Assistant, true).is_err());
        let log = e.entries();
        assert_eq!(log.len(), 2);
        assert!(log.iter().all(|l| !l.allowed));
    }

    #[test]
    fn account_host_only_for_account_purpose() {
        let e = Egress::new();
        assert!(e.check("https://flo.example.com/api/app/me", Purpose::Account, true).is_err());
        e.allow_account_host("flo.example.com");
        assert!(e.check("https://flo.example.com/api/app/me", Purpose::Account, true).is_ok());
        assert!(e.check("https://flo.example.com/x", Purpose::Assistant, true).is_err());
        assert!(e.check("https://evil.example.com/x", Purpose::Account, true).is_err());
    }

    #[test]
    fn google_apis_only_for_google() {
        for h in ["www.googleapis.com", "gmail.googleapis.com", "oauth2.googleapis.com"] {
            assert_eq!(classify_host(h), HostClass::Google, "{h}");
            assert!(is_allowed(h, Purpose::Google, false), "{h}");
            assert!(!is_allowed(h, Purpose::Assistant, true), "{h}");
            assert!(!is_allowed(h, Purpose::Slack, true), "{h}");
        }
        // Gemini stays a cloud provider, not a Google-integration host
        assert_eq!(classify_host("generativelanguage.googleapis.com"), HostClass::Provider);
        assert!(!is_allowed("generativelanguage.googleapis.com", Purpose::Google, false));
        assert_eq!(classify_host("evil.googleapis.com"), HostClass::Unknown);
        assert_eq!(classify_host("www.googleapis.com.evil.io"), HostClass::Unknown);
    }

    #[test]
    fn lookalike_hosts_denied() {
        assert_eq!(classify_host("api.openai.com.evil.io"), HostClass::Unknown);
        assert_eq!(classify_host("nothuggingface.co"), HostClass::Unknown);
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[tokio::test]
    async fn a_warm_up_follows_the_same_rules_as_a_request() {
        let e = Egress::new();
        // the assistant may not use the cloud: the provider is not contacted, and nothing is logged
        assert!(!e.prewarm("https://api.anthropic.com/", Purpose::Assistant, false).await);
        // a host that isn't on the list, or not a URL at all
        assert!(!e.prewarm("https://evil.example.com/", Purpose::Assistant, true).await);
        assert!(!e.prewarm("not a url", Purpose::Assistant, true).await);
        assert!(e.entries().is_empty());
        assert!(!e.is_warm("https://api.anthropic.com/v1/messages"));
        // a request marks its origin warm, so the next key press doesn't warm it again
        e.record("https://api.anthropic.com/v1/messages", Purpose::Assistant, 10);
        assert!(e.is_warm("https://api.anthropic.com/"));
        assert!(!e.is_warm("https://api.openai.com/v1"));
        assert!(!e.prewarm("https://api.anthropic.com/", Purpose::Assistant, true).await, "already warm: no extra request");
        assert_eq!(e.entries().len(), 1);
    }

    #[test]
    fn origins() {
        assert_eq!(origin_of("https://api.anthropic.com/v1/messages"), "https://api.anthropic.com");
        assert_eq!(origin_of("http://127.0.0.1:11434/v1"), "http://127.0.0.1:11434");
        assert_eq!(origin_of("nonsense"), "");
    }
}
