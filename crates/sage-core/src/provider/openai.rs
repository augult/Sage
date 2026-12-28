//! OpenAI-compatible chat-completions client with streaming, retries and vendor dialects.
//!
//! The wire shapes handled here were verified against live responses from DeepSeek V4.1 Flash and
//! GLM-5.3 (via an OpenRouter-style gateway); the native DeepSeek and Z.ai dialects follow their
//! published API contracts. So do the dialects of OpenAI, Anthropic, Gemini, xAI, Mistral, Groq,
//! Together and Fireworks, read from their documentation on 11 November 2026: none has been called.

use super::{
    ChatRequest, ChatResponse, Delta, DeltaSink, Effort, Message, ProviderError, Role, ToolCall,
    Usage, is_looping,
};
use crate::text::est_tokens;
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// How a vendor spells "think this hard" and "here is what I thought before".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// OpenRouter and gateways shaped like it: `reasoning: {effort}`, reasoning echoed as `reasoning`.
    OpenRouter,
    /// api.deepseek.com: `thinking` + `reasoning_effort`, reasoning echoed as `reasoning_content`
    /// (mandatory in tool loops: the API answers 400 without it).
    DeepSeek,
    /// api.z.ai: like DeepSeek plus `clear_thinking: false` so earlier reasoning stays in the prompt.
    Zai,
    /// logfare.ai: shaped like OpenRouter, but GLM there follows only a top-level `reasoning_effort`
    /// of `low`, `high` or `max` and thinks at `max` for anything else (measured 11 November 2026).
    Logfare,
    /// Plain OpenAI-style `reasoning_effort` and `max_tokens`: what self-hosted servers take.
    OpenAi,
    /// api.openai.com itself: `max_completion_tokens` (its reasoning models refuse `max_tokens`),
    /// and no reasoning text in either direction.
    OpenAiPlatform,
    /// Anthropic's OpenAI-compatible endpoint: it ignores `reasoning_effort`, returns no thinking
    /// and does not cache prompts.
    Anthropic,
    /// Gemini's OpenAI-compatible endpoint: efforts up to `high`, thinking that cannot be switched
    /// off, and on every tool call a thought signature that has to come back with it.
    Gemini,
    /// api.x.ai: `reasoning_effort` up to `xhigh`.
    Xai,
    /// api.mistral.ai: no `stream_options`, efforts from `none` to `xhigh`, and thinking streamed
    /// as chunks of `content`.
    Mistral,
    /// api.groq.com: `max_completion_tokens`, an effort on some models only, reasoning as `reasoning`.
    Groq,
    /// api.together.ai: an effort on the gpt-oss models only.
    Together,
    /// api.fireworks.ai: efforts up to `high`, reasoning as `reasoning_content`.
    Fireworks,
    /// api.moonshot.ai: `max_completion_tokens`, and Kimi K3 models that always think, at `low`,
    /// `high` or `max`, and take their `reasoning_content` back.
    Moonshot,
}

impl Dialect {
    pub fn parse(s: &str) -> Option<Dialect> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openrouter" => Some(Dialect::OpenRouter),
            "logfare" => Some(Dialect::Logfare),
            "deepseek" => Some(Dialect::DeepSeek),
            "zai" | "z.ai" | "glm" => Some(Dialect::Zai),
            "openai" => Some(Dialect::OpenAi),
            "openai-platform" => Some(Dialect::OpenAiPlatform),
            "anthropic" => Some(Dialect::Anthropic),
            "gemini" | "google" => Some(Dialect::Gemini),
            "xai" | "grok" => Some(Dialect::Xai),
            "mistral" => Some(Dialect::Mistral),
            "groq" => Some(Dialect::Groq),
            "together" => Some(Dialect::Together),
            "fireworks" => Some(Dialect::Fireworks),
            "moonshot" | "kimi" => Some(Dialect::Moonshot),
            _ => None,
        }
    }

    /// Whether earlier reasoning goes back to this vendor with the conversation.
    pub fn replays_reasoning(&self) -> bool {
        self.reasoning_key().is_some()
    }

    /// Whether the vendor streams the model's reasoning as it goes. One that does not can be silent
    /// for minutes while the model thinks, so its stream is given longer before it counts as stalled.
    fn streams_reasoning(&self) -> bool {
        !matches!(
            self,
            Dialect::OpenAiPlatform | Dialect::Anthropic | Dialect::Gemini
        )
    }

    /// The field of an assistant message that earlier reasoning goes back in, where the vendor
    /// takes it back at all.
    fn reasoning_key(&self) -> Option<&'static str> {
        match self {
            Dialect::OpenRouter | Dialect::Logfare | Dialect::Groq | Dialect::Together => {
                Some("reasoning")
            }
            Dialect::DeepSeek
            | Dialect::Zai
            | Dialect::OpenAi
            | Dialect::Xai
            | Dialect::Fireworks
            | Dialect::Moonshot => Some("reasoning_content"),
            Dialect::OpenAiPlatform | Dialect::Anthropic | Dialect::Gemini | Dialect::Mistral => {
                None
            }
        }
    }
}

/// `reasoning_effort` in a vendor's words: `off` is what switches thinking off there (nothing where
/// it cannot be), `max` the most it takes.
fn effort_word(
    effort: Effort,
    off: Option<&'static str>,
    max: &'static str,
) -> Option<&'static str> {
    match effort {
        Effort::Off => off,
        Effort::Low => Some("low"),
        Effort::High => Some("high"),
        Effort::Max => Some(max),
    }
}

/// What tells one tool call from another when its vendor's extras are looked up again.
fn extra_key(call: &ToolCall) -> String {
    format!("{}\u{0}{}\u{0}{}", call.id, call.name, call.arguments)
}

/// The text and the thinking of a `content` that came as chunks rather than as a string:
/// `[{type: "thinking", thinking: [{type: "text", text}]}, {type: "text", text}]`.
fn content_chunks(content: Option<&Value>) -> (Option<String>, Option<String>) {
    let Some(chunks) = content.and_then(Value::as_array) else {
        return (None, None);
    };
    let text_of = |chunk: &Value| {
        chunk
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let (mut text, mut thought) = (String::new(), String::new());
    for chunk in chunks {
        match chunk.get("type").and_then(Value::as_str) {
            Some("thinking") => thought.extend(
                chunk
                    .get("thinking")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(text_of),
            ),
            _ => text.push_str(&text_of(chunk)),
        }
    }
    (Some(text), Some(thought))
}

pub struct OpenAiProvider {
    pub base_url: String,
    pub model: String,
    pub dialect: Dialect,
    pub max_retries: u32,
    /// While set, a failure that can be retried is retried past `max_retries`, for as long as it
    /// takes: a rate limit ends when the provider says so, not after a count. Shared, so that it
    /// can be switched while a request is waiting for its next attempt.
    pub keep_retrying: Arc<AtomicBool>,
    pub idle_timeout: Duration,
    api_key: String,
    client: reqwest::Client,
    /// What a vendor attached to a tool call beyond the standard fields, to send back with it.
    extras: Mutex<HashMap<String, Value>>,
}

/// How often a request is sent again before the run stops with the error.
pub const MAX_RETRIES: u32 = 8;
const MAX_BACKOFF_SECS: u64 = 60;
const MAX_ERROR_BYTES: usize = 16 * 1024;
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

fn retry_after(value: &str, now: std::time::SystemTime) -> Option<u64> {
    let value = value.trim();
    value.parse().ok().or_else(|| {
        let delay = httpdate::parse_http_date(value)
            .ok()?
            .duration_since(now)
            .unwrap_or_default();
        Some(
            delay
                .as_secs()
                .saturating_add(u64::from(delay.subsec_nanos() != 0)),
        )
    })
}

fn check_frame_size(len: usize) -> Result<(), ProviderError> {
    if len > MAX_FRAME_BYTES {
        Err(ProviderError::Limit(
            "provider response frame exceeds size limit",
        ))
    } else {
        Ok(())
    }
}
/// How long a stream that carries the reasoning may send nothing before it counts as stalled.
const STALLED_SECS: u64 = 120;
/// The same for a vendor that keeps the reasoning to itself and is silent while the model thinks.
const SILENT_THINKING_SECS: u64 = 300;

impl OpenAiProvider {
    pub fn new(
        base_url: &str,
        api_key: &str,
        model: &str,
        dialect: Dialect,
    ) -> Result<Self, ProviderError> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("sage/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .tcp_keepalive(Duration::from_secs(30))
            // A client answers these redirects with a GET and drops the request's body, so the
            // server at the new address refuses it with a bare 405. Report the redirect instead.
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if matches!(attempt.status().as_u16(), 301..=303) {
                    attempt.stop()
                } else if attempt.previous().len() > 5 {
                    attempt.error("too many redirects")
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .map_err(|e| ProviderError::Network(e.to_string()))?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
            dialect,
            max_retries: MAX_RETRIES,
            keep_retrying: Arc::default(),
            idle_timeout: Duration::from_secs(SILENT_THINKING_SECS),
            api_key: api_key.to_string(),
            client,
            extras: Mutex::default(),
        })
    }

    /// Tool calls in wire form with Gemini's thought signatures put back. A reply none of whose
    /// calls has a known one gets, on its first call, the marker Gemini documents for skipping the
    /// check: without either it answers 400. Of parallel calls only the first carries a signature.
    fn signed(&self, calls: &[ToolCall], mut wire: Vec<Value>) -> Vec<Value> {
        if self.dialect != Dialect::Gemini {
            return wire;
        }
        let extras = self.extras.lock().unwrap();
        let known: Vec<Option<&Value>> = calls
            .iter()
            .map(|call| extras.get(&extra_key(call)))
            .collect();
        let none_known = known.iter().all(Option::is_none);
        for (i, (call, extra)) in wire.iter_mut().zip(known).enumerate() {
            match extra {
                Some(extra) => call["extra_content"] = extra.clone(),
                None if none_known && i == 0 => {
                    call["extra_content"] =
                        json!({"google": {"thought_signature": "skip_thought_signature_validator"}})
                }
                None => {}
            }
        }
        wire
    }

    /// Messages in wire form. Construction is deterministic so that an append-only history always
    /// serialises to a byte-identical prefix: that prefix is what the provider's cache is keyed on.
    pub fn wire_messages(&self, messages: &[Message]) -> Value {
        Value::Array(
            messages
                .iter()
                .map(|m| {
                    let mut o = Map::new();
                    o.insert("role".into(), json!(m.role.as_str()));
                    match m.role {
                        Role::Assistant => {
                            o.insert("content".into(), json!(m.content));
                            if let (Some(key), Some(r)) = (self.dialect.reasoning_key(), m.reasoning.as_deref().filter(|r| !r.is_empty())) {
                                o.insert(key.into(), json!(r));
                            }
                            if !m.tool_calls.is_empty() {
                                let calls: Vec<Value> = m
                                    .tool_calls
                                    .iter()
                                    .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.arguments}}))
                                    .collect();
                                o.insert("tool_calls".into(), Value::Array(self.signed(&m.tool_calls, calls)));
                            }
                        }
                        Role::Tool => {
                            o.insert("tool_call_id".into(), json!(m.tool_call_id.as_deref().unwrap_or("")));
                            o.insert("content".into(), json!(m.content));
                        }
                        Role::System | Role::User => {
                            o.insert("content".into(), json!(m.content));
                        }
                    }
                    Value::Object(o)
                })
                .collect(),
        )
    }

    fn body_options(&self, req: &ChatRequest<'_>) -> Map<String, Value> {
        let mut b = Map::new();
        if req.tools.as_array().is_some_and(|t| !t.is_empty()) {
            b.insert("tools".into(), req.tools.clone());
        }
        b.insert("stream".into(), json!(true));
        if self.dialect != Dialect::Mistral {
            b.insert("stream_options".into(), json!({"include_usage": true}));
        }
        let limit = if matches!(
            self.dialect,
            Dialect::OpenAiPlatform | Dialect::Groq | Dialect::Moonshot
        ) {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        b.insert(limit.into(), json!(req.max_tokens));
        let effort = req.effort;
        match self.dialect {
            Dialect::OpenRouter => {
                if effort == Effort::Off {
                    b.insert("reasoning".into(), json!({"enabled": false}));
                } else {
                    b.insert("reasoning".into(), json!({"effort": effort.as_str()}));
                    b.insert("include_reasoning".into(), json!(true));
                }
            }
            Dialect::Logfare => {
                // Both spellings: DeepSeek follows `reasoning`, GLM only `reasoning_effort`, which
                // has no "off": `low` is as little as it thinks.
                if effort == Effort::Off {
                    b.insert("reasoning".into(), json!({"enabled": false}));
                    b.insert("reasoning_effort".into(), json!("low"));
                } else {
                    b.insert("reasoning".into(), json!({"effort": effort.as_str()}));
                    b.insert("include_reasoning".into(), json!(true));
                    b.insert("reasoning_effort".into(), json!(effort.as_str()));
                }
            }
            Dialect::DeepSeek => {
                if effort == Effort::Off {
                    b.insert("thinking".into(), json!({"type": "disabled"}));
                } else {
                    b.insert("thinking".into(), json!({"type": "enabled"}));
                    b.insert("reasoning_effort".into(), json!(effort.as_str()));
                }
            }
            Dialect::Zai => {
                if effort == Effort::Off {
                    b.insert("thinking".into(), json!({"type": "disabled"}));
                } else {
                    b.insert(
                        "thinking".into(),
                        json!({"type": "enabled", "clear_thinking": false}),
                    );
                    b.insert("reasoning_effort".into(), json!(effort.as_str()));
                }
            }
            Dialect::OpenAi | Dialect::OpenAiPlatform => {
                if effort != Effort::Off {
                    b.insert("reasoning_effort".into(), json!(effort.as_str()));
                }
            }
            Dialect::Anthropic
            | Dialect::Gemini
            | Dialect::Xai
            | Dialect::Mistral
            | Dialect::Groq
            | Dialect::Together
            | Dialect::Fireworks
            | Dialect::Moonshot => {
                let model = self.model.as_str();
                let word = match self.dialect {
                    Dialect::Gemini | Dialect::Fireworks => effort_word(effort, None, "high"),
                    Dialect::Xai => effort_word(effort, None, "xhigh"),
                    Dialect::Mistral => effort_word(effort, Some("none"), "xhigh"),
                    // Efforts are per model there: gpt-oss always thinks, Qwen can stop, Llama takes none.
                    Dialect::Groq if model.starts_with("qwen/") => {
                        effort_word(effort, Some("none"), "high")
                    }
                    Dialect::Groq | Dialect::Together if model.contains("gpt-oss") => {
                        effort_word(effort, Some("low"), "high")
                    }
                    // K3 cannot stop thinking; the K2 models before it take no effort at all.
                    Dialect::Moonshot if model.starts_with("kimi-k3") => {
                        effort_word(effort, Some("low"), "max")
                    }
                    _ => None,
                };
                if let Some(word) = word {
                    b.insert("reasoning_effort".into(), json!(word));
                }
            }
        }
        b
    }

    pub fn body(&self, req: &ChatRequest<'_>) -> Value {
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model));
        body.insert("messages".into(), self.wire_messages(req.messages));
        body.extend(self.body_options(req));
        Value::Object(body)
    }

    pub async fn chat(
        &self,
        req: ChatRequest<'_>,
        on_delta: DeltaSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<ChatResponse, ProviderError> {
        self.chat_with(req, on_delta, cancel, None, None).await
    }

    pub(crate) async fn chat_with(
        &self,
        req: ChatRequest<'_>,
        on_delta: DeltaSink<'_>,
        cancel: &CancellationToken,
        wire: Option<&str>,
        max_attempts: Option<u32>,
    ) -> Result<ChatResponse, ProviderError> {
        let body = if let Some(wire) = wire {
            #[derive(serde::Serialize)]
            struct Body<'a> {
                model: &'a str,
                messages: &'a serde_json::value::RawValue,
                #[serde(flatten)]
                options: Map<String, Value>,
            }
            serde_json::from_str(wire).and_then(|messages| {
                serde_json::to_vec(&Body {
                    model: &self.model,
                    messages,
                    options: self.body_options(&req),
                })
            })
        } else {
            serde_json::to_vec(&self.body(&req))
        }
        .map_err(|e| ProviderError::Protocol(e.to_string()))?;
        let mut attempt = 0u32;
        loop {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            attempt += 1;
            on_delta(Delta::Attempt);
            match self
                .attempt(&body, req.reasoning_cap, on_delta, cancel)
                .await
            {
                Ok(mut r) => {
                    r.retries = attempt - 1;
                    return Ok(r);
                }
                Err(e)
                    if e.retryable()
                        && max_attempts.is_none_or(|limit| attempt < limit)
                        && (attempt <= self.max_retries
                            || self.keep_retrying.load(Ordering::Relaxed)) =>
                {
                    let wait_secs = match &e {
                        ProviderError::Http {
                            retry_after_secs: Some(s),
                            ..
                        } => (*s).max(1),
                        _ => (1u64 << attempt.min(6)).min(MAX_BACKOFF_SECS),
                    };
                    // Spread retries a little so parallel sessions do not stampede a recovering provider.
                    let jitter_ms = crate::util::fnv64(&crate::util::now_ms().to_le_bytes()) % 750;
                    let wait_ms = wait_secs.saturating_mul(1000).saturating_add(jitter_ms);
                    on_delta(Delta::Retry {
                        attempt,
                        wait_ms,
                        reason: e.to_string(),
                    });
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                        _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn stream_timeout(&self, saw_reasoning: bool) -> Duration {
        if saw_reasoning && self.dialect.streams_reasoning() {
            self.idle_timeout.min(Duration::from_secs(STALLED_SECS))
        } else {
            self.idle_timeout
        }
    }

    async fn attempt(
        &self,
        body: &[u8],
        reasoning_cap: usize,
        on_delta: DeltaSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<ChatResponse, ProviderError> {
        let send = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .bearer_auth(&self.api_key)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(body.to_vec())
            .send();
        // An endpoint that takes the request and then says nothing is waited for no longer than one
        // that stops in the middle of its answer: without a limit here the run would wait for ever.
        let resp = tokio::select! {
            r = tokio::time::timeout(self.idle_timeout, send) => match r {
                Ok(r) => r.map_err(|e| ProviderError::Network(e.to_string()))?,
                Err(_) => return Err(ProviderError::Network(format!("no answer from provider for {}s", self.idle_timeout.as_secs()))),
            },
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
        };
        let status = resp.status();
        if !status.is_success() {
            let retry_after_secs = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| retry_after(v, std::time::SystemTime::now()));
            let address = shown_address(resp.url());
            let moved = status
                .is_redirection()
                .then(|| resp.headers().get("location")?.to_str().ok())
                .flatten()
                .and_then(|to| resp.url().join(to).ok())
                .map(|to| shown_address(&to));
            let text = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                read = tokio::time::timeout(self.idle_timeout, async {
                    let mut stream = resp.bytes_stream();
                    let mut bytes = Vec::new();
                    while let Some(Ok(chunk)) = stream.next().await {
                        let n = (MAX_ERROR_BYTES - bytes.len()).min(chunk.len());
                        bytes.extend_from_slice(&chunk[..n]);
                        if bytes.len() == MAX_ERROR_BYTES { break; }
                    }
                    String::from_utf8_lossy(&bytes).into_owned()
                }) => {
                    read.unwrap_or_default()
                }
            };
            return Err(ProviderError::Http {
                status: status.as_u16(),
                message: match (moved, error_message(&text)) {
                    (Some(to), _) => format!("{address} has moved to {to}"),
                    // Some servers refuse without a word: say at least who did.
                    (None, said) if said.is_empty() => format!("no details from {address}"),
                    (None, said) => said,
                },
                retry_after_secs,
            });
        }

        let mut stream = resp.bytes_stream();
        let mut lines = BodyLines::default();
        let mut acc = Accum {
            fallback_prompt: est_tokens(std::str::from_utf8(body).unwrap_or("")),
            reasoning_cap,
            ..Accum::default()
        };
        let mut ended = false;
        let mut last_progress = tokio::time::Instant::now();
        let mut received = 0usize;
        loop {
            let idle = self.stream_timeout(!acc.reasoning.is_empty());
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                _ = tokio::time::sleep_until(last_progress + idle) => Err(()),
                n = stream.next() => Ok(n),
            };
            let chunk = match next {
                Err(_) | Ok(Some(Err(_)))
                    if !acc.finish.is_empty()
                        && lines.partial.is_empty()
                        && acc.pending_event.is_empty() =>
                {
                    // A completed reply is already available. A stall or HTTP body error
                    // between events can lose optional usage/DONE, but not the answer.
                    break;
                }
                Err(_) => {
                    return Err(ProviderError::Network(format!(
                        "no data from provider for {}s",
                        idle.as_secs()
                    )));
                }
                Ok(None) => break,
                Ok(Some(Err(e))) => return Err(ProviderError::Network(e.to_string())),
                Ok(Some(Ok(bytes))) => bytes,
            };
            received = received.saturating_add(chunk.len());
            if received > MAX_RESPONSE_BYTES {
                return Err(ProviderError::Limit("provider response exceeds size limit"));
            }
            let before = (acc.progress, acc.finish.is_empty());
            if lines.feed(&chunk, |line| acc.feed_line(line, on_delta))? {
                ended = true;
                break;
            }
            // Transport keepalives are not model progress.
            if before != (acc.progress, acc.finish.is_empty()) {
                last_progress = tokio::time::Instant::now();
            }
        }
        // Non-streaming JSON and some providers omit the final newline.
        if !ended && !lines.partial.is_empty() {
            ended = acc.feed_line(&lines.partial, on_delta)?;
        }
        acc.flush_event(on_delta)?;
        // Seen live: a gateway that closes a stream in the middle of the thought, with no error.
        // What came by then is no answer: it is asked for again, like a connection that dropped.
        if !ended && acc.broke_off() {
            return Err(ProviderError::Network(
                "the answer broke off before it ended".into(),
            ));
        }
        let (response, extras) = acc.finish_with_extras()?;
        if !extras.is_empty() {
            self.extras.lock().unwrap().extend(extras);
        }
        Ok(response)
    }
}

/// The provider's address as its user typed it: without the path every request adds, and without
/// anything in it that could be a secret.
fn shown_address(url: &reqwest::Url) -> String {
    let mut url = url.clone();
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    let text = url.to_string();
    let text = text.trim_end_matches('/');
    text.strip_suffix("/chat/completions")
        .unwrap_or(text)
        .to_owned()
}

fn error_message(body: &str) -> String {
    let from_json = serde_json::from_str::<Value>(body).ok().and_then(|v| {
        let e = v.get("error")?;
        e.get("message")
            .and_then(Value::as_str)
            .map(String::from)
            .or_else(|| e.as_str().map(String::from))
    });
    crate::util::truncate_chars(from_json.as_deref().unwrap_or(body.trim()), 400)
}

fn u64_at(v: &Value, path: &[&str]) -> Option<u64> {
    path.iter().try_fold(v, |cur, key| cur.get(key))?.as_u64()
}

/// Reads a `usage` object in any of the shapes providers send: chat completions, DeepSeek's cache
/// fields, the Responses API (`input_tokens`, `output_tokens_details`) and Anthropic's Messages API.
/// The benchmark's metering proxy reads other harnesses' traffic with this too, so every harness
/// is counted the same way.
pub fn parse_usage(u: &Value) -> Usage {
    let mut report = UsageReport::default();
    report.update(u);
    report.counts()
}

/// Providers can send cumulative counters on several different chunks. A later
/// snapshot replaces only the counters it supplies; a missing field is not a zero.
#[derive(Default)]
struct UsageReport {
    prompt: Option<u64>,
    input: Option<u64>,
    read: Option<u64>,
    written: Option<u64>,
    cached: Option<u64>,
    output: Option<u64>,
    reasoning: Option<u64>,
}

impl UsageReport {
    fn update(&mut self, u: &Value) {
        self.prompt = u64_at(u, &["prompt_tokens"]).or(self.prompt);
        self.input = u64_at(u, &["input_tokens"]).or(self.input);
        self.read = u64_at(u, &["cache_read_input_tokens"]).or(self.read);
        self.written = u64_at(u, &["cache_creation_input_tokens"]).or(self.written);
        self.cached = u64_at(u, &["prompt_tokens_details", "cached_tokens"])
            .or_else(|| u64_at(u, &["prompt_cache_hit_tokens"]))
            .or_else(|| u64_at(u, &["input_tokens_details", "cached_tokens"]))
            .or(self.cached);
        self.output = u64_at(u, &["completion_tokens"])
            .or_else(|| u64_at(u, &["output_tokens"]))
            .or(self.output);
        self.reasoning = u64_at(u, &["completion_tokens_details", "reasoning_tokens"])
            .or_else(|| u64_at(u, &["output_tokens_details", "reasoning_tokens"]))
            .or_else(|| u64_at(u, &["reasoning_tokens"]))
            .or(self.reasoning);
    }

    fn counts(&self) -> Usage {
        // Anthropic's input count excludes cache reads and writes. The Responses
        // API includes them and does not send those two separate counters.
        Usage {
            prompt: self.prompt.unwrap_or_else(|| {
                self.input
                    .unwrap_or(0)
                    .saturating_add(self.read.unwrap_or(0))
                    .saturating_add(self.written.unwrap_or(0))
            }),
            cached: self.cached.or(self.read).unwrap_or(0),
            output: self.output.unwrap_or(0),
            reasoning: self.reasoning.unwrap_or(0),
        }
    }
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
    /// `extra_content`: where Gemini puts a call's thought signature.
    extra: Option<Value>,
}

impl PartialCall {
    fn has_payload(&self) -> bool {
        !self.name.is_empty() || !self.arguments.trim().is_empty()
    }
}

/// Frame SSE (or plain JSON) lines without rescanning a prefix on every network read.
/// Complete lines borrow the network chunk; only a line crossing reads needs buffering.
#[derive(Default)]
struct BodyLines {
    partial: Vec<u8>,
    after_cr: bool,
}

impl BodyLines {
    fn feed(
        &mut self,
        mut bytes: &[u8],
        mut emit: impl FnMut(&[u8]) -> Result<bool, ProviderError>,
    ) -> Result<bool, ProviderError> {
        while !bytes.is_empty() {
            if std::mem::take(&mut self.after_cr) && bytes[0] == b'\n' {
                bytes = &bytes[1..];
                continue;
            }
            let Some(end) = memchr::memchr2(b'\n', b'\r', bytes) else {
                check_frame_size(self.partial.len().saturating_add(bytes.len()))?;
                self.partial.extend_from_slice(bytes);
                break;
            };
            check_frame_size(self.partial.len().saturating_add(end))?;
            let line = &bytes[..end];
            let done = if self.partial.is_empty() {
                emit(line)?
            } else {
                self.partial.extend_from_slice(line);
                let done = emit(&self.partial)?;
                self.partial.clear();
                done
            };
            if done {
                return Ok(true);
            }
            self.after_cr = bytes[end] == b'\r';
            bytes = &bytes[end + 1..];
        }
        Ok(false)
    }
}

/// Accumulates one streamed response.
#[derive(Default)]
pub(crate) struct Accum {
    progress: usize,
    reasoning_chars: usize,
    refusal: String,
    content: String,
    reasoning: String,
    calls: Vec<PartialCall>,
    usage: Option<UsageReport>,
    fallback_prompt: u64,
    finish: String,
    saw_event: bool,
    saw_line: bool,
    /// An incomplete JSON object may continue in another data line of this SSE event.
    pending_event: String,
    raw: String,
    unchecked: usize,
    /// Characters of reasoning allowed before anything else has come; 0 stands for `REASONING_CAP`.
    reasoning_cap: usize,
}

const LOOP_CHECK_EVERY: usize = 600;
/// Reasoning allowed in one reply before anything else has come (about 16,000 tokens). Past it the
/// reply would rather hit the output limit than act, having cost minutes; 56,000 characters cut
/// specification-heavy first turns that finished cleanly between 13,000 and 15,000 tokens.
const REASONING_CAP: usize = 64_000;

impl Accum {
    /// A stream of events that named no finish reason: with no `[DONE]` either, it was cut short.
    fn broke_off(&self) -> bool {
        self.saw_event && self.finish.is_empty()
    }

    fn flush_event(&mut self, on_delta: DeltaSink<'_>) -> Result<(), ProviderError> {
        if self.pending_event.is_empty() {
            return Ok(());
        }
        let v = serde_json::from_str(&self.pending_event)
            .map_err(|_| ProviderError::Protocol("invalid JSON in streamed event".into()))?;
        self.pending_event.clear();
        self.saw_event = true;
        self.apply_chunk(&v, on_delta)
    }

    /// Feeds one line of the response body. Returns true once the stream signalled completion.
    pub(crate) fn feed_line(
        &mut self,
        line: &[u8],
        on_delta: DeltaSink<'_>,
    ) -> Result<bool, ProviderError> {
        // Event streams may have one leading UTF-8 BOM. Do not strip it from later lines.
        let line = if std::mem::replace(&mut self.saw_line, true) {
            line
        } else {
            line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(line)
        };
        let line = std::str::from_utf8(line)
            .map_err(|_| ProviderError::Protocol("invalid UTF-8 in provider response".into()))?;
        if line.is_empty() {
            self.flush_event(on_delta)?;
            return Ok(false);
        }
        if line.starts_with(':') {
            return Ok(false);
        }
        let Some(payload) = line.strip_prefix("data:") else {
            // Not SSE. Either an `event:` field (ignored) or a plain JSON body from a server that
            // ignored `stream: true`; keep it so `finish` can try to read it as one.
            if !line.starts_with("event:")
                && !line.starts_with("id:")
                && !line.starts_with("retry:")
            {
                check_frame_size(self.raw.len().saturating_add(line.len()).saturating_add(1))?;
                self.raw.push_str(line);
                self.raw.push('\n');
            }
            return Ok(false);
        };
        let payload = payload.trim();
        if payload == "[DONE]" {
            self.flush_event(on_delta)?;
            return Ok(true);
        }
        if !self.pending_event.is_empty() {
            check_frame_size(
                self.pending_event
                    .len()
                    .saturating_add(payload.len())
                    .saturating_add(1),
            )?;
            self.pending_event.push('\n');
            self.pending_event.push_str(payload);
            return Ok(false);
        }
        if payload.is_empty() {
            return Ok(false);
        }
        // A missing event can turn two tool-argument fragments into a different
        // valid call. Discard the whole attempt, not just the damaged event.
        let v: Value = match serde_json::from_str(payload) {
            Ok(v) => v,
            Err(e) if e.is_eof() => {
                self.pending_event.push_str(payload);
                return Ok(false);
            }
            Err(_) => {
                return Err(ProviderError::Protocol(
                    "invalid JSON in streamed event".into(),
                ));
            }
        };
        self.saw_event = true;
        self.apply_chunk(&v, on_delta)?;
        Ok(false)
    }

    fn apply_chunk(&mut self, v: &Value, on_delta: DeltaSink<'_>) -> Result<(), ProviderError> {
        if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
            let status = err
                .get("code")
                .and_then(Value::as_u64)
                .filter(|c| (400..600).contains(c))
                .unwrap_or(502) as u16;
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| err.to_string());
            return Err(ProviderError::Http {
                status,
                message: crate::util::truncate_chars(&message, 400),
                retry_after_secs: None,
            });
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            self.usage.get_or_insert_default().update(u);
        }
        let Some(choice) = v.get("choices").and_then(|c| c.get(0)) else {
            return Ok(());
        };
        if let Some(f) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish = f.to_string();
        }
        let Some(delta) = choice.get("delta").or_else(|| choice.get("message")) else {
            return Ok(());
        };

        if let Some(text) = delta
            .get("refusal")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.refusal.push_str(text);
            self.progress += text.len();
            on_delta(Delta::Content(text.to_owned()));
        }
        let (chunk_text, chunk_thought) = content_chunks(delta.get("content"));
        let reasoning = delta
            .get("reasoning_content")
            .and_then(Value::as_str)
            .or_else(|| delta.get("reasoning").and_then(Value::as_str))
            .or(chunk_thought.as_deref());
        if let Some(r) = reasoning.filter(|r| !r.is_empty()) {
            self.reasoning_chars += r.chars().count();
            self.progress += r.len();
            self.reasoning.push_str(r);
            self.unchecked += r.len();
            on_delta(Delta::Reasoning(r.to_string()));
        }
        if let Some(c) = delta
            .get("content")
            .and_then(Value::as_str)
            .or(chunk_text.as_deref())
            .filter(|c| !c.is_empty())
        {
            self.progress += c.len();
            self.content.push_str(c);
            self.unchecked += c.len();
            on_delta(Delta::Content(c.to_string()));
        }
        let check_output = self.unchecked >= LOOP_CHECK_EVERY;
        if check_output {
            self.unchecked = 0;
            if is_looping(&self.reasoning) || is_looping(&self.content) {
                return Err(ProviderError::Degenerate);
            }
        }

        if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
            for (pos, tc) in tcs.iter().enumerate() {
                let id = tc.get("id").and_then(Value::as_str).unwrap_or("");
                let func = tc.get("function");
                let name = func
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let args = match func.and_then(|f| f.get("arguments")) {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(other) => other.to_string(),
                };
                let slot = match tc.get("index").and_then(Value::as_u64) {
                    Some(i) => i as usize,
                    None if !id.is_empty() => self
                        .calls
                        .iter()
                        .position(|c| c.id == id)
                        .unwrap_or(self.calls.len()),
                    None => self.calls.len().saturating_sub(1).max(pos),
                };
                if slot > 256 {
                    return Err(ProviderError::Protocol(
                        "tool call index out of range".into(),
                    ));
                }
                while self.calls.len() <= slot {
                    self.calls.push(PartialCall::default());
                }
                let call = &mut self.calls[slot];
                if !id.is_empty() {
                    call.id = id.to_string();
                }
                if !name.is_empty() && call.name != name {
                    self.progress += name.len();
                    call.name.push_str(name);
                }
                if !args.is_empty() {
                    self.progress += args.len();
                    on_delta(Delta::ToolBytes(args.len()));
                    call.arguments.push_str(&args);
                }
                if let Some(extra) = tc.get("extra_content").filter(|extra| !extra.is_null()) {
                    call.extra = Some(extra.clone());
                }
            }
        }
        // A single event can deliver the last reasoning and first tool call together.
        // Account for both before deciding the reply is thinking without acting.
        if self.content.is_empty() && self.refusal.is_empty() {
            let cap = if self.reasoning_cap == 0 {
                REASONING_CAP
            } else {
                self.reasoning_cap
            };
            if self.reasoning_chars > cap && !self.calls.iter().any(PartialCall::has_payload) {
                return Err(ProviderError::Overthinking(self.reasoning_chars));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn finish(self) -> Result<ChatResponse, ProviderError> {
        self.finish_with_extras().map(|(response, _)| response)
    }

    /// The response, and with it what the vendor attached to its tool calls, by `extra_key`.
    fn finish_with_extras(mut self) -> Result<(ChatResponse, Vec<(String, Value)>), ProviderError> {
        if !self.saw_event && !self.raw.trim().is_empty() {
            let v: Value = serde_json::from_str(self.raw.trim()).map_err(|_| {
                ProviderError::Protocol(crate::util::truncate_chars(self.raw.trim(), 200))
            })?;
            let mut sink = |_d: Delta| {};
            self.apply_chunk(&v, &mut sink)?;
        }
        if !self.refusal.is_empty() || self.finish == "content_filter" {
            self.calls.clear();
            self.content = if self.refusal.is_empty() {
                "The provider filtered this response.".to_owned()
            } else {
                self.finish = "refusal".to_owned();
                self.refusal
            };
        }
        let mut extras = Vec::new();
        let calls: Vec<ToolCall> = self
            .calls
            .into_iter()
            .filter(PartialCall::has_payload)
            .enumerate()
            .map(|(i, c)| {
                let call = ToolCall {
                    id: if c.id.is_empty() {
                        format!("call_{i}")
                    } else {
                        c.id
                    },
                    name: c.name,
                    arguments: c.arguments,
                };
                if let Some(extra) = c.extra {
                    extras.push((extra_key(&call), extra));
                }
                call
            })
            .collect();
        // A reply that ended (it named a finish reason, or the provider reported what it cost)
        // with nothing in it is still the model's answer: it is paid for, and asking for the same
        // request again tends to get the same nothing. The agent books it and sends the model a
        // note instead. Only a body that told nothing at all is a fault worth retrying.
        let ended = !self.finish.is_empty() || self.usage.is_some();
        if self.content.is_empty() && self.reasoning.is_empty() && calls.is_empty() && !ended {
            return Err(ProviderError::Protocol("empty response".into()));
        }
        let report = self.usage.unwrap_or_default();
        let has_prompt = report.prompt.is_some() || report.input.is_some();
        let usage_reported = has_prompt && report.output.is_some();
        let cache_reported = report.cached.is_some() || report.read.is_some();
        let mut usage = report.counts();
        if !has_prompt {
            // A separately reported cache count is a lower bound on the prompt.
            usage.prompt = self.fallback_prompt.max(usage.prompt).max(usage.cached);
        }
        if report.output.is_none() {
            usage.reasoning = report
                .reasoning
                .unwrap_or_else(|| est_tokens(&self.reasoning));
            let args: u64 = calls.iter().map(|c| est_tokens(&c.arguments) + 8).sum();
            usage.output = usage
                .reasoning
                .saturating_add(est_tokens(&self.content) + args);
        }
        Ok((
            ChatResponse {
                content: self.content,
                reasoning: self.reasoning,
                calls,
                usage,
                usage_reported,
                cache_reported,
                finish: self.finish,
                retries: 0,
            },
            extras,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(dialect: Dialect) -> OpenAiProvider {
        OpenAiProvider::new("https://example.invalid/v1/", "k", "m", dialect).unwrap()
    }

    #[test]
    fn retry_after_handles_long_delays_and_http_dates() {
        let now = std::time::UNIX_EPOCH + Duration::from_secs(784111177);
        assert_eq!(retry_after("600", now), Some(600));
        assert_eq!(retry_after("Sun, 06 Nov 1994 08:49:37 GMT", now), Some(600));
        assert_eq!(retry_after("bad date", now), None);
    }

    #[test]
    fn refuses_oversized_unterminated_line_before_allocating_more() {
        let mut frame = BodyLines::default();
        frame
            .feed(&vec![b'a'; MAX_FRAME_BYTES], |_| Ok(false))
            .unwrap();
        let err = frame.feed(b"a", |_| Ok(false)).unwrap_err();
        assert!(matches!(err, ProviderError::Limit(_)) && !err.retryable());
        assert_eq!(frame.partial.len(), MAX_FRAME_BYTES);
    }

    #[test]
    fn refusals_survive_with_their_text_and_are_distinct_from_empty_replies() {
        let (r, _) = feed(&[
            r#"data: {"choices":[{"delta":{"refusal":"No "}}]}"#,
            r#"data: {"choices":[{"delta":{"refusal":"thanks"},"finish_reason":"stop"}]}"#,
        ])
        .unwrap();
        assert_eq!(
            (r.finish.as_str(), r.content.as_str()),
            ("refusal", "No thanks")
        );
        let (r, _) = feed(&[
            r#"{"choices":[{"message":{"content":null},"finish_reason":"content_filter"}]}"#,
        ])
        .unwrap();
        assert_eq!(r.finish, "content_filter");
        assert!(!r.content.is_empty());
    }

    #[test]
    fn missing_cache_counters_are_not_measured_zero_and_overthinking_counts_chars() {
        for (u, reported) in [
            (json!({"prompt_tokens":12,"completion_tokens":2}), false),
            (
                json!({"prompt_tokens":12,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":0}}),
                true,
            ),
        ] {
            let frame =
                json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}],"usage":u})
                    .to_string();
            let (r, _) = feed(&[&frame]).unwrap();
            assert!(r.usage_reported);
            assert_eq!(r.cache_reported, reported);
        }
        let mut a = Accum {
            reasoning_cap: 10,
            ..Default::default()
        };
        a.apply_chunk(
            &json!({"choices":[{"delta":{"reasoning":"日本語日本語日本語日"}}]}),
            &mut |_| {},
        )
        .unwrap();
        assert!(matches!(
            a.apply_chunk(
                &json!({"choices":[{"delta":{"reasoning":"本"}}]}),
                &mut |_| {}
            ),
            Err(ProviderError::Overthinking(11))
        ));
    }

    #[tokio::test]
    async fn comment_only_stream_times_out_despite_frequent_keepalives() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            whole_request(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
                .await
                .unwrap();
            loop {
                if socket.write_all(b": ping\n\n").await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let mut p =
            OpenAiProvider::new(&format!("http://{address}"), "k", "m", Dialect::OpenAi).unwrap();
        p.idle_timeout = Duration::from_millis(150);
        p.max_retries = 0;
        let m = [Message::user("hi")];
        let tools = json!([]);
        let cancel = CancellationToken::new();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            p.chat(
                ChatRequest {
                    messages: &m,
                    tools: &tools,
                    effort: Effort::Low,
                    max_tokens: 10,
                    reasoning_cap: 0,
                },
                &mut |_| {},
                &cancel,
            ),
        )
        .await
        .unwrap();
        server.abort();
        assert!(matches!(result, Err(ProviderError::Network(_))));
    }

    #[test]
    fn only_a_stream_that_started_sending_reasoning_gets_the_shorter_idle_timeout() {
        let deepseek = provider(Dialect::DeepSeek);
        assert_eq!(deepseek.stream_timeout(false), Duration::from_secs(300));
        assert_eq!(deepseek.stream_timeout(true), Duration::from_secs(120));
        for dialect in [Dialect::OpenAiPlatform, Dialect::Anthropic, Dialect::Gemini] {
            assert_eq!(
                provider(dialect).stream_timeout(true),
                Duration::from_secs(300)
            );
        }
    }

    fn feed(lines: &[&str]) -> Result<(ChatResponse, Vec<String>), ProviderError> {
        let mut acc = Accum::default();
        let mut seen = Vec::new();
        let mut sink = |d: Delta| match d {
            Delta::Reasoning(t) => seen.push(format!("r:{t}")),
            Delta::Content(t) => seen.push(format!("c:{t}")),
            Delta::Attempt | Delta::Retry { .. } | Delta::ToolBytes(_) => {}
        };
        for l in lines {
            if acc.feed_line(l.as_bytes(), &mut sink)? {
                break;
            }
        }
        acc.flush_event(&mut sink)?;
        Ok((acc.finish()?, seen))
    }

    #[test]
    fn corrupted_streams_never_join_the_fragments_around_a_missing_event() {
        let start = r#"data: {"choices":[{"delta":{"content":"This is "}}]}"#;
        let end = r#"data: {"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}"#;
        for broken in ["data: {bad json}", "data: {\"choices\":["] {
            assert!(matches!(
                feed(&[start, "", broken, "", end, "data: [DONE]"]),
                Err(ProviderError::Protocol(_))
            ));
        }
        // A trailing damaged event at EOF cannot be silently ignored either.
        assert!(matches!(
            feed(&[end, "data: {"]),
            Err(ProviderError::Protocol(_))
        ));
    }

    #[test]
    fn invalid_utf8_in_model_data_is_not_changed_into_replacement_characters() {
        let line = b"data: {\"choices\":[{\"delta\":{\"content\":\"a\xffb\"}}]}";
        let result = Accum::default().feed_line(line, &mut |_| {});
        assert!(matches!(result, Err(ProviderError::Protocol(_))));
    }

    #[test]
    fn body_lines_preserve_mixed_endings_utf8_and_trailing_bytes_at_any_chunk_boundary() {
        let body = "é\r\nx\r\r\r\ny\n\nz末".as_bytes();
        for width in 1..=body.len() {
            let mut lines = BodyLines::default();
            let mut seen = Vec::new();
            for chunk in body.chunks(width) {
                assert!(
                    !lines
                        .feed(chunk, |line| {
                            seen.push(std::str::from_utf8(line).unwrap().to_owned());
                            Ok(false)
                        })
                        .unwrap()
                );
                assert!(!lines.feed(&[], |_| unreachable!()).unwrap());
            }
            assert_eq!(seen, ["é", "x", "", "", "y", ""], "chunk width {width}");
            assert_eq!(lines.partial, "z末".as_bytes());
        }
    }

    #[test]
    fn multiline_events_and_empty_keepalives_remain_valid() {
        let (reply, seen) = feed(&[
            ": ping",
            "event: message",
            "data:",
            "",
            r#"data: {"choices":["#,
            r#"data: {"delta":{"content":"hello"},"finish_reason":"stop"}]}"#,
            "",
            "data: [DONE]",
        ])
        .unwrap();
        assert_eq!(reply.content, "hello");
        assert_eq!(seen, ["c:hello"]);
    }

    /// Reads a whole request: answered before that, the answer may be lost with it.
    async fn whole_request(socket: &mut tokio::net::TcpStream) {
        use tokio::io::AsyncReadExt;
        let mut request = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
            if let Some(head) = text.find("\r\n\r\n") {
                let length = text[..head]
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if request.len() >= head + 4 + length {
                    break;
                }
            }
            match socket.read(&mut chunk).await {
                Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                _ => break,
            }
        }
    }

    #[tokio::test]
    async fn a_silent_refusal_names_the_address_and_a_redirect_where_it_goes() {
        for (status, wanted) in [
            ("405 Method Not Allowed", "HTTP 405: no details from {}"),
            // Followed, this would come back as a GET without a body.
            (
                "301 Moved Permanently\r\nlocation: https://user:secret@example.com/v1/chat/completions?key=secret",
                "HTTP 301: {} has moved to https://example.com/v1",
            ),
        ] {
            let base = failing_endpoint(9, status, "").await;
            let mut p = OpenAiProvider::new(&base, "key", "model", Dialect::OpenAi).unwrap();
            p.max_retries = 0;
            let error = p
                .chat(
                    ChatRequest {
                        messages: &[Message::user("hi")],
                        tools: &json!([]),
                        effort: Effort::High,
                        max_tokens: 64,
                        reasoning_cap: 0,
                    },
                    &mut |_| {},
                    &CancellationToken::new(),
                )
                .await
                .unwrap_err()
                .to_string();
            assert_eq!(
                error,
                format!("provider returned {}", wanted.replace("{}", &base))
            );
        }
    }

    async fn rate_limited_endpoint(failures: usize) -> String {
        failing_endpoint(
            failures,
            "429 Too Many Requests",
            r#"{"error":{"message":"rate limited"}}"#,
        )
        .await
    }

    /// A local endpoint that fails the first `failures` requests, then replies normally.
    async fn failing_endpoint(
        failures: usize,
        status: &'static str,
        error: &'static str,
    ) -> String {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut served = 0;
            while let Ok((mut socket, _)) = listener.accept().await {
                whole_request(&mut socket).await;
                let (status, extra, body) = if served < failures {
                    (status, "retry-after: 1\r\n", error)
                } else {
                    (
                        "200 OK",
                        "",
                        r#"{"choices":[{"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#,
                    )
                };
                served += 1;
                let answer = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(answer.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        format!("http://{address}/v1")
    }

    #[tokio::test]
    async fn invalid_tool_argument_http_500_is_not_retried_but_other_500s_are() {
        for (error, transient) in [
            (
                r#"{"error":{"message":"Failed to parse tool call arguments as JSON: missing closing quote"}}"#,
                false,
            ),
            (
                r#"{"error":{"message":"provider temporarily unavailable"}}"#,
                true,
            ),
        ] {
            let url = failing_endpoint(1, "500 Internal Server Error", error).await;
            let mut p = OpenAiProvider::new(&url, "k", "m", Dialect::OpenAi).unwrap();
            p.max_retries = 1;
            let mut attempts = 0;
            let mut retries = 0;
            let answer = p
                .chat(
                    ChatRequest {
                        messages: &[Message::user("aaa")],
                        tools: &json!([]),
                        effort: Effort::Low,
                        max_tokens: 83,
                        reasoning_cap: 0,
                    },
                    &mut |delta| match delta {
                        Delta::Attempt => attempts += 1,
                        Delta::Retry { .. } => retries += 1,
                        _ => (),
                    },
                    &CancellationToken::new(),
                )
                .await;
            if transient {
                assert_eq!(answer.unwrap().content, "done");
                assert_eq!((attempts, retries), (2, 1));
            } else {
                assert!(matches!(
                    answer,
                    Err(ProviderError::Http { status: 500, .. })
                ));
                assert_eq!((attempts, retries), (1, 0));
            }
        }
    }

    #[test]
    fn a_reply_that_ended_with_nothing_in_it_is_an_answer_and_a_body_that_said_nothing_is_not() {
        let (r, _) = feed(&[
            r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}]}"#,
            r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
            r#"data: {"choices":[],"usage":{"prompt_tokens":20000,"completion_tokens":1}}"#,
            "data: [DONE]",
        ])
        .unwrap();
        assert!(r.content.is_empty() && r.calls.is_empty() && r.usage_reported);
        assert_eq!((r.usage.prompt, r.finish.as_str()), (20000, "stop"));
        // A finish reason alone ends it too; nothing at all is a fault.
        assert!(feed(&[r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#]).is_ok());
        assert!(matches!(
            feed(&["data: [DONE]"]),
            Err(ProviderError::Protocol(m)) if m == "empty response"
        ));
    }

    #[tokio::test]
    async fn an_endpoint_that_takes_the_request_and_never_answers_is_given_up_on() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            // Connections are kept open and never answered.
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        let mut p = OpenAiProvider::new(&format!("http://{address}/v1"), "k", "m", Dialect::OpenAi)
            .unwrap();
        p.max_retries = 0;
        p.idle_timeout = Duration::from_millis(200);
        let messages = [Message::user("hi")];
        let tools = json!([]);
        let request = ChatRequest {
            messages: &messages,
            tools: &tools,
            effort: Effort::High,
            max_tokens: 64,
            reasoning_cap: 0,
        };
        let cancel = CancellationToken::new();
        let answer = tokio::time::timeout(
            Duration::from_secs(20),
            p.chat(request, &mut |_| {}, &cancel),
        )
        .await
        .expect("the request must not wait for ever");
        assert!(
            matches!(answer, Err(ProviderError::Network(_))),
            "{:?}",
            answer.err().map(|e| e.to_string())
        );
    }

    #[tokio::test]
    async fn stop_interrupts_a_stalled_error_body() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            whole_request(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 10\r\n\r\n")
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;
            stop.cancel();
            std::future::pending::<()>().await;
        });
        let provider =
            OpenAiProvider::new(&format!("http://{address}/v1"), "k", "m", Dialect::OpenAi)
                .unwrap();
        let answer = tokio::time::timeout(
            Duration::from_secs(5),
            provider.chat(
                ChatRequest {
                    messages: &[Message::user("hi")],
                    tools: &json!([]),
                    effort: Effort::High,
                    max_tokens: 64,
                    reasoning_cap: 0,
                },
                &mut |_| {},
                &cancel,
            ),
        )
        .await;
        server.abort();
        assert!(matches!(answer, Ok(Err(ProviderError::Cancelled))));
    }

    #[tokio::test]
    async fn gives_up_at_the_limit_unless_told_to_keep_retrying() {
        let mut p = OpenAiProvider::new(&rate_limited_endpoint(3).await, "k", "m", Dialect::OpenAi)
            .unwrap();
        p.max_retries = 0;
        let messages = [Message::user("hi")];
        let tools = json!([]);
        let ask = || ChatRequest {
            messages: &messages,
            tools: &tools,
            effort: Effort::High,
            max_tokens: 64,
            reasoning_cap: 0,
        };
        let cancel = CancellationToken::new();

        let gave_up = p.chat(ask(), &mut |_| {}, &cancel).await.unwrap_err();
        assert!(
            matches!(gave_up, ProviderError::Http { status: 429, .. }),
            "{gave_up}"
        );

        // Two rate limits are left: both are waited out, past a limit of no retries at all.
        p.keep_retrying.store(true, Ordering::Relaxed);
        let mut attempts = Vec::new();
        let mut sink = |d: Delta| {
            if let Delta::Retry { attempt, .. } = d {
                attempts.push(attempt);
            }
        };
        let reply = p.chat(ask(), &mut sink, &cancel).await.unwrap();
        assert_eq!(
            (reply.content.as_str(), reply.retries, attempts.as_slice()),
            ("done", 2, &[1, 2][..])
        );
    }

    async fn reply_with_idle_tail(body: &'static str) -> Result<ChatResponse, ProviderError> {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            whole_request(&mut socket).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}"
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(8)).await;
        });
        let mut p = OpenAiProvider::new(&format!("http://{address}/v1"), "k", "m", Dialect::OpenAi)
            .unwrap();
        p.idle_timeout = Duration::from_secs(1);
        p.max_retries = 0;
        let result = p
            .chat(
                ChatRequest {
                    messages: &[Message::user("hi")],
                    tools: &json!([]),
                    effort: Effort::High,
                    max_tokens: 64,
                    reasoning_cap: 0,
                },
                &mut |_| {},
                &CancellationToken::new(),
            )
            .await;
        server.abort();
        result
    }

    #[tokio::test]
    async fn sse_accepts_cr_lines_and_an_initial_bom_without_losing_content() {
        let cr = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"CR\"},\"finish_reason\":\"stop\"}]}\r\r",
            "data: [DONE]\r\r"
        );
        let bom = concat!(
            "\u{FEFF}data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" second\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let (cr, bom) = tokio::join!(reply_with_idle_tail(cr), reply_with_idle_tail(bom));
        assert_eq!(
            bom.expect("BOM-prefixed event stream").content,
            "first second"
        );
        assert_eq!(cr.expect("CR-delimited event stream").content, "CR");
    }

    #[tokio::test]
    async fn deep_review_terminal_reply_remains_valid_when_provider_tail_goes_idle() {
        let reply = reply_with_idle_tail(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Answer complete\"},\"finish_reason\":\"stop\"}]}\n\n"
        ).await.expect("a finish reason ended the reply before the optional stream tail stalled");
        assert_eq!(
            (reply.content.as_str(), reply.finish.as_str()),
            ("Answer complete", "stop")
        );
        assert!(
            !reply.usage_reported,
            "the provider did not send reported usage"
        );
    }

    #[tokio::test]
    async fn a_stalled_incomplete_reply_is_still_a_network_error() {
        let unfinished = "data: {\"choices\":[{\"delta\":{\"content\":\"Not done\"}}]}\n\n";
        // A received terminal reply does not authorize swallowing a damaged trailing event.
        let partial = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"usage\":"
        );
        let (one, two) = tokio::join!(
            reply_with_idle_tail(unfinished),
            reply_with_idle_tail(partial)
        );
        assert!(matches!(one, Err(ProviderError::Network(_))));
        assert!(matches!(two, Err(ProviderError::Network(_))));
    }

    async fn reply_with_dropped_http_tail(
        body: &'static str,
    ) -> Result<ChatResponse, ProviderError> {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            whole_request(&mut socket).await;
            // The connection drops after one complete HTTP chunk but before the terminal chunk.
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        let mut p = OpenAiProvider::new(&format!("http://{address}/v1"), "k", "m", Dialect::OpenAi)
            .unwrap();
        p.max_retries = 0;
        let result = p
            .chat(
                ChatRequest {
                    messages: &[Message::user("hi")],
                    tools: &json!([]),
                    effort: Effort::High,
                    max_tokens: 64,
                    reasoning_cap: 0,
                },
                &mut |_| {},
                &CancellationToken::new(),
            )
            .await;
        server.await.unwrap();
        result
    }

    #[tokio::test]
    async fn preserves_a_finished_answer_if_the_optional_http_tail_drops() {
        let result = reply_with_dropped_http_tail(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"full answer\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":79,\"completion_tokens\":2}}\n\n",
        ))
        .await
        .expect("a transport drop after a completed answer must not erase the outcome");
        assert_eq!(result.content, "full answer");
        assert_eq!(result.finish, "stop");
        assert_eq!(result.retries, 0);
        assert!(result.usage_reported);
        assert_eq!(result.usage.prompt, 79);
    }

    #[tokio::test]
    async fn a_dropped_http_tail_is_still_an_error_when_the_reply_or_event_is_incomplete() {
        let (reply, event) = tokio::join!(
            reply_with_dropped_http_tail(
                "data: {\"choices\":[{\"delta\":{\"content\":\"unfinished reply\"}}]}\n\n"
            ),
            reply_with_dropped_http_tail(concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"full answer\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"usage\":",
            )),
        );
        assert!(matches!(reply, Err(ProviderError::Network(_))));
        assert!(matches!(event, Err(ProviderError::Network(_))));
    }

    #[tokio::test]
    async fn a_stream_that_breaks_off_is_asked_for_again() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut served = 0;
            while let Ok((mut socket, _)) = listener.accept().await {
                whole_request(&mut socket).await;
                // The first answer stops in the middle of the thought: no finish reason, no `[DONE]`.
                let end = if served == 0 {
                    ""
                } else {
                    "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
                };
                served += 1;
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {{\"choices\":[{{\"delta\":{{\"reasoning_content\":\"We need\"}},\"finish_reason\":null}}]}}\n\n{end}"
                );
                let _ = socket.write_all(answer.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        let mut p = OpenAiProvider::new(&format!("http://{address}/v1"), "k", "m", Dialect::OpenAi)
            .unwrap();
        let messages = [Message::user("hi")];
        let tools = json!([]);
        let ask = || ChatRequest {
            messages: &messages,
            tools: &tools,
            effort: Effort::High,
            max_tokens: 64,
            reasoning_cap: 0,
        };
        let cancel = CancellationToken::new();
        let reply = p.chat(ask(), &mut |_| {}, &cancel).await.unwrap();
        assert_eq!(
            (reply.content.as_str(), reply.finish.as_str(), reply.retries),
            ("done", "stop", 1)
        );

        // With no attempt left, the half of a thought is an error and not an answer.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                whole_request(&mut socket).await;
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"reasoning_content\":\"We need\"},\"finish_reason\":null}]}\n\n").await;
                let _ = socket.shutdown().await;
            }
        });
        p = OpenAiProvider::new(&format!("http://{address}/v1"), "k", "m", Dialect::OpenAi)
            .unwrap();
        p.max_retries = 0;
        let gave_up = p.chat(ask(), &mut |_| {}, &cancel).await.unwrap_err();
        assert!(
            matches!(&gave_up, ProviderError::Network(why) if why.contains("broke off")),
            "{gave_up}"
        );
    }

    #[test]
    fn parses_stream_as_seen_live_from_glm() {
        // Shapes copied from a real GLM-5.3 stream: reasoning deltas, whole tool calls per chunk,
        // then a usage-only chunk with empty choices.
        let (r, seen) = feed(&[
            r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","reasoning":"The"},"finish_reason":null}]}"#,
            r#"data: {"choices":[{"index":0,"delta":{"reasoning":" user wants"},"finish_reason":null}]}"#,
            ": keep-alive",
            r#"data: {"choices":[{"index":0,"delta":{"content":"","tool_calls":[{"index":0,"id":"a1","type":"function","function":{"name":"read","arguments":"{\"path\":\"a.txt\"}"}}],"reasoning":"."},"finish_reason":null}]}"#,
            r#"data: {"choices":[{"index":0,"delta":{"content":"","tool_calls":[{"index":1,"id":"b2","type":"function","function":{"name":"shell","arguments":"{\"cmd\":\"ls\",\"expect\":{\"exit\":0}}"}}]},"finish_reason":"tool_calls"}]}"#,
            r#"data: {"choices":[],"usage":{"prompt_tokens":1610,"completion_tokens":104,"total_tokens":1714,"prompt_tokens_details":{"cached_tokens":1536},"completion_tokens_details":{"reasoning_tokens":63}}}"#,
            "data: [DONE]",
            r#"data: {"choices":[{"delta":{"content":"ignored after DONE"}}]}"#,
        ])
        .unwrap();
        assert_eq!(r.reasoning, "The user wants.");
        assert_eq!(seen, vec!["r:The", "r: user wants", "r:."]);
        assert_eq!(r.content, "");
        assert_eq!(r.calls.len(), 2);
        assert_eq!(
            r.calls[1],
            ToolCall {
                id: "b2".into(),
                name: "shell".into(),
                arguments: r#"{"cmd":"ls","expect":{"exit":0}}"#.into()
            }
        );
        assert_eq!(
            r.usage,
            Usage {
                prompt: 1610,
                cached: 1536,
                output: 104,
                reasoning: 63
            }
        );
        assert!(r.usage_reported);
        assert_eq!(r.finish, "tool_calls");
    }

    #[test]
    fn assembles_fragmented_tool_arguments_and_deepseek_usage_fields() {
        let (r, _) = feed(&[
            r#"data: {"choices":[{"delta":{"reasoning_content":"hm"}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"edit","arguments":""}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.py\"}"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":900,"prompt_cache_hit_tokens":800,"prompt_cache_miss_tokens":100,"completion_tokens":40}}"#,
        ])
        .unwrap();
        assert_eq!(r.reasoning, "hm");
        assert_eq!(
            r.calls,
            vec![ToolCall {
                id: "c1".into(),
                name: "edit".into(),
                arguments: r#"{"path":"a.py"}"#.into()
            }]
        );
        assert_eq!(r.usage.cached, 800);
    }

    #[test]
    fn accepts_a_plain_json_body_when_the_server_ignores_streaming() {
        let (r, _) = feed(&[r#"{"choices":[{"message":{"role":"assistant","content":"done","reasoning":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#]).unwrap();
        assert_eq!(
            (r.content.as_str(), r.reasoning.as_str(), r.finish.as_str()),
            ("done", "ok", "stop")
        );
    }

    #[test]
    fn surfaces_midstream_errors_and_empty_responses() {
        let err =
            feed(&[r#"data: {"error":{"message":"Provider overloaded","code":429}}"#]).unwrap_err();
        assert!(matches!(err, ProviderError::Http { status: 429, .. }) && err.retryable());
        assert!(matches!(
            feed(&["data: [DONE]"]).unwrap_err(),
            ProviderError::Protocol(_)
        ));
    }

    #[test]
    fn a_tool_call_in_the_same_event_counts_as_acting_for_the_reasoning_limit() {
        let thought = "Long reasoning ".repeat(50);
        let chunk = |function| {
            format!(
                "data: {}",
                json!({"choices":[{"delta":{
                "reasoning": &thought,
                "tool_calls": [{"index": 0, "id": "call_1", "function": function}]
            },"finish_reason":"tool_calls"}]})
            )
        };
        let mut acted = Accum {
            reasoning_cap: 10,
            ..Accum::default()
        };
        acted
            .feed_line(
                chunk(json!({"name": "read", "arguments": "{\"path\":\"notes.md\"}"})).as_bytes(),
                &mut |_| {},
            )
            .expect("a tool call arrived before evaluating whether this reply had only thought");
        let reply = acted.finish().unwrap();
        assert_eq!(reply.finish, "tool_calls");
        assert_eq!(reply.calls[0].name, "read");
        assert_eq!(reply.reasoning, thought);

        let mut empty_call = Accum {
            reasoning_cap: 10,
            ..Accum::default()
        };
        assert!(matches!(
            empty_call.feed_line(chunk(json!({})).as_bytes(), &mut |_| {}),
            Err(ProviderError::Overthinking(_))
        ));
    }

    #[test]
    fn cuts_a_looping_stream() {
        let chunk = format!(
            r#"data: {{"choices":[{{"delta":{{"reasoning":"{}"}}}}]}}"#,
            "I should re-check the file. ".repeat(30)
        );
        let lines: Vec<&str> = vec![chunk.as_str(); 4];
        assert!(matches!(
            feed(&lines).unwrap_err(),
            ProviderError::Degenerate
        ));

        // Thinking without end is cut too, unless an answer or a call has begun.
        let thought: String = (0..700)
            .map(|i| format!("Step {i}: consider case {i}. "))
            .collect();
        let chunk = format!(r#"data: {{"choices":[{{"delta":{{"reasoning":"{thought}"}}}}]}}"#);
        assert!(
            matches!(feed(&[chunk.as_str(); 4]).unwrap_err(), ProviderError::Overthinking(n) if n > REASONING_CAP)
        );
        // Where long thought is allowed, the same reply is let through.
        let mut patient = Accum {
            reasoning_cap: 8 * REASONING_CAP,
            ..Accum::default()
        };
        for _ in 0..4 {
            assert!(matches!(
                patient.feed_line(chunk.as_bytes(), &mut |_| {}),
                Ok(false)
            ));
        }
        let answer = r#"data: {"choices":[{"delta":{"content":"Here is the answer."}}]}"#;
        assert!(
            feed(&[
                answer,
                chunk.as_str(),
                chunk.as_str(),
                chunk.as_str(),
                chunk.as_str(),
                "data: [DONE]"
            ])
            .is_ok()
        );
    }

    #[test]
    fn wire_prefix_is_byte_stable_when_history_only_grows() {
        let p = provider(Dialect::DeepSeek);
        let mut msgs = vec![Message::system("sys"), Message::user("task")];
        let first = p.wire_messages(&msgs).to_string();
        msgs.push(Message {
            role: Role::Assistant,
            content: String::new(),
            reasoning: Some("thinking…".into()),
            tool_calls: vec![ToolCall {
                id: "x".into(),
                name: "shell".into(),
                arguments: "{\"cmd\": \"ls\" }".into(),
            }],
            tool_call_id: None,
        });
        msgs.push(Message::tool("x", "[ok] exit 0"));
        let second = p.wire_messages(&msgs).to_string();
        assert!(
            second.starts_with(&first[..first.len() - 1]),
            "earlier turns must serialise identically"
        );
        // Arguments are echoed exactly as produced, odd spacing included.
        assert!(second.contains(r#""arguments":"{\"cmd\": \"ls\" }""#));
        assert!(second.contains(r#""reasoning_content":"thinking…""#));
    }

    #[test]
    fn gemini_signatures_go_back_with_their_calls_and_chunked_content_is_read() {
        let mut acc = Accum::default();
        let mut sink = |_d: Delta| {};
        let lines = [
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"g1","function":{"name":"read","arguments":"{\"path\":\"a\"}"},"extra_content":{"google":{"thought_signature":"SIG"}}},{"index":1,"id":"g2","function":{"name":"read","arguments":"{\"path\":\"b\"}"}}]}}]}"#,
            "data: [DONE]",
        ];
        for line in lines {
            acc.feed_line(line.as_bytes(), &mut sink).unwrap();
        }
        let (response, extras) = acc.finish_with_extras().unwrap();
        assert_eq!(
            extras.len(),
            1,
            "of parallel calls only the first carries a signature"
        );

        let p = provider(Dialect::Gemini);
        p.extras.lock().unwrap().extend(extras);
        let unknown = ToolCall {
            id: "x".into(),
            name: "shell".into(),
            arguments: "{}".into(),
        };
        let reply = |calls: Vec<ToolCall>| Message {
            role: Role::Assistant,
            content: "".into(),
            reasoning: None,
            tool_calls: calls,
            tool_call_id: None,
        };
        let wire = p.wire_messages(&[reply(response.calls.clone()), reply(vec![unknown.clone()])]);
        assert_eq!(
            wire[0]["tool_calls"][0]["extra_content"],
            json!({"google": {"thought_signature": "SIG"}})
        );
        assert!(wire[0]["tool_calls"][1].get("extra_content").is_none());
        assert_eq!(
            wire[1]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            json!("skip_thought_signature_validator")
        );
        assert!(
            provider(Dialect::OpenAi).wire_messages(&[reply(vec![unknown])])[0]["tool_calls"][0]
                .get("extra_content")
                .is_none()
        );

        // Mistral: thinking and text as chunks of `content`.
        let (r, _) = feed(&[
            r#"data: {"choices":[{"delta":{"content":[{"type":"thinking","thinking":[{"type":"text","text":"hm"}]},{"type":"text","text":"done"}]},"finish_reason":"stop"}]}"#,
            "data: [DONE]",
        ])
        .unwrap();
        assert_eq!((r.reasoning.as_str(), r.content.as_str()), ("hm", "done"));
    }

    #[test]
    fn dialects_spell_reasoning_their_own_way() {
        let tools = json!([]);
        let msgs = [Message::user("x")];
        let req = |effort| ChatRequest {
            messages: &msgs,
            tools: &tools,
            effort,
            max_tokens: 100,
            reasoning_cap: 0,
        };

        let b = provider(Dialect::OpenRouter).body(&req(Effort::High));
        assert_eq!(b["reasoning"], json!({"effort": "high"}));
        assert_eq!(b["include_reasoning"], json!(true));
        assert!(b.get("tools").is_none(), "an empty tools array is omitted");

        let b = provider(Dialect::Logfare).body(&req(Effort::High));
        assert_eq!(
            (&b["reasoning"], &b["reasoning_effort"]),
            (&json!({"effort": "high"}), &json!("high"))
        );
        let b = provider(Dialect::Logfare).body(&req(Effort::Off));
        assert_eq!(
            (&b["reasoning"], &b["reasoning_effort"]),
            (&json!({"enabled": false}), &json!("low"))
        );

        let b = provider(Dialect::DeepSeek).body(&req(Effort::Max));
        assert_eq!(
            (&b["thinking"], &b["reasoning_effort"]),
            (&json!({"type": "enabled"}), &json!("max"))
        );
        assert_eq!(
            provider(Dialect::DeepSeek).body(&req(Effort::Off))["thinking"],
            json!({"type": "disabled"})
        );

        let b = provider(Dialect::Zai).body(&req(Effort::Low));
        assert_eq!(
            b["thinking"],
            json!({"type": "enabled", "clear_thinking": false})
        );

        // The vendors nobody here has called: what their documentation says they take.
        let b = provider(Dialect::OpenAiPlatform).body(&req(Effort::Max));
        assert_eq!(
            (
                &b["max_completion_tokens"],
                &b["reasoning_effort"],
                b.get("max_tokens")
            ),
            (&json!(100), &json!("max"), None)
        );
        let b = provider(Dialect::Anthropic).body(&req(Effort::High));
        assert_eq!(
            (b.get("reasoning_effort"), &b["max_tokens"]),
            (None, &json!(100))
        );
        let b = provider(Dialect::Gemini).body(&req(Effort::Max));
        assert_eq!(b["reasoning_effort"], json!("high"));
        assert!(
            provider(Dialect::Gemini)
                .body(&req(Effort::Off))
                .get("reasoning_effort")
                .is_none(),
            "Gemini cannot stop thinking"
        );
        assert_eq!(
            provider(Dialect::Xai).body(&req(Effort::Max))["reasoning_effort"],
            json!("xhigh")
        );
        let b = provider(Dialect::Mistral).body(&req(Effort::Off));
        assert_eq!(
            (&b["reasoning_effort"], b.get("stream_options")),
            (&json!("none"), None)
        );
        let groq = |model: &str, effort| {
            OpenAiProvider::new("https://example.invalid", "k", model, Dialect::Groq)
                .unwrap()
                .body(&req(effort))
        };
        assert_eq!(
            (
                &groq("openai/gpt-oss-120b", Effort::Max)["reasoning_effort"],
                &groq("openai/gpt-oss-120b", Effort::Off)["reasoning_effort"]
            ),
            (&json!("high"), &json!("low"))
        );
        assert!(
            groq("llama-3.3-70b-versatile", Effort::High)
                .get("reasoning_effort")
                .is_none()
        );
        assert_eq!(
            groq("llama-3.3-70b-versatile", Effort::High)["max_completion_tokens"],
            json!(100)
        );
        assert!(
            provider(Dialect::Together)
                .body(&req(Effort::High))
                .get("reasoning_effort")
                .is_none()
        );
        assert_eq!(
            provider(Dialect::Fireworks).body(&req(Effort::Max))["reasoning_effort"],
            json!("high")
        );
        let kimi = |model: &str, effort| {
            OpenAiProvider::new("https://example.invalid", "k", model, Dialect::Moonshot)
                .unwrap()
                .body(&req(effort))
        };
        assert_eq!(
            (
                &kimi("kimi-k3.1-pro", Effort::Max)["reasoning_effort"],
                &kimi("kimi-k3", Effort::Off)["reasoning_effort"]
            ),
            (&json!("max"), &json!("low"))
        );
        assert_eq!(
            (
                kimi("kimi-k2.6", Effort::High).get("reasoning_effort"),
                &kimi("kimi-k3", Effort::High)["max_completion_tokens"]
            ),
            (None, &json!(100))
        );

        let said = [Message {
            role: Role::Assistant,
            content: "".into(),
            reasoning: Some("r".into()),
            tool_calls: vec![],
            tool_call_id: None,
        }];
        assert!(
            provider(Dialect::OpenAiPlatform).wire_messages(&said)[0]
                .get("reasoning_content")
                .is_none(),
            "OpenAI refuses fields it does not know"
        );
        assert_eq!(
            provider(Dialect::Groq).wire_messages(&said)[0]["reasoning"],
            json!("r")
        );
        assert_eq!(
            provider(Dialect::Moonshot).wire_messages(&said)[0]["reasoning_content"],
            json!("r")
        );

        let p = provider(Dialect::OpenRouter);
        assert_eq!(p.base_url, "https://example.invalid/v1");
        let wire = p.wire_messages(&[Message {
            role: Role::Assistant,
            content: "".into(),
            reasoning: Some("r".into()),
            tool_calls: vec![],
            tool_call_id: None,
        }]);
        assert_eq!(wire[0]["reasoning"], json!("r"));
    }

    #[test]
    fn streamed_usage_totals_merge_by_field_without_adding_snapshots() {
        let (r, _) = feed(&[
            r#"data: {"choices":[{"delta":{"content":"yes"}}],"usage":{"prompt_tokens":2500,"prompt_tokens_details":{"cached_tokens":1200},"completion_tokens":2}}"#,
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"completion_tokens":41,"completion_tokens_details":{"reasoning_tokens":21}}}"#,
            r#"data: {"choices":[],"usage":{"completion_tokens":41,"prompt_tokens":null}}"#,
            r#"data: {"choices":[],"usage":{}}"#,
            "data: [DONE]",
        ]).unwrap();
        assert_eq!(
            r.usage,
            Usage {
                prompt: 2500,
                cached: 1200,
                output: 41,
                reasoning: 21
            }
        );
        assert!(r.usage_reported);

        let (r, _) = feed(&[
            r#"data: {"choices":[],"usage":{"input_tokens":10,"cache_read_input_tokens":60}}"#,
            r#"data: {"choices":[],"usage":{"cache_creation_input_tokens":30,"output_tokens":40}}"#,
            r#"data: {"choices":[],"usage":{"cache_read_input_tokens":0,"output_tokens":80}}"#,
            "data: [DONE]",
        ])
        .unwrap();
        assert!(r.usage_reported);
        assert_eq!(
            r.usage,
            Usage {
                prompt: 40,
                cached: 0,
                output: 80,
                reasoning: 0
            }
        );
    }

    #[test]
    fn partial_usage_estimates_missing_totals_but_keeps_reported_components() {
        let (r, _) = feed(&[
            r#"data: {"choices":[{"delta":{"content":"12345678","reasoning":"abcd"},"finish_reason":"stop"}],"usage":{"prompt_tokens":500,"reasoning_tokens":11}}"#,
            "data: [DONE]",
        ]).unwrap();
        assert!(!r.usage_reported);
        assert_eq!(
            r.usage,
            Usage {
                prompt: 500,
                cached: 0,
                output: 13,
                reasoning: 11
            }
        );
        let (r, _) = feed(&[
            r#"{"choices":[{"message":{"content":"12345678"},"finish_reason":"stop"}],"usage":{}}"#,
        ])
        .unwrap();
        assert!(!r.usage_reported);
        assert_eq!(r.usage.output, 2);
    }

    #[test]
    fn partial_usage_is_not_a_measured_cache_miss_and_zero_is_not_missing() {
        let (r, _) = feed(&[
            r#"data: {"choices":[],"usage":{"output_tokens":5,"input_tokens_details":{"cached_tokens":600}}}"#,
            "data: [DONE]",
        ]).unwrap();
        assert!(!r.usage_reported);
        assert_eq!((r.usage.prompt, r.usage.cached), (600, 600));
        let mut ctx = crate::context::Context::new("system");
        let (_, verdict) = ctx.audit(&r.usage, r.usage_reported, true);
        assert_eq!(verdict, crate::events::CacheVerdict::Unknown);

        let (zero, _) = feed(&[
            r#"data: {"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":0}}"#,
            "data: [DONE]",
        ])
        .unwrap();
        assert!(zero.usage_reported);
        assert_eq!(zero.usage.output, 0);
    }

    #[tokio::test]
    async fn partial_usage_books_the_actual_prompt_or_output_and_never_prompts_a_retry() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for usage in [
                json!({"output_tokens": 72}),
                json!({"prompt_tokens": 500}),
                json!({}),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                whole_request(&mut socket).await;
                let body = json!({"choices":[{"message":{"content":"12345678"},"finish_reason":"stop"}],"usage":usage}).to_string();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        let mut p = OpenAiProvider::new(&format!("http://{address}/v1"), "k", "m", Dialect::OpenAi)
            .unwrap();
        p.max_retries = 0;
        let messages = [Message::user("hi")];
        let tools = json!([]);
        let ask = || ChatRequest {
            messages: &messages,
            tools: &tools,
            effort: Effort::High,
            max_tokens: 80,
            reasoning_cap: 0,
        };
        let estimate = est_tokens(&p.body(&ask()).to_string());
        let cancel = CancellationToken::new();
        for expected in [(estimate, 72), (500, 2), (estimate, 2)] {
            let r = p.chat(ask(), &mut |_| {}, &cancel).await.unwrap();
            assert_eq!(r.retries, 0);
            assert!(!r.usage_reported);
            assert_eq!((r.usage.prompt, r.usage.output), expected);
        }
        server.await.unwrap();
    }

    #[test]
    fn usage_is_read_in_every_shape_including_reasoning_under_output_tokens_details() {
        let chat = serde_json::json!({"prompt_tokens": 100, "completion_tokens": 40,
            "prompt_tokens_details": {"cached_tokens": 60},
            "completion_tokens_details": {"reasoning_tokens": 30}});
        let responses = serde_json::json!({"input_tokens": 100, "output_tokens": 40,
            "input_tokens_details": {"cached_tokens": 60},
            "output_tokens_details": {"reasoning_tokens": 30}});
        for u in [chat, responses] {
            let usage = parse_usage(&u);
            assert_eq!(
                (usage.prompt, usage.cached, usage.output, usage.reasoning),
                (100, 60, 40, 30),
                "{u}"
            );
        }
        // Anthropic counts the cache apart from `input_tokens`: the prompt is all of it.
        let anthropic = serde_json::json!({"input_tokens": 10, "cache_read_input_tokens": 60,
            "cache_creation_input_tokens": 30, "output_tokens": 40});
        let usage = parse_usage(&anthropic);
        assert_eq!((usage.prompt, usage.cached, usage.output), (100, 60, 40));
    }
}
