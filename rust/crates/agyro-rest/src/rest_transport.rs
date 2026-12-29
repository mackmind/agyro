//! Low-level HTTP transport, transient retries, SSE body watchdog, and error classification.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::StatusCode;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use url::Url;

use agyro_core::config::{classify_limit, model_unavailable_patterns, RouteConfig};

use crate::rest_client::{
    RestCallResult, RestProgressCallback, RestProgressEvent, CHECKPOINT_EVERY_CHARS,
    DEFAULT_STALL_MS,
};
use crate::sse::{looks_like_sse_body, read_sse_stream, SseState, Utf8StreamDecoder};

pub(crate) fn is_false(v: &bool) -> bool {
    !*v
}

fn limit_body_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(429|402|rate[\s_-]*limit(?:ed|ing)?|quota|credit|too many requests|overloaded|context[\s_-]*(?:length|window)|maximum context|prompt is too long|token limit)\b",
        )
        .ok()
    })
    .as_ref()
}

pub(crate) fn fatal_400_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(model[\s_-]*not[\s_-]*found|invalid[\s_-]*api[\s_-]*key|authentication|unauthorized|context[\s_-]*(?:length|window)|maximum context)\b",
        )
        .ok()
    })
    .as_ref()
}

pub(crate) fn mentions_stream_opts_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)stream_options|include_usage").ok())
        .as_ref()
}

pub(crate) fn mentions_stream_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bstream\b").ok())
        .as_ref()
}

fn is_loopback_url(url_str: &str) -> bool {
    let Ok(parsed) = Url::parse(url_str) else {
        return false;
    };
    matches!(
        parsed.host_str().map(str::to_ascii_lowercase).as_deref(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

/// Build a `reqwest::Client` configured for the target URL.
/// Loopback hosts (`127.0.0.1`, `localhost`, `[::1]`) disable proxies and force HTTP/1.1
/// for deterministic Windows loopback compatibility.
pub fn build_http_client(base_url: &str) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder();
    if is_loopback_url(base_url) {
        builder = builder.no_proxy().http1_only();
    }
    builder.build()
}

pub(crate) fn map_reasoning_effort(effort: &str, route: &RouteConfig) -> Option<String> {
    let trimmed = effort.trim();
    if trimmed.is_empty() || trimmed == "off" {
        return None;
    }
    if let Some(arr) = route
        .extra
        .get("supportedEfforts")
        .and_then(Value::as_array)
    {
        if arr.iter().any(|v| v.as_str() == Some(trimmed)) {
            return Some(trimmed.to_string());
        }
    }
    if matches!(trimmed, "max" | "ultra" | "xhigh" | "high") {
        return Some("high".to_string());
    }
    Some(trimmed.to_string())
}

pub(crate) fn route_extra_bool(route: &RouteConfig, key: &str) -> bool {
    route
        .extra
        .get(key)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub(crate) fn route_extra_u64(route: &RouteConfig, key: &str) -> Option<u64> {
    route
        .extra
        .get(key)
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
}

pub(crate) fn route_extra_headers(route: &RouteConfig) -> HeaderMap {
    let mut map = HeaderMap::new();
    let Some(obj) = route.extra.get("extraHeaders").and_then(Value::as_object) else {
        return map;
    };
    for (k, v) in obj {
        let Some(val_str) = v.as_str() else {
            continue;
        };
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(val_str),
        ) {
            map.insert(name, val);
        }
    }
    map
}

fn snippet_compact(text: &str, max_chars: usize) -> String {
    let sliced: String = text.chars().take(max_chars).collect();
    sliced.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn tail_chars(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    text.chars().skip(total - max_chars).collect()
}

pub(crate) fn is_cancelled(token: Option<&CancellationToken>) -> bool {
    token.is_some_and(CancellationToken::is_cancelled)
}

async fn sleep_cancellable(duration: Duration, cancel: Option<&CancellationToken>) -> bool {
    match cancel {
        Some(tok) => tokio::select! {
            _ = tok.cancelled() => false,
            _ = tokio::time::sleep(duration) => true,
        },
        None => {
            tokio::time::sleep(duration).await;
            true
        }
    }
}

fn is_transient_network_error(err: &reqwest::Error) -> bool {
    !err.is_timeout() && (err.is_connect() || err.is_request())
}

pub(crate) enum SendOutcome {
    Response(reqwest::Response),
    Cancelled,
    Timeout,
    NetworkError { msg: String, transient: bool },
}

async fn send_once(
    client: &reqwest::Client,
    endpoint: &str,
    headers: &HeaderMap,
    payload: &Value,
    ttfb_timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> SendOutcome {
    let req = client
        .post(endpoint)
        .headers(headers.clone())
        .json(payload)
        .send();
    let timed = match cancel {
        Some(tok) => tokio::select! {
            biased;
            _ = tok.cancelled() => return SendOutcome::Cancelled,
            r = tokio::time::timeout(ttfb_timeout, req) => r,
        },
        None => tokio::time::timeout(ttfb_timeout, req).await,
    };
    match timed {
        Ok(Ok(resp)) => SendOutcome::Response(resp),
        Ok(Err(err)) if err.is_timeout() => SendOutcome::Timeout,
        Ok(Err(err)) => SendOutcome::NetworkError {
            transient: is_transient_network_error(&err),
            msg: err.to_string(),
        },
        Err(_) => SendOutcome::Timeout,
    }
}

pub(crate) async fn send_with_transient_retry(
    client: &reqwest::Client,
    endpoint: &str,
    headers: &HeaderMap,
    payload: &Value,
    ttfb_timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> SendOutcome {
    match send_once(client, endpoint, headers, payload, ttfb_timeout, cancel).await {
        SendOutcome::Response(resp)
            if matches!(
                resp.status(),
                StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE
            ) =>
        {
            drop(resp);
            if !sleep_cancellable(Duration::from_millis(1_500), cancel).await {
                return SendOutcome::Cancelled;
            }
            send_once(client, endpoint, headers, payload, ttfb_timeout, cancel).await
        }
        SendOutcome::NetworkError {
            transient: true, ..
        } => {
            if is_cancelled(cancel) {
                return SendOutcome::Cancelled;
            }
            if !sleep_cancellable(Duration::from_millis(1_500), cancel).await {
                return SendOutcome::Cancelled;
            }
            send_once(client, endpoint, headers, payload, ttfb_timeout, cancel).await
        }
        other => other,
    }
}

pub(crate) struct ReadBodyOutcome {
    pub(crate) raw: String,
    pub(crate) streaming: bool,
    pub(crate) sse_text: Option<String>,
    pub(crate) sse_usage: Option<Value>,
    pub(crate) stalled_ms: u64,
    pub(crate) hard_timed_out: bool,
    pub(crate) cancelled: bool,
    pub(crate) ttft_ms: u64,
    pub(crate) error: Option<String>,
}

impl ReadBodyOutcome {
    fn cancelled(ttft_ms: u64) -> Self {
        Self {
            raw: String::new(),
            streaming: false,
            sse_text: None,
            sse_usage: None,
            stalled_ms: 0,
            hard_timed_out: false,
            cancelled: true,
            ttft_ms,
            error: None,
        }
    }
}

pub(crate) async fn read_body_with_watchdog(
    res: reqwest::Response,
    stall_timeout_ms: u64,
    hard_cap_ms: u64,
    started_at: Instant,
    on_progress: Option<&RestProgressCallback>,
    cancel: Option<&CancellationToken>,
) -> ReadBodyOutcome {
    let is_sse = res
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    if !is_sse {
        return read_non_streaming(res, hard_cap_ms, started_at, on_progress, cancel).await;
    }

    let effective_stall_ms = if stall_timeout_ms > 0 {
        stall_timeout_ms
    } else {
        DEFAULT_STALL_MS
    };
    let mut stream = res.bytes_stream();
    let mut decoder = Utf8StreamDecoder::new();
    let mut raw = String::new();
    let mut raw_chars: usize = 0;
    let mut last_checkpoint: usize = 0;
    let mut sse_buf = String::new();
    let mut sse_state = SseState::new();
    let mut ttft_ms: Option<u64> = None;
    let mut stalled_ms: u64 = 0;
    let mut hard_timed_out = false;
    let mut cancelled = false;
    let mut read_error: Option<String> = None;

    loop {
        let elapsed_ms = started_at.elapsed().as_millis() as u64;
        if hard_cap_ms > 0 && elapsed_ms >= hard_cap_ms {
            hard_timed_out = true;
            break;
        }
        let wait_ms = if hard_cap_ms > 0 {
            effective_stall_ms.min(hard_cap_ms.saturating_sub(elapsed_ms).max(100))
        } else {
            effective_stall_ms
        };
        let next_item = match cancel {
            Some(tok) => tokio::select! {
                biased;
                _ = tok.cancelled() => {
                    cancelled = true;
                    break;
                }
                r = tokio::time::timeout(Duration::from_millis(wait_ms), stream.next()) => r,
            },
            None => tokio::time::timeout(Duration::from_millis(wait_ms), stream.next()).await,
        };
        let chunk = match next_item {
            Ok(Some(Ok(bytes))) => bytes,
            Ok(Some(Err(err))) => {
                read_error = Some(err.to_string());
                break;
            }
            Ok(None) => break,
            Err(_) => {
                if hard_cap_ms > 0 && (started_at.elapsed().as_millis() as u64) >= hard_cap_ms {
                    hard_timed_out = true;
                } else {
                    stalled_ms = effective_stall_ms;
                }
                break;
            }
        };

        let piece = decoder.push(&chunk);
        if piece.is_empty() {
            continue;
        }
        raw_chars += piece.chars().count();
        raw.push_str(&piece);
        sse_buf.push_str(&piece);
        while let Some(nl) = sse_buf.find('\n') {
            let line = sse_buf[..nl].strip_suffix('\r').unwrap_or(&sse_buf[..nl]);
            sse_state.consume_line(line);
            sse_buf.drain(..=nl);
            if ttft_ms.is_none() && !sse_state.text.is_empty() {
                ttft_ms = Some(started_at.elapsed().as_millis() as u64);
            }
        }
        if let Some(cb) = on_progress {
            cb(RestProgressEvent::Text {
                chars: raw_chars,
                ttft_ms,
            });
            if raw_chars.saturating_sub(last_checkpoint) >= CHECKPOINT_EVERY_CHARS {
                last_checkpoint = raw_chars;
                let sofar = if sse_state.saw_event {
                    sse_state.text.as_str()
                } else {
                    ""
                };
                cb(RestProgressEvent::Checkpoint {
                    chars: sofar.chars().count(),
                    tail: tail_chars(sofar, 1_500),
                });
            }
        }
    }

    let tail_piece = decoder.finish();
    if !tail_piece.is_empty() {
        raw.push_str(&tail_piece);
        sse_buf.push_str(&tail_piece);
    }
    if !sse_buf.is_empty() {
        sse_state.consume_line(sse_buf.strip_suffix('\r').unwrap_or(&sse_buf));
    }
    ReadBodyOutcome {
        raw,
        streaming: true,
        sse_text: sse_state.saw_event.then_some(sse_state.text),
        sse_usage: sse_state.usage,
        stalled_ms,
        hard_timed_out,
        cancelled,
        ttft_ms: ttft_ms.unwrap_or_else(|| started_at.elapsed().as_millis() as u64),
        error: read_error,
    }
}

async fn read_non_streaming(
    res: reqwest::Response,
    hard_cap_ms: u64,
    started_at: Instant,
    on_progress: Option<&RestProgressCallback>,
    cancel: Option<&CancellationToken>,
) -> ReadBodyOutcome {
    let remaining = if hard_cap_ms > 0 {
        let elapsed = started_at.elapsed().as_millis() as u64;
        Duration::from_millis(hard_cap_ms.saturating_sub(elapsed).max(100))
    } else {
        Duration::from_millis(DEFAULT_STALL_MS)
    };
    let text_res = match cancel {
        Some(tok) => tokio::select! {
            biased;
            _ = tok.cancelled() => {
                return ReadBodyOutcome::cancelled(started_at.elapsed().as_millis() as u64);
            }
            r = tokio::time::timeout(remaining, res.text()) => r,
        },
        None => tokio::time::timeout(remaining, res.text()).await,
    };
    let ttft_ms = started_at.elapsed().as_millis() as u64;
    let raw = match text_res {
        Ok(Ok(s)) => s,
        Ok(Err(err)) => {
            return ReadBodyOutcome {
                error: Some(err.to_string()),
                ..ReadBodyOutcome::cancelled(ttft_ms)
            }
            .with_cancelled(false);
        }
        Err(_) => {
            return ReadBodyOutcome {
                hard_timed_out: true,
                ..ReadBodyOutcome::cancelled(ttft_ms)
            }
            .with_cancelled(false);
        }
    };
    if let Some(cb) = on_progress {
        if !raw.is_empty() {
            cb(RestProgressEvent::Text {
                chars: raw.chars().count(),
                ttft_ms: Some(ttft_ms),
            });
        }
    }
    if looks_like_sse_body(&raw) {
        let parsed = read_sse_stream(&raw);
        return ReadBodyOutcome {
            raw,
            streaming: true,
            sse_text: parsed.text,
            sse_usage: parsed.usage,
            stalled_ms: 0,
            hard_timed_out: false,
            cancelled: false,
            ttft_ms,
            error: None,
        };
    }
    ReadBodyOutcome {
        raw,
        streaming: false,
        sse_text: None,
        sse_usage: None,
        stalled_ms: 0,
        hard_timed_out: false,
        cancelled: false,
        ttft_ms,
        error: None,
    }
}

impl ReadBodyOutcome {
    fn with_cancelled(mut self, cancelled: bool) -> Self {
        self.cancelled = cancelled;
        self
    }
}

pub(crate) fn classify_http_error(
    status: StatusCode,
    rate_limit_headers: Option<BTreeMap<String, String>>,
    err_body: &str,
    clean: &dyn Fn(&str) -> String,
) -> RestCallResult {
    let snippet = snippet_compact(err_body, 200);
    let code = status.as_u16();
    let msg = if snippet.is_empty() {
        format!("HTTP {code}")
    } else {
        format!("HTTP {code}: {snippet}")
    };
    if status == StatusCode::UNAUTHORIZED {
        return RestCallResult {
            ok: false,
            reason_type: Some("limit".to_string()),
            limit_kind: Some("auth_expired".to_string()),
            rate_limit_headers,
            reason: Some(clean(&msg)),
            ..Default::default()
        };
    }
    if status == StatusCode::NOT_FOUND
        || model_unavailable_patterns().is_some_and(|re| re.is_match(&snippet))
    {
        return RestCallResult {
            ok: false,
            reason_type: Some("limit".to_string()),
            limit_kind: Some("model_unavailable".to_string()),
            rate_limit_headers,
            reason: Some(clean(&msg)),
            ..Default::default()
        };
    }
    let is_limit = status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::PAYMENT_REQUIRED
        || limit_body_re().is_some_and(|re| re.is_match(&snippet));
    let limit_kind = is_limit.then(|| {
        if status == StatusCode::PAYMENT_REQUIRED {
            "quota"
        } else if status == StatusCode::TOO_MANY_REQUESTS {
            "rate_limit"
        } else {
            classify_limit(&snippet, false).unwrap_or("limit")
        }
    });
    RestCallResult {
        ok: false,
        reason_type: Some(
            if limit_kind.is_some() {
                "limit"
            } else {
                "error"
            }
            .to_string(),
        ),
        limit_kind: limit_kind.map(ToString::to_string),
        rate_limit_headers,
        reason: Some(clean(&msg)),
        ..Default::default()
    }
}
