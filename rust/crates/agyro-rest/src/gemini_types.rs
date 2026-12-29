//! Shared types, pricing helpers, guardrail checks, and ledger wrappers for Gemini Pro tools.

use std::path::PathBuf;

use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use agyro_core::config::RouterConfig;
use agyro_core::guardrails::{check_guardrail_allow, GuardrailCheckOptions, GuardrailDecision};
use agyro_core::usage::{
    estimate_tokens, record_usage_event, LedgerEntry, RecordUsageOptions, UsageEvent,
};

pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
pub const API_KEY_FALLBACK_HINT: &str =
    "Set GEMINI_API_KEY or use free/coder tier routes via delegate_smart_task.";
pub const ROUTER_FALLBACK_HINT: &str = "Use free/coder tier routes via delegate_smart_task.";
pub const GEMINI_CLI_FALLBACK_HINT: &str =
    "Install official Gemini CLI (gemini on PATH) or use free/coder tier routes via delegate_smart_task.";
pub const COLAB_GUIDANCE: &str =
    "Use official colab-mcp open_colab_browser_connection for interactive GPU notebooks.";

/// Colab Pro CCU burn rates per GPU hour (matching `COLAB_CCU_PER_HOUR` in `gemini-pro-tools.mjs`).
pub const COLAB_CCU_PER_HOUR: &[(&str, f64)] = &[
    ("T4", 1.96),
    ("L4", 4.82),
    ("A100", 11.77),
    ("V100", 5.36),
    ("CPU", 0.08),
];

/// Look up CCU/hour rate for a GPU tier, defaulting to T4 (1.96).
pub fn colab_ccu_rate(gpu: &str) -> f64 {
    let key = gpu.trim().to_ascii_uppercase();
    COLAB_CCU_PER_HOUR
        .iter()
        .find(|(name, _)| *name == key)
        .map_or(1.96, |(_, rate)| *rate)
}

#[derive(Debug, Clone)]
pub struct GeminiBatchOptions {
    pub cfg: RouterConfig,
    pub model: String,
    pub requests: Vec<Value>,
    pub ledger_path: Option<PathBuf>,
    pub base_url: Option<String>,
    pub api_key_override: Option<String>,
}

impl GeminiBatchOptions {
    pub fn new(cfg: RouterConfig, requests: Vec<Value>) -> Self {
        Self {
            cfg,
            model: "gemini-4-helium".to_string(),
            requests,
            ledger_path: None,
            base_url: None,
            api_key_override: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GeminiBatchStatusOptions {
    pub name: String,
    pub base_url: Option<String>,
    pub api_key_override: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GeminiCacheCreateOptions {
    pub cfg: RouterConfig,
    pub model: String,
    pub contents: Value,
    pub system_instruction: Option<Value>,
    pub ttl_seconds: Option<u64>,
    pub display_name: Option<String>,
    pub ledger_path: Option<PathBuf>,
    pub base_url: Option<String>,
    pub api_key_override: Option<String>,
}

impl GeminiCacheCreateOptions {
    pub fn new(cfg: RouterConfig, contents: Value) -> Self {
        Self {
            cfg,
            model: "gemini-4-helium".to_string(),
            contents,
            system_instruction: None,
            ttl_seconds: None,
            display_name: None,
            ledger_path: None,
            base_url: None,
            api_key_override: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GeminiCacheGenerateOptions {
    pub cfg: RouterConfig,
    pub model: String,
    pub cached_content: Option<String>,
    pub prompt: String,
    pub ledger_path: Option<PathBuf>,
    pub base_url: Option<String>,
    pub api_key_override: Option<String>,
}

impl GeminiCacheGenerateOptions {
    pub fn new(cfg: RouterConfig, prompt: impl Into<String>) -> Self {
        Self {
            cfg,
            model: "gemini-4-helium".to_string(),
            cached_content: None,
            prompt: prompt.into(),
            ledger_path: None,
            base_url: None,
            api_key_override: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GeminiCacheDeleteOptions {
    pub name: String,
    pub base_url: Option<String>,
    pub api_key_override: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GeminiCliOptions {
    pub cfg: RouterConfig,
    pub prompt: String,
    pub cwd: Option<PathBuf>,
    pub timeout_ms: u64,
    pub ledger_path: Option<PathBuf>,
    pub bin_override: Option<String>,
}

impl GeminiCliOptions {
    pub fn new(cfg: RouterConfig, prompt: impl Into<String>) -> Self {
        Self {
            cfg,
            prompt: prompt.into(),
            cwd: None,
            timeout_ms: 120_000,
            ledger_path: None,
            bin_override: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ColabCcuOptions {
    pub cfg: RouterConfig,
    pub gpu: String,
    pub minutes: f64,
    pub ccu: Option<f64>,
    pub note: Option<String>,
    pub ledger_path: Option<PathBuf>,
}

impl ColabCcuOptions {
    pub fn new(cfg: RouterConfig) -> Self {
        Self {
            cfg,
            gpu: "T4".to_string(),
            minutes: 0.0,
            ccu: None,
            note: None,
            ledger_path: None,
        }
    }
}

/// Unified result shape for all 7 Gemini Pro tool actions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiProResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub unavailable: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub blocked: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discount_factor: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ccu_used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guardrail: Option<GuardrailDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<LedgerEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

pub(crate) fn is_false(v: &bool) -> bool {
    !*v
}

pub(crate) fn trim_base(base_url: Option<&str>) -> String {
    base_url
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_GEMINI_BASE_URL)
        .trim_end_matches('/')
        .to_string()
}

pub(crate) fn resolve_gemini_api_key(override_key: Option<String>) -> Option<String> {
    match override_key {
        Some(k) if !k.is_empty() => Some(k),
        Some(_) => None,
        None => std::env::var("GEMINI_API_KEY")
            .ok()
            .filter(|v| !v.is_empty()),
    }
}

pub(crate) fn num_val(v: Option<&Value>, fallback: f64) -> f64 {
    v.and_then(|val| {
        val.as_f64()
            .or_else(|| val.as_str().and_then(|s| s.parse::<f64>().ok()))
    })
    .filter(|n| n.is_finite())
    .unwrap_or(fallback)
}

fn model_pricing(cfg: &RouterConfig, model: &str) -> Value {
    let pricing = cfg
        .budgets
        .as_ref()
        .and_then(|b| b.pointer("/gemini/pricingPer1M"))
        .and_then(Value::as_object);
    pricing
        .and_then(|p| p.get(model).or_else(|| p.get("_default")))
        .cloned()
        .unwrap_or_else(|| json!({ "input": 0.0, "output": 0.0, "cached": 0.0 }))
}

pub(crate) fn compute_cost_usd(
    cfg: &RouterConfig,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
    reasoning_tokens: u64,
) -> f64 {
    let price = model_pricing(cfg, model);
    let in_tok = input_tokens as f64;
    let raw_cached = cached_tokens as f64;
    let cached_tok = if in_tok > 0.0 {
        raw_cached.min(in_tok)
    } else {
        raw_cached
    };
    let non_cached_in = (in_tok - cached_tok).max(0.0);
    let out_tok = output_tokens as f64;
    let reason_tok = reasoning_tokens as f64;
    (non_cached_in * num_val(price.get("input"), 0.0)
        + cached_tok * num_val(price.get("cached"), 0.0)
        + (out_tok + reason_tok) * num_val(price.get("output"), 0.0))
        / 1_000_000.0
}

pub(crate) fn estimate_batch_tokens(requests: &[Value]) -> (u64, u64) {
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    for req in requests {
        let explicit_in = req
            .get("inputTokens")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n > 0.0);
        let in_tok = match explicit_in {
            Some(n) => n as u64,
            None => estimate_tokens(req.as_str().unwrap_or(&req.to_string())),
        };
        let explicit_out = req
            .get("outputTokens")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0);
        let max_out = req
            .get("maxOutputTokens")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n > 0.0);
        let out_tok = explicit_out.or(max_out).map_or(in_tok, |n| n as u64);
        input_tokens = input_tokens.saturating_add(in_tok);
        output_tokens = output_tokens.saturating_add(out_tok);
    }
    (input_tokens, output_tokens)
}

pub(crate) fn refusal_from_guardrail(
    check: GuardrailDecision,
    fallback_hint: &str,
) -> GeminiProResult {
    GeminiProResult {
        ok: false,
        blocked: check.status == "blocked",
        disabled: check.status == "disabled",
        status: Some(Value::String(check.status.clone())),
        reason: Some(check.reason.clone()),
        guardrail: Some(check),
        fallback_hint: Some(fallback_hint.to_string()),
        ..Default::default()
    }
}

pub(crate) fn error_message_from(status: u16, data: Option<&Value>, text: &str) -> String {
    if let Some(msg) = data
        .and_then(|d| d.pointer("/error/message").or_else(|| d.get("message")))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return msg.to_string();
    }
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        trimmed.chars().take(500).collect()
    } else {
        format!("HTTP {status}")
    }
}

pub(crate) fn api_headers(api_key: &str, json_body: bool) -> HeaderMap {
    let mut hm = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(api_key) {
        hm.insert("x-goog-api-key", val);
    }
    if json_body {
        hm.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    hm
}

pub(crate) async fn check_guardrail_async(
    service: &'static str,
    cfg: RouterConfig,
    ledger_path: Option<PathBuf>,
    estimated_cost_usd: f64,
    estimated_calls: u64,
    estimated_ccu: f64,
) -> GuardrailDecision {
    match tokio::task::spawn_blocking(move || {
        check_guardrail_allow(
            service,
            &cfg,
            &GuardrailCheckOptions {
                ledger_path: ledger_path.as_deref(),
                now_ms: None,
                external_balances: None,
                estimated_cost_usd,
                estimated_calls,
                estimated_ccu,
            },
        )
    })
    .await
    {
        Ok(d) => d,
        Err(e) => GuardrailDecision {
            allowed: false,
            status: "blocked".to_string(),
            reason: format!("guardrail check failed: {e}"),
            headroom: 0.0,
        },
    }
}

pub(crate) async fn record_event_async(
    event: UsageEvent,
    ledger_path: Option<PathBuf>,
) -> Option<LedgerEntry> {
    tokio::task::spawn_blocking(move || {
        record_usage_event(
            event,
            &RecordUsageOptions {
                ledger_path: ledger_path.as_deref(),
                skip_cooldown: true,
                now_ms: None,
            },
        )
    })
    .await
    .ok()
}
