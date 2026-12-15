//! Pure request and response conversion. No network, credentials or billing side effects.
#![forbid(unsafe_code)]

use serde::Deserialize;
use serde_json::{json, Value};
use thiserror::Error;

/// Explicit upstream dialect from an approved mapping, never inferred from a model name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// Anthropic Messages with plain text blocks.
    Claude,
    /// Gemini generateContent with a pinned model version.
    Gemini,
    /// `DeepSeek` chat with explicit cache hit and miss counters.
    DeepSeek,
    /// GLM's compatible chat endpoint, only when cache details are supplied.
    GlmChat,
    /// Qwen's compatible chat endpoint, only when cache details are supplied.
    QwenChat,
    /// Opt-in compatible text endpoint.
    Compatible,
}

/// Failures never include request bodies, provider messages or headers.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum Fault {
    /// Malformed or unsupported customer input or model mapping.
    #[error("unsupported text request")]
    Request,
    /// Original upstream HTTP status.
    #[error("upstream status {0}")]
    Status(u16),
    /// Unable to establish a connection.
    #[error("connection failed")]
    Connect,
    /// Upstream deadline reached.
    #[error("upstream timeout")]
    Timeout,
    /// Unrecognized or ambiguous success response. Keep the hold for reconciliation.
    #[error("invalid upstream result")]
    Response,
    /// Meter fields are inconsistent or unrepresentable.
    #[error("invalid usage")]
    Usage,
}

impl Fault {
    /// Whether a different pre-approved channel may be considered before downstream headers.
    /// Customer cancellation, retry budget and idempotency remain the gateway's responsibility.
    #[must_use]
    pub const fn may_switch(&self, headers_sent: bool) -> bool {
        !headers_sent
            && matches!(
                self,
                Self::Connect | Self::Timeout | Self::Status(429 | 500..=599)
            )
    }
}

/// Bound request. The provider response must be decoded with this same handle.
pub struct Prepared {
    dialect: Dialect,
    customer: String,
    upstream: String,
    limit: u32,
    suffix: String,
    body: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    model: String,
    max_tokens: u32,
    #[serde(default)]
    stream: bool,
    messages: Vec<Message>,
}
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Message {
    role: String,
    content: String,
}

fn object_shape(v: &Value) -> bool {
    v.as_object().is_some_and(|map| {
        map.iter().all(|(name, field)| match field {
            Value::Array(rows) => {
                matches!(
                    name.as_str(),
                    "messages" | "choices" | "content" | "candidates" | "parts"
                ) && !rows.is_empty()
                    && rows.iter().all(object_shape)
            }
            Value::Object(_) => object_shape(field),
            Value::String(_) | Value::Number(_) | Value::Null | Value::Bool(_) => true,
        })
    })
}

fn parse<T: serde::de::DeserializeOwned>(raw: &[u8]) -> Option<T> {
    let typed = serde_json::from_slice(raw).ok()?;
    let shape: Value = serde_json::from_slice(raw).ok()?;
    object_shape(&shape).then_some(typed)
}

fn model(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl Prepared {
    /// Translate a single text conversation after exact model resolution.
    ///
    /// # Errors
    /// Rejects unsupported roles, controls, streaming, unknown fields, aliases and limits.
    pub fn new(
        dialect: Dialect,
        customer: &str,
        upstream: &str,
        cap: u32,
        raw: &[u8],
    ) -> Result<Self, Fault> {
        if raw.len() > 65536 || !model(customer) || !model(upstream) {
            return Err(Fault::Request);
        }
        let req: Request = parse(raw).ok_or(Fault::Request)?;
        let limit = req.max_tokens;
        if req.model != customer
            || req.stream
            || !(1..=cap).contains(&limit)
            || req.messages.len() > 128
            || req.messages.iter().any(|m| m.content.is_empty())
        {
            return Err(Fault::Request);
        }
        let system = req.messages.first().filter(|m| m.role == "system");
        let turns = &req.messages[usize::from(system.is_some())..];
        if turns.len().is_multiple_of(2)
            || turns
                .iter()
                .enumerate()
                .any(|(i, m)| m.role != if i % 2 == 0 { "user" } else { "assistant" })
        {
            return Err(Fault::Request);
        }
        let (suffix, body) = match dialect {
            Dialect::Claude => {
                let mut body =
                    json!({"model":upstream, "messages":turns, "max_tokens":limit,"stream":false});
                if let Some(s) = system {
                    body["system"] = json!(s.content);
                }
                ("messages".to_owned(), body)
            }
            Dialect::Gemini => {
                let contents: Vec<_> = turns
                    .iter()
                    .map(|m| {
                        let role = if m.role == "assistant" {
                            "model"
                        } else {
                            "user"
                        };
                        json!({"role":role,"parts":[{"text":m.content}]})
                    })
                    .collect();
                let mut body = json!({"contents":contents,"generationConfig":{"maxOutputTokens":limit,"candidateCount":1}});
                if let Some(s) = system {
                    body["systemInstruction"] = json!({"parts":[{"text":s.content}]});
                }
                (format!("models/{upstream}:generateContent"), body)
            }
            Dialect::DeepSeek | Dialect::GlmChat | Dialect::QwenChat | Dialect::Compatible => (
                "chat/completions".to_owned(),
                json!({"model":upstream,"messages":req.messages,"max_tokens":limit,"stream":false}),
            ),
        };
        Ok(Self {
            dialect,
            customer: req.model,
            upstream: upstream.into(),
            limit,
            suffix,
            body,
        })
    }
    /// Relative POST path below the separately approved versioned API root.
    #[must_use]
    pub fn suffix(&self) -> &str {
        &self.suffix
    }
    /// JSON body, including private user content. Never log it.
    #[must_use]
    pub const fn body(&self) -> &Value {
        &self.body
    }
    /// Original public model alias.
    #[must_use]
    pub fn customer(&self) -> &str {
        &self.customer
    }
    /// Pinned upstream identifier.
    #[must_use]
    pub fn upstream(&self) -> &str {
        &self.upstream
    }
    /// Exact output cap.
    #[must_use]
    pub const fn limit(&self) -> u32 {
        self.limit
    }
    /// Chosen protocol.
    #[must_use]
    pub const fn dialect(&self) -> Dialect {
        self.dialect
    }
}

mod response;
pub use response::{Completion, Usage};
