use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use url::Url;

#[tokio::main]
async fn main() {
    let base_url = match std::env::var("MCP_TARGET_URL") {
        Ok(value) if !value.is_empty() => value,
        _ => {
            eprintln!("[env-http-bridge] MCP_TARGET_URL is required");
            std::process::exit(2);
        }
    };
    let reader = tokio::io::BufReader::new(tokio::io::stdin());
    let mut writer = tokio::io::stdout();
    if let Err(error) = run_bridge(reader, &mut writer, &base_url, &read_env).await {
        eprintln!("[env-http-bridge] {error}");
        std::process::exit(1);
    }
}

fn read_env(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

fn build_url(base: &str, get_env: &impl Fn(&str) -> Option<String>) -> anyhow::Result<Url> {
    let mut url = Url::parse(base)?;
    let param = get_env("MCP_QUERY_TOKEN_PARAM");
    let env_name = get_env("MCP_QUERY_TOKEN_ENV");
    if let (Some(param), Some(env_name)) = (param, env_name) {
        match get_env(&env_name) {
            None => eprintln!("[env-http-bridge] env var {env_name} is not set"),
            Some(value) => set_query_param(&mut url, &param, &value),
        }
    }
    Ok(url)
}

fn set_query_param(url: &mut Url, name: &str, value: &str) {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut replaced = false;
    for (key, existing) in url.query_pairs() {
        if key == name {
            if !replaced {
                pairs.push((key.into_owned(), value.to_string()));
                replaced = true;
            }
        } else {
            pairs.push((key.into_owned(), existing.into_owned()));
        }
    }
    if !replaced {
        pairs.push((name.to_string(), value.to_string()));
    }
    url.query_pairs_mut().clear().extend_pairs(pairs);
}

fn base_headers(get_env: &impl Fn(&str) -> Option<String>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/event-stream"),
    );
    let name = get_env("MCP_AUTH_HEADER_NAME");
    let env_name = get_env("MCP_AUTH_ENV");
    if let (Some(name), Some(env_name)) = (name, env_name) {
        match get_env(&env_name) {
            None => eprintln!("[env-http-bridge] env var {env_name} is not set"),
            Some(value) => {
                let prefix = get_env("MCP_AUTH_PREFIX").unwrap_or_default();
                add_auth_header(&mut headers, &name, &format!("{prefix}{value}"));
            }
        }
    }
    headers
}

fn add_auth_header(headers: &mut HeaderMap, name: &str, value: &str) {
    match (
        HeaderName::from_bytes(name.as_bytes()),
        HeaderValue::from_str(value),
    ) {
        (Ok(name), Ok(value)) => {
            headers.insert(name, value);
        }
        _ => eprintln!("[env-http-bridge] invalid auth header"),
    }
}

fn parse_sse(text: &str) -> Vec<Value> {
    let mut messages = Vec::new();
    for block in split_sse_blocks(text) {
        let mut data_lines: Vec<&str> = Vec::new();
        for line in split_sse_lines(block) {
            if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
            }
        }
        if data_lines.is_empty() {
            continue;
        }
        let data = data_lines.join("\n");
        if data.is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(&data) {
            messages.push(value);
        }
    }
    messages
}

fn split_sse_blocks(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut blocks = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        if let Some(len) = sse_separator_len(bytes, index) {
            blocks.push(&text[start..index]);
            start = index + len;
            index = start;
        } else {
            index += 1;
        }
    }
    blocks.push(&text[start..]);
    blocks
}

fn sse_separator_len(bytes: &[u8], index: usize) -> Option<usize> {
    let first = newline_len(bytes, index)?;
    let second = newline_len(bytes, index + first)?;
    Some(first + second)
}

fn newline_len(bytes: &[u8], index: usize) -> Option<usize> {
    match bytes.get(index) {
        Some(&b'\n') => Some(1),
        Some(&b'\r') if bytes.get(index + 1) == Some(&b'\n') => Some(2),
        _ => None,
    }
}

fn split_sse_lines(block: &str) -> Vec<&str> {
    let bytes = block.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
            lines.push(&block[start..index]);
            start = index + 2;
            index = start;
        } else if bytes[index] == b'\n' {
            lines.push(&block[start..index]);
            start = index + 1;
            index = start;
        } else {
            index += 1;
        }
    }
    lines.push(&block[start..]);
    lines
}

struct BridgeState {
    client: reqwest::Client,
    url: Url,
    session_id: Option<String>,
    protocol_version: Option<String>,
}

fn build_request_headers(
    state: &BridgeState,
    get_env: &impl Fn(&str) -> Option<String>,
) -> HeaderMap {
    let mut headers = base_headers(get_env);
    if let Some(value) = state
        .session_id
        .as_deref()
        .and_then(|sid| HeaderValue::from_str(sid).ok())
    {
        headers.insert("mcp-session-id", value);
    }
    if let Some(value) = state
        .protocol_version
        .as_deref()
        .and_then(|version| HeaderValue::from_str(version).ok())
    {
        headers.insert("mcp-protocol-version", value);
    }
    headers
}

fn header_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn build_error_message(id: Option<&Value>, message: &str) -> Option<Value> {
    let id = id?;
    if id.is_null() {
        return None;
    }
    Some(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": -32000, "message": message }
    }))
}

async fn emit<W: AsyncWrite + Unpin>(writer: &mut W, message: &Value) -> anyhow::Result<()> {
    let line = serde_json::to_string(message)?;
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
    Ok(())
}

async fn emit_error<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: Option<&Value>,
    message: &str,
) -> anyhow::Result<()> {
    if let Some(payload) = build_error_message(id, message) {
        emit(writer, &payload).await?;
    }
    Ok(())
}

async fn forward<W, F>(
    state: &mut BridgeState,
    message: &Value,
    writer: &mut W,
    get_env: &F,
) -> anyhow::Result<()>
where
    W: AsyncWrite + Unpin,
    F: Fn(&str) -> Option<String>,
{
    let id = message.get("id");
    let headers = build_request_headers(state, get_env);
    let body = serde_json::to_string(message)?;
    let response = match state
        .client
        .post(state.url.clone())
        .headers(headers)
        .body(body)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            let error_text = error.to_string();
            eprintln!("[env-http-bridge] fetch failed: {error_text}");
            emit_error(writer, id, &format!("network error: {error_text}")).await?;
            return Ok(());
        }
    };
    if let Some(session_id) = header_string(response.headers(), "mcp-session-id") {
        state.session_id = Some(session_id);
    }
    let status = response.status();
    let status_code = status.as_u16();
    if status_code == 202 || status_code == 204 {
        return Ok(());
    }
    let content_type = header_string(response.headers(), "content-type")
        .unwrap_or_default()
        .to_lowercase();
    let text = match response.text().await {
        Ok(text) => text,
        Err(error) => {
            if status.is_success() {
                emit_error(writer, id, &format!("body read failed: {error}")).await?;
                return Ok(());
            }
            String::new()
        }
    };
    if !status.is_success() {
        let preview: String = text.chars().take(200).collect();
        eprintln!("[env-http-bridge] HTTP {status_code}: {preview}");
        emit_error(writer, id, &format!("HTTP {status_code}")).await?;
        return Ok(());
    }
    let messages = if content_type.contains("text/event-stream") {
        parse_sse(&text)
    } else {
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Array(items)) => items,
            Ok(value) => vec![value],
            Err(_) => {
                emit_error(writer, id, "invalid JSON response").await?;
                return Ok(());
            }
        }
    };
    let is_initialize = message.get("method").and_then(Value::as_str) == Some("initialize");
    for item in &messages {
        if is_initialize {
            if let Some(version) = item
                .get("result")
                .and_then(|result| result.get("protocolVersion"))
                .and_then(Value::as_str)
                .filter(|version| !version.is_empty())
            {
                state.protocol_version = Some(version.to_string());
            }
        }
        emit(writer, item).await?;
    }
    Ok(())
}

async fn run_bridge<R, W, F>(
    reader: R,
    writer: &mut W,
    base_url: &str,
    get_env: &F,
) -> anyhow::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
    F: Fn(&str) -> Option<String>,
{
    let url = build_url(base_url, get_env)?;
    let is_loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "::1"));
    let client = if is_loopback {
        reqwest::Client::builder().no_proxy().build()?
    } else {
        reqwest::Client::builder().build()?
    };
    let mut state = BridgeState {
        client,
        url,
        session_id: None,
        protocol_version: None,
    };
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(trimmed) {
            Ok(message) => message,
            Err(_) => continue,
        };
        if let Err(error) = forward(&mut state, &message, writer, get_env).await {
            let error_text = error.to_string();
            eprintln!("[env-http-bridge] {error_text}");
            emit_error(writer, message.get("id"), &error_text).await?;
        }
    }
    if let Some(session_id) = state.session_id.as_deref().map(str::to_owned) {
        let mut headers = base_headers(get_env);
        if let Ok(value) = HeaderValue::from_str(&session_id) {
            headers.insert("mcp-session-id", value);
        }
        if let Err(err) = state
            .client
            .delete(state.url.clone())
            .headers(headers)
            .send()
            .await
        {
            eprintln!("[env-http-bridge] session close failed: {err}");
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests unwrap and expect for concise assertions"
)]
mod tests;
