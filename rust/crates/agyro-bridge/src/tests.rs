use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

fn env_from(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |name: &str| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_string())
    }
}

#[test]
fn build_url_without_token_config_keeps_base() {
    let env = env_from(&[]);
    let url = build_url("https://example.com/mcp?x=1", &env).unwrap();
    assert_eq!(url.as_str(), "https://example.com/mcp?x=1");
}

#[test]
fn build_url_sets_query_token() {
    let env = env_from(&[
        ("MCP_QUERY_TOKEN_PARAM", "token"),
        ("MCP_QUERY_TOKEN_ENV", "MY_TOKEN"),
        ("MY_TOKEN", "abc 123"),
    ]);
    let url = build_url("https://example.com/mcp", &env).unwrap();
    assert_eq!(url.as_str(), "https://example.com/mcp?token=abc+123");
}

#[test]
fn build_url_replaces_existing_query_param_in_place() {
    let env = env_from(&[
        ("MCP_QUERY_TOKEN_PARAM", "token"),
        ("MCP_QUERY_TOKEN_ENV", "MY_TOKEN"),
        ("MY_TOKEN", "new"),
    ]);
    let url = build_url("https://example.com/mcp?token=old&x=1&token=dup", &env).unwrap();
    assert_eq!(url.as_str(), "https://example.com/mcp?token=new&x=1");
}

#[test]
fn build_url_requires_both_param_and_env_names() {
    let env = env_from(&[("MCP_QUERY_TOKEN_PARAM", "token")]);
    let url = build_url("https://example.com/mcp", &env).unwrap();
    assert_eq!(url.as_str(), "https://example.com/mcp");
}

#[test]
fn build_url_skips_missing_token_env() {
    let env = env_from(&[
        ("MCP_QUERY_TOKEN_PARAM", "token"),
        ("MCP_QUERY_TOKEN_ENV", "MISSING"),
    ]);
    let url = build_url("https://example.com/mcp", &env).unwrap();
    assert_eq!(url.as_str(), "https://example.com/mcp");
}

#[test]
fn base_headers_defaults() {
    let env = env_from(&[]);
    let headers = base_headers(&env);
    assert_eq!(headers.get("content-type").unwrap(), "application/json");
    assert_eq!(
        headers.get("accept").unwrap(),
        "application/json, text/event-stream"
    );
    assert!(headers.get("authorization").is_none());
}

#[test]
fn base_headers_adds_auth_with_prefix() {
    let env = env_from(&[
        ("MCP_AUTH_HEADER_NAME", "Authorization"),
        ("MCP_AUTH_PREFIX", "Bearer "),
        ("MCP_AUTH_ENV", "TOKEN"),
        ("TOKEN", "s3cret"),
    ]);
    let headers = base_headers(&env);
    assert_eq!(headers.get("authorization").unwrap(), "Bearer s3cret");
}

#[test]
fn base_headers_adds_auth_without_prefix() {
    let env = env_from(&[
        ("MCP_AUTH_HEADER_NAME", "X-Api-Key"),
        ("MCP_AUTH_ENV", "TOKEN"),
        ("TOKEN", "s3cret"),
    ]);
    let headers = base_headers(&env);
    assert_eq!(headers.get("x-api-key").unwrap(), "s3cret");
}

#[test]
fn base_headers_skips_missing_auth_env() {
    let env = env_from(&[
        ("MCP_AUTH_HEADER_NAME", "X-Api-Key"),
        ("MCP_AUTH_ENV", "MISSING"),
    ]);
    let headers = base_headers(&env);
    assert!(headers.get("x-api-key").is_none());
}

#[test]
fn parse_sse_basic_events() {
    let sse = "event: message\ndata: {\"a\":1}\n\ndata:{\"b\":2}\n\n";
    let parsed = parse_sse(sse);
    assert_eq!(parsed, vec![json!({"a": 1}), json!({"b": 2})]);
}

#[test]
fn parse_sse_crlf_and_multiline_data() {
    let sse = "data: {\"a\":\r\ndata: 1}\r\n\r\ndata: [1,2]\r\n\r\n";
    let parsed = parse_sse(sse);
    assert_eq!(parsed, vec![json!({"a": 1}), json!([1, 2])]);
}

#[test]
fn parse_sse_ignores_non_json_and_non_data_lines() {
    let sse = ": comment\n\nevent: ping\n\ndata: not-json\n\ndata: {\"ok\":true}\n\n";
    let parsed = parse_sse(sse);
    assert_eq!(parsed, vec![json!({"ok": true})]);
}

#[test]
fn parse_sse_skips_empty_data() {
    let sse = "data:\n\ndata:   \n\ndata: 5\n\n";
    let parsed = parse_sse(sse);
    assert_eq!(parsed, vec![json!(5)]);
}

#[test]
fn parse_sse_empty_text() {
    assert!(parse_sse("").is_empty());
}

#[test]
fn error_message_respects_id_presence() {
    assert!(build_error_message(None, "boom").is_none());
    assert!(build_error_message(Some(&Value::Null), "boom").is_none());
    let value = build_error_message(Some(&json!(7)), "boom").unwrap();
    assert_eq!(
        serde_json::to_string(&value).unwrap(),
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"error\":{\"code\":-32000,\"message\":\"boom\"}}"
    );
}

#[derive(Debug)]
struct RecordedRequest {
    method: String,
    session_id: Option<String>,
    protocol_version: Option<String>,
    authorization: Option<String>,
    content_type: Option<String>,
    query: Option<String>,
    body: Option<Value>,
}

#[derive(Default)]
struct MockState {
    requests: Vec<RecordedRequest>,
}

type SharedState = Arc<Mutex<MockState>>;

// Emit RFC 9112 chunked encoding for non-empty bodies: on this Windows host,
// loopback HTTP/1.1 responses using Content-Length have that header rewritten
// to `transfer-encoding: chunked` without re-encoding the body.
fn encode_chunked(body: &str) -> String {
    if body.is_empty() {
        return "0\r\n\r\n".to_string();
    }
    format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len())
}

fn http_response(status: &str, headers: &[(&str, &str)], body: &str) -> Vec<u8> {
    let mut raw = if body.is_empty() {
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n")
    } else {
        format!("HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n")
    };
    for (name, value) in headers {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    raw.push_str("\r\n");
    if !body.is_empty() {
        raw.push_str(&encode_chunked(body));
    }
    raw.into_bytes()
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

async fn read_http_request(
    stream: &mut TcpStream,
) -> Option<(String, Option<String>, HeaderMap, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = find_header_end(&buf) {
            break end;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end - 4]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?;
    let query = target.split_once('?').map(|(_, q)| q.to_string());

    let mut headers = HeaderMap::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let trimmed = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = trimmed.parse::<usize>().unwrap_or(0);
            }
            if let (Ok(h_name), Ok(h_val)) = (
                HeaderName::from_bytes(name.trim().as_bytes()),
                HeaderValue::from_str(trimmed),
            ) {
                headers.insert(h_name, h_val);
            }
        }
    }

    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);
    Some((method, query, headers, body))
}

fn handle_mock_request(
    state: &SharedState,
    method: String,
    query: Option<String>,
    headers: &HeaderMap,
    body: &[u8],
) -> Vec<u8> {
    if method == "DELETE" {
        let mut guard = state.lock().unwrap();
        guard.requests.push(RecordedRequest {
            method,
            session_id: header_string(headers, "mcp-session-id"),
            protocol_version: header_string(headers, "mcp-protocol-version"),
            authorization: header_string(headers, "authorization"),
            content_type: header_string(headers, "content-type"),
            query,
            body: None,
        });
        drop(guard);
        return http_response("200 OK", &[], "");
    }

    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let rpc_method = parsed
        .as_ref()
        .and_then(|value| value.get("method"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut guard = state.lock().unwrap();
    guard.requests.push(RecordedRequest {
        method,
        session_id: header_string(headers, "mcp-session-id"),
        protocol_version: header_string(headers, "mcp-protocol-version"),
        authorization: header_string(headers, "authorization"),
        content_type: header_string(headers, "content-type"),
        query,
        body: parsed,
    });
    drop(guard);

    match rpc_method.as_str() {
        "initialize" => http_response(
            "200 OK",
            &[
                ("content-type", "application/json"),
                ("mcp-session-id", "sess-abc"),
            ],
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"mock","version":"1.0"}}}"#,
        ),
        "notifications/initialized" => http_response("202 Accepted", &[], ""),
        "tools/list" => {
            let sse = concat!(
                "event: message\n",
                "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{\"level\":\"info\",\"data\":\"listing\"}}\n",
                "\n",
                "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"echo\"}]}}\n",
                "\n"
            );
            http_response("200 OK", &[("content-type", "text/event-stream")], sse)
        }
        "get_fail" => http_response(
            "500 Internal Server Error",
            &[("content-type", "text/plain")],
            &"E".repeat(250),
        ),
        "no_content" => http_response("204 No Content", &[], ""),
        "batch" => http_response(
            "200 OK",
            &[("content-type", "application/json")],
            r#"[{"jsonrpc":"2.0","id":3,"result":{"ok":true}},{"jsonrpc":"2.0","id":4,"result":{"ok":false}}]"#,
        ),
        "bad_json" => http_response(
            "200 OK",
            &[("content-type", "application/json")],
            "not json {",
        ),
        _ => http_response(
            "404 Not Found",
            &[("content-type", "application/json")],
            r#"{"error":"not found"}"#,
        ),
    }
}

async fn spawn_mock() -> (String, SharedState, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state: SharedState = Arc::new(Mutex::new(MockState::default()));
    let server_state = state.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let state = server_state.clone();
            tokio::spawn(async move {
                if let Some((method, query, headers, body)) = read_http_request(&mut stream).await {
                    let resp = handle_mock_request(&state, method, query, &headers, &body);
                    let _ = stream.write_all(&resp).await;
                    let _ = stream.flush().await;
                    let _ = stream.shutdown().await;
                }
            });
        }
    });
    (format!("http://{addr}/mcp"), state, handle)
}

#[tokio::test]
async fn bridge_forwards_initialize_sse_and_deletes_session() {
    let (base_url, state, server) = spawn_mock().await;
    let env = |name: &str| -> Option<String> {
        match name {
            "MCP_AUTH_HEADER_NAME" => Some("Authorization".to_string()),
            "MCP_AUTH_PREFIX" => Some("Bearer ".to_string()),
            "MCP_AUTH_ENV" => Some("MOCK_TOKEN".to_string()),
            "MOCK_TOKEN" => Some("s3cret".to_string()),
            "MCP_QUERY_TOKEN_PARAM" => Some("token".to_string()),
            "MCP_QUERY_TOKEN_ENV" => Some("QUERY_TOKEN".to_string()),
            "QUERY_TOKEN" => Some("qtoken".to_string()),
            _ => None,
        }
    };
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
        "\n",
        "this is not json\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n"
    );
    let reader = tokio::io::BufReader::new(input.as_bytes());
    let mut output: Vec<u8> = Vec::new();
    run_bridge(reader, &mut output, &base_url, &env)
        .await
        .unwrap();

    let stdout = String::from_utf8(output).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "stdout: {stdout}");
    let first: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(first["result"]["protocolVersion"], "2025-03-26");
    let second: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(second["method"], "notifications/message");
    let third: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(third["id"], 2);
    assert_eq!(third["result"]["tools"][0]["name"], "echo");

    let guard = state.lock().unwrap();
    let methods: Vec<&str> = guard.requests.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, vec!["POST", "POST", "POST", "DELETE"]);
    assert_eq!(guard.requests[0].query.as_deref(), Some("token=qtoken"));
    assert_eq!(
        guard.requests[0].content_type.as_deref(),
        Some("application/json")
    );
    assert_eq!(
        guard.requests[0].authorization.as_deref(),
        Some("Bearer s3cret")
    );
    assert!(guard.requests[0].session_id.is_none());
    assert!(guard.requests[0].protocol_version.is_none());
    assert_eq!(
        guard.requests[0].body.as_ref().unwrap()["method"],
        "initialize"
    );
    let notification = &guard.requests[1];
    assert_eq!(notification.session_id.as_deref(), Some("sess-abc"));
    assert_eq!(notification.protocol_version.as_deref(), Some("2025-03-26"));
    assert_eq!(
        notification.body.as_ref().unwrap()["method"],
        "notifications/initialized"
    );
    let tools = &guard.requests[2];
    assert_eq!(tools.session_id.as_deref(), Some("sess-abc"));
    assert_eq!(tools.protocol_version.as_deref(), Some("2025-03-26"));
    let delete = &guard.requests[3];
    assert_eq!(delete.session_id.as_deref(), Some("sess-abc"));
    assert!(delete.protocol_version.is_none());
    assert_eq!(delete.authorization.as_deref(), Some("Bearer s3cret"));
    server.abort();
}

#[tokio::test]
async fn bridge_handles_http_errors_batch_rows_and_invalid_json() {
    let (base_url, state, server) = spawn_mock().await;
    let env = |_name: &str| -> Option<String> { None };
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"get_fail\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"no_content\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"no_content\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":12,\"method\":\"batch\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"bad_json\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":13,\"method\":\"bad_json\"}\n"
    );
    let reader = tokio::io::BufReader::new(input.as_bytes());
    let mut output: Vec<u8> = Vec::new();
    run_bridge(reader, &mut output, &base_url, &env)
        .await
        .unwrap();

    let stdout = String::from_utf8(output).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 4, "stdout: {stdout}");
    let http_error: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(http_error["id"], 10);
    assert_eq!(http_error["error"]["code"], -32000);
    assert_eq!(http_error["error"]["message"], "HTTP 500");
    let batch_first: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(batch_first["id"], 3);
    let batch_second: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(batch_second["id"], 4);
    let invalid_json: Value = serde_json::from_str(lines[3]).unwrap();
    assert_eq!(invalid_json["id"], 13);
    assert_eq!(invalid_json["error"]["code"], -32000);
    assert_eq!(invalid_json["error"]["message"], "invalid JSON response");

    let guard = state.lock().unwrap();
    let methods: Vec<&str> = guard.requests.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(
        methods,
        vec!["POST", "POST", "POST", "POST", "POST", "POST"]
    );
    server.abort();
}

#[tokio::test]
async fn bridge_reports_network_error_and_skips_null_id() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let base_url = format!("http://{addr}/mcp");
    let env = |_name: &str| -> Option<String> { None };
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\"}\n"
    );
    let reader = tokio::io::BufReader::new(input.as_bytes());
    let mut output: Vec<u8> = Vec::new();
    run_bridge(reader, &mut output, &base_url, &env)
        .await
        .unwrap();

    let stdout = String::from_utf8(output).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1);
    let error: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(error["id"], 7);
    assert_eq!(error["error"]["code"], -32000);
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("network error: "));
}
