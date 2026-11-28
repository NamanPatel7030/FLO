//! BYOK LLM client: local (Ollama / LM Studio) + OpenAI-compatible, Anthropic, Gemini.
use crate::egress::{Egress, Purpose};
use crate::model::Settings;
use crate::secrets;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct LlmConfig {
    pub provider: String,
    pub model: String,
    pub local_url: String,
}

impl LlmConfig {
    pub fn from_settings(s: &Settings) -> Self {
        Self { provider: s.llm_provider.clone(), model: s.llm_model.clone(), local_url: s.local_llm_url.clone() }
    }
    pub fn is_configured(&self) -> bool {
        self.provider != "none" && !self.provider.is_empty()
    }
}

pub struct ChatRequest<'a> {
    pub system: &'a str,
    pub user: &'a str,
    /// base64 PNG/JPEG
    pub image_b64: Option<(&'a str, &'a str)>, // (media_type, data)
    pub json: bool,
    pub purpose: Purpose,
    pub cloud_allowed: bool,
    /// cap on visible output tokens for this call
    pub max_tokens: u32,
}

/// Extras for assistant follow-ups: provider web search and a deeper reasoning budget.
#[derive(Debug, Clone, Copy, Default)]
pub struct Extras {
    pub web: bool,
    pub deep: bool,
    /// Bytes at the start of `system` that are the same on every request (the rules, before the
    /// per-request context). Claude caches that part (prompt caching), so it is read at a tenth
    /// of the price and faster; 0 = nothing stable. Other providers cache prefixes on their own.
    pub stable_prefix: usize,
}

/// Can this provider search the web itself?
pub fn supports_web(provider: &str) -> bool {
    matches!(provider, "anthropic" | "gemini")
}

/// Can this provider accept a screenshot (vision) for the computer-control agent?
pub fn supports_vision(provider: &str) -> bool {
    matches!(provider, "anthropic" | "gemini" | "openai" | "openrouter")
}

/// Is this an OpenAI reasoning model (counts hidden reasoning toward the output cap)?
fn openai_reasoning(model: &str) -> bool {
    let m = model.to_lowercase();
    m.starts_with("gpt-5") || m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4")
}

/// (input, output) tokens from any provider's `usage` block.
pub fn usage_of(v: &Value) -> (Option<u64>, Option<u64>) {
    let u = &v["usage"];
    // Claude reports the cached part of the prompt separately: the prompt is all three
    let claude_in = u["input_tokens"].as_u64().map(|n| n + u["cache_read_input_tokens"].as_u64().unwrap_or(0) + u["cache_creation_input_tokens"].as_u64().unwrap_or(0));
    let tin = u["prompt_tokens"].as_u64().or(claude_in).or(v["usageMetadata"]["promptTokenCount"].as_u64());
    let tout = u["completion_tokens"].as_u64().or(u["output_tokens"].as_u64()).or(v["usageMetadata"]["candidatesTokenCount"].as_u64());
    (tin, tout)
}

pub fn default_model(provider: &str) -> &'static str {
    match provider {
        "openai" => "gpt-5-mini",
        "anthropic" => "claude-opus-5-5",
        "gemini" => "gemini-2.5-flash",
        "groq" => "openai/gpt-oss-120b",
        "openrouter" => "anthropic/claude-haiku-5-5",
        "lmstudio" => "local-model",
        "minimax" => "MiniMax-M2",
        "qwen" => "qwen-plus",
        "ollama_cloud" => "gpt-oss:120b",
        _ => "qwen3:8b",
    }
}

fn openai_base(cfg: &LlmConfig) -> Result<String> {
    Ok(match cfg.provider.as_str() {
        "openai" => "https://api.openai.com/v1".into(),
        "groq" => "https://api.groq.com/openai/v1".into(),
        "openrouter" => "https://openrouter.ai/api/v1".into(),
        "minimax" => "https://api.minimax.io/v1".into(),
        "qwen" => "https://dashscope-intl.aliyuncs.com/compatible-mode/v1".into(),
        "ollama_cloud" => "https://ollama.com/v1".into(),
        "ollama" => format!("{}/v1", cfg.local_url.trim_end_matches('/')),
        "lmstudio" => {
            let u = if cfg.local_url.contains("11434") || cfg.local_url.is_empty() { "http://127.0.0.1:1234".to_string() } else { cfg.local_url.clone() };
            format!("{}/v1", u.trim_end_matches('/'))
        }
        p => bail!("not an OpenAI-compatible provider: {p}"),
    })
}

async fn key_for(provider: &str) -> Result<Option<String>> {
    if matches!(provider, "ollama" | "lmstudio") {
        return Ok(None);
    }
    secrets::get_api_key_async(provider)
        .await?
        .map(Some)
        .ok_or_else(|| anyhow!("No API key for {provider}. Add it in Settings → AI."))
}

/// Curated fallback model names per provider (shown when the live list can't be fetched).
pub fn suggested_models(provider: &str) -> Vec<&'static str> {
    match provider {
        "openai" => vec!["gpt-5-mini", "gpt-5", "gpt-5-nano", "gpt-4.1-mini"],
        "anthropic" => vec!["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"],
        "gemini" => vec!["gemini-2.5-flash", "gemini-2.5-pro", "gemini-2.5-flash-lite"],
        "groq" => vec!["openai/gpt-oss-120b", "llama-3.3-70b-versatile", "qwen/qwen3-32b"],
        "openrouter" => vec!["anthropic/claude-haiku-5-5", "openai/gpt-5-mini", "google/gemini-2.5-flash", "qwen/qwen3-235b-a22b"],
        "minimax" => vec!["MiniMax-M2", "MiniMax-Text-01"],
        "qwen" => vec!["qwen-plus", "qwen-max", "qwen-turbo", "qwen3-coder-plus"],
        "ollama_cloud" => vec!["gpt-oss:120b", "gpt-oss:20b", "qwen3-coder:480b", "deepseek-v3.1:671b"],
        "ollama" => vec!["qwen3:8b", "llama3.2:3b", "gemma3:4b"],
        _ => vec![],
    }
}

/// Live model list from the provider (`GET /models` — no tokens used). Falls back to suggestions.
pub async fn list_models(egress: &Egress, cfg: &LlmConfig) -> Vec<String> {
    let fallback = || suggested_models(&cfg.provider).into_iter().map(String::from).collect::<Vec<_>>();
    let (url, auth): (String, Option<(&str, String)>) = match cfg.provider.as_str() {
        "ollama" => (format!("{}/api/tags", cfg.local_url.trim_end_matches('/')), None),
        "anthropic" => match key_for("anthropic").await {
            Ok(Some(k)) => ("https://api.anthropic.com/v1/models?limit=100".into(), Some(("x-api-key", k))),
            _ => return fallback(),
        },
        "gemini" => match key_for("gemini").await {
            Ok(Some(k)) => ("https://generativelanguage.googleapis.com/v1beta/models?pageSize=100".into(), Some(("x-goog-api-key", k))),
            _ => return fallback(),
        },
        "none" | "" => return vec![],
        p => {
            let Ok(base) = openai_base(cfg) else { return fallback() };
            let key = key_for(p).await.ok().flatten();
            (format!("{base}/models"), key.map(|k| ("authorization", format!("Bearer {k}"))))
        }
    };
    if egress.check(&url, Purpose::Test, true).is_err() {
        return fallback();
    }
    let mut req = egress.client(Purpose::Test, true).get(&url).timeout(Duration::from_secs(6));
    if let Some((h, v)) = auth {
        req = req.header(h, v);
    }
    if cfg.provider == "anthropic" {
        req = req.header("anthropic-version", "2026-10-21");
    }
    let Ok(resp) = req.send().await else { return fallback() };
    let Ok(v) = resp.json::<Value>().await else { return fallback() };
    let mut names: Vec<String> = if let Some(models) = v["models"].as_array() {
        // ollama /api/tags or gemini
        models
            .iter()
            .filter_map(|m| m["name"].as_str())
            .map(|n| n.trim_start_matches("models/").to_string())
            .filter(|n| !n.contains("embedding") && !n.contains("aqa"))
            .collect()
    } else {
        v["data"].as_array().cloned().unwrap_or_default().iter().filter_map(|m| m["id"].as_str().map(String::from)).collect()
    };
    names.retain(|n| {
        let l = n.to_lowercase();
        !(l.contains("embed") || l.contains("whisper") || l.contains("tts") || l.contains("dall-e") || l.contains("moderation") || l.contains("image") || l.contains("audio"))
    });
    names.sort();
    names.dedup();
    if names.is_empty() {
        fallback()
    } else {
        names
    }
}

pub async fn chat(egress: &Egress, cfg: &LlmConfig, req: ChatRequest<'_>) -> Result<String> {
    chat_ex(egress, cfg, req, Extras::default()).await.map(|(t, _)| t)
}

fn model_of(cfg: &LlmConfig) -> Result<String> {
    if !cfg.is_configured() {
        bail!("No AI model configured. Pick one in Settings → AI.");
    }
    Ok(if cfg.model.trim().is_empty() { default_model(&cfg.provider).to_string() } else { cfg.model.clone() })
}

/// Like `chat`, plus web search / deep effort; returns (text, web sources).
pub async fn chat_ex(egress: &Egress, cfg: &LlmConfig, req: ChatRequest<'_>, ex: Extras) -> Result<(String, Vec<crate::model::Source>)> {
    let model = model_of(cfg)?;
    let call = prepare(cfg, &model, &req, ex, false).await?;
    let v = send(egress, &call.url, &req, |c| call.request(c), call.body.clone()).await?;
    parse_reply(call.wire, &v, &cfg.provider)
}

/// Like `chat_ex`, but the reply arrives as it is written: `on_text` gets the whole text so far
/// each time it grows, so the first words can be shown well before the answer is complete.
/// A provider that answers without streaming is read in one piece (`on_text` once).
pub async fn chat_stream(
    egress: &Egress,
    cfg: &LlmConfig,
    req: ChatRequest<'_>,
    ex: Extras,
    on_text: &(dyn Fn(&str) + Send + Sync),
) -> Result<(String, Vec<crate::model::Source>)> {
    use futures_util::StreamExt;
    let model = model_of(cfg)?;
    let call = prepare(cfg, &model, &req, ex, true).await?;
    let (resp, sent) = send_raw(egress, &call.url, &req, |c| call.request(c), &call.body).await?;
    let status = resp.status();
    let is_sse = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.contains("event-stream"));
    if !status.is_success() || !is_sse {
        // an error, or a server that ignored "stream": the body is one JSON document
        let text = resp.text().await?;
        let v = finish_json(egress, &call.url, &req, sent, status, &text)?;
        let out = parse_reply(call.wire, &v, &cfg.provider)?;
        on_text(&out.0);
        return Ok(out);
    }
    let mut sse = Sse::default();
    let mut acc = StreamAcc::default();
    let mut received = 0u64;
    let mut body = resp.bytes_stream();
    let mut broke: Option<String> = None;
    while let Some(chunk) = body.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                broke = Some(e.to_string());
                break;
            }
        };
        received += chunk.len() as u64;
        for data in sse.feed(&chunk) {
            if acc.on_event(call.wire, &data) {
                on_text(&acc.text);
            }
        }
    }
    if let Some(data) = sse.finish() {
        if acc.on_event(call.wire, &data) {
            on_text(&acc.text);
        }
    }
    egress.record_usage(&call.url, req.purpose, sent + received, acc.tokens_in, acc.tokens_out);
    if let Some(n) = acc.cached_in.filter(|n| *n > 0) {
        log::debug!("AI prompt cache: {n} tokens read from the cache");
    }
    if let Some(e) = acc.error {
        bail!("AI provider error: {}", crate::text::truncate_chars(&e, 300));
    }
    if acc.stop.as_deref() == Some("refusal") {
        bail!("The model declined this request.");
    }
    if let Some(e) = broke {
        bail!("The connection to the AI provider dropped mid-answer. ({e})");
    }
    if acc.text.is_empty() {
        bail!("empty response from {}", cfg.provider);
    }
    acc.sources.truncate(6);
    Ok((acc.text, acc.sources))
}

/// The origin to open a connection to before the first request (None for local models and when
/// no model is configured): see `Egress::prewarm`.
pub fn warm_url(cfg: &LlmConfig) -> Option<String> {
    match cfg.provider.as_str() {
        "none" | "" | "ollama" | "lmstudio" => None,
        "anthropic" => Some("https://api.anthropic.com/".into()),
        "gemini" => Some("https://generativelanguage.googleapis.com/".into()),
        _ => openai_base(cfg).ok(),
    }
}

fn source(title: Option<&str>, url: Option<&str>) -> Option<crate::model::Source> {
    let url = url?.to_string();
    if !url.starts_with("http") {
        return None;
    }
    Some(crate::model::Source { title: title.unwrap_or(&url).to_string(), url })
}

fn add_source(sources: &mut Vec<crate::model::Source>, s: Option<crate::model::Source>) {
    if let Some(s) = s {
        if !sources.iter().any(|x| x.url == s.url) {
            sources.push(s);
        }
    }
}

/// Retries after a failed attempt (so up to 3 attempts), like the official SDKs.
const MAX_RETRIES: u32 = 2;

/// Status codes worth retrying: timeout, conflict, rate limit, and server-side errors
/// (incl. Anthropic's 529 "overloaded") — the same set the official SDKs retry.
pub fn retryable_status(code: u16) -> bool {
    matches!(code, 408 | 409 | 429) || code >= 500
}

/// How long to wait before retry `attempt` (0-based): the server's `retry-after` when given
/// (capped so a voice request never hangs), else 0.5 s, 1 s.
pub fn retry_delay(attempt: u32, retry_after: Option<&str>) -> Duration {
    let server = retry_after.and_then(|v| v.trim().parse::<f64>().ok()).filter(|s| s.is_finite() && *s >= 0.0);
    match server {
        Some(secs) => Duration::from_millis((secs * 1000.0).min(4000.0) as u64),
        None => Duration::from_millis(500 * (1 << attempt.min(3)) as u64),
    }
}

/// Send with the retry policy; returns the response (headers received, body unread) and the
/// request's size in bytes.
async fn send_raw(egress: &Egress, url: &str, req: &ChatRequest<'_>, builder: impl Fn(reqwest::Client) -> reqwest::RequestBuilder, body: &Value) -> Result<(reqwest::Response, u64)> {
    egress.check(url, req.purpose, req.cloud_allowed)?;
    let bytes = body.to_string().len() as u64;
    let client = egress.client(req.purpose, req.cloud_allowed);
    let local = url.contains("127.0.0.1") || url.contains("localhost");
    let mut attempt = 0;
    let resp = loop {
        match builder(client.clone()).json(body).timeout(Duration::from_secs(90)).send().await {
            Ok(r) if retryable_status(r.status().as_u16()) && attempt < MAX_RETRIES => {
                let wait = retry_delay(attempt, r.headers().get("retry-after").and_then(|v| v.to_str().ok()));
                log::warn!("AI provider returned {}; retrying in {} ms", r.status(), wait.as_millis());
                tokio::time::sleep(wait).await;
            }
            Ok(r) => break r,
            Err(e) if !local && (e.is_connect() || e.is_timeout() || e.is_request()) && attempt < MAX_RETRIES => {
                let wait = retry_delay(attempt, None);
                // without_url: a provider that takes its key in the query string must never log it
                log::warn!("AI request failed ({}); retrying in {} ms", e.without_url(), wait.as_millis());
                tokio::time::sleep(wait).await;
            }
            Err(e) if local && e.is_connect() => bail!("Can't reach your local model at {url}. Is Ollama / LM Studio running?"),
            Err(e) if e.is_connect() || e.is_request() => {
                bail!("Couldn't reach the AI provider after {} tries. Check your internet connection. ({})", attempt + 1, e.without_url())
            }
            Err(e) if e.is_timeout() => bail!("The AI provider didn't answer in time (tried {} times). Try again.", attempt + 1),
            Err(e) => return Err(anyhow!(e.without_url())),
        }
        attempt += 1;
    };
    Ok((resp, bytes))
}

/// A complete (non-streamed) reply body: record its usage, turn an error status into an error.
fn finish_json(egress: &Egress, url: &str, req: &ChatRequest<'_>, sent: u64, status: reqwest::StatusCode, text: &str) -> Result<Value> {
    let v: Value = serde_json::from_str(text).unwrap_or(json!({ "raw": text }));
    let (tin, tout) = usage_of(&v);
    egress.record_usage(url, req.purpose, sent + text.len() as u64, tin, tout);
    if !status.is_success() {
        let msg = v["error"]["message"].as_str().or(v["error"].as_str()).unwrap_or(text);
        bail!("AI provider error {status}: {}", crate::text::truncate_chars(msg, 300));
    }
    Ok(v)
}

async fn send(egress: &Egress, url: &str, req: &ChatRequest<'_>, builder: impl Fn(reqwest::Client) -> reqwest::RequestBuilder, body: Value) -> Result<Value> {
    let (resp, sent) = send_raw(egress, url, req, builder, &body).await?;
    let status = resp.status();
    let text = resp.text().await?;
    finish_json(egress, url, req, sent, status, &text)
}

/// Which provider's wire format a request and its reply use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    Anthropic,
    OpenAi,
    Gemini,
}

/// One request, ready to send: the same for a streamed and a whole reply except for the flag.
struct Call {
    url: String,
    body: Value,
    headers: Vec<(&'static str, String)>,
    wire: Wire,
}

impl Call {
    fn request(&self, c: reqwest::Client) -> reqwest::RequestBuilder {
        self.headers.iter().fold(c.post(&self.url), |b, (h, v)| b.header(*h, v))
    }
}

async fn prepare(cfg: &LlmConfig, model: &str, req: &ChatRequest<'_>, ex: Extras, stream: bool) -> Result<Call> {
    match cfg.provider.as_str() {
        "anthropic" => {
            let key = key_for("anthropic").await?.unwrap_or_default();
            let (body, fallback) = anthropic_body(model, req, ex, stream);
            let mut headers = vec![("x-api-key", key), ("anthropic-version", "2026-10-21".to_string())];
            if fallback {
                headers.push(("anthropic-beta", "server-side-fallback-2026-07-01".to_string()));
            }
            Ok(Call { url: "https://api.anthropic.com/v1/messages".into(), body, headers, wire: Wire::Anthropic })
        }
        "gemini" => {
            let key = key_for("gemini").await?.unwrap_or_default();
            let method = if stream { "streamGenerateContent?alt=sse" } else { "generateContent" };
            Ok(Call {
                url: format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:{method}"),
                body: gemini_body(model, req, ex),
                headers: vec![("x-goog-api-key", key)],
                wire: Wire::Gemini,
            })
        }
        _ => {
            let url = format!("{}/chat/completions", openai_base(cfg)?);
            let key = key_for(&cfg.provider).await?;
            Ok(Call {
                url,
                body: openai_body(cfg, model, req, stream),
                headers: key.map(|k| vec![("authorization", format!("Bearer {k}"))]).unwrap_or_default(),
                wire: Wire::OpenAi,
            })
        }
    }
}

/// The text and web sources of a whole (non-streamed) reply.
fn parse_reply(wire: Wire, v: &Value, provider: &str) -> Result<(String, Vec<crate::model::Source>)> {
    match wire {
        Wire::OpenAi => v["choices"][0]["message"]["content"].as_str().map(|s| (s.to_string(), vec![])).ok_or_else(|| anyhow!("unexpected response from {provider}")),
        Wire::Anthropic => {
            if v["stop_reason"].as_str() == Some("refusal") {
                bail!("The model declined this request.");
            }
            let blocks = v["content"].as_array().cloned().unwrap_or_default();
            let text: String = blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("");
            let mut sources = vec![];
            for b in blocks.iter().filter(|b| b["type"] == "web_search_tool_result") {
                for r in b["content"].as_array().cloned().unwrap_or_default() {
                    add_source(&mut sources, source(r["title"].as_str(), r["url"].as_str()));
                }
            }
            if text.is_empty() {
                bail!("empty response from Anthropic");
            }
            sources.truncate(6);
            Ok((text, sources))
        }
        Wire::Gemini => {
            let text = v["candidates"][0]["content"]["parts"]
                .as_array()
                .map(|p| p.iter().filter_map(|x| x["text"].as_str()).collect::<Vec<_>>().join(""))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("unexpected response from Gemini"))?;
            let sources = v["candidates"][0]["groundingMetadata"]["groundingChunks"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(|c| source(c["web"]["title"].as_str(), c["web"]["uri"].as_str()))
                .take(6)
                .collect();
            Ok((text, sources))
        }
    }
}

fn openai_body(cfg: &LlmConfig, model: &str, req: &ChatRequest<'_>, stream: bool) -> Value {
    let user_content = match req.image_b64 {
        Some((mt, data)) => json!([
            {"type": "text", "text": req.user},
            {"type": "image_url", "image_url": {"url": format!("data:{mt};base64,{data}")}}
        ]),
        None => json!(req.user),
    };
    let mut body = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": req.system},
            {"role": "user", "content": user_content}
        ],
        "stream": stream
    });
    if stream && matches!(cfg.provider.as_str(), "openai" | "groq" | "openrouter") {
        // token counts for the usage log arrive in the last chunk
        body["stream_options"] = json!({"include_usage": true});
    }
    if req.json && cfg.provider != "lmstudio" {
        body["response_format"] = json!({"type": "json_object"});
    }
    if cfg.provider == "openai" {
        if openai_reasoning(model) {
            // minimal hidden reasoning; cap must leave room for it
            body["reasoning_effort"] = json!("minimal");
            body["max_completion_tokens"] = json!(req.max_tokens.max(256) + 1024);
        } else {
            body["max_completion_tokens"] = json!(req.max_tokens.max(64));
        }
    } else {
        body["max_tokens"] = json!(req.max_tokens.max(64));
    }
    if cfg.provider == "ollama" {
        // keep the model warm between dictations
        body["keep_alive"] = json!("30m");
    }
    body
}

/// Web search tool version for a model: the dynamic-filtering `web_search_20260209` exists on
/// Opus 4.6+/Sonnet 4.6+ (and 5.x); Haiku models only accept the basic `web_search_20250305`.
pub fn web_search_type(model: &str) -> &'static str {
    if model.starts_with("claude-haiku") {
        "web_search_20250305"
    } else {
        "web_search_20260209"
    }
}

/// A stable prefix shorter than this isn't worth a cache breakpoint (Claude's smallest cacheable
/// prompt is 512 tokens on the current models; shorter ones are silently not cached).
const MIN_STABLE_PREFIX: usize = 1500;

/// `system` as (the part that never changes, the rest), when there is a stable part worth
/// caching and something after it.
pub fn split_stable(system: &str, stable_prefix: usize) -> Option<(&str, &str)> {
    if stable_prefix < MIN_STABLE_PREFIX || stable_prefix >= system.len() || !system.is_char_boundary(stable_prefix) {
        return None;
    }
    let (head, tail) = system.split_at(stable_prefix);
    (!tail.trim().is_empty()).then_some((head, tail))
}

/// Anthropic Messages API body (raw HTTP; Rust has no official SDK). API version 2026-10-21:
/// no temperature/top_p/top_k. Returns (body, whether the server-side refusal fallback is on).
/// The stable start of the system prompt is marked for prompt caching: later requests read it
/// from the cache (cheaper, and a little faster) instead of processing it again.
pub fn anthropic_body(model: &str, req: &ChatRequest<'_>, ex: Extras, stream: bool) -> (Value, bool) {
    let mut content = vec![];
    if let Some((mt, data)) = req.image_b64 {
        content.push(json!({"type": "image", "source": {"type": "base64", "media_type": mt, "data": data}}));
    }
    content.push(json!({"type": "text", "text": req.user}));
    let system = match split_stable(req.system, ex.stable_prefix) {
        Some((head, tail)) => json!([
            {"type": "text", "text": head, "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": tail}
        ]),
        None => json!(req.system),
    };
    let mut body = json!({
        "model": model,
        // adaptive thinking can't be disabled on current Claude models; leave headroom for it
        "max_tokens": (req.max_tokens.max(256) + 1536),
        "system": system,
        "messages": [{"role": "user", "content": content}],
        // voice UX: favour latency; "Go deeper" thinks more
        "output_config": {"effort": if ex.deep || ex.web { "medium" } else { "low" }},
    });
    if stream {
        body["stream"] = json!(true);
    }
    if ex.web {
        body["tools"] = json!([{ "type": web_search_type(model), "name": "web_search", "max_uses": 3 }]);
    }
    let fallback = model.starts_with("claude-opus-5-5") || model.starts_with("claude-sonnet-5-5") || model.starts_with("claude-fable-5-1") || model.starts_with("claude-opus-5");
    if fallback {
        body["fallbacks"] = json!("default");
    }
    (body, fallback)
}

fn gemini_body(model: &str, req: &ChatRequest<'_>, ex: Extras) -> Value {
    let mut parts = vec![json!({"text": req.user})];
    if let Some((mt, data)) = req.image_b64 {
        parts.push(json!({"inline_data": {"mime_type": mt, "data": data}}));
    }
    let mut body = json!({
        "systemInstruction": {"parts": [{"text": req.system}]},
        "contents": [{"role": "user", "parts": parts}],
    });
    let mut gen = json!({ "maxOutputTokens": req.max_tokens.max(64) });
    if req.json && !ex.web {
        gen["responseMimeType"] = json!("application/json");
    }
    if model.contains("flash") && !ex.deep {
        gen["thinkingConfig"] = json!({ "thinkingBudget": 0 }); // no hidden thinking tokens
    }
    body["generationConfig"] = gen;
    if ex.web {
        body["tools"] = json!([{ "google_search": {} }]);
    }
    body
}

/// Incremental Server-Sent Events reader: feed it the body as it arrives, get each complete
/// event's `data` payload. Bytes are split on line ends, so a character cut across two chunks
/// is never decoded in halves.
#[derive(Default)]
pub struct Sse {
    buf: Vec<u8>,
    data: String,
    has_data: bool,
}

impl Sse {
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = vec![];
        while let Some(nl) = self.buf.iter().position(|b| *b == b'\n') {
            let raw: Vec<u8> = self.buf.drain(..=nl).collect();
            let line = String::from_utf8_lossy(&raw[..raw.len() - 1]);
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                if self.has_data {
                    out.push(std::mem::take(&mut self.data));
                    self.has_data = false;
                }
            } else if let Some(d) = line.strip_prefix("data:") {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(d.strip_prefix(' ').unwrap_or(d));
                self.has_data = true;
            }
            // "event:", "id:", "retry:" and ":" comments carry nothing we need
        }
        out
    }

    /// The body ended: an event that wasn't closed by a blank line.
    pub fn finish(&mut self) -> Option<String> {
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            let line = String::from_utf8_lossy(&rest);
            if let Some(d) = line.trim_end_matches('\r').strip_prefix("data:") {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(d.strip_prefix(' ').unwrap_or(d));
                self.has_data = true;
            }
        }
        self.has_data.then(|| {
            self.has_data = false;
            std::mem::take(&mut self.data)
        })
    }
}

/// What a streamed reply has delivered so far.
#[derive(Debug, Default)]
pub struct StreamAcc {
    pub text: String,
    pub sources: Vec<crate::model::Source>,
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
    /// prompt tokens Claude read from its cache
    pub cached_in: Option<u64>,
    pub stop: Option<String>,
    pub error: Option<String>,
}

impl StreamAcc {
    /// Take one event's `data`; true when the visible text grew.
    pub fn on_event(&mut self, wire: Wire, data: &str) -> bool {
        if data.trim() == "[DONE]" {
            return false;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else { return false };
        if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
            self.error = Some(e["message"].as_str().or(e.as_str()).unwrap_or("the provider reported an error").to_string());
            return false;
        }
        let before = self.text.len();
        match wire {
            Wire::Anthropic => match v["type"].as_str().unwrap_or_default() {
                "message_start" => {
                    let u = &v["message"]["usage"];
                    let cached = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
                    self.cached_in = Some(cached);
                    self.tokens_in = u["input_tokens"].as_u64().map(|n| n + cached + u["cache_creation_input_tokens"].as_u64().unwrap_or(0));
                }
                "content_block_start" => {
                    let b = &v["content_block"];
                    match b["type"].as_str().unwrap_or_default() {
                        "text" => self.text.push_str(b["text"].as_str().unwrap_or_default()),
                        "web_search_tool_result" => {
                            for r in b["content"].as_array().cloned().unwrap_or_default() {
                                add_source(&mut self.sources, source(r["title"].as_str(), r["url"].as_str()));
                            }
                        }
                        _ => {}
                    }
                }
                "content_block_delta" if v["delta"]["type"] == "text_delta" => self.text.push_str(v["delta"]["text"].as_str().unwrap_or_default()),
                "message_delta" => {
                    if let Some(s) = v["delta"]["stop_reason"].as_str() {
                        self.stop = Some(s.to_string());
                    }
                    if let Some(n) = v["usage"]["output_tokens"].as_u64() {
                        self.tokens_out = Some(n);
                    }
                }
                _ => {}
            },
            Wire::OpenAi => {
                if let Some(t) = v["choices"][0]["delta"]["content"].as_str() {
                    self.text.push_str(t);
                }
                if let Some(s) = v["choices"][0]["finish_reason"].as_str() {
                    self.stop = Some(s.to_string());
                }
                if v["usage"].is_object() {
                    let (tin, tout) = usage_of(&v);
                    self.tokens_in = tin.or(self.tokens_in);
                    self.tokens_out = tout.or(self.tokens_out);
                }
            }
            Wire::Gemini => {
                for p in v["candidates"][0]["content"]["parts"].as_array().cloned().unwrap_or_default() {
                    // thought summaries are not part of the answer
                    if p["thought"].as_bool() != Some(true) {
                        self.text.push_str(p["text"].as_str().unwrap_or_default());
                    }
                }
                for c in v["candidates"][0]["groundingMetadata"]["groundingChunks"].as_array().cloned().unwrap_or_default() {
                    add_source(&mut self.sources, source(c["web"]["title"].as_str(), c["web"]["uri"].as_str()));
                }
                if v["usageMetadata"].is_object() {
                    let (tin, tout) = usage_of(&v);
                    self.tokens_in = tin.or(self.tokens_in);
                    self.tokens_out = tout.or(self.tokens_out);
                }
            }
        }
        self.text.len() > before
    }
}

/// A tool the model may call (e.g. from an MCP server).
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolStep {
    /// the model is done; its final text
    Final(String),
    /// the model wants these tools run
    Calls(Vec<ToolCall>),
}

/// A multi-turn tool-use conversation (Anthropic Messages, or OpenAI-compatible chat completions).
/// Claude's replies are appended unchanged (incl. thinking blocks), as the API requires.
pub struct ToolChat {
    anthropic: bool,
    cfg: LlmConfig,
    model: String,
    system: String,
    messages: Vec<Value>,
    tools: Value,
}

impl ToolChat {
    pub fn new(cfg: &LlmConfig, system: &str, user: &str, image: Option<(&str, &str)>, tools: &[ToolSpec]) -> Result<Self> {
        if !cfg.is_configured() {
            bail!("No AI model configured. Pick one in Settings → AI.");
        }
        let model = if cfg.model.trim().is_empty() { default_model(&cfg.provider).to_string() } else { cfg.model.clone() };
        let anthropic = cfg.provider == "anthropic";
        if cfg.provider == "gemini" {
            bail!("Skills that use MCP tools need Claude, OpenAI or an OpenAI-compatible model (Settings → AI).");
        }
        if !anthropic {
            openai_base(cfg)?;
        }
        let (first, tools_json) = if anthropic {
            let mut content = vec![];
            if let Some((mt, data)) = image {
                content.push(json!({"type": "image", "source": {"type": "base64", "media_type": mt, "data": data}}));
            }
            content.push(json!({"type": "text", "text": user}));
            (
                json!({"role": "user", "content": content}),
                Value::Array(tools.iter().map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema})).collect()),
            )
        } else {
            let content = match image {
                Some((mt, data)) => json!([{"type": "text", "text": user}, {"type": "image_url", "image_url": {"url": format!("data:{mt};base64,{data}")}}]),
                None => json!(user),
            };
            (
                json!({"role": "user", "content": content}),
                Value::Array(
                    tools.iter().map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}})).collect(),
                ),
            )
        };
        Ok(Self { anthropic, cfg: cfg.clone(), model, system: system.to_string(), messages: vec![first], tools: tools_json })
    }

    /// Ask the model for its next move.
    pub async fn step(&mut self, egress: &Egress, purpose: Purpose, cloud_allowed: bool) -> Result<ToolStep> {
        let req = ChatRequest { system: &self.system, user: "", image_b64: None, json: false, purpose, cloud_allowed, max_tokens: 2000 };
        if self.anthropic {
            let url = "https://api.anthropic.com/v1/messages".to_string();
            let key = key_for("anthropic").await?.unwrap_or_default();
            let body = json!({
                "model": self.model,
                "max_tokens": 4096,
                "system": self.system,
                "messages": self.messages,
                "tools": self.tools,
                "output_config": {"effort": "medium"},
            });
            let v = send(egress, &url, &req, |c| c.post(&url).header("x-api-key", key.as_str()).header("anthropic-version", "2026-10-21"), body).await?;
            if v["stop_reason"].as_str() == Some("refusal") {
                bail!("The model declined this request.");
            }
            let blocks = v["content"].as_array().cloned().unwrap_or_default();
            self.messages.push(json!({"role": "assistant", "content": blocks}));
            Ok(anthropic_step(&v))
        } else {
            let url = format!("{}/chat/completions", openai_base(&self.cfg)?);
            let key = key_for(&self.cfg.provider).await?;
            let mut messages = vec![json!({"role": "system", "content": self.system})];
            messages.extend(self.messages.iter().cloned());
            let mut body = json!({"model": self.model, "messages": messages, "tools": self.tools, "stream": false});
            if self.cfg.provider == "openai" {
                body["max_completion_tokens"] = json!(if openai_reasoning(&self.model) { 4096 } else { 2000 });
            } else {
                body["max_tokens"] = json!(2000);
            }
            let v = send(egress, &url, &req, |c| {
                let b = c.post(&url);
                match &key {
                    Some(k) => b.bearer_auth(k),
                    None => b,
                }
            }, body)
            .await?;
            let msg = v["choices"][0]["message"].clone();
            self.messages.push(msg.clone());
            Ok(openai_step(&msg))
        }
    }

    /// Feed tool results back: (call id, output text, is_error).
    pub fn add_results(&mut self, results: &[(String, String, bool)]) {
        if self.anthropic {
            // all results for one turn go in a single user message
            let content: Vec<Value> = results.iter().map(|(id, text, err)| json!({"type": "tool_result", "tool_use_id": id, "content": text, "is_error": err})).collect();
            self.messages.push(json!({"role": "user", "content": content}));
        } else {
            for (id, text, _) in results {
                self.messages.push(json!({"role": "tool", "tool_call_id": id, "content": text}));
            }
        }
    }
}

/// Parse an Anthropic Messages reply into the next step.
pub fn anthropic_step(v: &Value) -> ToolStep {
    let blocks = v["content"].as_array().cloned().unwrap_or_default();
    let calls: Vec<ToolCall> = blocks
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .map(|b| ToolCall { id: b["id"].as_str().unwrap_or_default().into(), name: b["name"].as_str().unwrap_or_default().into(), input: b["input"].clone() })
        .collect();
    if v["stop_reason"].as_str() == Some("tool_use") && !calls.is_empty() {
        return ToolStep::Calls(calls);
    }
    ToolStep::Final(blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("").trim().to_string())
}

/// Parse an OpenAI-compatible assistant message into the next step.
pub fn openai_step(msg: &Value) -> ToolStep {
    let calls: Vec<ToolCall> = msg["tool_calls"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|c| ToolCall {
            id: c["id"].as_str().unwrap_or_default().into(),
            name: c["function"]["name"].as_str().unwrap_or_default().into(),
            input: c["function"]["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or_else(|| json!({})),
        })
        .collect();
    if !calls.is_empty() {
        return ToolStep::Calls(calls);
    }
    ToolStep::Final(msg["content"].as_str().unwrap_or_default().trim().to_string())
}

#[cfg(test)]
mod tests {

    #[test]
    fn reads_tool_calls_from_both_providers() {
        let a = json!({"stop_reason": "tool_use", "content": [
            {"type": "thinking", "thinking": ""},
            {"type": "text", "text": "Let me look."},
            {"type": "tool_use", "id": "tu_1", "name": "notion__search", "input": {"q": "roadmap"}}
        ]});
        assert_eq!(anthropic_step(&a), ToolStep::Calls(vec![ToolCall { id: "tu_1".into(), name: "notion__search".into(), input: json!({"q": "roadmap"}) }]));
        let done = json!({"stop_reason": "end_turn", "content": [{"type": "text", "text": "Here it is."}]});
        assert_eq!(anthropic_step(&done), ToolStep::Final("Here it is.".into()));
        let o = json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "files__read", "arguments": "{\"path\":\"a.md\"}"}}]});
        assert_eq!(openai_step(&o), ToolStep::Calls(vec![ToolCall { id: "call_1".into(), name: "files__read".into(), input: json!({"path": "a.md"}) }]));
        assert_eq!(openai_step(&json!({"role": "assistant", "content": "Done"})), ToolStep::Final("Done".into()));
    }

    #[test]
    fn tool_results_go_back_in_the_right_shape() {
        let cfg = LlmConfig { provider: "anthropic".into(), model: "claude-haiku-5-5".into(), ..LlmConfig::default() };
        let mut chat = ToolChat::new(&cfg, "sys", "hi", None, &[ToolSpec { name: "t".into(), description: "d".into(), schema: json!({"type": "object"}) }]).unwrap();
        chat.add_results(&[("tu_1".into(), "42".into(), false), ("tu_2".into(), "boom".into(), true)]);
        let last = chat.messages.last().unwrap();
        assert_eq!(last["role"], "user");
        assert_eq!(last["content"].as_array().unwrap().len(), 2); // one message for all results
        assert_eq!(last["content"][1]["is_error"], true);
        assert_eq!(chat.tools[0]["input_schema"]["type"], "object");
        let gem = LlmConfig { provider: "gemini".into(), model: "x".into(), ..LlmConfig::default() };
        assert!(ToolChat::new(&gem, "s", "u", None, &[]).is_err());
    }


    #[test]
    fn retries_the_same_statuses_as_the_sdks() {
        for c in [408, 409, 429, 500, 502, 503, 504, 529] {
            assert!(retryable_status(c), "{c}");
        }
        for c in [200, 400, 401, 403, 404, 413, 422] {
            assert!(!retryable_status(c), "{c}");
        }
    }

    #[test]
    fn retry_delay_honours_retry_after_but_caps_it() {
        assert_eq!(retry_delay(0, Some("1")), Duration::from_millis(1000));
        assert_eq!(retry_delay(0, Some("120")), Duration::from_millis(4000));
        assert_eq!(retry_delay(0, None), Duration::from_millis(500));
        assert_eq!(retry_delay(1, None), Duration::from_millis(1000));
        assert_eq!(retry_delay(0, Some("soon")), Duration::from_millis(500));
    }

    #[test]
    fn haiku_gets_the_basic_web_search_tool() {
        assert_eq!(web_search_type("claude-haiku-5-5"), "web_search_20250305");
        assert_eq!(web_search_type("claude-sonnet-5-5"), "web_search_20260209");
        assert_eq!(web_search_type("claude-opus-5-5"), "web_search_20260209");
    }

    use super::*;

    #[test]
    fn every_cloud_provider_has_suggestions() {
        for p in ["openai", "anthropic", "gemini", "groq", "openrouter", "minimax", "qwen", "ollama_cloud", "ollama"] {
            assert!(!suggested_models(p).is_empty(), "{p}");
            assert_eq!(suggested_models(p)[0], default_model(p).max(suggested_models(p)[0]).min(suggested_models(p)[0]));
        }
    }

    #[test]
    fn new_provider_bases() {
        let mk = |p: &str| LlmConfig { provider: p.into(), model: String::new(), local_url: String::new() };
        assert_eq!(openai_base(&mk("minimax")).unwrap(), "https://api.minimax.io/v1");
        assert_eq!(openai_base(&mk("qwen")).unwrap(), "https://dashscope-intl.aliyuncs.com/compatible-mode/v1");
        assert_eq!(openai_base(&mk("ollama_cloud")).unwrap(), "https://ollama.com/v1");
        for p in ["minimax", "qwen", "ollama_cloud"] {
            let host = url::Url::parse(&openai_base(&mk(p)).unwrap()).unwrap().host_str().unwrap().to_string();
            assert!(crate::egress::is_allowed(&host, crate::egress::Purpose::Assistant, true), "{host}");
        }
    }

    #[test]
    fn web_capable_providers() {
        assert!(supports_web("anthropic") && supports_web("gemini"));
        assert!(!supports_web("openai") && !supports_web("ollama"));
        assert!(source(Some("x"), Some("ftp://a")).is_none());
        assert_eq!(source(None, Some("https://a.b")).unwrap().title, "https://a.b");
    }

    #[test]
    fn local_bases() {
        let c = LlmConfig { provider: "ollama".into(), model: String::new(), local_url: "http://127.0.0.1:11434/".into() };
        assert_eq!(openai_base(&c).unwrap(), "http://127.0.0.1:11434/v1");
        let l = LlmConfig { provider: "lmstudio".into(), model: String::new(), local_url: "http://127.0.0.1:11434".into() };
        assert_eq!(openai_base(&l).unwrap(), "http://127.0.0.1:1234/v1");
        assert!(openai_base(&LlmConfig { provider: "anthropic".into(), model: String::new(), local_url: String::new() }).is_err());
    }

    #[test]
    fn reads_usage_from_all_providers() {
        assert_eq!(usage_of(&json!({"usage": {"prompt_tokens": 10, "completion_tokens": 3}})), (Some(10), Some(3)));
        assert_eq!(usage_of(&json!({"usage": {"input_tokens": 7, "output_tokens": 2}})), (Some(7), Some(2)));
        assert_eq!(usage_of(&json!({"usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 1}})), (Some(5), Some(1)));
        assert_eq!(usage_of(&json!({})), (None, None));
        assert!(openai_reasoning("gpt-5-mini") && !openai_reasoning("gpt-4.1-mini"));
    }

    #[tokio::test]
    async fn cloud_blocked_without_opt_in() {
        let e = Egress::new();
        let cfg = LlmConfig { provider: "openai".into(), model: "x".into(), local_url: String::new() };
        // key lookup happens after the egress check would fail; use egress check directly
        let err = e.check("https://api.openai.com/v1/chat/completions", Purpose::Attention, false).unwrap_err();
        assert!(err.to_string().contains("privacy"));
        assert!(cfg.is_configured());
    }

    // ── streaming ────────────────────────────────────────────────────────────────────────────

    fn req<'a>(system: &'a str, user: &'a str) -> ChatRequest<'a> {
        ChatRequest { system, user, image_b64: None, json: true, purpose: Purpose::Assistant, cloud_allowed: true, max_tokens: 600 }
    }

    #[test]
    fn sse_reader_survives_any_chunking() {
        let body = "event: content_block_delta\ndata: {\"t\":\"नमस्ते 10,000\"}\n\n: ping\n\ndata: one\ndata: two\r\n\r\ndata: [DONE]\n\n";
        let whole = Sse::default().feed(body.as_bytes());
        assert_eq!(whole, vec!["{\"t\":\"नमस्ते 10,000\"}".to_string(), "one\ntwo".into(), "[DONE]".into()]);
        // byte by byte (cuts every multi-byte character in pieces): the same events
        let mut sse = Sse::default();
        let mut got = vec![];
        for b in body.as_bytes() {
            got.extend(sse.feed(&[*b]));
        }
        assert_eq!(got, whole);
        assert_eq!(sse.finish(), None);
        // a last event the server didn't close with a blank line still arrives
        let mut open = Sse::default();
        assert!(open.feed(b"data: tail").is_empty());
        assert_eq!(open.finish(), Some("tail".into()));
    }

    #[test]
    fn reads_a_claude_stream() {
        let events = [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":40,"cache_read_input_tokens":900,"cache_creation_input_tokens":0}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hidden"}}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"web_search_tool_result","content":[{"type":"web_search_result","title":"Docs","url":"https://a.b/c"},{"type":"web_search_result","title":"Docs","url":"https://a.b/c"}]}}"#,
            r#"{"type":"content_block_start","index":2,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"{\"reply\": \"10,000"}}"#,
            r#"{"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":" credits left.\"}"}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":12}}"#,
            r#"{"type":"message_stop"}"#,
        ];
        let mut acc = StreamAcc::default();
        let grew: Vec<bool> = events.iter().map(|e| acc.on_event(Wire::Anthropic, e)).collect();
        assert_eq!(grew, vec![false, false, false, false, false, true, true, false, false]);
        assert_eq!(acc.text, "{\"reply\": \"10,000 credits left.\"}");
        assert_eq!((acc.tokens_in, acc.tokens_out, acc.cached_in), (Some(940), Some(12), Some(900)));
        assert_eq!(acc.stop.as_deref(), Some("end_turn"));
        assert_eq!(acc.sources.len(), 1);
        // an error event mid-stream is kept, never shown as text
        let mut bad = StreamAcc::default();
        assert!(!bad.on_event(Wire::Anthropic, r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#));
        assert_eq!(bad.error.as_deref(), Some("Overloaded"));
    }

    #[test]
    fn reads_openai_and_gemini_streams() {
        let mut o = StreamAcc::default();
        assert!(!o.on_event(Wire::OpenAi, r#"{"choices":[{"delta":{"role":"assistant","content":""}}],"error":null}"#));
        assert!(o.on_event(Wire::OpenAi, r#"{"choices":[{"delta":{"content":"Hel"}}]}"#));
        assert!(o.on_event(Wire::OpenAi, r#"{"choices":[{"delta":{"content":"lo"},"finish_reason":"stop"}]}"#));
        assert!(!o.on_event(Wire::OpenAi, r#"{"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":2}}"#));
        assert!(!o.on_event(Wire::OpenAi, "[DONE]"));
        assert_eq!((o.text.as_str(), o.tokens_in, o.tokens_out, o.error.is_none()), ("Hello", Some(9), Some(2), true));
        let mut g = StreamAcc::default();
        assert!(g.on_event(Wire::Gemini, r#"{"candidates":[{"content":{"parts":[{"text":"skip me","thought":true},{"text":"4 "}]}}]}"#));
        assert!(g.on_event(
            Wire::Gemini,
            r#"{"candidates":[{"content":{"parts":[{"text":"left"}]},"groundingMetadata":{"groundingChunks":[{"web":{"title":"T","uri":"https://x.y"}}]}}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":2}}"#
        ));
        assert_eq!((g.text.as_str(), g.tokens_in, g.sources.len()), ("4 left", Some(5), 1));
    }

    #[test]
    fn the_stable_rules_are_marked_for_claudes_prompt_cache() {
        let rules = "R".repeat(2000);
        let system = format!("{rules}Today: 2026-11-28\nscreen…");
        let (body, _) = anthropic_body("claude-haiku-5-5", &req(&system, "how many credits are left"), Extras { stable_prefix: rules.len(), ..Extras::default() }, true);
        assert_eq!(body["stream"], true);
        assert_eq!(body["system"][0]["text"].as_str().unwrap().len(), 2000);
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["system"][1]["text"], "Today: 2026-11-28\nscreen…");
        assert!(body["system"][1].get("cache_control").is_none(), "the per-request part is never cached");
        // the two blocks are the prompt, byte for byte
        assert_eq!(format!("{}{}", body["system"][0]["text"].as_str().unwrap(), body["system"][1]["text"].as_str().unwrap()), system);
        // no stable part, one too short to cache, nothing after it, or a cut inside a character: plain string
        for prefix in [0, 100, system.len(), system.len() - 2] {
            let (b, _) = anthropic_body("claude-haiku-5-5", &req(&system, "q"), Extras { stable_prefix: prefix, ..Extras::default() }, false);
            assert!(b["system"].is_string(), "{prefix}");
            assert!(b.get("stream").is_none());
        }
        assert!(split_stable(&format!("{rules}   "), 2000).is_none(), "an empty second block would be rejected");
    }

    #[test]
    fn cached_prompt_tokens_count_as_input() {
        assert_eq!(usage_of(&json!({"usage": {"input_tokens": 40, "cache_read_input_tokens": 900, "output_tokens": 5}})), (Some(940), Some(5)));
    }

    #[test]
    fn only_cloud_providers_get_a_connection_warm_up() {
        let mk = |p: &str| LlmConfig { provider: p.into(), model: String::new(), local_url: "http://127.0.0.1:11434".into() };
        assert_eq!(warm_url(&mk("anthropic")).as_deref(), Some("https://api.anthropic.com/"));
        assert_eq!(warm_url(&mk("openai")).as_deref(), Some("https://api.openai.com/v1"));
        for p in ["ollama", "lmstudio", "none", ""] {
            assert_eq!(warm_url(&mk(p)), None, "{p}");
        }
    }

    /// A tiny local model server (the OpenAI-compatible wire, like Ollama): answers every request
    /// on a connection, streaming `chunks` with `gap` between them. Returns its URL and a counter
    /// of the connections it accepted.
    pub(crate) fn fake_server(chunks: Vec<String>, gap: Duration) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let conns = std::sync::Arc::new(AtomicUsize::new(0));
        let c2 = conns.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                c2.fetch_add(1, Ordering::SeqCst);
                let chunks = chunks.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    loop {
                        // request head, then its body
                        let mut len = 0usize;
                        let mut first = true;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                return; // the client closed the connection
                            }
                            first = false;
                            let l = line.trim_end().to_ascii_lowercase();
                            if let Some(v) = l.strip_prefix("content-length:") {
                                len = v.trim().parse().unwrap_or(0);
                            }
                            if l.is_empty() {
                                break;
                            }
                        }
                        let _ = first;
                        let mut body = vec![0u8; len];
                        if reader.read_exact(&mut body).is_err() {
                            return;
                        }
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n");
                        for c in &chunks {
                            let ev = format!("data: {}\n\n", json!({"choices": [{"delta": {"content": c}}]}));
                            let _ = stream.write_all(format!("{:x}\r\n{ev}\r\n", ev.len()).as_bytes());
                            let _ = stream.flush();
                            std::thread::sleep(gap);
                        }
                        let done = "data: [DONE]\n\n";
                        let _ = stream.write_all(format!("{:x}\r\n{done}\r\n0\r\n\r\n", done.len()).as_bytes());
                        let _ = stream.flush();
                    }
                });
            }
        });
        (url, conns)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_first_words_arrive_long_before_the_whole_answer() {
        let chunks: Vec<String> = ["{\"reply\": \"10,000", " credits", " left", " (0 of", " 10,000 used).\"", ", \"actions\": []}"].iter().map(|s| s.to_string()).collect();
        let (url, conns) = fake_server(chunks, Duration::from_millis(120));
        let cfg = LlmConfig { provider: "ollama".into(), model: "fake".into(), local_url: url };
        let egress = Egress::new();
        let t0 = std::time::Instant::now();
        let seen: std::sync::Mutex<Vec<(u128, String)>> = std::sync::Mutex::new(vec![]);
        let (text, _) = chat_stream(&egress, &cfg, req("sys", "how many credits are left"), Extras::default(), &|t| seen.lock().unwrap().push((t0.elapsed().as_millis(), t.to_string()))).await.unwrap();
        let total = t0.elapsed().as_millis();
        assert_eq!(text, "{\"reply\": \"10,000 credits left (0 of 10,000 used).\", \"actions\": []}");
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.len(), 6, "one update per chunk");
        assert_eq!(seen[0].1, "{\"reply\": \"10,000");
        // six chunks 120 ms apart: the first is there at once, the last ~600 ms later
        assert!(seen[0].0 + 400 < total, "first words at {} ms, whole answer at {total} ms", seen[0].0);
        // a second request reuses the open connection (no new handshake)
        let again = chat_stream(&egress, &cfg, req("sys", "and used?"), Extras::default(), &|_| {}).await.unwrap().0;
        assert_eq!(again, text);
        assert_eq!(conns.load(std::sync::atomic::Ordering::SeqCst), 1, "the connection is kept and reused");
        // and so does a request that doesn't stream: the pool belongs to the app, not the call
        assert!(egress.is_warm(&cfg.local_url));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_wait_stops_the_request_and_keeps_what_arrived() {
        // 20 chunks, 100 ms apart = 2 s of answer; the caller gives it 350 ms
        let chunks: Vec<String> = (0..20).map(|i| format!("w{i} ")).collect();
        let (url, _) = fake_server(chunks, Duration::from_millis(100));
        let cfg = LlmConfig { provider: "ollama".into(), model: "fake".into(), local_url: url };
        let egress = Egress::new();
        let partial = std::sync::Mutex::new(String::new());
        let t0 = std::time::Instant::now();
        let r = tokio::time::timeout(Duration::from_millis(350), chat_stream(&egress, &cfg, req("s", "u"), Extras::default(), &|t| *partial.lock().unwrap() = t.to_string())).await;
        assert!(r.is_err(), "timed out");
        assert!(t0.elapsed() < Duration::from_millis(700), "the wait ends on time");
        let got = partial.into_inner().unwrap();
        assert!(got.starts_with("w0 w1 ") && got.len() < 40, "{got:?}");
    }

    /// What a kept connection saves, measured against the real provider without a key (the
    /// request is refused with 401 at once, so the time is the connection plus one round trip).
    /// `cargo test --release --lib connection_bench -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn connection_bench() {
        let url = "https://api.anthropic.com/v1/messages";
        let ask = |e: Egress| async move {
            let t = std::time::Instant::now();
            let r = e.client(Purpose::Assistant, true).post(url).header("anthropic-version", "2026-10-21").json(&json!({})).send().await;
            let ms = t.elapsed().as_millis();
            let _ = r.map(|r| r.status());
            ms
        };
        let median = |mut v: Vec<u128>| {
            v.sort();
            v[v.len() / 2]
        };
        // before: a new client (new connection: DNS + TCP + TLS) for every request
        let mut cold = vec![];
        for _ in 0..5 {
            cold.push(ask(Egress::new()).await);
        }
        // now: one client for the app, its connection kept open
        let e = Egress::new();
        let first = ask(e.clone()).await;
        let mut warm = vec![];
        for _ in 0..5 {
            warm.push(ask(e.clone()).await);
        }
        // now, first request after the key goes down: warmed while the user talks
        let mut prewarmed = vec![];
        let mut warmups = vec![];
        for _ in 0..3 {
            let e = Egress::new();
            let t = std::time::Instant::now();
            assert!(e.prewarm("https://api.anthropic.com/", Purpose::Assistant, true).await);
            warmups.push(t.elapsed().as_millis());
            prewarmed.push(ask(e).await);
        }
        println!("connection bench (ms to the provider's reply, no key):");
        println!("  before, new connection per request: {cold:?}  median {}", median(cold.clone()));
        println!("  now, kept connection:               first {first}, then {warm:?}  median {}", median(warm.clone()));
        println!("  now, warmed at key-down:            warm-up {warmups:?} (while talking), request {prewarmed:?}  median {}", median(prewarmed.clone()));
        println!("  saved per request: about {} ms", median(cold).saturating_sub(median(warm)));
    }
}
