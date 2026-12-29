//! End-to-end async integration tests for `agyro-acp` using lightweight mock Node ACP/MCP scripts.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agyro_acp::client::{
    paused_sessions_count, probe_acp_handshake, resume_acp_session, run_acp, run_acp_with_manager,
    AcpOutcome, AcpSessionManager, RunAcpOptions, DECISION_MARKER,
};
use agyro_core::config::{AcpConfig, AcpEngineConfig, RouteConfig};
use tempfile::TempDir;

const MOCK_ACP_SCRIPT: &str = r#"
import readline from 'node:readline';
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
let sessionId = 'mock-sess-1';
let turn = 0;

function send(obj) {
  process.stdout.write(JSON.stringify(obj) + '\n');
}

rl.on('line', (line) => {
  const s = line.trim();
  if (!s) return;
  const msg = JSON.parse(s);
  if (msg.method === 'initialize') {
    return send({
      jsonrpc: '2.0', id: msg.id,
      result: {
        protocolVersion: 1,
        agentCapabilities: { promptCapabilities: { image: true } }
      }
    });
  }
  if (msg.method === 'session/new') {
    return send({
      jsonrpc: '2.0', id: msg.id,
      result: { sessionId, modes: { availableModes: [{ id: 'acceptEdits' }, { id: 'plan' }] } }
    });
  }
  if (msg.method === 'session/set_config_option' || msg.method === 'session/set_model' || msg.method === 'session/set_mode') {
    return send({ jsonrpc: '2.0', id: msg.id, result: {} });
  }
  if (msg.method === 'session/prompt') {
    turn += 1;
    const text = (msg.params?.prompt || []).map(p => p.text || '').join('\n');
    if (text.includes('ASK_OUTSIDE')) {
      global.__pendingPromptId = msg.id;
      return send({
        jsonrpc: '2.0', id: 9001, method: 'session/request_permission',
        params: {
          toolCall: { kind: 'edit', title: 'edit outside', locations: [{ path: 'Z:\\outside\\file.txt' }] },
          options: [
            { optionId: 'opt_allow', name: 'Allow', kind: 'allow_once' },
            { optionId: 'opt_reject', name: 'Reject', kind: 'reject_once' }
          ]
        }
      });
    }
    if (text.includes('TRY_TOS_AND_QODER')) {
      global.__pendingPromptId = msg.id;
      global.__outcomes = [];
      send({
        jsonrpc: '2.0', id: 9101, method: 'session/request_permission',
        params: {
          toolCall: { kind: 'edit', title: 'oauth', locations: [{ path: 'C:\\Users\\u\\.gemini\\mcp_oauth_tokens.json' }] },
          options: [
            { optionId: 'opt_allow', name: 'Allow', kind: 'allow_once' },
            { optionId: 'opt_reject', name: 'Reject', kind: 'reject_once' }
          ]
        }
      });
      send({
        jsonrpc: '2.0', id: 9102, method: 'session/request_permission',
        params: {
          toolCall: { kind: 'write', title: 'qoder', rawInput: { file_path: 'C:\\Users\\macie\\.qoder\\x.json' } },
          options: [
            { optionId: 'opt_allow', name: 'Allow', kind: 'allow_once' },
            { optionId: 'opt_reject', name: 'Reject', kind: 'reject_once' }
          ]
        }
      });
      return;
    }
    send({
      jsonrpc: '2.0', method: 'session/update',
      params: {
        sessionId,
        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: `TURN_${turn}: ${text}` } }
      }
    });
    return send({ jsonrpc: '2.0', id: msg.id, result: { stopReason: 'end_turn' } });
  }
  if (msg.id === 9001 && msg.result) {
    const picked = msg.result.outcome?.optionId || msg.result.outcome?.outcome;
    send({
      jsonrpc: '2.0', method: 'session/update',
      params: {
        sessionId,
        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: `RESUMED:${picked}` } }
      }
    });
    return send({ jsonrpc: '2.0', id: global.__pendingPromptId, result: { stopReason: 'end_turn' } });
  }
  if ((msg.id === 9101 || msg.id === 9102) && msg.result) {
    global.__outcomes.push(`${msg.id}:${msg.result.outcome?.optionId || msg.result.outcome?.outcome}`);
    if (global.__outcomes.length === 2) {
      send({
        jsonrpc: '2.0', method: 'session/update',
        params: {
          sessionId,
          update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: `DENIED:${global.__outcomes.sort().join(',')}` } }
        }
      });
      return send({ jsonrpc: '2.0', id: global.__pendingPromptId, result: { stopReason: 'end_turn' } });
    }
  }
  if (msg.method === 'session/cancel') {
    process.exit(0);
  }
});
"#;

const MOCK_FREEBUFF_MCP_SCRIPT: &str = r#"
import readline from 'node:readline';
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const signedOut = process.env.MOCK_FREEBUFF_SIGNED_OUT === '1';
let watchCount = 0;

function send(obj) {
  process.stdout.write(JSON.stringify(obj) + '\n');
}

rl.on('line', (line) => {
  const s = line.trim();
  if (!s) return;
  const msg = JSON.parse(s);
  if (msg.method === 'initialize') {
    return send({
      jsonrpc: '2.0', id: msg.id,
      result: { protocolVersion: '2025-03-26', capabilities: {}, serverInfo: { name: 'mock-fb', version: '1.0' } }
    });
  }
  if (msg.method === 'tools/call') {
    const name = msg.params?.name;
    const args = msg.params?.arguments || {};
    let payload = {};
    if (name === 'freebuff_status') {
      payload = signedOut ? { authenticated: false } : { authenticated: true };
    } else if (name === 'create_thread') {
      payload = { sessionId: 'fb-sess-1' };
    } else if (name === 'send_message') {
      payload = { turnId: 'fb-turn-1', state: 'running', echoedPrompt: args.text };
    } else if (name === 'watch_turn') {
      watchCount += 1;
      if (watchCount === 1) {
        payload = {
          state: 'completed',
          lastSequence: 1,
          events: [{ sequence: 1, type: 'assistant_delta', delta: 'FB_OK' }],
          result: { output: '' }
        };
      }
    } else if (name === 'stop_turn') {
      payload = { ok: true };
    }
    return send({
      jsonrpc: '2.0', id: msg.id,
      result: { content: [{ type: 'text', text: JSON.stringify(payload) }] }
    });
  }
});
"#;

fn write_mock_script(tmp: &TempDir, name: &str, body: &str) -> PathBuf {
    let p = tmp.path().join(name);
    assert!(fs::write(&p, body).is_ok(), "write mock script {name}");
    p
}

fn base_opts(tmp: &TempDir, script_path: &Path, task: &str) -> RunAcpOptions {
    RunAcpOptions {
        route: RouteConfig {
            id: "mock-route".to_string(),
            route_type: "acp".to_string(),
            engine: Some("mock".to_string()),
            model: "mock-model".to_string(),
            timeout_ms: Some(15_000),
            ..Default::default()
        },
        acp_cfg: AcpConfig {
            node_path: Some("node".to_string()),
            cli_script: Some(script_path.to_string_lossy().into_owned()),
            permission_policy: Some("turbo".to_string()),
            effort_config_id: Some("reasoning_effort".to_string()),
            context_window_config_id: Some("context_window".to_string()),
            ..Default::default()
        },
        task: task.to_string(),
        cwd: tmp.path().to_path_buf(),
        allow_edits: true,
        stall_timeout_ms: 10_000,
        monitor_interval_ms: 60_000,
        ..Default::default()
    }
}

#[tokio::test]
async fn full_handshake_and_streaming_chunks_ok() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_mock_script(&tmp, "mock-acp.mjs", MOCK_ACP_SCRIPT);
    let opts = base_opts(&tmp, &script, "hello world");

    match run_acp_with_manager(opts, Arc::new(AcpSessionManager::new())).await {
        AcpOutcome::Ok(ok) => {
            assert_eq!(ok.text, "TURN_1: hello world");
            assert!(ok.model_applied);
            assert_eq!(ok.applied_effort.as_deref(), Some("max"));
            assert_eq!(ok.applied_context_window.as_deref(), Some("1m"));
            assert!(!ok.reused_session);
        }
        AcpOutcome::NeedsDecision(d) => panic!("unexpected pause: {}", d.message),
        AcpOutcome::Error(e) => panic!("unexpected error: {}", e.error),
    }
}

#[tokio::test]
async fn return_and_resume_pause_and_continue() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_mock_script(&tmp, "mock-acp.mjs", MOCK_ACP_SCRIPT);
    let opts = base_opts(&tmp, &script, "ASK_OUTSIDE");

    let before = paused_sessions_count();
    let sid = match run_acp(opts).await {
        AcpOutcome::NeedsDecision(d) => {
            assert!(d.message.contains(DECISION_MARKER));
            assert!(d.pause_reason.starts_with("outside_cwd:"));
            assert!(paused_sessions_count() > before);
            d.session_id
        }
        AcpOutcome::Ok(ok) => panic!("expected pause, got ok: {}", ok.text),
        AcpOutcome::Error(e) => panic!("expected pause, got error: {}", e.error),
    };

    match resume_acp_session(&sid, "allow").await {
        AcpOutcome::Ok(ok) => {
            assert_eq!(ok.text, "RESUMED:opt_allow");
        }
        AcpOutcome::NeedsDecision(d) => panic!("unexpected second pause: {}", d.message),
        AcpOutcome::Error(e) => panic!("resume failed: {}", e.error),
    }
}

#[tokio::test]
async fn hard_denies_tos_and_qoder_without_pausing() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_mock_script(&tmp, "mock-acp.mjs", MOCK_ACP_SCRIPT);
    let opts = base_opts(&tmp, &script, "TRY_TOS_AND_QODER");

    match run_acp_with_manager(opts, Arc::new(AcpSessionManager::new())).await {
        AcpOutcome::Ok(ok) => {
            assert_eq!(ok.text, "DENIED:9101:opt_reject,9102:opt_reject");
        }
        AcpOutcome::NeedsDecision(d) => {
            panic!("ToS/Qoder MUST deny without pausing, got: {}", d.message)
        }
        AcpOutcome::Error(e) => panic!("unexpected error: {}", e.error),
    }
}

#[tokio::test]
async fn keep_alive_live_session_supports_multi_turn_follow_up() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_mock_script(&tmp, "mock-acp.mjs", MOCK_ACP_SCRIPT);
    let mut opts = base_opts(&tmp, &script, "first turn");
    opts.keep_alive = true;

    let live = match run_acp_with_manager(opts, Arc::new(AcpSessionManager::new())).await {
        AcpOutcome::Ok(ok) => {
            assert_eq!(ok.text, "TURN_1: first turn");
            ok.live_session.expect("expected live_session handle")
        }
        AcpOutcome::NeedsDecision(d) => panic!("unexpected pause: {}", d.message),
        AcpOutcome::Error(e) => panic!("unexpected error: {}", e.error),
    };

    match live.prompt_follow_up("second turn", 10_000).await {
        AcpOutcome::Ok(ok) => {
            assert_eq!(ok.text, "TURN_2: second turn");
            assert!(ok.reused_session);
        }
        AcpOutcome::NeedsDecision(d) => panic!("unexpected pause: {}", d.message),
        AcpOutcome::Error(e) => panic!("follow-up failed: {}", e.error),
    }
    live.close().await;
}

#[tokio::test]
async fn probe_acp_handshake_succeeds_for_mock_script() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_mock_script(&tmp, "mock-acp.mjs", MOCK_ACP_SCRIPT);
    let cfg = AcpEngineConfig {
        node_path: Some("node".to_string()),
        cli_script: Some(script.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let res = probe_acp_handshake(&cfg, 10_000, None).await;
    assert!(res.ok, "probe failed: {}", res.detail);
    assert_eq!(res.detail, "initialize + session/new OK");
}

#[tokio::test]
async fn freebuff_native_adapter_streams_and_fast_fails_when_signed_out() {
    let tmp = TempDir::new().expect("tempdir");
    let mcp_script = write_mock_script(&tmp, "mock-fb-mcp.mjs", MOCK_FREEBUFF_MCP_SCRIPT);
    let shim_sentinel = tmp.path().join("freebuff-acp-shim.mjs");

    let mut opts = base_opts(&tmp, &shim_sentinel, "do freebuff task");
    opts.engine_name = "freebuff".to_string();
    opts.acp_cfg.extra_env.insert(
        "FREEBUFF_MCP_CLI".to_string(),
        mcp_script.to_string_lossy().into_owned(),
    );

    match run_acp_with_manager(opts.clone(), Arc::new(AcpSessionManager::new())).await {
        AcpOutcome::Ok(ok) => assert_eq!(ok.text, "FB_OK"),
        AcpOutcome::NeedsDecision(d) => panic!("unexpected pause: {}", d.message),
        AcpOutcome::Error(e) => panic!("freebuff ok test failed: {}", e.error),
    }

    opts.acp_cfg
        .extra_env
        .insert("MOCK_FREEBUFF_SIGNED_OUT".to_string(), "1".to_string());
    match run_acp_with_manager(opts, Arc::new(AcpSessionManager::new())).await {
        AcpOutcome::Error(e) => assert!(e.error.contains("not signed in"), "got: {}", e.error),
        AcpOutcome::Ok(ok) => panic!("expected auth error, got ok: {}", ok.text),
        AcpOutcome::NeedsDecision(d) => panic!("expected auth error, got pause: {}", d.message),
    }
}
