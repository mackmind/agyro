//! Official Gemini Batch API and Context Cache API clients.

use std::time::Duration;

use serde_json::{json, Value};

use agyro_core::guardrails::get_plan_limits;
use agyro_core::usage::{estimate_tokens, UsageEvent};

pub use crate::gemini_cli::{record_colab_ccu_usage, run_gemini_cli_readonly};
use crate::gemini_types::{
    api_headers, check_guardrail_async, compute_cost_usd, error_message_from,
    estimate_batch_tokens, num_val, record_event_async, refusal_from_guardrail,
    resolve_gemini_api_key, trim_base,
};
pub use crate::gemini_types::{
    colab_ccu_rate, ColabCcuOptions, GeminiBatchOptions, GeminiBatchStatusOptions,
    GeminiCacheCreateOptions, GeminiCacheDeleteOptions, GeminiCacheGenerateOptions,
    GeminiCliOptions, GeminiProResult, API_KEY_FALLBACK_HINT, COLAB_CCU_PER_HOUR, COLAB_GUIDANCE,
    DEFAULT_GEMINI_BASE_URL, GEMINI_CLI_FALLBACK_HINT, ROUTER_FALLBACK_HINT,
};
use crate::rest_client::build_http_client;

fn unavailable_no_key() -> GeminiProResult {
    GeminiProResult {
        ok: false,
        unavailable: true,
        fallback_hint: Some(API_KEY_FALLBACK_HINT.to_string()),
        ..Default::default()
    }
}

fn error_result(msg: impl Into<String>) -> GeminiProResult {
    GeminiProResult {
        ok: false,
        error: Some(msg.into()),
        ..Default::default()
    }
}

/// Submit a batch job to the official Gemini Batch API (50% discount accounting).
pub async fn submit_gemini_batch(opts: GeminiBatchOptions) -> GeminiProResult {
    let Some(api_key) = resolve_gemini_api_key(opts.api_key_override) else {
        return unavailable_no_key();
    };
    let limits = get_plan_limits(&opts.cfg);
    if limits
        .pointer("/geminiBatch/enabled")
        .and_then(Value::as_bool)
        == Some(false)
    {
        return GeminiProResult {
            ok: false,
            unavailable: true,
            disabled: true,
            reason: Some("geminiBatch disabled by planLimits".to_string()),
            fallback_hint: Some(API_KEY_FALLBACK_HINT.to_string()),
            ..Default::default()
        };
    }

    let discount_factor = num_val(limits.pointer("/geminiBatch/discountFactor"), 0.5);
    let (est_in, est_out) = estimate_batch_tokens(&opts.requests);
    let base_cost = compute_cost_usd(&opts.cfg, &opts.model, est_in, est_out, 0, 0);
    let estimated_cost_usd = base_cost * discount_factor;

    let check = check_guardrail_async(
        "googleCredits",
        opts.cfg.clone(),
        opts.ledger_path.clone(),
        estimated_cost_usd,
        0,
        0.0,
    )
    .await;
    if !check.allowed {
        let mut r = refusal_from_guardrail(check, ROUTER_FALLBACK_HINT);
        r.estimated_cost_usd = Some(estimated_cost_usd);
        return r;
    }

    let base = trim_base(opts.base_url.as_deref());
    let client = match build_http_client(&base) {
        Ok(c) => c,
        Err(e) => return error_result(e.to_string()),
    };
    let url = format!("{base}/v1beta/models/{}:batchGenerateContent", opts.model);
    let resp = match client
        .post(&url)
        .headers(api_headers(&api_key, true))
        .timeout(Duration::from_secs(120))
        .json(&json!({ "requests": opts.requests }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return error_result(e.to_string()),
    };
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let data: Option<Value> = serde_json::from_str(&text).ok();
    if !status.is_success() {
        return GeminiProResult {
            ok: false,
            status: Some(Value::from(status.as_u16())),
            error: Some(error_message_from(status.as_u16(), data.as_ref(), &text)),
            data,
            ..Default::default()
        };
    }

    let usage = data.as_ref().and_then(|d| {
        d.pointer("/response/usageMetadata")
            .or_else(|| d.get("usageMetadata"))
            .or_else(|| d.get("usage"))
    });
    let input_tokens = usage
        .and_then(|u| u.get("promptTokenCount").or_else(|| u.get("inputTokens")))
        .and_then(Value::as_u64)
        .unwrap_or(est_in);
    let output_tokens = usage
        .and_then(|u| {
            u.get("candidatesTokenCount")
                .or_else(|| u.get("outputTokens"))
        })
        .and_then(Value::as_u64)
        .unwrap_or(est_out);
    let cached_tokens = usage
        .and_then(|u| {
            u.get("cachedContentTokenCount")
                .or_else(|| u.get("cachedTokens"))
        })
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let final_base = if usage.is_some() {
        compute_cost_usd(
            &opts.cfg,
            &opts.model,
            input_tokens,
            output_tokens,
            cached_tokens,
            0,
        )
    } else {
        base_cost
    };
    let cost_usd = final_base * discount_factor;

    let entry = record_event_async(
        UsageEvent {
            kind: Some("gemini_batch".to_string()),
            route_id: Some("gemini-batch".to_string()),
            engine: Some("gemini-batch".to_string()),
            model: Some(opts.model.clone()),
            status: Some("ok".to_string()),
            input_tokens,
            output_tokens,
            cached_tokens,
            cost_usd: Some(cost_usd),
            tokens_estimated: usage.is_none(),
            saved_agy_turn: true,
            ..Default::default()
        },
        opts.ledger_path,
    )
    .await;

    let name = data
        .as_ref()
        .and_then(|d| {
            d.get("name")
                .or_else(|| d.pointer("/response/name"))
                .and_then(Value::as_str)
        })
        .map(ToString::to_string);

    GeminiProResult {
        ok: true,
        name,
        model: Some(opts.model),
        input_tokens: Some(input_tokens),
        output_tokens: Some(output_tokens),
        cost_usd: Some(cost_usd),
        discount_factor: Some(discount_factor),
        guardrail: Some(check),
        entry,
        data,
        ..Default::default()
    }
}

/// Fetch status of an existing Gemini Batch API job.
pub async fn get_gemini_batch_status(opts: GeminiBatchStatusOptions) -> GeminiProResult {
    let Some(api_key) = resolve_gemini_api_key(opts.api_key_override) else {
        return unavailable_no_key();
    };
    if opts.name.trim().is_empty() {
        return error_result("name is required (e.g. \"batches/123\")");
    }
    let base = trim_base(opts.base_url.as_deref());
    let client = match build_http_client(&base) {
        Ok(c) => c,
        Err(e) => return error_result(e.to_string()),
    };
    let url = format!("{base}/v1beta/{}", opts.name.trim_start_matches('/'));
    let resp = match client
        .get(&url)
        .headers(api_headers(&api_key, false))
        .timeout(Duration::from_secs(60))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return error_result(e.to_string()),
    };
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let data: Option<Value> = serde_json::from_str(&text).ok();
    if !status.is_success() {
        return GeminiProResult {
            ok: false,
            status: Some(Value::from(status.as_u16())),
            error: Some(error_message_from(status.as_u16(), data.as_ref(), &text)),
            data,
            ..Default::default()
        };
    }
    GeminiProResult {
        ok: true,
        status: Some(Value::from(status.as_u16())),
        data,
        ..Default::default()
    }
}

/// Create a Gemini Context Cache entry with TTL clamped to `[60, maxTtlSeconds]`.
pub async fn create_gemini_cache(opts: GeminiCacheCreateOptions) -> GeminiProResult {
    let Some(api_key) = resolve_gemini_api_key(opts.api_key_override) else {
        return unavailable_no_key();
    };
    let limits = get_plan_limits(&opts.cfg);
    if limits
        .pointer("/geminiCache/enabled")
        .and_then(Value::as_bool)
        == Some(false)
    {
        return GeminiProResult {
            ok: false,
            unavailable: true,
            disabled: true,
            reason: Some("geminiCache disabled by planLimits".to_string()),
            fallback_hint: Some(ROUTER_FALLBACK_HINT.to_string()),
            ..Default::default()
        };
    }
    let check = check_guardrail_async(
        "googleCredits",
        opts.cfg.clone(),
        opts.ledger_path.clone(),
        0.0,
        0,
        0.0,
    )
    .await;
    if !check.allowed {
        return refusal_from_guardrail(check, ROUTER_FALLBACK_HINT);
    }

    let max_ttl = num_val(limits.pointer("/geminiCache/maxTtlSeconds"), 7200.0).max(60.0) as u64;
    let default_ttl = (num_val(limits.pointer("/geminiCache/defaultTtlSeconds"), 1800.0).max(60.0)
        as u64)
        .min(max_ttl);
    let ttl = match opts.ttl_seconds {
        Some(req) if req > 0 => req.clamp(60, max_ttl),
        _ => default_ttl,
    };

    let clean_model = opts.model.trim_start_matches("models/");
    let mut body = json!({
        "model": format!("models/{clean_model}"),
        "contents": opts.contents,
        "ttl": format!("{ttl}s"),
    });
    if let Some(obj) = body.as_object_mut() {
        if let Some(sys) = opts.system_instruction {
            obj.insert("systemInstruction".to_string(), sys);
        }
        if let Some(dn) = opts.display_name.filter(|s| !s.is_empty()) {
            obj.insert("displayName".to_string(), Value::String(dn));
        }
    }

    let base = trim_base(opts.base_url.as_deref());
    let client = match build_http_client(&base) {
        Ok(c) => c,
        Err(e) => return error_result(e.to_string()),
    };
    let resp = match client
        .post(format!("{base}/v1beta/cachedContents"))
        .headers(api_headers(&api_key, true))
        .timeout(Duration::from_secs(60))
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return error_result(e.to_string()),
    };
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let data: Option<Value> = serde_json::from_str(&text).ok();
    if !status.is_success() {
        return GeminiProResult {
            ok: false,
            status: Some(Value::from(status.as_u16())),
            error: Some(error_message_from(status.as_u16(), data.as_ref(), &text)),
            data,
            ..Default::default()
        };
    }
    let name = data
        .as_ref()
        .and_then(|d| d.get("name").and_then(Value::as_str))
        .map(ToString::to_string);

    GeminiProResult {
        ok: true,
        name,
        model: Some(opts.model),
        ttl_seconds: Some(ttl),
        guardrail: Some(check),
        data,
        ..Default::default()
    }
}

/// Run `generateContent` referencing a cached context entry and log cached token usage.
pub async fn generate_with_gemini_cache(opts: GeminiCacheGenerateOptions) -> GeminiProResult {
    let Some(api_key) = resolve_gemini_api_key(opts.api_key_override) else {
        return unavailable_no_key();
    };
    let limits = get_plan_limits(&opts.cfg);
    if limits
        .pointer("/geminiCache/enabled")
        .and_then(Value::as_bool)
        == Some(false)
    {
        return GeminiProResult {
            ok: false,
            unavailable: true,
            disabled: true,
            reason: Some("geminiCache disabled by planLimits".to_string()),
            fallback_hint: Some(ROUTER_FALLBACK_HINT.to_string()),
            ..Default::default()
        };
    }
    let check = check_guardrail_async(
        "googleCredits",
        opts.cfg.clone(),
        opts.ledger_path.clone(),
        0.0,
        0,
        0.0,
    )
    .await;
    if !check.allowed {
        return refusal_from_guardrail(check, ROUTER_FALLBACK_HINT);
    }

    let mut body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": opts.prompt }] }]
    });
    if let (Some(cc), Some(obj)) = (
        opts.cached_content.filter(|s| !s.is_empty()),
        body.as_object_mut(),
    ) {
        obj.insert("cachedContent".to_string(), Value::String(cc));
    }

    let base = trim_base(opts.base_url.as_deref());
    let client = match build_http_client(&base) {
        Ok(c) => c,
        Err(e) => return error_result(e.to_string()),
    };
    let url = format!("{base}/v1beta/models/{}:generateContent", opts.model);
    let resp = match client
        .post(&url)
        .headers(api_headers(&api_key, true))
        .timeout(Duration::from_secs(120))
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return error_result(e.to_string()),
    };
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let data: Option<Value> = serde_json::from_str(&text).ok();
    if !status.is_success() {
        return GeminiProResult {
            ok: false,
            status: Some(Value::from(status.as_u16())),
            error: Some(error_message_from(status.as_u16(), data.as_ref(), &text)),
            data,
            ..Default::default()
        };
    }

    let output_text = data
        .as_ref()
        .and_then(|d| d.pointer("/candidates/0/content/parts"))
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default();

    let usage_opt = data.as_ref().and_then(|d| d.get("usageMetadata"));
    let input_tokens = usage_opt
        .and_then(|u| u.get("promptTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or_else(|| estimate_tokens(&opts.prompt));
    let cached_tokens = usage_opt
        .and_then(|u| u.get("cachedContentTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(input_tokens);
    let output_tokens = usage_opt
        .and_then(|u| u.get("candidatesTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or_else(|| estimate_tokens(&output_text));
    let cost_usd = compute_cost_usd(
        &opts.cfg,
        &opts.model,
        input_tokens,
        output_tokens,
        cached_tokens,
        0,
    );

    let entry = record_event_async(
        UsageEvent {
            kind: Some("gemini_cache".to_string()),
            route_id: Some("gemini-cache".to_string()),
            engine: Some("gemini-cache".to_string()),
            model: Some(opts.model.clone()),
            status: Some("ok".to_string()),
            input_tokens,
            output_tokens,
            cached_tokens,
            cost_usd: Some(cost_usd),
            tokens_estimated: usage_opt.is_none(),
            saved_agy_turn: true,
            ..Default::default()
        },
        opts.ledger_path,
    )
    .await;

    GeminiProResult {
        ok: true,
        text: Some(output_text),
        cached_tokens: Some(cached_tokens),
        input_tokens: Some(input_tokens),
        output_tokens: Some(output_tokens),
        cost_usd: Some(cost_usd),
        usage: usage_opt.cloned(),
        guardrail: Some(check),
        entry,
        data,
        ..Default::default()
    }
}

/// Delete a Gemini Context Cache entry.
pub async fn delete_gemini_cache(opts: GeminiCacheDeleteOptions) -> GeminiProResult {
    let Some(api_key) = resolve_gemini_api_key(opts.api_key_override) else {
        return unavailable_no_key();
    };
    if opts.name.trim().is_empty() {
        return error_result("name is required (e.g. \"cachedContents/abc\")");
    }
    let base = trim_base(opts.base_url.as_deref());
    let client = match build_http_client(&base) {
        Ok(c) => c,
        Err(e) => return error_result(e.to_string()),
    };
    let url = format!("{base}/v1beta/{}", opts.name.trim_start_matches('/'));
    let resp = match client
        .delete(&url)
        .headers(api_headers(&api_key, false))
        .timeout(Duration::from_secs(60))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return error_result(e.to_string()),
    };
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let data: Option<Value> = serde_json::from_str(&text).ok();
    if !status.is_success() {
        return GeminiProResult {
            ok: false,
            status: Some(Value::from(status.as_u16())),
            error: Some(error_message_from(status.as_u16(), data.as_ref(), &text)),
            data,
            ..Default::default()
        };
    }
    GeminiProResult {
        ok: true,
        status: Some(Value::from(status.as_u16())),
        deleted: true,
        data,
        ..Default::default()
    }
}
