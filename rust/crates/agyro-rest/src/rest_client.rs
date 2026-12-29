//! OpenAI-compatible streaming SSE REST client.
//!
//! 1:1 parity with `router/rest-client.mjs`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use agyro_context::{
    normalize_context_mode, pack_rest_files, ContextMode, PackRestOptions, PackRestStats,
};
use agyro_core::config::{classify_limit, load_images, probe_tcp_port, RouteConfig};
use agyro_core::redact::redact_secrets;

pub use crate::rest_hedged::call_rest_hedged;
pub use crate::rest_transport::build_http_client;
use crate::rest_transport::{
    classify_http_error, fatal_400_re, is_cancelled, is_false, map_reasoning_effort,
    mentions_stream_opts_re, mentions_stream_re, read_body_with_watchdog, route_extra_bool,
    route_extra_headers, route_extra_u64, send_with_transient_retry, SendOutcome,
};
use crate::sse::{extract_rate_limit_headers, read_sse_text, NormalizedUsage};

pub const DECISION_MARKER: &str = "[WYMAGANA DECYZJA SUBAGENTA]";
pub const DEFAULT_STALL_MS: u64 = 90_000;
pub const CHECKPOINT_EVERY_CHARS: usize = 2_000;
pub const DEFAULT_HEDGE_DELAY_MS: u64 = 4_000;

pub const SYSTEM_PROMPT: &str = "You are a senior software engineer acting as a delegated sub-agent. Return complete, ready-to-apply code (or unified diffs / full files) or a concise analysis. Do not invent file contents you were not given. If a critical requirement is genuinely ambiguous and you cannot proceed safely, reply ONLY with: \"[WYMAGANA DECYZJA SUBAGENTA]: <your precise question and options>\".";

/// Progress events emitted during context packing and SSE streaming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RestProgressEvent {
    ContextPack { stats: PackRestStats },
    Text { chars: usize, ttft_ms: Option<u64> },
    Checkpoint { chars: usize, tail: String },
}

/// Callback invoked for progress updates during [`call_rest`].
pub type RestProgressCallback = Arc<dyn Fn(RestProgressEvent) + Send + Sync>;

/// Options for [`call_rest`].
#[derive(Clone)]
pub struct RestCallOptions {
    pub route: RouteConfig,
    pub task: String,
    pub cwd: Option<String>,
    pub file_paths: Vec<String>,
    pub image_paths: Vec<String>,
    pub reasoning_effort: String,
    pub max_file_chars: usize,
    pub file_context_mode: String,
    pub tier: String,
    pub compress_threshold_chars: Option<usize>,
    pub target_file_chars: Option<usize>,
    pub force_tight_context: bool,
    pub stall_timeout_ms: u64,
    pub on_progress: Option<RestProgressCallback>,
    pub cancel_token: Option<CancellationToken>,
    pub prefix_system: Option<String>,
    /// Optional explicit API key override for isolated unit tests (avoids mutating env).
    pub api_key_override: Option<String>,
}

impl RestCallOptions {
    pub fn new(route: RouteConfig, task: impl Into<String>) -> Self {
        Self {
            route,
            task: task.into(),
            cwd: None,
            file_paths: Vec::new(),
            image_paths: Vec::new(),
            reasoning_effort: "max".to_string(),
            max_file_chars: 400_000,
            file_context_mode: "auto".to_string(),
            tier: "auto".to_string(),
            compress_threshold_chars: None,
            target_file_chars: None,
            force_tight_context: false,
            stall_timeout_ms: DEFAULT_STALL_MS,
            on_progress: None,
            cancel_token: None,
            prefix_system: None,
            api_key_override: None,
        }
    }
}

/// Options for [`call_rest_hedged`].
#[derive(Clone)]
pub struct HedgedRestOptions {
    pub routes: Vec<RouteConfig>,
    pub hedge_delay_ms: u64,
    pub call: RestCallOptions,
}

impl HedgedRestOptions {
    pub fn new(routes: Vec<RouteConfig>, task: impl Into<String>) -> Self {
        let first = routes.first().cloned().unwrap_or_default();
        Self {
            routes,
            hedge_delay_ms: DEFAULT_HEDGE_DELAY_MS,
            call: RestCallOptions::new(first, task),
        }
    }
}

/// Result returned by [`call_rest`] and [`call_rest_hedged`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestCallResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub needs_decision: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hedged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<NormalizedUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_headers: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_stats: Option<PackRestStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<RouteConfig>,
}

fn outcome_to_err(
    outcome: SendOutcome,
    ttfb_timeout_ms: u64,
    cancel_ref: Option<&CancellationToken>,
    clean: &dyn Fn(&str) -> String,
) -> Result<reqwest::Response, Box<RestCallResult>> {
    match outcome {
        SendOutcome::Response(r) => Ok(r),
        SendOutcome::Cancelled => Err(Box::new(RestCallResult {
            ok: false,
            reason_type: Some("cancelled".to_string()),
            reason: Some("cancelled by caller".to_string()),
            ..Default::default()
        })),
        SendOutcome::Timeout => Err(Box::new(RestCallResult {
            ok: false,
            reason_type: Some("timeout".to_string()),
            reason: Some(format!("TTFB timeout after {ttfb_timeout_ms}ms")),
            ..Default::default()
        })),
        SendOutcome::NetworkError { msg, .. } => {
            if is_cancelled(cancel_ref) {
                Err(Box::new(RestCallResult {
                    ok: false,
                    reason_type: Some("cancelled".to_string()),
                    reason: Some("cancelled by caller".to_string()),
                    ..Default::default()
                }))
            } else {
                Err(Box::new(RestCallResult {
                    ok: false,
                    reason_type: Some("error".to_string()),
                    reason: Some(format!("network error: {}", clean(&msg))),
                    ..Default::default()
                }))
            }
        }
    }
}

/// Execute a single OpenAI-compatible chat completion call (streaming SSE or JSON).
pub async fn call_rest(opts: RestCallOptions) -> RestCallResult {
    let route = opts.route;
    let api_key_env = route.api_key_env.clone().unwrap_or_default();
    let key = match opts.api_key_override {
        Some(k) if !k.is_empty() => k,
        Some(_) => {
            return RestCallResult {
                ok: false,
                skipped: true,
                reason: Some(format!("Missing env var {api_key_env}")),
                ..Default::default()
            };
        }
        None => match std::env::var(&api_key_env) {
            Ok(v) if !v.is_empty() => v,
            _ => {
                return RestCallResult {
                    ok: false,
                    skipped: true,
                    reason: Some(format!("Missing env var {api_key_env}")),
                    ..Default::default()
                };
            }
        },
    };
    let secrets: Vec<String> = if key.chars().count() >= 8 {
        vec![key.clone()]
    } else {
        Vec::new()
    };
    let clean = |s: &str| redact_secrets(s, &secrets);

    let base_url = route.base_url.clone().unwrap_or_default();
    if route_extra_bool(&route, "localHealthCheck") && !probe_tcp_port(&base_url, 1_000).await {
        return RestCallResult {
            ok: false,
            skipped: true,
            reason: Some(format!("Local service offline at {base_url}")),
            ..Default::default()
        };
    }

    let mapped_effort = map_reasoning_effort(&opts.reasoning_effort, &route);
    let cwd_str = opts.cwd.clone().unwrap_or_else(|| ".".to_string());
    let file_paths = opts.file_paths.clone();
    let image_paths = opts.image_paths.clone();
    let max_file_chars = opts.max_file_chars;
    let mode = normalize_context_mode(Some(&opts.file_context_mode), ContextMode::Auto);
    let tier = opts.tier.clone();
    let threshold_chars = opts.compress_threshold_chars;
    let target_chars = opts.target_file_chars;
    let force_tight = opts.force_tight_context;
    let task_for_pack = opts.task.clone();

    let prep_res = tokio::task::spawn_blocking(move || {
        let cwd_path = Path::new(&cwd_str);
        let imgs = load_images(&image_paths, Some(cwd_path));
        let packed = pack_rest_files(&PackRestOptions {
            file_paths: &file_paths,
            cwd: cwd_path,
            max_file_chars,
            mode,
            tier: &tier,
            threshold_chars,
            target_chars,
            force_tight,
            task_query: &task_for_pack,
            include_one_hop_symbols: true,
        });
        (imgs, packed)
    })
    .await;

    let (loaded_images, packed) = match prep_res {
        Ok(pair) => pair,
        Err(err) => {
            return RestCallResult {
                ok: false,
                reason_type: Some("error".to_string()),
                reason: Some(clean(&format!("context prep failed: {err}"))),
                ..Default::default()
            };
        }
    };

    if packed.stats.saved_chars > 0 {
        if let Some(ref cb) = opts.on_progress {
            cb(RestProgressEvent::ContextPack {
                stats: packed.stats.clone(),
            });
        }
    }

    let note_text = if loaded_images.notes.is_empty() {
        String::new()
    } else {
        format!("\n\n(Uwagi o obrazach: {})", loaded_images.notes.join("; "))
    };
    let system_text = match opts.prefix_system.as_deref() {
        Some(prefix) if !prefix.is_empty() => format!("{SYSTEM_PROMPT}\n\n{prefix}"),
        _ => SYSTEM_PROMPT.to_string(),
    };
    let user_prefix = if packed.text.is_empty() {
        String::new()
    } else {
        format!("{}\n\n", packed.text.trim_start())
    };
    let user_text = format!("{user_prefix}{}{note_text}", opts.task);

    let system_msg = if route_extra_bool(&route, "cacheControl") {
        json!({
            "role": "system",
            "content": [{ "type": "text", "text": system_text, "cache_control": { "type": "ephemeral" } }]
        })
    } else {
        json!({ "role": "system", "content": system_text })
    };

    let user_content = if loaded_images.images.is_empty() {
        Value::String(user_text)
    } else {
        let mut parts = vec![json!({ "type": "text", "text": user_text })];
        for img in &loaded_images.images {
            parts.push(json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{};base64,{}", img.mime_type, img.data) }
            }));
        }
        Value::Array(parts)
    };

    let mut payload_obj = Map::new();
    payload_obj.insert("model".to_string(), Value::String(route.model.clone()));
    payload_obj.insert(
        "messages".to_string(),
        json!([system_msg, { "role": "user", "content": user_content }]),
    );
    if route.disable_stream != Some(true) {
        payload_obj.insert("stream".to_string(), Value::Bool(true));
        payload_obj.insert(
            "stream_options".to_string(),
            json!({ "include_usage": true }),
        );
    }
    if let Some(effort) = mapped_effort {
        payload_obj.insert("reasoning_effort".to_string(), Value::String(effort));
    }

    let client = match build_http_client(&base_url) {
        Ok(c) => c,
        Err(err) => {
            return RestCallResult {
                ok: false,
                reason_type: Some("error".to_string()),
                reason: Some(clean(&format!("HTTP client init failed: {err}"))),
                ..Default::default()
            };
        }
    };

    let mut headers = route_extra_headers(&route);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(auth_val) = HeaderValue::from_str(&format!("Bearer {key}")) {
        headers.insert(AUTHORIZATION, auth_val);
    }

    let endpoint = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let started_at = Instant::now();
    let route_timeout = route.timeout_ms.unwrap_or(90_000);
    let ttfb_timeout_ms =
        route_extra_u64(&route, "ttfbTimeoutMs").unwrap_or_else(|| route_timeout.clamp(1, 90_000));
    let hard_cap_ms = route_extra_u64(&route, "hardCapMs")
        .unwrap_or_else(|| route.timeout_ms.unwrap_or(180_000).max(300_000));
    let ttfb_timeout = Duration::from_millis(ttfb_timeout_ms);
    let cancel_ref = opts.cancel_token.as_ref();

    let initial = send_with_transient_retry(
        &client,
        &endpoint,
        &headers,
        &Value::Object(payload_obj.clone()),
        ttfb_timeout,
        cancel_ref,
    )
    .await;
    let mut res = match outcome_to_err(initial, ttfb_timeout_ms, cancel_ref, &clean) {
        Ok(r) => r,
        Err(e) => return *e,
    };

    // Strip unsupported params on HTTP 400/422 (reasoning_effort first to preserve include_usage).
    for _ in 0..3 {
        let status = res.status();
        if status != StatusCode::BAD_REQUEST && status != StatusCode::UNPROCESSABLE_ENTITY {
            break;
        }
        let rl_headers = extract_rate_limit_headers(res.headers());
        let err_text = res.text().await.unwrap_or_default();
        if fatal_400_re().is_some_and(|re| re.is_match(&err_text)) {
            return classify_http_error(status, rl_headers, &err_text, &clean);
        }
        let mentions_opts = mentions_stream_opts_re().is_some_and(|re| re.is_match(&err_text));
        let mentions_stream =
            mentions_stream_re().is_some_and(|re| re.is_match(&err_text)) && !mentions_opts;

        if mentions_opts && payload_obj.contains_key("stream_options") {
            payload_obj.remove("stream_options");
        } else if mentions_stream && payload_obj.contains_key("stream") {
            payload_obj.remove("stream");
            payload_obj.remove("stream_options");
        } else if payload_obj.contains_key("reasoning_effort") {
            payload_obj.remove("reasoning_effort");
        } else if payload_obj.contains_key("stream_options") {
            payload_obj.remove("stream_options");
        } else if payload_obj.contains_key("stream") {
            payload_obj.remove("stream");
        } else {
            return classify_http_error(status, rl_headers, &err_text, &clean);
        }

        let retry = send_with_transient_retry(
            &client,
            &endpoint,
            &headers,
            &Value::Object(payload_obj.clone()),
            ttfb_timeout,
            cancel_ref,
        )
        .await;
        res = match outcome_to_err(retry, ttfb_timeout_ms, cancel_ref, &clean) {
            Ok(r) => r,
            Err(e) => return *e,
        };
    }

    let rate_limit_headers = extract_rate_limit_headers(res.headers());
    let status = res.status();
    if !status.is_success() {
        let err_body = res.text().await.unwrap_or_default();
        return classify_http_error(status, rate_limit_headers, &err_body, &clean);
    }

    let body = read_body_with_watchdog(
        res,
        opts.stall_timeout_ms,
        hard_cap_ms,
        started_at,
        opts.on_progress.as_ref(),
        cancel_ref,
    )
    .await;

    if body.cancelled || is_cancelled(cancel_ref) {
        return RestCallResult {
            ok: false,
            reason_type: Some("cancelled".to_string()),
            ttft_ms: Some(body.ttft_ms),
            reason: Some("cancelled by caller".to_string()),
            ..Default::default()
        };
    }
    if let Some(err_msg) = body.error {
        return RestCallResult {
            ok: false,
            reason_type: Some("error".to_string()),
            ttft_ms: Some(body.ttft_ms),
            rate_limit_headers,
            reason: Some(clean(&format!("body read failed: {err_msg}"))),
            ..Default::default()
        };
    }
    if body.hard_timed_out || body.stalled_ms > 0 {
        let is_cap = body.hard_timed_out;
        let reason_type = if is_cap { "timeout" } else { "stall" };
        let label = if is_cap {
            format!(
                "stream hard cap reached after {}s ({} chars received)",
                (hard_cap_ms as f64 / 1000.0).round() as u64,
                body.raw.chars().count()
            )
        } else {
            format!(
                "stream stalled: no data for {}s ({} chars received)",
                (body.stalled_ms as f64 / 1000.0).round() as u64,
                body.raw.chars().count()
            )
        };
        let partial = body
            .sse_text
            .or_else(|| read_sse_text(&body.raw))
            .unwrap_or_default();
        return RestCallResult {
            ok: false,
            reason_type: Some(reason_type.to_string()),
            ttft_ms: Some(body.ttft_ms),
            rate_limit_headers,
            reason: Some(label),
            partial_text: Some(clean(&partial)),
            ..Default::default()
        };
    }

    let (raw_text, mut usage_val) = if body.streaming {
        (body.sse_text.unwrap_or_default(), body.sse_usage)
    } else {
        (body.raw, None)
    };

    let text = if !body.streaming
        && (raw_text.trim_start().starts_with('{') || raw_text.trim_start().starts_with('['))
    {
        let parsed: Value = match serde_json::from_str(&raw_text) {
            Ok(v) => v,
            Err(_) => {
                return RestCallResult {
                    ok: false,
                    reason_type: Some("error".to_string()),
                    rate_limit_headers,
                    ttft_ms: Some(body.ttft_ms),
                    reason: Some("invalid JSON response".to_string()),
                    ..Default::default()
                };
            }
        };
        if let Some(u) = parsed.get("usage").filter(|u| u.is_object()) {
            usage_val = Some(u.clone());
        }
        parsed
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .map(ToString::to_string)
    } else {
        Some(raw_text.clone())
    };

    let Some(reply) = text.filter(|s| !s.trim().is_empty()) else {
        let head: String = raw_text.chars().take(400).collect();
        if let Some(kind) = classify_limit(&head, true) {
            let snip: String = raw_text.chars().take(200).collect();
            return RestCallResult {
                ok: false,
                reason_type: Some("limit".to_string()),
                limit_kind: Some(kind.to_string()),
                rate_limit_headers,
                ttft_ms: Some(body.ttft_ms),
                reason: Some(clean(&format!("{kind} in empty completion: {snip}"))),
                ..Default::default()
            };
        }
        return RestCallResult {
            ok: false,
            rate_limit_headers,
            ttft_ms: Some(body.ttft_ms),
            reason: Some("empty completion".to_string()),
            ..Default::default()
        };
    };

    let normalized_usage = usage_val.as_ref().and_then(NormalizedUsage::from_value);
    let trimmed = reply.trim();
    if trimmed.starts_with(DECISION_MARKER) {
        return RestCallResult {
            ok: true,
            needs_decision: true,
            usage: normalized_usage,
            rate_limit_headers,
            ttft_ms: Some(body.ttft_ms),
            text: Some(format!(
                "{trimmed}\n(Trasa REST nie ma sesji: wywołaj ponownie delegate_smart_task z rozszerzonym task_description zawierającym Twoją decyzję.)"
            )),
            ..Default::default()
        };
    }

    RestCallResult {
        ok: true,
        text: Some(trimmed.to_string()),
        usage: normalized_usage,
        rate_limit_headers,
        ttft_ms: Some(body.ttft_ms),
        context_stats: Some(packed.stats),
        ..Default::default()
    }
}
