//! A minimal client for OpenAI-compatible chat completions endpoints
//! (hosted providers, llama.cpp, llama-swap, Ollama, LM Studio, vLLM...).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum AiError {
    #[error("no AI endpoint is configured")]
    NotConfigured,
    #[error("no model is configured for {0}")]
    NoModel(&'static str),
    #[error("the daily limit of {0} AI calls is reached")]
    DailyLimit(i64),
    #[error("could not reach the AI endpoint: {0}")]
    Network(String),
    /// A user's own endpoint points into the server's private network.
    /// Only the server's default endpoint and admins' settings may.
    #[error(
        "{}. Only the server's default AI endpoint (SLUICE_AI_BASE_URL) or an admin's AI settings may use a private address.",
        sluice_net::BLOCKED_MESSAGE
    )]
    PrivateNetwork,
    #[error("the AI endpoint answered HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("the AI endpoint sent something that isn't a chat completion: {0}")]
    BadResponse(String),
    #[error(
        "the model spent its whole answer thinking and gave no reply; turn thinking off in AI settings, or use a model or alias without thinking"
    )]
    OnlyThinking,
    #[error("the model's reply couldn't be understood: {0}")]
    Unparseable(String),
    #[error(transparent)]
    Store(#[from] sluice_store::StoreError),
}

impl AiError {
    /// Worth retrying later (the endpoint may be down or loading a model).
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Network(_) => true,
            Self::Status { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }
}

/// Endpoint and credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// Base URL ending before `/chat/completions`, e.g. `http://localhost:8012/v1`.
    pub base_url: String,
    pub api_key: Option<String>,
    pub thinking: Thinking,
    /// Set by the server operator (`SLUICE_AI_BASE_URL`) or an admin, so it
    /// may point into the private network (a local model server, say). A
    /// regular user's own endpoint is fetched through the SSRF guard.
    pub trusted: bool,
}

/// Whether a model may think before it answers. Thinking makes calls many
/// times slower and can use up `max_tokens` before any reply, so it is off
/// unless asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Thinking {
    /// Off, asking with `chat_template_kwargs` only where the server is not
    /// a hosted API known to reject unknown fields.
    #[default]
    Auto,
    /// Off, always asking.
    Off,
    /// The model thinks as it likes; replies get more room for it.
    On,
}

impl Thinking {
    pub fn parse(s: &str) -> Self {
        match s {
            "off" => Self::Off,
            "on" => Self::On,
            _ => Self::Auto,
        }
    }
}

/// Extra tokens a thinking model gets on top of the reply's own budget.
pub const THINKING_TOKENS: u32 = 4096;

/// Hosted APIs that reject request fields they don't know, or have no
/// chat template to pass them to.
const HOSTED_HOSTS: [&str; 8] = [
    "api.openai.com",
    "openai.azure.com",
    "api.anthropic.com",
    "generativelanguage.googleapis.com",
    "api.mistral.ai",
    "api.groq.com",
    "api.cohere.com",
    "api.deepseek.com",
];

fn host_of(base_url: &str) -> &str {
    let rest = base_url.split_once("://").map_or(base_url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    host.split(':').next().unwrap_or(host)
}

/// A hosted API that would answer 400 to `chat_template_kwargs`.
pub fn is_hosted(base_url: &str) -> bool {
    let host = host_of(base_url).to_ascii_lowercase();
    HOSTED_HOSTS
        .iter()
        .any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

/// What the client has learnt about an endpoint and model, so a retry
/// isn't paid on every call.
#[derive(Debug, Clone, Copy, Default)]
struct Quirks {
    /// It answered 400 to `chat_template_kwargs`.
    no_kwargs: bool,
    /// It ignores `enable_thinking` (a proxy may strip it) and thinks
    /// anyway: the reply is started with an empty think block instead.
    prefill: bool,
}

/// An empty think block: Qwen3-style templates write this themselves when
/// thinking is off; as the start of the reply it makes the model skip
/// straight to its answer on servers that continue a final assistant
/// message (llama.cpp, vLLM).
const EMPTY_THINK: &str = "<think>\n\n</think>\n\n";

#[derive(Debug, Clone)]
pub struct Completion {
    pub text: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub elapsed: Duration,
    /// The model stopped because it hit `max_tokens`.
    pub truncated: bool,
}

#[derive(Clone)]
pub struct LlmClient {
    /// For trusted endpoints: unguarded, so a local model server works.
    trusted: reqwest::Client,
    /// For everyone else's endpoints: guarded by the fetch policy.
    guarded: reqwest::Client,
    quirks: Arc<Mutex<HashMap<(String, String), Quirks>>>,
}

#[derive(Deserialize)]
struct Response {
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<UsageJson>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
}

#[derive(Deserialize, Default)]
struct UsageJson {
    #[serde(default)]
    prompt_tokens: i64,
    #[serde(default)]
    completion_tokens: i64,
}

/// Removes `<think>...</think>` blocks some models put inline.
pub fn strip_thinking(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</think>") {
            Some(end) => rest = &rest[start + end + "</think>".len()..],
            // An unclosed block: the model ran out of tokens while thinking.
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// Whether `text` has a think block with something in it (an empty one,
/// such as our own prefill echoed back, doesn't count).
fn has_thinking(text: &str) -> bool {
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        let inner = &rest[start + "<think>".len()..];
        let (thought, after) = match inner.find("</think>") {
            Some(end) => (&inner[..end], &inner[end + "</think>".len()..]),
            None => (inner, ""),
        };
        if !thought.trim().is_empty() {
            return true;
        }
        rest = after;
    }
    false
}

impl LlmClient {
    /// A client whose untrusted endpoints are guarded by `policy`.
    pub fn new(policy: &sluice_net::FetchPolicy) -> Self {
        // Local models can take a while, especially when loading.
        let finish = |b: reqwest::ClientBuilder| {
            b.user_agent(sluice_core::USER_AGENT)
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(300))
                .build()
                .expect("reqwest client builds")
        };
        Self {
            trusted: finish(reqwest::Client::builder()),
            guarded: finish(sluice_net::client_builder(policy, 10)),
            quirks: Arc::default(),
        }
    }

    /// One chat completion: a system prompt and a user message.
    ///
    /// With thinking off, asks the server not to think
    /// (`chat_template_kwargs.enable_thinking = false`, understood by
    /// llama.cpp, vLLM and SGLang for Qwen3-style templates). A server that
    /// rejects the field is asked again without it; one that thinks anyway
    /// is asked again with the reply started by an empty think block. Both
    /// are remembered for the endpoint and model.
    pub async fn chat(
        &self,
        endpoint: &Endpoint,
        model: &str,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<Completion, AiError> {
        let key = (endpoint.base_url.clone(), model.to_owned());
        let quirks = || {
            self.quirks
                .lock()
                .map(|q| q.get(&key).copied())
                .ok()
                .flatten()
        };
        let remember = |f: &dyn Fn(&mut Quirks)| {
            if let Ok(mut q) = self.quirks.lock() {
                f(q.entry(key.clone()).or_default());
            }
        };
        if endpoint.thinking == Thinking::On {
            let budget = max_tokens.saturating_add(THINKING_TOKENS);
            return self
                .request(endpoint, model, system, user, budget, false, false)
                .await
                .map(|(c, _)| c);
        }
        let hosted = is_hosted(&endpoint.base_url);
        let q = quirks().unwrap_or_default();
        let mut kwargs = !q.no_kwargs && (endpoint.thinking == Thinking::Off || !hosted);
        let mut prefill = q.prefill && !hosted;
        let mut started = Instant::now();
        let mut result = self
            .request(endpoint, model, system, user, max_tokens, kwargs, prefill)
            .await;
        if kwargs
            && let Err(AiError::Status { status: 400, body }) = &result
            && (body.contains("chat_template_kwargs") || body.contains("enable_thinking"))
        {
            remember(&|q| q.no_kwargs = true);
            kwargs = false;
            started = Instant::now();
            result = self
                .request(endpoint, model, system, user, max_tokens, kwargs, prefill)
                .await;
        }
        let thought = match &result {
            Err(AiError::OnlyThinking) => true,
            Ok((_, thought)) => *thought,
            Err(_) => false,
        };
        if thought && !prefill && !hosted {
            // Asked not to think and thought anyway: from now on, start the
            // reply past the thinking. A reply that got there costs nothing
            // more now; one that didn't is asked again.
            remember(&|q| q.prefill = true);
            prefill = true;
            if result.is_err() {
                started = Instant::now();
                result = self
                    .request(endpoint, model, system, user, max_tokens, kwargs, prefill)
                    .await;
            }
        }
        result.map(|(mut c, _)| {
            c.elapsed = started.elapsed();
            c
        })
    }

    /// One HTTP call. Also says whether the model thought.
    #[allow(clippy::too_many_arguments)]
    async fn request(
        &self,
        endpoint: &Endpoint,
        model: &str,
        system: &str,
        user: &str,
        max_tokens: u32,
        no_think_kwargs: bool,
        prefill: bool,
    ) -> Result<(Completion, bool), AiError> {
        let url = format!(
            "{}/chat/completions",
            endpoint.base_url.trim_end_matches('/')
        );
        let mut messages = vec![
            json!({"role": "system", "content": system}),
            json!({"role": "user", "content": user}),
        ];
        if prefill {
            messages.push(json!({"role": "assistant", "content": EMPTY_THINK}));
        }
        let mut body = json!({
            "model": model,
            "messages": messages,
            "max_tokens": max_tokens,
            "temperature": 0.2,
            "stream": false,
        });
        if no_think_kwargs {
            body["chat_template_kwargs"] = json!({"enable_thinking": false});
        }
        let http = if endpoint.trusted {
            &self.trusted
        } else {
            &self.guarded
        };
        let mut req = http.post(&url).json(&body);
        if let Some(key) = endpoint.api_key.as_deref().filter(|k| !k.is_empty()) {
            req = req.bearer_auth(key);
        }
        let started = Instant::now();
        let res = req.send().await.map_err(|e| {
            if sluice_net::is_refused(&e) {
                AiError::PrivateNetwork
            } else {
                AiError::Network(without_url(&e))
            }
        })?;
        let status = res.status();
        let text = res
            .text()
            .await
            .map_err(|e| AiError::Network(without_url(&e)))?;
        if !status.is_success() {
            let mut body = text.trim().to_owned();
            body.truncate(300);
            return Err(AiError::Status {
                status: status.as_u16(),
                body,
            });
        }
        let parsed: Response = serde_json::from_str(&text).map_err(|e| {
            let mut snippet = text.clone();
            snippet.truncate(200);
            AiError::BadResponse(format!("{e}: {snippet}"))
        })?;
        let choice = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| AiError::BadResponse("no choices".into()))?;
        let truncated = choice.finish_reason.as_deref() == Some("length");
        let raw = choice.message.content.unwrap_or_default();
        let reasoned = choice
            .message
            .reasoning_content
            .or(choice.message.reasoning)
            .is_some_and(|r| !r.trim().is_empty());
        let content = strip_thinking(&raw);
        let thought = reasoned || has_thinking(&raw);
        if content.is_empty() {
            if thought {
                return Err(AiError::OnlyThinking);
            }
            return Err(AiError::BadResponse("empty reply".into()));
        }
        let usage = parsed.usage.unwrap_or_default();
        Ok((
            Completion {
                text: content,
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                elapsed: started.elapsed(),
                truncated,
            },
            thought,
        ))
    }
}

impl Default for LlmClient {
    fn default() -> Self {
        Self::new(&sluice_net::FetchPolicy::strict())
    }
}

/// reqwest errors include the URL, which may carry credentials in a query.
fn without_url(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "timed out".into();
    }
    if e.is_connect() {
        return "connection failed".into();
    }
    e.without_url_ref().to_string()
}

trait WithoutUrlRef {
    fn without_url_ref(&self) -> String;
}

impl WithoutUrlRef for reqwest::Error {
    fn without_url_ref(&self) -> String {
        let text = self.to_string();
        match self.url() {
            Some(url) => text.replace(url.as_str(), "the endpoint"),
            None => text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_blocks_are_removed() {
        assert_eq!(
            strip_thinking("<think>hmm\nok</think>\n{\"a\":1}"),
            "{\"a\":1}"
        );
        assert_eq!(strip_thinking("<think>still going"), "");
        assert_eq!(strip_thinking("plain"), "plain");
        assert!(has_thinking("<think>hmm</think>ok"));
        assert!(has_thinking("<think>still going"));
        assert!(!has_thinking("<think>\n\n</think>\n\nok"));
        assert!(!has_thinking("ok"));
    }

    #[test]
    fn hosted_apis() {
        assert!(is_hosted("https://api.openai.com/v1"));
        assert!(is_hosted("https://me.openai.azure.com/openai/v1"));
        assert!(is_hosted(
            "https://generativelanguage.googleapis.com/v1beta/openai"
        ));
        assert!(!is_hosted("http://127.0.0.1:8012/v1"));
        assert!(!is_hosted("https://openrouter.ai/api/v1"));
        assert!(!is_hosted("http://api.openai.com.example:9/v1"));
        assert_eq!(Thinking::parse("on"), Thinking::On);
        assert_eq!(Thinking::parse("nonsense"), Thinking::Auto);
    }

    /// How the fake server treats thinking.
    #[derive(Clone, Copy, PartialEq)]
    enum Server {
        /// Honours `enable_thinking` (llama.cpp with a Qwen3 template).
        Honours,
        /// Answers 400 to unknown fields (a strict hosted API).
        Strict,
        /// Drops the field and thinks unless the reply is pre-filled (a
        /// llama-swap model ID that forces thinking on).
        Ignores,
    }

    async fn fake(server: Server) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
        use axum::{Json, Router, routing::post};
        let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        let log = seen.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<serde_json::Value>| {
                let log = log.clone();
                async move {
                    log.lock().unwrap().push(body.clone());
                    let kwargs = body.get("chat_template_kwargs").is_some();
                    let prefilled =
                        body["messages"].as_array().unwrap().last().unwrap()["role"] == "assistant";
                    if server == Server::Strict && kwargs {
                        return (
                            axum::http::StatusCode::BAD_REQUEST,
                            Json(json!({"error": {"message":
                                "Unrecognized request argument supplied: chat_template_kwargs"}})),
                        );
                    }
                    let thinks = match server {
                        Server::Honours => !kwargs && !prefilled,
                        Server::Strict => false,
                        Server::Ignores => !prefilled,
                    };
                    let message = if thinks {
                        json!({"content": "", "reasoning_content": "Let me think..."})
                    } else if prefilled {
                        json!({"content": "<think>\n\n</think>\n\nOK"})
                    } else {
                        json!({"content": "OK"})
                    };
                    let finish = if thinks { "length" } else { "stop" };
                    (
                        axum::http::StatusCode::OK,
                        Json(json!({"choices": [{"message": message, "finish_reason": finish}]})),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}/v1"), seen)
    }

    fn endpoint(base_url: &str, thinking: Thinking) -> Endpoint {
        Endpoint {
            base_url: base_url.into(),
            api_key: None,
            thinking,
            // The test servers are local, as an admin's might be.
            trusted: true,
        }
    }

    /// For each request: (sent the kwarg, pre-filled the reply).
    fn shape(seen: &Mutex<Vec<serde_json::Value>>) -> Vec<(bool, bool)> {
        let seen = std::mem::take(&mut *seen.lock().unwrap());
        seen.iter()
            .map(|b| {
                (
                    b.get("chat_template_kwargs").is_some(),
                    b["messages"].as_array().unwrap().len() == 3,
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn untrusted_private_endpoint_is_refused() {
        let client = LlmClient::new(&sluice_net::FetchPolicy::strict());
        let (url, seen) = fake(Server::Honours).await;
        // A regular user's endpoint on a private address: refused unsent.
        let mut e = endpoint(&url, Thinking::Auto);
        e.trusted = false;
        let err = client.chat(&e, "m", "sys", "user", 50).await.unwrap_err();
        assert!(matches!(err, AiError::PrivateNetwork), "{err}");
        assert!(!err.is_transient());
        assert!(seen.lock().unwrap().is_empty());
        // The server default or an admin's endpoint: allowed.
        e.trusted = true;
        assert_eq!(
            client.chat(&e, "m", "sys", "user", 50).await.unwrap().text,
            "OK"
        );
    }

    #[tokio::test]
    async fn thinking_is_turned_off() {
        let client = LlmClient::default();
        let chat = |e: Endpoint| {
            let client = client.clone();
            async move { client.chat(&e, "m", "sys", "user", 50).await }
        };

        // A server that honours the field: one call.
        let (url, seen) = fake(Server::Honours).await;
        assert_eq!(
            chat(endpoint(&url, Thinking::Auto)).await.unwrap().text,
            "OK"
        );
        assert_eq!(shape(&seen), [(true, false)]);
        // Thinking on: nothing sent, more room, and the model thinks.
        let err = chat(endpoint(&url, Thinking::On)).await.unwrap_err();
        assert!(matches!(err, AiError::OnlyThinking));
        assert_eq!(shape(&seen), [(false, false)]);

        // A strict server: retried without the field, then never sent again.
        let (url, seen) = fake(Server::Strict).await;
        assert_eq!(
            chat(endpoint(&url, Thinking::Off)).await.unwrap().text,
            "OK"
        );
        assert_eq!(shape(&seen), [(true, false), (false, false)]);
        chat(endpoint(&url, Thinking::Off)).await.unwrap();
        assert_eq!(shape(&seen), [(false, false)]);

        // A server that ignores the field: retried with the reply started
        // past the thinking, which is remembered; the echoed empty block
        // isn't taken for thinking.
        let (url, seen) = fake(Server::Ignores).await;
        assert_eq!(
            chat(endpoint(&url, Thinking::Auto)).await.unwrap().text,
            "OK"
        );
        assert_eq!(shape(&seen), [(true, false), (true, true)]);
        assert_eq!(
            chat(endpoint(&url, Thinking::Auto)).await.unwrap().text,
            "OK"
        );
        assert_eq!(shape(&seen), [(true, true)]);
    }
}
