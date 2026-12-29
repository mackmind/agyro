//! Loopback Gemini-4 schema-sanitizing HTTP proxy for Dirac.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::any;
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const STRIP_SCHEMA_KEYS: &[&str] = &["pattern", "minimum", "maximum", "minItems", "maxItems"];
const DEFAULT_EXTRA_TOOLS: &str = "urlContext,codeExecution";

/// Recursively strip FSM-exploding schema keys from Gemini function declarations.
pub fn clean_gemini_schema(node: &Value) -> Value {
    match node {
        Value::Array(arr) => Value::Array(arr.iter().map(clean_gemini_schema).collect()),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if STRIP_SCHEMA_KEYS.contains(&k.as_str()) {
                    continue;
                }
                out.insert(k.clone(), clean_gemini_schema(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Parse `DIRAC_GEMINI_EXTRA_TOOLS` CSV (default: `urlContext,codeExecution`).
pub fn parse_extra_tools(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or(DEFAULT_EXTRA_TOOLS)
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Rewrite a Gemini `generateContent` JSON request body: strip FSM schema keys,
/// inject configured server-side tools, and set `includeServerSideToolInvocations`.
/// Returns `None` when `body` is not JSON or does not contain a `tools` array.
pub fn transform_gemini_request_body(body: &str, extra_tools: &[String]) -> Option<String> {
    if body.is_empty() {
        return None;
    }
    let mut j: Value = serde_json::from_str(body).ok()?;
    let tools = j.get_mut("tools")?.as_array_mut()?;

    for tool in tools.iter_mut() {
        if let Some(decls) = tool
            .get_mut("functionDeclarations")
            .and_then(Value::as_array_mut)
        {
            for decl in decls.iter_mut() {
                if let Some(obj) = decl.as_object_mut() {
                    if let Some(params) = obj.get("parameters").cloned() {
                        obj.insert("parameters".to_string(), clean_gemini_schema(&params));
                    }
                    if let Some(params_js) = obj.get("parametersJsonSchema").cloned() {
                        obj.insert(
                            "parametersJsonSchema".to_string(),
                            clean_gemini_schema(&params_js),
                        );
                    }
                }
            }
        }
    }

    for tool_name in extra_tools {
        let already_present = tools
            .iter()
            .any(|t| t.as_object().is_some_and(|m| m.contains_key(tool_name)));
        if !already_present {
            let mut obj = Map::new();
            obj.insert(tool_name.clone(), Value::Object(Map::new()));
            tools.push(Value::Object(obj));
        }
    }

    if !extra_tools.is_empty() {
        if let Some(root) = j.as_object_mut() {
            let cfg = root
                .entry("toolConfig".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if !cfg.is_object() {
                *cfg = Value::Object(Map::new());
            }
            if let Some(cfg_obj) = cfg.as_object_mut() {
                cfg_obj.insert(
                    "includeServerSideToolInvocations".to_string(),
                    Value::Bool(true),
                );
            }
        }
    }

    serde_json::to_string(&j).ok()
}

#[derive(Clone)]
struct AdapterState {
    client: reqwest::Client,
    upstream_base: String,
    extra_tools: Arc<Vec<String>>,
    ttfb_timeout: Duration,
}

/// Running loopback Gemini-4 HTTP proxy handle.
pub struct DiracProxyHandle {
    pub url: String,
    pub shutdown: CancellationToken,
}

fn bad_gateway(msg: String) -> Response {
    let body = json!({ "error": { "code": 502, "message": format!("[dirac-shim] upstream error: {msg}") } });
    let bytes = Bytes::from(body.to_string());
    let stream = futures_util::stream::once(async move { Ok::<Bytes, std::io::Error>(bytes) });
    Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .header("content-type", "application/json")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn proxy_handler(State(state): State<AdapterState>, req: axum::extract::Request) -> Response {
    let method = req.method().clone();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let req_headers: HeaderMap = req.headers().clone();

    let body_bytes: Bytes = match axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return bad_gateway(format!("read request body failed: {e}")),
    };

    let out_body: Bytes = if !body_bytes.is_empty() && method == axum::http::Method::POST {
        match std::str::from_utf8(&body_bytes) {
            Ok(txt) => match transform_gemini_request_body(txt, &state.extra_tools) {
                Some(rewritten) => Bytes::from(rewritten),
                None => body_bytes,
            },
            Err(_) => body_bytes,
        }
    } else {
        body_bytes
    };

    let target_url = format!("{}{}", state.upstream_base, path_and_query);
    let req_method = match reqwest::Method::from_bytes(method.as_str().as_bytes()) {
        Ok(m) => m,
        Err(e) => return bad_gateway(format!("invalid method: {e}")),
    };
    let mut builder = state.client.request(req_method, &target_url);
    for (name, val) in &req_headers {
        let lower = name.as_str();
        if lower == "host" || lower == "content-length" {
            continue;
        }
        builder = builder.header(name.as_str(), val.as_bytes());
    }
    if !out_body.is_empty() {
        builder = builder.body(out_body);
    }

    let upstream = match tokio::time::timeout(state.ttfb_timeout, builder.send()).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => return bad_gateway(e.to_string()),
        Err(_) => {
            return bad_gateway(format!(
                "TTFB timeout after {}ms",
                state.ttfb_timeout.as_millis()
            ));
        }
    };

    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut resp_builder = Response::builder().status(status);
    for (k, v) in upstream.headers() {
        let lower = k.as_str();
        if matches!(
            lower,
            "content-encoding" | "transfer-encoding" | "content-length"
        ) {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            resp_builder = resp_builder.header(hn, hv);
        }
    }

    let stream = upstream
        .bytes_stream()
        .map(|chunk| chunk.map_err(std::io::Error::other));
    resp_builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|e| bad_gateway(e.to_string()))
}

/// Start the loopback Gemini-4 HTTP adapter proxy on `127.0.0.1:0`.
pub async fn start_gemini_adapter(
    upstream_base_url: String,
    extra_tools: Vec<String>,
    ttfb_timeout_ms: u64,
    shutdown: CancellationToken,
) -> Result<DiracProxyHandle, String> {
    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| format!("dirac proxy client build failed: {e}"))?;
    let state = AdapterState {
        client,
        upstream_base: upstream_base_url.trim_end_matches('/').to_string(),
        extra_tools: Arc::new(extra_tools),
        ttfb_timeout: Duration::from_millis(ttfb_timeout_ms.max(1000)),
    };

    let app = Router::new().fallback(any(proxy_handler)).with_state(state);
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("dirac proxy bind failed: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("dirac proxy local_addr failed: {e}"))?;
    let url = format!("http://127.0.0.1:{}", local_addr.port());

    let token_clone = shutdown.clone();
    tokio::spawn(async move {
        let server = axum::serve(listener, app).with_graceful_shutdown(async move {
            token_clone.cancelled().await;
        });
        let _err_ignored = server.await.err();
    });

    Ok(DiracProxyHandle { url, shutdown })
}
