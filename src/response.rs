use crate::{Dialect, Fault, Prepared};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

/// Three disjoint token categories.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Usage {
    /// Ordinary input, excluding cache reads.
    pub input: u64,
    /// Cached input.
    pub cached: u64,
    /// Output text.
    pub output: u64,
}

/// A validated response and its matching meter.
pub struct Completion {
    usage: Usage,
    chat: Value,
}

impl Completion {
    /// Exact token counts.
    #[must_use]
    pub const fn usage(&self) -> Usage {
        self.usage
    }
    /// Normalized text choice and strict Router usage envelope. Contains private content.
    #[must_use]
    pub const fn chat(&self) -> &Value {
        &self.chat
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claude {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    role: String,
    model: String,
    content: [Block; 1],
    stop_reason: String,
    stop_sequence: (),
    usage: ClaudeMeter,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
    text: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaudeMeter {
    input_tokens: u64,
    cache_read_input_tokens: u64,
    #[serde(rename = "cache_creation_input_tokens")]
    created_cache: u64,
    output_tokens: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Gemini {
    model_version: String,
    response_id: String,
    candidates: [Candidate; 1],
    usage_metadata: GoogleMeter,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Candidate {
    content: Content,
    finish_reason: String,
    index: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Content {
    role: String,
    parts: [Part; 1],
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    text: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct GoogleMeter {
    prompt_token_count: u64,
    cached_content_token_count: u64,
    candidates_token_count: u64,
    total_token_count: u64,
    #[serde(default)]
    #[serde(rename = "thoughtsTokenCount")]
    thoughts: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Chat<M> {
    id: String,
    object: String,
    model: String,
    created: u64,
    choices: [Choice; 1],
    usage: M,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    index: u32,
    message: crate::Message,
    finish_reason: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Detail {
    cached_tokens: u64,
    #[serde(default)]
    audio_tokens: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
#[derive(Default)]
struct OutputDetail {
    audio_tokens: u64,
    #[serde(rename = "reasoning_tokens")]
    reasoning: u64,
    accepted_prediction_tokens: u64,
    rejected_prediction_tokens: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatMeter {
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    prompt_tokens_details: Detail,
    #[serde(default)]
    completion_tokens_details: OutputDetail,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeepMeter {
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    #[serde(rename = "prompt_cache_hit_tokens")]
    hits: u64,
    prompt_cache_miss_tokens: u64,
}

struct Reply {
    id: String,
    model: String,
    text: String,
    finish: &'static str,
    usage: Usage,
    created: Option<u64>,
}
fn read<T: DeserializeOwned>(raw: &[u8]) -> Result<T, Fault> {
    crate::parse(raw).ok_or(Fault::Response)
}
fn split(input: u64, cached: u64, output: u64, total: u64) -> Result<Usage, Fault> {
    if input.checked_add(output) != Some(total) {
        return Err(Fault::Usage);
    }
    Ok(Usage {
        input: input.checked_sub(cached).ok_or(Fault::Usage)?,
        cached,
        output,
    })
}
fn chat<M>(v: Chat<M>, usage: Usage) -> Result<Reply, Fault> {
    let [choice] = v.choices;
    if v.object != "chat.completion" || choice.index != 0 || choice.message.role != "assistant" {
        return Err(Fault::Response);
    }
    let finish = match choice.finish_reason.as_str() {
        "stop" => "stop",
        "length" => "length",
        _ => return Err(Fault::Response),
    };
    Ok(Reply {
        id: v.id,
        model: v.model,
        text: choice.message.content,
        finish,
        usage,
        created: Some(v.created),
    })
}
fn convert(dialect: Dialect, raw: &[u8]) -> Result<Reply, Fault> {
    match dialect {
        Dialect::Claude => {
            let v: Claude = read(raw)?;
            let [block] = v.content;
            let () = v.stop_sequence;
            if v.kind != "message" || v.role != "assistant" || block.kind != "text" {
                return Err(Fault::Response);
            }
            if v.usage.created_cache != 0 {
                return Err(Fault::Usage);
            }
            let finish = match v.stop_reason.as_str() {
                "end_turn" => "stop",
                "max_tokens" => "length",
                _ => return Err(Fault::Response),
            };
            Ok(Reply {
                id: v.id,
                model: v.model,
                text: block.text,
                finish,
                created: None,
                usage: Usage {
                    input: v.usage.input_tokens,
                    cached: v.usage.cache_read_input_tokens,
                    output: v.usage.output_tokens,
                },
            })
        }
        Dialect::Gemini => {
            let v: Gemini = read(raw)?;
            let [candidate] = v.candidates;
            let [part] = candidate.content.parts;
            if candidate.index != 0 || candidate.content.role != "model" {
                return Err(Fault::Response);
            }
            let finish = match candidate.finish_reason.as_str() {
                "STOP" => "stop",
                "MAX_TOKENS" => "length",
                _ => return Err(Fault::Response),
            };
            let m = v.usage_metadata;
            if m.thoughts != 0 {
                return Err(Fault::Usage);
            }
            Ok(Reply {
                id: v.response_id,
                model: v.model_version,
                text: part.text,
                finish,
                created: None,
                usage: split(
                    m.prompt_token_count,
                    m.cached_content_token_count,
                    m.candidates_token_count,
                    m.total_token_count,
                )?,
            })
        }
        Dialect::DeepSeek => {
            let v: Chat<DeepMeter> = read(raw)?;
            let m = &v.usage;
            let usage = split(m.prompt_tokens, m.hits, m.completion_tokens, m.total_tokens)?;
            if usage.input != m.prompt_cache_miss_tokens {
                return Err(Fault::Usage);
            }
            chat(v, usage)
        }
        Dialect::GlmChat | Dialect::QwenChat | Dialect::Compatible => {
            let v: Chat<ChatMeter> = read(raw)?;
            let m = &v.usage;
            let d = &m.completion_tokens_details;
            if [
                m.prompt_tokens_details.audio_tokens,
                d.audio_tokens,
                d.reasoning,
                d.accepted_prediction_tokens,
                d.rejected_prediction_tokens,
            ]
            .iter()
            .any(|n| *n != 0)
            {
                return Err(Fault::Usage);
            }
            let usage = split(
                m.prompt_tokens,
                m.prompt_tokens_details.cached_tokens,
                m.completion_tokens,
                m.total_tokens,
            )?;
            chat(v, usage)
        }
    }
}

impl Prepared {
    /// Consume this request and normalize exactly one complete, nonstreaming upstream reply.
    ///
    /// # Errors
    /// Preserve non-200 status. Reject ambiguous responses, model mismatch or unsafe metering.
    /// Never infer zero usage or automatically switch channels after a malformed success.
    pub fn finish(self, status: u16, raw: &[u8]) -> Result<Completion, Fault> {
        if status != 200 {
            return Err(Fault::Status(status));
        }
        if raw.len() > 16 * 1024 * 1024 {
            return Err(Fault::Response);
        }
        let v = convert(self.dialect, raw)?;
        if v.model != self.upstream
            || v.id.is_empty()
            || v.id.len() > 256
            || v.id.chars().any(char::is_control)
            || v.text.is_empty()
        {
            return Err(Fault::Response);
        }
        let usage = v.usage;
        let prompt = usage.input.checked_add(usage.cached).ok_or(Fault::Usage)?;
        let total = prompt.checked_add(usage.output).ok_or(Fault::Usage)?;
        if [usage.input, usage.cached, usage.output]
            .into_iter()
            .any(|n| i64::try_from(n).is_err())
            || prompt == 0
            || !(1..=u64::from(self.limit)).contains(&usage.output)
        {
            return Err(Fault::Usage);
        }
        let mut chat = json!({
            "id":v.id,"object":"chat.completion","model":self.customer,
            "choices":[{"index":0,"message":{"role":"assistant","content":v.text},"finish_reason":v.finish}],
            "usage":{"prompt_tokens":prompt,"completion_tokens":usage.output,"total_tokens":total,
             "prompt_tokens_details":{"cached_tokens":usage.cached,"audio_tokens":0},
             "completion_tokens_details":{"reasoning_tokens":0,"audio_tokens":0,"accepted_prediction_tokens":0,"rejected_prediction_tokens":0}}
        });
        if let Some(created) = v.created {
            chat["created"] = json!(created);
        }
        Ok(Completion { usage, chat })
    }
}

#[cfg(test)]
mod meter_tests {
    use super::*;

    #[test]
    fn every_cache_split_preserves_the_total_or_rejects_the_input() {
        for prompt in 0..=32 {
            for cache in 0..=33 {
                for output in [0, 1, 32, u64::MAX] {
                    let exact = u128::from(prompt) + u128::from(output);
                    let total = u64::try_from(exact).unwrap_or_default();
                    if exact > u128::from(u64::MAX) || cache > prompt {
                        assert_eq!(split(prompt, cache, output, total), Err(Fault::Usage));
                    } else {
                        let usage = split(prompt, cache, output, total).unwrap();
                        assert_eq!(
                            (usage.input, usage.cached, usage.output),
                            (prompt - cache, cache, output)
                        );
                        assert_eq!(split(prompt, cache, output, total ^ 1), Err(Fault::Usage));
                    }
                }
            }
        }
        assert_eq!(split(u64::MAX, u64::MAX, 0, u64::MAX).unwrap().input, 0);
    }

    fn compatible(meter: &Value) -> Value {
        json!({"id":"a","object":"chat.completion","model":"test","created":20,
            "choices":[{"index":0,"message":{"role":"assistant","content":"汉字"},"finish_reason":"length"}],
            "usage":meter})
    }

    fn decode(kind: Dialect, body: &Value) -> Result<Reply, Fault> {
        convert(kind, &serde_json::to_vec(body).unwrap())
    }

    #[test]
    fn deepseek_requires_hit_miss_and_total_to_agree() {
        let mut body = compatible(
            &json!({"prompt_tokens":10,"completion_tokens":3,"total_tokens":13,
            "prompt_cache_hit_tokens":6,"prompt_cache_miss_tokens":4}),
        );
        let answer = decode(Dialect::DeepSeek, &body).unwrap();
        assert_eq!(
            answer.usage,
            Usage {
                input: 4,
                cached: 6,
                output: 3
            }
        );
        assert_eq!(answer.text, "汉字");
        assert!(matches!(
            decode(Dialect::Compatible, &body),
            Err(Fault::Response)
        ));
        body["usage"]["prompt_cache_miss_tokens"] = json!(5);
        assert!(matches!(
            decode(Dialect::DeepSeek, &body),
            Err(Fault::Usage)
        ));
    }

    #[test]
    fn compatible_glm_and_qwen_exclude_unpriced_categories() {
        let body = compatible(
            &json!({"prompt_tokens":10,"completion_tokens":3,"total_tokens":13,
            "prompt_tokens_details":{"cached_tokens":10}}),
        );
        for kind in [Dialect::GlmChat, Dialect::QwenChat, Dialect::Compatible] {
            let reply = decode(kind, &body).unwrap();
            assert_eq!(
                (reply.usage.input, reply.usage.cached, reply.finish),
                (0, 10, "length")
            );
            for field in [
                "reasoning_tokens",
                "audio_tokens",
                "accepted_prediction_tokens",
                "rejected_prediction_tokens",
            ] {
                let mut other = body.clone();
                other["usage"]["completion_tokens_details"] = json!({(field):1});
                assert!(matches!(decode(kind, &other), Err(Fault::Usage)));
            }
            let mut other = body.clone();
            other["choices"][0]["index"] = json!(1);
            assert!(matches!(decode(kind, &other), Err(Fault::Response)));
        }
    }

    #[test]
    fn claude_input_excludes_cached_reads_and_rejects_creation() {
        let mut body = json!({"id":"r","type":"message","role":"assistant","model":"m",
            "content":[{"type":"text","text":"ok"}],"stop_reason":"max_tokens","stop_sequence":null,
            "usage":{"input_tokens":1,"cache_read_input_tokens":5,"cache_creation_input_tokens":0,"output_tokens":2}});
        let reply = decode(Dialect::Claude, &body).unwrap();
        assert_eq!(
            reply.usage,
            Usage {
                input: 1,
                cached: 5,
                output: 2
            }
        );
        assert_eq!(reply.finish, "length");
        body["usage"]["cache_creation_input_tokens"] = json!(1);
        assert!(matches!(decode(Dialect::Claude, &body), Err(Fault::Usage)));
    }

    #[test]
    fn gemini_cache_is_part_of_prompt_and_thoughts_are_not_billable_text() {
        let mut body = json!({"modelVersion":"v","responseId":"r",
            "candidates":[{"index":0,"content":{"role":"model","parts":[{"text":"ok"}]},"finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":12,"cachedContentTokenCount":9,
                "candidatesTokenCount":4,"totalTokenCount":16}});
        let reply = decode(Dialect::Gemini, &body).unwrap();
        assert_eq!(
            reply.usage,
            Usage {
                input: 3,
                cached: 9,
                output: 4
            }
        );
        assert_eq!(reply.finish, "stop");
        body["usageMetadata"]["thoughtsTokenCount"] = json!(1);
        assert!(matches!(decode(Dialect::Gemini, &body), Err(Fault::Usage)));
    }

    #[test]
    fn retryable_faults_stop_at_the_downstream_header_boundary() {
        for code in 100..=600 {
            assert_eq!(
                Fault::Status(code).may_switch(false),
                code == 429 || code / 100 == 5
            );
            assert!(!Fault::Status(code).may_switch(true));
        }
        for fault in [Fault::Timeout, Fault::Connect] {
            assert!(fault.may_switch(false));
            assert!(!fault.may_switch(true));
        }
        for fault in [Fault::Usage, Fault::Response, Fault::Request] {
            assert!(!fault.may_switch(false));
            assert!(!fault.may_switch(true));
        }
    }
}
