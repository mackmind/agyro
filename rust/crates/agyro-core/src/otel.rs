//! Optional OpenTelemetry GenAI Semantic Conventions OTLP/JSON exporter.
//!
//! 1:1 parity with `router/otel-exporter.mjs` (service version from `CARGO_PKG_VERSION`).
//! Strictly opt-in via `AGYRO_OTLP_ENDPOINT`; default off, fail-open, zero secrets, zero prompt bodies.

use std::time::Duration;

use chrono::Utc;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const SERVICE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Generate a random 32-char lowercase hex OTLP trace ID (16 bytes).
pub fn new_trace_id() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Generate a random 16-char lowercase hex OTLP span ID (8 bytes).
pub fn new_span_id() -> String {
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Result of attempting to send an OTLP span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtlpExportResult {
    pub sent: bool,
    #[serde(default)]
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn is_hex_of_len(s: &str, expected: usize) -> bool {
    s.len() == expected && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn attr_str(key: &str, val: Option<&str>) -> Option<Value> {
    let v = val?;
    if v.is_empty() {
        return None;
    }
    Some(json!({ "key": key, "value": { "stringValue": v } }))
}

fn attr_int(key: &str, val: i64) -> Value {
    json!({ "key": key, "value": { "intValue": val.to_string() } })
}

fn attr_opt_num(key: &str, val: Option<&Value>) -> Option<Value> {
    let v = val?;
    if v.is_null() {
        return None;
    }
    if let Some(i) = v.as_i64() {
        return Some(json!({ "key": key, "value": { "intValue": i.to_string() } }));
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() {
            if f.fract() == 0.0 && f.abs() < (i64::MAX as f64) {
                return Some(
                    json!({ "key": key, "value": { "intValue": (f as i64).to_string() } }),
                );
            }
            return Some(json!({ "key": key, "value": { "doubleValue": f } }));
        }
    }
    None
}

fn attr_opt_bool(key: &str, val: Option<bool>) -> Option<Value> {
    val.map(|b| json!({ "key": key, "value": { "boolValue": b } }))
}

fn opt_i64_field(ev: &Value, key: &str) -> i64 {
    ev.get(key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map_or(0, |v| v as i64)
}

/// Build an OTLP/JSON GenAI semantic-conventions span payload without prompt bodies or secrets.
pub fn build_gen_ai_otlp_span(ev: &Value, now_ms: Option<i64>) -> Value {
    let trace_id = ev
        .get("traceId")
        .and_then(Value::as_str)
        .filter(|s| is_hex_of_len(s, 32))
        .map_or_else(new_trace_id, str::to_lowercase);
    let span_id = ev
        .get("spanId")
        .and_then(Value::as_str)
        .filter(|s| is_hex_of_len(s, 16))
        .map_or_else(new_span_id, str::to_lowercase);
    let parent_span_id = ev
        .get("parentSpanId")
        .and_then(Value::as_str)
        .filter(|s| is_hex_of_len(s, 16))
        .map(str::to_lowercase);

    let end_ms = now_ms.unwrap_or_else(|| Utc::now().timestamp_millis());
    let dur_ms = ev
        .get("durationMs")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map_or(0_i128, |v| v.round().max(0.0) as i128);
    let end_ns = (end_ms as i128) * 1_000_000;
    let start_ns = end_ns - dur_ms * 1_000_000;

    let system = ev
        .get("family")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            ev.get("engine")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("unknown");
    let model = ev
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");
    let kind = ev
        .get("kind")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("delegate");
    let route_id = ev.get("routeId").and_then(Value::as_str).unwrap_or("");
    let status = ev.get("status").and_then(Value::as_str);

    let mut attributes = Vec::with_capacity(19);
    if let Some(a) = attr_str("gen_ai.system", Some(system)) {
        attributes.push(a);
    }
    if let Some(a) = attr_str("gen_ai.request.model", Some(model)) {
        attributes.push(a);
    }
    if let Some(a) = attr_str("gen_ai.operation.name", Some(kind)) {
        attributes.push(a);
    }
    attributes.push(attr_int(
        "gen_ai.usage.input_tokens",
        opt_i64_field(ev, "inputTokens"),
    ));
    attributes.push(attr_int(
        "gen_ai.usage.output_tokens",
        opt_i64_field(ev, "outputTokens"),
    ));
    attributes.push(attr_int(
        "gen_ai.usage.reasoning_tokens",
        opt_i64_field(ev, "reasoningTokens"),
    ));
    attributes.push(attr_int(
        "gen_ai.usage.cached_tokens",
        opt_i64_field(ev, "cachedTokens"),
    ));

    for (attr_key, ev_key) in [
        ("agyro.route.id", "routeId"),
        ("agyro.tier", "tier"),
        ("agyro.pool.id", "poolId"),
        ("agyro.billing.mode", "billingMode"),
        ("agyro.status", "status"),
        ("agyro.reason_type", "reasonType"),
        ("agyro.limit_kind", "limitKind"),
        ("agyro.caller_tag", "callerTag"),
    ] {
        if let Some(a) = attr_str(attr_key, ev.get(ev_key).and_then(Value::as_str)) {
            attributes.push(a);
        }
    }
    if let Some(a) = attr_opt_num("agyro.ttft_ms", ev.get("ttftMs")) {
        attributes.push(a);
    }
    if let Some(a) = attr_opt_bool(
        "agyro.w1.passed",
        ev.get("w1Passed").and_then(Value::as_bool),
    ) {
        attributes.push(a);
    }
    if let Some(a) = attr_opt_num("agyro.w2.blocking_count", ev.get("w2BlockingCount")) {
        attributes.push(a);
    }
    if let Some(a) = attr_opt_num("agyro.cost_usd", ev.get("costUsd")) {
        attributes.push(a);
    }

    let name = format!("agyro.{kind} {route_id}").trim().to_string();
    let mut span_obj = serde_json::Map::new();
    span_obj.insert("traceId".to_string(), Value::String(trace_id));
    span_obj.insert("spanId".to_string(), Value::String(span_id));
    if let Some(pid) = parent_span_id {
        span_obj.insert("parentSpanId".to_string(), Value::String(pid));
    }
    span_obj.insert("name".to_string(), Value::String(name));
    span_obj.insert("kind".to_string(), json!(3));
    span_obj.insert(
        "startTimeUnixNano".to_string(),
        Value::String(start_ns.to_string()),
    );
    span_obj.insert(
        "endTimeUnixNano".to_string(),
        Value::String(end_ns.to_string()),
    );
    span_obj.insert("attributes".to_string(), Value::Array(attributes));
    span_obj.insert(
        "status".to_string(),
        json!({ "code": if status == Some("ok") { 1 } else { 2 } }),
    );

    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": "agyro" } },
                    { "key": "service.version", "value": { "stringValue": SERVICE_VERSION } },
                ]
            },
            "scopeSpans": [{
                "scope": { "name": "agyro.router", "version": SERVICE_VERSION },
                "spans": [Value::Object(span_obj)]
            }]
        }]
    })
}

/// Fail-open POST of an OTLP/JSON span to `endpoint` (or `AGYRO_OTLP_ENDPOINT`).
pub async fn export_otlp_span(ev: &Value, endpoint: Option<&str>) -> OtlpExportResult {
    let resolved = endpoint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::var("AGYRO_OTLP_ENDPOINT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let Some(url) = resolved else {
        return OtlpExportResult {
            sent: false,
            skipped: true,
            status: None,
            error: None,
        };
    };

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            return OtlpExportResult {
                sent: false,
                skipped: false,
                status: None,
                error: Some(err.to_string()),
            };
        }
    };

    let payload = build_gen_ai_otlp_span(ev, None);
    match client.post(&url).json(&payload).send().await {
        Ok(resp) => {
            let code = resp.status().as_u16();
            OtlpExportResult {
                sent: resp.status().is_success(),
                skipped: false,
                status: Some(code),
                error: None,
            }
        }
        Err(err) => OtlpExportResult {
            sent: false,
            skipped: false,
            status: None,
            error: Some(err.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_compliant_genai_otlp_span_without_prompt() {
        let trace_id = new_trace_id();
        let span_id = new_span_id();
        assert_eq!(trace_id.len(), 32);
        assert_eq!(span_id.len(), 16);

        let payload = build_gen_ai_otlp_span(
            &json!({
                "traceId": trace_id,
                "spanId": span_id,
                "routeId": "rest-deepseek-v4.1-flash",
                "family": "deepseek",
                "model": "deepseek-chat",
                "kind": "delegate",
                "status": "ok",
                "durationMs": 1234,
                "ttftMs": 250,
                "inputTokens": 100,
                "outputTokens": 50,
                "billingMode": "paid",
                "poolId": "pool:deepseek-direct",
                "prompt": "MUST_NOT_LEAK"
            }),
            Some(1_700_000_000_000),
        );

        let serialized = serde_json::to_string(&payload).unwrap();
        assert!(!serialized.contains("MUST_NOT_LEAK"));
        assert!(serialized.contains(&format!(
            "\"service.version\",\"value\":{{\"stringValue\":\"{SERVICE_VERSION}\"}}"
        )));

        let span = &payload["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(span["traceId"], trace_id);
        assert_eq!(span["spanId"], span_id);
        assert_eq!(span["status"]["code"], 1);
        let attrs = span["attributes"].as_array().unwrap();
        assert!(attrs
            .iter()
            .any(|a| a["key"] == "gen_ai.usage.input_tokens" && a["value"]["intValue"] == "100"));
    }

    #[tokio::test]
    async fn export_skips_when_endpoint_empty() {
        let res = export_otlp_span(&json!({"status": "ok"}), Some("   ")).await;
        assert!(!res.sent);
        assert!(res.skipped);
    }
}
