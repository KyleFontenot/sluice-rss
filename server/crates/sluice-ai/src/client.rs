//! A minimal client for OpenAI-compatible chat completions endpoints
//! (hosted providers, llama.cpp, llama-swap, Ollama, LM Studio, vLLM...).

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
    #[error("the AI endpoint answered HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("the AI endpoint sent something that isn't a chat completion: {0}")]
    BadResponse(String),
    #[error(
        "the model spent its whole answer thinking and gave no reply; use a model or alias with thinking turned off"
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
}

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
    http: reqwest::Client,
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

impl LlmClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent(sluice_core::USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            // Local models can take a while, especially when loading.
            .timeout(Duration::from_secs(300))
            .build()
            .unwrap_or_default();
        Self { http }
    }

    /// One chat completion: a system prompt and a user message.
    pub async fn chat(
        &self,
        endpoint: &Endpoint,
        model: &str,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<Completion, AiError> {
        let url = format!(
            "{}/chat/completions",
            endpoint.base_url.trim_end_matches('/')
        );
        let body = json!({
            "model": model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "max_tokens": max_tokens,
            "temperature": 0.2,
            "stream": false,
        });
        let mut req = self.http.post(&url).json(&body);
        if let Some(key) = endpoint.api_key.as_deref().filter(|k| !k.is_empty()) {
            req = req.bearer_auth(key);
        }
        let started = Instant::now();
        let res = req
            .send()
            .await
            .map_err(|e| AiError::Network(without_url(&e)))?;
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
        let content = strip_thinking(choice.message.content.as_deref().unwrap_or(""));
        if content.is_empty() {
            let thought = choice
                .message
                .reasoning_content
                .or(choice.message.reasoning)
                .is_some_and(|r| !r.trim().is_empty());
            let raw = choice.message.content.unwrap_or_default();
            if thought || raw.contains("<think>") {
                return Err(AiError::OnlyThinking);
            }
            return Err(AiError::BadResponse("empty reply".into()));
        }
        let usage = parsed.usage.unwrap_or_default();
        Ok(Completion {
            text: content,
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            elapsed: started.elapsed(),
            truncated,
        })
    }
}

impl Default for LlmClient {
    fn default() -> Self {
        Self::new()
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
    }
}
