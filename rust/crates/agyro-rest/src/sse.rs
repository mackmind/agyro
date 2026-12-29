//! SSE stream parsing, mislabeled-SSE sniffing, and rate-limit header extraction.
//!
//! 1:1 parity with the SSE helpers in `router/rest-client.mjs`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Normalized token usage extracted from OpenAI-compatible JSON or SSE payloads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub cached_tokens: u64,
}

impl NormalizedUsage {
    /// Normalize an OpenAI/Anthropic-style usage JSON object.
    pub fn from_value(usage: &Value) -> Option<Self> {
        let obj = usage.as_object()?;
        let as_u64 = |v: Option<&Value>| -> u64 {
            v.and_then(|val| {
                val.as_u64()
                    .or_else(|| {
                        val.as_f64()
                            .filter(|f| f.is_finite() && *f >= 0.0)
                            .map(|f| f as u64)
                    })
                    .or_else(|| val.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(0)
        };
        let prompt_tokens = as_u64(obj.get("prompt_tokens").or_else(|| obj.get("input_tokens")));
        let completion_tokens = as_u64(
            obj.get("completion_tokens")
                .or_else(|| obj.get("output_tokens")),
        );
        let reasoning_tokens = as_u64(
            obj.get("completion_tokens_details")
                .and_then(|d| d.get("reasoning_tokens"))
                .or_else(|| obj.get("reasoning_tokens")),
        );
        let cached_tokens = as_u64(
            obj.get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .or_else(|| obj.get("cached_tokens")),
        );
        Some(Self {
            prompt_tokens,
            completion_tokens,
            reasoning_tokens,
            cached_tokens,
        })
    }
}

/// Incremental state machine for OpenAI-compatible `data: {...}` SSE lines.
#[derive(Debug, Clone, Default)]
pub struct SseState {
    pub saw_event: bool,
    pub text: String,
    pub usage: Option<Value>,
}

impl SseState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Consume a single SSE line (with optional trailing `\r` already stripped).
    pub fn consume_line(&mut self, line: &str) {
        let Some(rest) = line.strip_prefix("data:") else {
            return;
        };
        let payload = rest.trim();
        if payload.is_empty() || payload == "[DONE]" {
            return;
        }
        let Ok(ev) = serde_json::from_str::<Value>(payload) else {
            return;
        };
        self.saw_event = true;
        let choice0 = ev
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first());
        let delta = choice0
            .and_then(|c| c.get("delta"))
            .and_then(|d| d.get("content"))
            .and_then(Value::as_str)
            .or_else(|| {
                choice0
                    .and_then(|c| c.get("message"))
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_str)
            });
        if let Some(piece) = delta {
            self.text.push_str(piece);
        }
        if let Some(usage) = ev.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(usage.clone());
        }
    }
}

/// Parsed result of a complete SSE body string.
#[derive(Debug, Clone, Default)]
pub struct ParsedSse {
    pub text: Option<String>,
    pub usage: Option<Value>,
}

/// Parse an entire SSE response body into assistant text and optional raw usage object.
pub fn read_sse_stream(raw: &str) -> ParsedSse {
    let mut state = SseState::new();
    for line in raw.split('\n') {
        state.consume_line(line.strip_suffix('\r').unwrap_or(line));
    }
    ParsedSse {
        text: if state.saw_event {
            Some(state.text)
        } else {
            None
        },
        usage: state.usage,
    }
}

/// Extract assistant text from an SSE response body if at least one JSON event was present.
pub fn read_sse_text(raw: &str) -> Option<String> {
    read_sse_stream(raw).text
}

/// Detect mislabeled SSE responses (e.g. HTTP 200 `application/json` containing `data: {...}`).
pub fn looks_like_sse_body(raw: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*data:\s*\{").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(raw))
}

/// Canonical rate-limit header names tracked for proactive cooldowns and reset delay parsing.
pub const RATE_LIMIT_HEADER_NAMES: &[&str] = &[
    "retry-after",
    "x-ratelimit-limit-requests",
    "x-ratelimit-remaining-requests",
    "x-ratelimit-reset-requests",
    "x-ratelimit-limit-tokens",
    "x-ratelimit-remaining-tokens",
    "x-ratelimit-reset-tokens",
    "x-ratelimit-reset",
    "ratelimit-remaining",
    "ratelimit-reset",
    "ratelimit-limit",
];

/// Extract non-empty rate-limit headers from an HTTP response into a lowercased map.
pub fn extract_rate_limit_headers(headers: &HeaderMap) -> Option<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for &name in RATE_LIMIT_HEADER_NAMES {
        if let Some(val) = headers.get(name) {
            if let Ok(s) = val.to_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    out.insert(name.to_string(), trimmed.to_string());
                }
            }
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Stateful UTF-8 byte decoder that retains incomplete trailing multi-byte sequences across chunks.
#[derive(Debug, Default)]
pub struct Utf8StreamDecoder {
    pending: Vec<u8>,
}

impl Utf8StreamDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decode `chunk`, buffering any incomplete trailing UTF-8 sequence until the next push.
    pub fn push(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.pending.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(prefix) = std::str::from_utf8(&self.pending[..valid_up_to]) {
                            out.push_str(prefix);
                        }
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            out.push(char::REPLACEMENT_CHARACTER);
                            self.pending.drain(..valid_up_to + invalid_len);
                        }
                        None => {
                            if valid_up_to > 0 {
                                self.pending.drain(..valid_up_to);
                            }
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    /// Flush any leftover bytes at end-of-stream using lossy UTF-8 replacement.
    pub fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let s = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn parses_sse_deltas_usage_and_done() {
        let raw = concat!(
            ": keep-alive\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\r\n",
            "data: not-json\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"world!\"}}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":5,\"completion_tokens_details\":{\"reasoning_tokens\":2},\"prompt_tokens_details\":{\"cached_tokens\":4}}}\n",
            "data: [DONE]\n"
        );
        let parsed = read_sse_stream(raw);
        assert_eq!(parsed.text.as_deref(), Some("Hello world!"));
        let usage = parsed.usage.as_ref().and_then(NormalizedUsage::from_value);
        assert_eq!(
            usage,
            Some(NormalizedUsage {
                prompt_tokens: 12,
                completion_tokens: 5,
                reasoning_tokens: 2,
                cached_tokens: 4,
            })
        );
        assert!(looks_like_sse_body(raw));
        assert!(!looks_like_sse_body("{\"choices\":[]}"));
    }

    #[test]
    fn utf8_stream_decoder_preserves_split_multibyte_chars() {
        let sample = "Cześć 🚀 świat";
        let bytes = sample.as_bytes();
        let mut dec = Utf8StreamDecoder::new();
        let mut reconstructed = String::new();
        for chunk in bytes.chunks(2) {
            reconstructed.push_str(&dec.push(chunk));
        }
        reconstructed.push_str(&dec.finish());
        assert_eq!(reconstructed, sample);
    }

    #[test]
    fn extracts_only_non_empty_rate_limit_headers() {
        let mut hm = HeaderMap::new();
        hm.insert("retry-after", HeaderValue::from_static("12"));
        hm.insert(
            "x-ratelimit-remaining-requests",
            HeaderValue::from_static("0"),
        );
        hm.insert("x-ratelimit-reset", HeaderValue::from_static(""));
        hm.insert("content-type", HeaderValue::from_static("application/json"));

        let extracted = extract_rate_limit_headers(&hm).unwrap();
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted.get("retry-after").map(String::as_str), Some("12"));
        assert_eq!(
            extracted
                .get("x-ratelimit-remaining-requests")
                .map(String::as_str),
            Some("0")
        );
    }
}
