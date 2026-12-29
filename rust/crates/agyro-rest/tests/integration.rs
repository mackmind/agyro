//! Async loopback integration tests for `agyro-rest` using raw `TcpListener`
//! (explicit HTTP/1.1 framing, immune to Windows proxy/hyper quirks).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agyro_core::config::{RouteConfig, RouterConfig};
use agyro_core::usage::read_ledger_entries;
use agyro_rest::{
    call_rest, call_rest_hedged, create_gemini_cache, delete_gemini_cache,
    generate_with_gemini_cache, get_gemini_batch_status, record_colab_ccu_usage,
    run_gemini_cli_readonly, submit_gemini_batch, ColabCcuOptions, GeminiBatchOptions,
    GeminiBatchStatusOptions, GeminiCacheCreateOptions, GeminiCacheDeleteOptions,
    GeminiCacheGenerateOptions, GeminiCliOptions, HedgedRestOptions, RestCallOptions,
    RestProgressEvent, COLAB_GUIDANCE, DECISION_MARKER,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn read_http_request(stream: &mut TcpStream) -> (String, String, String, String) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            return (String::new(), String::new(), String::new(), String::new());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut content_len = 0usize;
    let mut lines = head.split("\r\n");
    let req_line = lines.next().unwrap_or("").to_string();
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse::<usize>().unwrap_or(0);
            }
        }
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    let body_str = String::from_utf8_lossy(&body[..body.len().min(content_len)]).into_owned();
    (method, path, head, body_str)
}

fn chunk_encode(body: &str) -> String {
    if body.is_empty() {
        return "0\r\n\r\n".to_string();
    }
    format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len())
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) {
    let mut resp = format!("HTTP/1.1 {status}\r\n");
    for (k, v) in extra_headers {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    if body.is_empty() {
        resp.push_str("Content-Length: 0\r\nConnection: close\r\n\r\n");
    } else {
        resp.push_str(&format!(
            "Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n{}",
            chunk_encode(body)
        ));
    }
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
}

fn test_route(id: &str, base_url: String) -> RouteConfig {
    RouteConfig {
        id: id.to_string(),
        enabled: Some(true),
        route_type: "openai_chat".to_string(),
        base_url: Some(base_url),
        api_key_env: Some("AGYRO_UNUSED_TEST_KEY".to_string()),
        model: "test-model".to_string(),
        ..Default::default()
    }
}

fn gemini_cfg(monthly_limit_usd: f64, colab_limit: f64) -> RouterConfig {
    RouterConfig {
        budgets: Some(json!({
            "gemini": {
                "pricingPer1M": {
                    "gemini-4-helium": { "input": 1.5, "output": 6.0, "cached": 0.075 }
                }
            }
        })),
        plan_limits: Some(json!({
            "googleCredits": { "monthlyLimitUsd": monthly_limit_usd, "warnAtPct": 80, "softBlockAtPct": 100, "plnRate": 4 },
            "geminiCli": { "enabled": true, "dailyLimit": 2, "warnAtPct": 80, "softBlockAtPct": 100 },
            "colabPro": { "enabled": true, "monthlyLimitCcu": colab_limit, "warnAtPct": 80, "softBlockAtPct": 100 },
            "geminiBatch": { "enabled": true, "discountFactor": 0.5 },
            "geminiCache": { "enabled": true, "defaultTtlSeconds": 1800, "maxTtlSeconds": 7200 }
        })),
        ..Default::default()
    }
}

#[tokio::test]
async fn sse_streaming_with_checkpoints_usage_and_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let (_m, _p, _h, _b) = read_http_request(&mut stream).await;
        let big = "a".repeat(2_200);
        let sse = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{big}\"}}}}]}}\n\n\
             data: {{\"choices\":[{{\"delta\":{{\"content\":\" ok\"}}}}],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":5}}}}\n\n\
             data: [DONE]\n\n"
        );
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-RateLimit-Remaining-Requests: 7\r\nX-RateLimit-Reset: 25\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(head.as_bytes()).await;
        // Split across two chunked frames to exercise streaming SSE path.
        let mid = sse.len() / 2;
        let c1 = format!("{:x}\r\n{}\r\n", mid, &sse[..mid]);
        let c2 = format!("{:x}\r\n{}\r\n0\r\n\r\n", sse.len() - mid, &sse[mid..]);
        let _ = stream.write_all(c1.as_bytes()).await;
        let _ = stream.flush().await;
        tokio::time::sleep(Duration::from_millis(15)).await;
        let _ = stream.write_all(c2.as_bytes()).await;
        let _ = stream.flush().await;
    });

    let events = Arc::new(Mutex::new(Vec::<RestProgressEvent>::new()));
    let ev_clone = Arc::clone(&events);
    let mut opts = RestCallOptions::new(test_route("r1", format!("http://{addr}")), "stream test");
    opts.api_key_override = Some("test-secret-key-12345".to_string());
    opts.on_progress = Some(Arc::new(move |ev| {
        if let Ok(mut guard) = ev_clone.lock() {
            guard.push(ev);
        }
    }));

    let res = call_rest(opts).await;
    assert!(res.ok, "expected ok, got {:?}", res);
    assert!(res.text.as_deref().unwrap().ends_with(" ok"));
    assert_eq!(res.text.as_deref().unwrap().len(), 2_203);
    assert_eq!(res.usage.as_ref().unwrap().prompt_tokens, 10);
    assert_eq!(res.usage.as_ref().unwrap().completion_tokens, 5);
    assert!(res.ttft_ms.is_some());
    let rl = res.rate_limit_headers.unwrap();
    assert_eq!(
        rl.get("x-ratelimit-remaining-requests").map(String::as_str),
        Some("7")
    );
    assert_eq!(rl.get("x-ratelimit-reset").map(String::as_str), Some("25"));

    let captured = events.lock().unwrap();
    assert!(captured
        .iter()
        .any(|e| matches!(e, RestProgressEvent::Text { .. })));
    assert!(captured
        .iter()
        .any(|e| matches!(e, RestProgressEvent::Checkpoint { .. })));
}

#[tokio::test]
async fn sniffs_mislabeled_sse_in_json_response() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = read_http_request(&mut stream).await;
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"sniffed \"}}]}\n\
                    data: {\"choices\":[{\"delta\":{\"content\":\"sse\"}}]}\n\
                    data: [DONE]\n";
        write_http_response(
            &mut stream,
            "200 OK",
            &[("Content-Type", "application/json")],
            body,
        )
        .await;
    });

    let mut opts = RestCallOptions::new(test_route("r-sniff", format!("http://{addr}")), "hi");
    opts.api_key_override = Some("k-1234567890".to_string());
    let res = call_rest(opts).await;
    assert!(res.ok, "{res:?}");
    assert_eq!(res.text.as_deref(), Some("sniffed sse"));
}

#[tokio::test]
async fn streaming_stall_timeout_returns_partial_text_redacted() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let secret = "super-secret-api-token-999";
    let secret_srv = secret.to_string();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = read_http_request(&mut stream).await;
        let chunk = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"partial {secret_srv}\"}}}}]}}\n\n"
        );
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        let framed = format!("{:x}\r\n{chunk}\r\n", chunk.len());
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(framed.as_bytes()).await;
        let _ = stream.flush().await;
        // Hang silently to trigger stall watchdog.
        tokio::time::sleep(Duration::from_secs(5)).await;
    });

    let mut opts = RestCallOptions::new(test_route("r-stall", format!("http://{addr}")), "hi");
    opts.api_key_override = Some(secret.to_string());
    opts.stall_timeout_ms = 250;
    let res = call_rest(opts).await;
    assert!(!res.ok);
    assert_eq!(res.reason_type.as_deref(), Some("stall"));
    let partial = res.partial_text.unwrap_or_default();
    assert!(partial.contains("partial"));
    assert!(
        !partial.contains(secret),
        "secret leaked in partial_text: {partial}"
    );
    assert!(partial.contains("[REDACTED]"));
}

#[tokio::test]
async fn http_400_strips_reasoning_effort_before_stream_options() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = Arc::clone(&bodies);
    tokio::spawn(async move {
        for attempt in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (_m, _p, _h, body_str) = read_http_request(&mut stream).await;
            if let Ok(v) = serde_json::from_str::<Value>(&body_str) {
                bodies_srv.lock().unwrap().push(v);
            }
            if attempt == 0 {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    &[("Content-Type", "application/json")],
                    "{\"error\":\"unsupported parameter: reasoning_effort\"}",
                )
                .await;
            } else {
                write_http_response(
                    &mut stream,
                    "200 OK",
                    &[("Content-Type", "application/json")],
                    "{\"choices\":[{\"message\":{\"content\":\"recovered\"}}]}",
                )
                .await;
            }
        }
    });

    let mut opts = RestCallOptions::new(test_route("r-400", format!("http://{addr}")), "hi");
    opts.api_key_override = Some("k-1234567890".to_string());
    let res = call_rest(opts).await;
    assert!(res.ok, "{res:?}");
    assert_eq!(res.text.as_deref(), Some("recovered"));

    let seen = bodies.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].get("reasoning_effort").is_some());
    assert!(seen[0].get("stream_options").is_some());
    assert!(seen[1].get("reasoning_effort").is_none());
    assert!(
        seen[1].get("stream_options").is_some(),
        "must preserve stream_options"
    );
}

#[tokio::test]
async fn http_429_401_404_and_decision_marker_classification() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let cases = [
            ("429 Too Many Requests", vec![("Retry-After", "18")], "{\"error\":\"slow down\"}"),
            ("401 Unauthorized", vec![], "{\"error\":\"bad key secret-value-xyz\"}"),
            ("404 Not Found", vec![], "{\"error\":\"model not found\"}"),
            (
                "200 OK",
                vec![("Content-Type", "application/json")],
                "{\"choices\":[{\"message\":{\"content\":\"[WYMAGANA DECYZJA SUBAGENTA]: choose A or B\"}}]}",
            ),
        ];
        for (status, hdrs, body) in cases {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await;
            write_http_response(&mut stream, status, &hdrs, body).await;
        }
    });

    let base = format!("http://{addr}");

    let mut o1 = RestCallOptions::new(test_route("r1", base.clone()), "hi");
    o1.api_key_override = Some("secret-value-xyz".into());
    let r1 = call_rest(o1).await;
    assert_eq!(r1.limit_kind.as_deref(), Some("rate_limit"));
    assert_eq!(
        r1.rate_limit_headers
            .unwrap()
            .get("retry-after")
            .map(String::as_str),
        Some("18")
    );

    let mut o2 = RestCallOptions::new(test_route("r2", base.clone()), "hi");
    o2.api_key_override = Some("secret-value-xyz".into());
    let r2 = call_rest(o2).await;
    assert_eq!(r2.limit_kind.as_deref(), Some("auth_expired"));
    assert!(!r2
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("secret-value-xyz"));

    let mut o3 = RestCallOptions::new(test_route("r3", base.clone()), "hi");
    o3.api_key_override = Some("secret-value-xyz".into());
    let r3 = call_rest(o3).await;
    assert_eq!(r3.limit_kind.as_deref(), Some("model_unavailable"));

    let mut o4 = RestCallOptions::new(test_route("r4", base), "hi");
    o4.api_key_override = Some("secret-value-xyz".into());
    let r4 = call_rest(o4).await;
    assert!(r4.ok);
    assert!(r4.needs_decision);
    assert!(r4
        .text
        .as_deref()
        .unwrap_or("")
        .starts_with(DECISION_MARKER));
}

#[tokio::test]
async fn hedged_rest_picks_fast_secondary_and_cancels_slow_primary() {
    let slow_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_addr = slow_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = slow_listener.accept().await.unwrap();
        let _ = read_http_request(&mut stream).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        write_http_response(
            &mut stream,
            "200 OK",
            &[("Content-Type", "application/json")],
            "{\"choices\":[{\"message\":{\"content\":\"slow\"}}]}",
        )
        .await;
    });

    let fast_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fast_addr = fast_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = fast_listener.accept().await.unwrap();
        let _ = read_http_request(&mut stream).await;
        write_http_response(
            &mut stream,
            "200 OK",
            &[("Content-Type", "application/json")],
            "{\"choices\":[{\"message\":{\"content\":\"fast-secondary\"}}]}",
        )
        .await;
    });

    let mut opts = HedgedRestOptions::new(
        vec![
            test_route("primary", format!("http://{slow_addr}")),
            test_route("secondary", format!("http://{fast_addr}")),
        ],
        "race",
    );
    opts.hedge_delay_ms = 120;
    opts.call.api_key_override = Some("hedge-key-12345".to_string());

    let res = call_rest_hedged(opts).await;
    assert!(res.ok, "{res:?}");
    assert!(res.hedged);
    assert_eq!(res.text.as_deref(), Some("fast-secondary"));
    assert_eq!(res.route.as_ref().map(|r| r.id.as_str()), Some("secondary"));
}

#[tokio::test]
async fn skipped_when_key_missing_or_local_health_offline() {
    let mut r = test_route("missing", "http://127.0.0.1:1".to_string());
    r.api_key_env = Some("AGYRO_DEFINITELY_MISSING_KEY_XYZ".to_string());
    let res = call_rest(RestCallOptions::new(r, "hi")).await;
    assert!(!res.ok);
    assert!(res.skipped);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener); // Port is closed.

    let mut offline_route = test_route("offline", format!("http://{addr}"));
    offline_route
        .extra
        .insert("localHealthCheck".to_string(), json!(true));
    let mut opts = RestCallOptions::new(offline_route, "hi");
    opts.api_key_override = Some("local-key-12345".to_string());
    let res2 = call_rest(opts).await;
    assert!(!res2.ok);
    assert!(res2.skipped);
    assert!(res2.reason.unwrap_or_default().contains("offline"));
}

#[tokio::test]
async fn gemini_pro_batch_cache_cli_and_colab_actions() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = tmp.path().join("usage-ledger.jsonl");
    let blocked_ledger = tmp.path().join("blocked-ledger.jsonl");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let (method, path, head, body) = read_http_request(&mut stream).await;
            if method.is_empty() {
                continue;
            }
            hits_srv.fetch_add(1, Ordering::SeqCst);
            assert!(
                head.to_ascii_lowercase()
                    .contains("x-goog-api-key: test-gem-key"),
                "missing x-goog-api-key header: {head}"
            );
            let resp = match (method.as_str(), path.as_str()) {
                ("POST", "/v1beta/models/gemini-4-helium:batchGenerateContent") => {
                    json!({ "name": "batches/b-1" })
                }
                ("GET", "/v1beta/batches/b-1") => {
                    json!({ "name": "batches/b-1", "state": "SUCCEEDED" })
                }
                ("POST", "/v1beta/cachedContents") => {
                    let req_json: Value = serde_json::from_str(&body).unwrap_or_default();
                    assert_eq!(req_json.get("ttl").and_then(Value::as_str), Some("7200s"));
                    json!({ "name": "cachedContents/c-1", "ttl": "7200s" })
                }
                ("POST", "/v1beta/models/gemini-4-helium:generateContent") => {
                    json!({
                        "candidates": [{ "content": { "parts": [{ "text": "hello cached" }] } }],
                        "usageMetadata": {
                            "promptTokenCount": 1000,
                            "cachedContentTokenCount": 600,
                            "candidatesTokenCount": 100
                        }
                    })
                }
                ("DELETE", "/v1beta/cachedContents/c-1") => json!({}),
                _ => {
                    write_http_response(
                        &mut stream,
                        "404 Not Found",
                        &[("Content-Type", "application/json")],
                        "{\"error\":{\"message\":\"not found\"}}",
                    )
                    .await;
                    continue;
                }
            };
            write_http_response(
                &mut stream,
                "200 OK",
                &[("Content-Type", "application/json")],
                &resp.to_string(),
            )
            .await;
        }
    });

    let base_url = format!("http://{addr}");
    let cfg = gemini_cfg(10.0, 10.0);

    // 1. Unavailable when key missing (empty override avoids global env mutation)
    let mut no_key_opts = GeminiBatchOptions::new(
        cfg.clone(),
        vec![json!({ "inputTokens": 100, "outputTokens": 0 })],
    );
    no_key_opts.base_url = Some(base_url.clone());
    no_key_opts.api_key_override = Some(String::new());
    let unavail = submit_gemini_batch(no_key_opts).await;
    assert!(!unavail.ok);
    assert!(unavail.unavailable);
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 2. Pre-flight guardrail refusal ($0.75 > $0.50 limit) never hits HTTP
    let blocked_cfg = gemini_cfg(0.5, 10.0);
    let mut blk_opts = GeminiBatchOptions::new(
        blocked_cfg,
        vec![json!({ "inputTokens": 1_000_000, "outputTokens": 0 })],
    );
    blk_opts.ledger_path = Some(blocked_ledger.clone());
    blk_opts.base_url = Some(base_url.clone());
    blk_opts.api_key_override = Some("test-gem-key".to_string());
    let refused = submit_gemini_batch(blk_opts).await;
    assert!(!refused.ok);
    assert!(refused.blocked);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(read_ledger_entries(Some(&blocked_ledger)).is_empty());

    // 3. Batch submit (50% discount: 1M * $1.5 / 1M * 0.5 = $0.75)
    let mut batch_opts = GeminiBatchOptions::new(
        cfg.clone(),
        vec![json!({ "inputTokens": 1_000_000, "outputTokens": 0 })],
    );
    batch_opts.ledger_path = Some(ledger.clone());
    batch_opts.base_url = Some(base_url.clone());
    batch_opts.api_key_override = Some("test-gem-key".to_string());
    let batch = submit_gemini_batch(batch_opts).await;
    assert!(batch.ok, "{batch:?}");
    assert_eq!(batch.name.as_deref(), Some("batches/b-1"));
    assert!((batch.cost_usd.unwrap() - 0.75).abs() < 1e-6);

    // 4. Batch status
    let status = get_gemini_batch_status(GeminiBatchStatusOptions {
        name: "batches/b-1".to_string(),
        base_url: Some(base_url.clone()),
        api_key_override: Some("test-gem-key".to_string()),
    })
    .await;
    assert!(status.ok);
    assert_eq!(
        status.data.unwrap().get("state").and_then(Value::as_str),
        Some("SUCCEEDED")
    );

    // 5. Cache create (TTL clamped to 7200s)
    let mut cc_opts = GeminiCacheCreateOptions::new(
        cfg.clone(),
        json!([{ "role": "user", "parts": [{ "text": "ctx" }] }]),
    );
    cc_opts.ttl_seconds = Some(999_999);
    cc_opts.ledger_path = Some(ledger.clone());
    cc_opts.base_url = Some(base_url.clone());
    cc_opts.api_key_override = Some("test-gem-key".to_string());
    let created = create_gemini_cache(cc_opts).await;
    assert!(created.ok, "{created:?}");
    assert_eq!(created.ttl_seconds, Some(7200));
    assert_eq!(created.name.as_deref(), Some("cachedContents/c-1"));

    // 6. Cache generate (600 cached tokens logged)
    let mut cg_opts = GeminiCacheGenerateOptions::new(cfg.clone(), "question");
    cg_opts.cached_content = Some("cachedContents/c-1".to_string());
    cg_opts.ledger_path = Some(ledger.clone());
    cg_opts.base_url = Some(base_url.clone());
    cg_opts.api_key_override = Some("test-gem-key".to_string());
    let gen = generate_with_gemini_cache(cg_opts).await;
    assert!(gen.ok, "{gen:?}");
    assert_eq!(gen.text.as_deref(), Some("hello cached"));
    assert_eq!(gen.cached_tokens, Some(600));

    // 7. Cache delete
    let del = delete_gemini_cache(GeminiCacheDeleteOptions {
        name: "cachedContents/c-1".to_string(),
        base_url: Some(base_url),
        api_key_override: Some("test-gem-key".to_string()),
    })
    .await;
    assert!(del.ok);
    assert!(del.deleted);

    // 8. CLI unavailable when binary does not exist
    let mut cli_opts = GeminiCliOptions::new(cfg.clone(), "ping");
    cli_opts.bin_override = Some("agyro-nonexistent-gemini-bin-xyz".to_string());
    cli_opts.ledger_path = Some(ledger.clone());
    let cli_missing = run_gemini_cli_readonly(cli_opts).await;
    assert!(!cli_missing.ok);
    assert!(cli_missing.unavailable);

    // 9. Colab CCU logging (30 min T4 = 0.98 CCU) + hard block over 10 CCU
    let mut colab_ok = ColabCcuOptions::new(cfg.clone());
    colab_ok.gpu = "T4".to_string();
    colab_ok.minutes = 30.0;
    colab_ok.ledger_path = Some(ledger.clone());
    let c1 = record_colab_ccu_usage(colab_ok);
    assert!(c1.ok);
    assert!((c1.ccu_used.unwrap() - 0.98).abs() < 1e-9);
    assert_eq!(c1.guidance.as_deref(), Some(COLAB_GUIDANCE));

    let mut colab_blk = ColabCcuOptions::new(cfg);
    colab_blk.gpu = "A100".to_string();
    colab_blk.ccu = Some(100.0);
    colab_blk.ledger_path = Some(ledger.clone());
    let c2 = record_colab_ccu_usage(colab_blk);
    assert!(!c2.ok);
    assert!(c2.blocked);

    // Verify ledger entries: batch + cache + colab (blocked not written)
    let entries = read_ledger_entries(Some(&ledger));
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].kind.as_deref(), Some("gemini_batch"));
    assert_eq!(entries[1].kind.as_deref(), Some("gemini_cache"));
    assert_eq!(entries[2].kind.as_deref(), Some("colab_ccu"));
}

#[tokio::test]
async fn http_502_retries_once_and_recovers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for attempt in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await;
            if attempt == 0 {
                write_http_response(
                    &mut stream,
                    "502 Bad Gateway",
                    &[("Content-Type", "application/json")],
                    "{\"error\":\"transient\"}",
                )
                .await;
            } else {
                write_http_response(
                    &mut stream,
                    "200 OK",
                    &[("Content-Type", "application/json")],
                    "{\"choices\":[{\"message\":{\"content\":\"after-502\"}}]}",
                )
                .await;
            }
        }
    });

    let mut opts = RestCallOptions::new(test_route("r-502", format!("http://{addr}")), "retry");
    opts.api_key_override = Some("k-1234567890".to_string());
    let res = call_rest(opts).await;
    assert!(res.ok, "{res:?}");
    assert_eq!(res.text.as_deref(), Some("after-502"));
}

#[tokio::test]
async fn hedged_rest_fast_primary_skips_secondary() {
    let fast_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fast_addr = fast_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = fast_listener.accept().await.unwrap();
        let _ = read_http_request(&mut stream).await;
        write_http_response(
            &mut stream,
            "200 OK",
            &[("Content-Type", "application/json")],
            "{\"choices\":[{\"message\":{\"content\":\"fast-primary\"}}]}",
        )
        .await;
    });

    let sec_hits = Arc::new(AtomicUsize::new(0));
    let sec_hits_srv = Arc::clone(&sec_hits);
    let sec_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sec_addr = sec_listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = sec_listener.accept().await {
            sec_hits_srv.fetch_add(1, Ordering::SeqCst);
            let _ = read_http_request(&mut stream).await;
            write_http_response(
                &mut stream,
                "200 OK",
                &[("Content-Type", "application/json")],
                "{\"choices\":[{\"message\":{\"content\":\"secondary\"}}]}",
            )
            .await;
        }
    });

    let mut opts = HedgedRestOptions::new(
        vec![
            test_route("primary", format!("http://{fast_addr}")),
            test_route("secondary", format!("http://{sec_addr}")),
        ],
        "fast",
    );
    opts.hedge_delay_ms = 500;
    opts.call.api_key_override = Some("k-1234567890".to_string());
    let res = call_rest_hedged(opts).await;
    assert!(res.ok, "{res:?}");
    assert!(!res.hedged);
    assert_eq!(res.text.as_deref(), Some("fast-primary"));
    assert_eq!(res.route.as_ref().map(|r| r.id.as_str()), Some("primary"));
    assert_eq!(sec_hits.load(Ordering::SeqCst), 0);
}
