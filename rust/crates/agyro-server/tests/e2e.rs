//! End-to-end stdio MCP tests spawning the compiled `agyro.exe` binary.

#![allow(clippy::unwrap_used, reason = "integration test helper assertions")]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(config_path: &Path, runs_dir: &Path, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agyro"));
        cmd.env("AGYRO_CONFIG", config_path)
            .env("AGYRO_RUNS_DIR", runs_dir)
            .env("MOCK_REST_KEY", "test-mock-key-123456")
            .env_remove("AGYRO_OTLP_ENDPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next_id: 0,
        }
    }

    fn send_notification(&mut self, method: &str, params: Value) {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();

        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).unwrap();
            assert!(
                n > 0,
                "agyro.exe closed stdout before replying to id={id} ({method})"
            );
            let val: Value = serde_json::from_str(line.trim()).unwrap();
            if val.get("id").and_then(Value::as_u64) == Some(id) {
                return val;
            }
        }
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let resp = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert!(
            resp.get("error").is_none(),
            "tool {name} returned JSON-RPC error: {resp}"
        );
        resp["result"].clone()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_full_http_request(stream: &mut std::net::TcpStream) -> bool {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        match stream.read(&mut tmp) {
            Ok(0) => return false,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
            }
            Err(_) => return false,
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]);
    let mut content_len = 0usize;
    for line in head.split("\r\n") {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse::<usize>().unwrap_or(0);
            }
        }
    }
    let mut have = buf.len().saturating_sub(header_end + 4);
    while have < content_len {
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => have += n,
        }
    }
    true
}

/// Start a minimal RFC 9112 chunked HTTP/1.1 mock OpenAI-compatible SSE server.
/// Drains full request body and uses `Transfer-Encoding: chunked` to avoid Windows loopback quirks.
fn start_chunked_mock_rest_server() -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_c.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    if !read_full_http_request(&mut stream) {
                        continue;
                    }
                    let body = concat!(
                        "data: {\"id\":\"chatcmpl-mock\",\"choices\":[{\"delta\":{\"content\":\"MOCK_REST_OK\"}}]}\n\n",
                        "data: {\"id\":\"chatcmpl-mock\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":4}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    let chunk = format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len());
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\n\
                         Content-Type: text/event-stream\r\n\
                         Transfer-Encoding: chunked\r\n\
                         Connection: close\r\n\r\n{chunk}"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(15));
                }
                Err(_) => break,
            }
        }
    });

    (format!("http://{addr}/v1"), stop, handle)
}

fn write_mock_acp_script(dir: &Path) -> PathBuf {
    let script_path = dir.join("mock-acp-pause.mjs");
    let script = r#"
import readline from 'node:readline';

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const send = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');
let paused = false;

rl.on('line', (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let msg;
  try { msg = JSON.parse(trimmed); } catch { return; }
  const { id, method, params } = msg;

  if (method === 'initialize') {
    send({ jsonrpc: '2.0', id, result: { protocolVersion: 1, agentCapabilities: {} } });
    return;
  }
  if (method === 'session/new') {
    send({ jsonrpc: '2.0', id, result: { sessionId: 'sess-mock-1', modes: { availableModes: [{ id: 'accept-edits' }] } } });
    return;
  }
  if (method === 'session/set_model' || method === 'session/set_mode' || method === 'session/set_config_option') {
    send({ jsonrpc: '2.0', id, result: {} });
    return;
  }
  if (method === 'session/prompt') {
    if (!paused) {
      paused = true;
      send({
        jsonrpc: '2.0',
        id: 'perm-1',
        method: 'session/request_permission',
        params: {
          sessionId: 'sess-mock-1',
          toolCall: { title: 'confirm choice', kind: 'ask' },
          options: [
            { optionId: 'opt-a', name: 'Option A', kind: 'allow_once' },
            { optionId: 'opt-b', name: 'Option B', kind: 'reject_once' }
          ]
        }
      });
      setTimeout(() => {}, 10);
      globalThis.__promptId = id;
    } else {
      send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'sess-mock-1', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'RESUMED_ACP_OK' } } } });
      send({ jsonrpc: '2.0', id, result: { stopReason: 'end_turn' } });
    }
    return;
  }
  if (id === 'perm-1' && globalThis.__promptId !== undefined) {
    const pid = globalThis.__promptId;
    globalThis.__promptId = undefined;
    send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'sess-mock-1', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'RESUMED_ACP_OK' } } } });
    send({ jsonrpc: '2.0', id: pid, result: { stopReason: 'end_turn' } });
  }
});
"#;
    fs::write(&script_path, script.trim_start()).unwrap();
    script_path
}

fn init_clean_git_repo(dir: &Path) {
    let run_git = |args: &[&str]| {
        let mut cmd = Command::new("git");
        cmd.args(args)
            .current_dir(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let status = cmd.status().unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "e2e@example.com"]);
    run_git(&["config", "user.name", "E2E"]);
    fs::write(dir.join("README.md"), "clean repo\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "init"]);
}

fn find_node() -> Option<String> {
    let mut cmd = Command::new("node");
    cmd.arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.status()
        .ok()
        .filter(|s| s.success())
        .map(|_| "node".to_string())
}

#[test]
fn stdio_e2e_protocol_tools_resources_rest_acp_and_async() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("models.json");
    let runs_dir = tmp.path().join("runs");
    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&runs_dir).unwrap();
    fs::create_dir_all(&repo_dir).unwrap();
    init_clean_git_repo(&repo_dir);

    let (mock_base_url, stop_rest, rest_thread) = start_chunked_mock_rest_server();
    let mock_acp_script = write_mock_acp_script(tmp.path());
    let has_node = find_node().is_some();

    let cfg = json!({
        "acp": {
            "nodePath": "node",
            "cliScript": mock_acp_script.to_string_lossy(),
            "permissionPolicy": "ask",
            "timeoutMs": 15000,
            "stallTimeoutMs": 10000
        },
        "acpEngines": {
            "mockacp": {
                "nodePath": "node",
                "cliScript": mock_acp_script.to_string_lossy(),
                "permissionPolicy": "ask",
                "timeoutMs": 15000,
                "stallTimeoutMs": 10000
            }
        },
        "rest": {
            "maxFileChars": 100000
        },
        "cascade": [
            {
                "id": "mock-rest-1",
                "type": "openai_chat",
                "model": "mock-model",
                "label": "Mock REST",
                "baseUrl": mock_base_url,
                "apiKeyEnv": "MOCK_REST_KEY",
                "enabled": true,
                "timeoutMs": 15000
            },
            {
                "id": "mock-acp-1",
                "type": "acp",
                "engine": "mockacp",
                "model": "mock-acp-model",
                "label": "Mock ACP",
                "enabled": true,
                "timeoutMs": 15000
            }
        ],
        "tiers": {
            "coder": { "label": "Coder", "routes": ["mock-rest-1", "mock-acp-1"] },
            "routine": { "label": "Routine", "routes": ["mock-rest-1"] },
            "advanced": { "label": "Advanced", "routes": ["mock-acp-1", "mock-rest-1"] },
            "reviewer": { "label": "Reviewer", "routes": ["mock-rest-1"] },
            "multimodal": { "label": "Multimodal", "routes": ["mock-rest-1"] }
        }
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

    let mut client = McpClient::spawn(&cfg_path, &runs_dir, &[]);

    // 1. initialize
    let init = client.request(
        "initialize",
        json!({ "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "e2e", "version": "1.0" } }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "agyro");
    assert_eq!(
        init["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(
        init["result"]["capabilities"]["resources"]["subscribe"],
        true
    );
    client.send_notification("notifications/initialized", json!({}));

    // 2. ping
    let ping = client.request("ping", json!({}));
    assert!(ping.get("result").is_some());

    // 3. tools/list (exact 12 tool names)
    let tools_resp = client.request("tools/list", json!({}));
    let names: Vec<&str> = tools_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "delegate_smart_task",
            "get_task_status",
            "cancel_task",
            "list_router_models",
            "manage_router_models",
            "run_quality_gate",
            "review_diff",
            "get_router_usage",
            "open_router_panel",
            "app_router_action",
            "get_router_capabilities",
            "gemini_pro_action",
        ]
    );

    // 4. resources/list & resources/read
    let res_list = client.request("resources/list", json!({}));
    assert_eq!(res_list["result"]["resources"].as_array().unwrap().len(), 2);

    let app_read = client.request("resources/read", json!({ "uri": "ui://agyro/app.html" }));
    let html = app_read["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(html.len() > 100_000);
    assert!(html.contains("<title>agyro</title>"));

    let caps_read = client.request("resources/read", json!({ "uri": "agyro://capabilities" }));
    let caps_json: Value =
        serde_json::from_str(caps_read["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert!(caps_json["routingMatrix"].is_object());

    // 5. list_router_models, get_router_capabilities, manage_router_models, app_router_action
    let list_res = client.call_tool("list_router_models", json!({}));
    assert_eq!(list_res["structuredContent"]["routeCount"], 2);

    let caps_tool = client.call_tool("get_router_capabilities", json!({}));
    assert!(caps_tool["structuredContent"]["tiers"].is_object());

    let toggled = client.call_tool(
        "manage_router_models",
        json!({ "action": "toggle_route", "id": "mock-acp-1", "enabled": false }),
    );
    assert_ne!(toggled.get("isError").and_then(Value::as_bool), Some(true));
    let toggled_back = client.call_tool(
        "manage_router_models",
        json!({ "action": "toggle_route", "id": "mock-acp-1", "enabled": true }),
    );
    assert_ne!(
        toggled_back.get("isError").and_then(Value::as_bool),
        Some(true)
    );

    let refresh = client.call_tool("app_router_action", json!({ "action": "refresh" }));
    assert_eq!(refresh["structuredContent"]["notice"], "Odświeżono.");

    // 6. run_quality_gate on clean temp git repo
    let gate = client.call_tool(
        "run_quality_gate",
        json!({ "working_directory": repo_dir.to_string_lossy() }),
    );
    assert_ne!(gate.get("isError").and_then(Value::as_bool), Some(true));

    // 7. delegate_smart_task against chunked RFC 9112 loopback mock REST server
    let rest_del = client.call_tool(
        "delegate_smart_task",
        json!({
            "task_description": "Reply with MOCK_REST_OK",
            "working_directory": repo_dir.to_string_lossy(),
            "mode": "rest_only",
            "preferred_model": "mock-rest-1",
            "strict_model": true,
            "allow_edits": false,
            "memory_mode": "off",
            "bugbot_mode": "off",
            "save_progress": false
        }),
    );
    assert_ne!(
        rest_del.get("isError").and_then(Value::as_bool),
        Some(true),
        "REST delegate failed: {rest_del}"
    );
    let rest_text = rest_del["content"][0]["text"].as_str().unwrap();
    assert!(
        rest_text.contains("MOCK_REST_OK"),
        "unexpected REST text: {rest_text}"
    );

    // 8. delegate_smart_task against mock ACP script testing Return-and-Resume
    if has_node {
        let pause_res = client.call_tool(
            "delegate_smart_task",
            json!({
                "task_description": "Trigger permission pause",
                "working_directory": repo_dir.to_string_lossy(),
                "mode": "acp_only",
                "preferred_model": "mock-acp-1",
                "strict_model": true,
                "allow_edits": true,
                "memory_mode": "off",
                "bugbot_mode": "off",
                "save_progress": false
            }),
        );
        let pause_text = pause_res["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            pause_text.starts_with("[WYMAGANA DECYZJA SUBAGENTA]"),
            "expected Return-and-Resume pause, got: {pause_res}"
        );
        let sid = pause_res["structuredContent"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string();

        let resumed = client.call_tool(
            "delegate_smart_task",
            json!({
                "resume_session_id": sid,
                "decision_reply": "opt-a"
            }),
        );
        assert_ne!(
            resumed.get("isError").and_then(Value::as_bool),
            Some(true),
            "resume failed: {resumed}"
        );
        let resumed_text = resumed["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            resumed_text.contains("RESUMED_ACP_OK"),
            "unexpected resumed text: {resumed_text}"
        );
    }

    // 9. delegate_smart_task with async: true -> get_task_status -> completed
    let async_start = client.call_tool(
        "delegate_smart_task",
        json!({
            "task_description": "Async mock rest task",
            "working_directory": repo_dir.to_string_lossy(),
            "mode": "rest_only",
            "preferred_model": "mock-rest-1",
            "strict_model": true,
            "allow_edits": false,
            "memory_mode": "off",
            "bugbot_mode": "off",
            "save_progress": false,
            "async": true
        }),
    );
    let task_id = async_start["structuredContent"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(async_start["structuredContent"]["status"], "running");

    let mut final_status = String::new();
    for _ in 0..50 {
        let st = client.call_tool("get_task_status", json!({ "task_id": task_id }));
        let s = st["structuredContent"]["status"].as_str().unwrap_or("");
        if s != "running" {
            final_status = s.to_string();
            assert!(
                st["structuredContent"]["text"]
                    .as_str()
                    .unwrap_or("")
                    .contains("MOCK_REST_OK"),
                "async task text missing MOCK_REST_OK: {st}"
            );
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(final_status, "completed");

    stop_rest.store(true, Ordering::Relaxed);
    let _ = rest_thread.join();
}
