//! In-process native engine shims and unified child-process transport abstraction.
//!
//! Replaces the four Node passthrough shims (`opencode-acp-shim.mjs`,
//! `vibe-acp-shim.mjs`, `dirac-acp-shim.mjs`, `freebuff-acp-shim.mjs`) while
//! keeping custom/mock scripts spawned via `node_path` + `cli_script`.

pub mod dirac;
mod dirac_proxy;
pub mod freebuff;
mod freebuff_mcp;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::win_job::ProcessJobGuard;

/// Win32 process creation flag suppressing visible console windows.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Detected transport strategy for a configured ACP `cli_script`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShimKind {
    CustomScript,
    OpenCodeDirect,
    VibeDirect,
    DiracNative,
    FreebuffNative,
}

/// Inspect the trailing filename of `cli_script` to select an in-process shim.
/// Custom scripts (e.g. `mock-acp.mjs` in tests) always map to [`ShimKind::CustomScript`].
pub fn detect_shim_kind(cli_script: &str) -> ShimKind {
    let normalized = cli_script.trim().replace('\\', "/").to_lowercase();
    let file_name = normalized.rsplit('/').next().unwrap_or(&normalized);
    match file_name {
        "opencode-acp-shim.mjs" => ShimKind::OpenCodeDirect,
        "vibe-acp-shim.mjs" => ShimKind::VibeDirect,
        "dirac-acp-shim.mjs" => ShimKind::DiracNative,
        "freebuff-acp-shim.mjs" => ShimKind::FreebuffNative,
        _ => ShimKind::CustomScript,
    }
}

/// Read an environment variable from `env` case-insensitively on Windows.
pub fn env_get<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    if let Some(v) = env.get(key) {
        return Some(v.as_str());
    }
    if cfg!(windows) {
        env.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    } else {
        None
    }
}

/// Resolve the user home directory from a sanitized env map (or process env fallback).
pub fn resolve_home_dir(env: &BTreeMap<String, String>) -> PathBuf {
    let from_env = if cfg!(windows) {
        env_get(env, "USERPROFILE").or_else(|| env_get(env, "HOME"))
    } else {
        env_get(env, "HOME")
    };
    if let Some(val) = from_env {
        if !val.trim().is_empty() {
            return PathBuf::from(val);
        }
    }
    let fallback = if cfg!(windows) {
        std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME"))
    } else {
        std::env::var("HOME")
    };
    PathBuf::from(fallback.unwrap_or_default())
}

/// Resolve the native `opencode-cli.exe` binary path.
pub fn resolve_opencode_bin(env: &BTreeMap<String, String>) -> PathBuf {
    if let Some(custom) = env_get(env, "OPENCODE_ACP_BIN") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(local_app_data) = env_get(env, "LOCALAPPDATA") {
        let trimmed = local_app_data.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join("Programs")
                .join("ai.opencode.desktop")
                .join("resources")
                .join("opencode-cli.exe");
        }
    }
    resolve_home_dir(env)
        .join("AppData")
        .join("Local")
        .join("Programs")
        .join("ai.opencode.desktop")
        .join("resources")
        .join("opencode-cli.exe")
}

/// Resolve the native `vibe-acp.exe` binary path.
pub fn resolve_vibe_bin(env: &BTreeMap<String, String>) -> PathBuf {
    if let Some(custom) = env_get(env, "VIBE_ACP_BIN") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    resolve_home_dir(env)
        .join(".local")
        .join("bin")
        .join("vibe-acp.exe")
}

/// Apply `CREATE_NO_WINDOW` (`0x0800_0000`) to a child command on Windows.
pub fn configure_hidden_cmd(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Exit notification emitted once the underlying child process or bridge task terminates.
#[derive(Debug, Clone)]
pub struct ExitEvent {
    pub code: Option<i32>,
    pub spawn_error: Option<String>,
}

/// Unified line-oriented JSON-RPC transport backed either by a child process
/// inside a [`ProcessJobGuard`] or by an in-process async bridge task.
pub struct TransportHandle {
    pub tx_in: mpsc::UnboundedSender<String>,
    pub rx_out: mpsc::UnboundedReceiver<String>,
    pub rx_stderr: mpsc::UnboundedReceiver<String>,
    pub rx_exit: oneshot::Receiver<ExitEvent>,
    pub job: Option<Arc<ProcessJobGuard>>,
    pub shutdown_token: CancellationToken,
    pub child_pid: Option<u32>,
    pub grace_ms: u64,
}

impl TransportHandle {
    /// Enqueue a JSON-RPC line for transmission to the agent.
    pub fn send_line(&self, line: String) -> Result<(), String> {
        self.tx_in
            .send(line)
            .map_err(|_| "transport input channel closed".to_string())
    }

    /// Force-cancel auxiliary bridge tasks and terminate the entire Job Object tree.
    pub fn force_terminate(&self) {
        self.shutdown_token.cancel();
        if let Some(ref job) = self.job {
            let _err_ignored = job.terminate(1).err();
        }
    }
}

/// Spawn parameters for creating an ACP transport.
pub struct SpawnTransportParams<'a> {
    pub engine_name: &'a str,
    pub node_path: &'a str,
    pub cli_script: &'a str,
    pub extra_args: &'a [String],
    pub cwd: &'a Path,
    pub env: BTreeMap<String, String>,
}

/// Resolve CLI arguments for a custom script spawn (matching `spawnArgs` in `acp-client.mjs`).
pub fn custom_spawn_args(
    cli_script: &str,
    explicit_args: Option<&[String]>,
    extra_args: &[String],
) -> Vec<String> {
    let mut out =
        Vec::with_capacity(1 + extra_args.len() + explicit_args.map_or(0, <[String]>::len));
    out.push(cli_script.to_string());
    if let Some(args) = explicit_args {
        if !args.is_empty() {
            out.extend(args.iter().cloned());
            return out;
        }
    }
    if !extra_args.is_empty() {
        out.push("acp".to_string());
        out.extend(extra_args.iter().cloned());
    }
    out
}

/// Spawn a child process configured with sanitized environment, `CREATE_NO_WINDOW`,
/// piped stdio, and immediate Job Object assignment.
pub(crate) fn spawn_guarded_child(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Result<(Child, Arc<ProcessJobGuard>), String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure_hidden_cmd(&mut cmd);

    let child = cmd
        .spawn()
        .map_err(|e| format!("spawn failed ({}): {e}", program.display()))?;

    let job = ProcessJobGuard::new().map_err(|e| format!("create job object failed: {e}"))?;
    if let Some(pid) = child.id() {
        job.assign_pid(pid)
            .map_err(|e| format!("assign pid {pid} to job object failed: {e}"))?;
    }
    Ok((child, Arc::new(job)))
}

/// Wire a spawned child process's stdio streams into a [`TransportHandle`].
/// `stdout_transform` optionally intercepts each stdout line (used by Dirac plan mirroring).
pub(crate) fn attach_child_stdio<F>(
    mut child: Child,
    job: Arc<ProcessJobGuard>,
    shutdown_token: CancellationToken,
    grace_ms: u64,
    mut stdout_transform: F,
) -> TransportHandle
where
    F: FnMut(String, &mpsc::UnboundedSender<String>) + Send + 'static,
{
    let child_pid = child.id();
    let (tx_in, mut rx_in) = mpsc::unbounded_channel::<String>();
    let (tx_out, rx_out) = mpsc::unbounded_channel::<String>();
    let (tx_stderr, rx_stderr) = mpsc::unbounded_channel::<String>();
    let (tx_exit, rx_exit) = oneshot::channel::<ExitEvent>();

    if let Some(mut stdin) = child.stdin.take() {
        tokio::spawn(async move {
            while let Some(line) = rx_in.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if !line.ends_with('\n') && stdin.write_all(b"\n").await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
            let _shutdown_err = stdin.shutdown().await.err();
        });
    }

    if let Some(stdout) = child.stdout.take() {
        let tx_out_clone = tx_out.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                stdout_transform(line, &tx_out_clone);
            }
        });
    }

    if let Some(mut stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                        if tx_stderr.send(chunk).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }

    let token_clone = shutdown_token.clone();
    tokio::spawn(async move {
        let code = child.wait().await.ok().and_then(|s| s.code());
        token_clone.cancel();
        let _sent = tx_exit.send(ExitEvent {
            code,
            spawn_error: None,
        });
    });

    TransportHandle {
        tx_in,
        rx_out,
        rx_stderr,
        rx_exit,
        job: Some(job),
        shutdown_token,
        child_pid,
        grace_ms,
    }
}

fn resolve_native_args(explicit_args: Option<&[String]>, default_args: &[&str]) -> Vec<String> {
    if let Some(args) = explicit_args {
        if !args.is_empty() {
            return args.to_vec();
        }
    }
    default_args.iter().map(|s| (*s).to_string()).collect()
}

/// Dispatch transport creation based on [`detect_shim_kind`].
pub async fn spawn_acp_transport(
    params: SpawnTransportParams<'_>,
    explicit_args: Option<&[String]>,
) -> Result<TransportHandle, String> {
    let kind = detect_shim_kind(params.cli_script);
    let grace_ms = if params.engine_name.eq_ignore_ascii_case("freebuff")
        || kind == ShimKind::FreebuffNative
    {
        2500
    } else {
        1500
    };

    match kind {
        ShimKind::OpenCodeDirect => {
            let bin = resolve_opencode_bin(&params.env);
            if !tokio::fs::try_exists(&bin).await.unwrap_or(false) {
                return Err(format!("opencode binary not found: {}", bin.display()));
            }
            let args = resolve_native_args(explicit_args, &["acp"]);
            let (child, job) = spawn_guarded_child(&bin, &args, params.cwd, &params.env)?;
            Ok(attach_child_stdio(
                child,
                job,
                CancellationToken::new(),
                grace_ms,
                |line, tx| {
                    let _sent = tx.send(line);
                },
            ))
        }
        ShimKind::VibeDirect => {
            let bin = resolve_vibe_bin(&params.env);
            if !tokio::fs::try_exists(&bin).await.unwrap_or(false) {
                return Err(format!("vibe binary not found: {}", bin.display()));
            }
            let args = resolve_native_args(explicit_args, &[]);
            let (child, job) = spawn_guarded_child(&bin, &args, params.cwd, &params.env)?;
            Ok(attach_child_stdio(
                child,
                job,
                CancellationToken::new(),
                grace_ms,
                |line, tx| {
                    let _sent = tx.send(line);
                },
            ))
        }
        ShimKind::DiracNative => {
            let args = resolve_native_args(explicit_args, &[]);
            dirac::spawn_dirac_transport(params.node_path, &args, params.cwd, params.env, grace_ms)
                .await
        }
        ShimKind::FreebuffNative => {
            freebuff::spawn_freebuff_transport(params.node_path, params.cwd, params.env, grace_ms)
                .await
        }
        ShimKind::CustomScript => {
            let args = custom_spawn_args(params.cli_script, explicit_args, params.extra_args);
            let (child, job) =
                spawn_guarded_child(Path::new(params.node_path), &args, params.cwd, &params.env)?;
            Ok(attach_child_stdio(
                child,
                job,
                CancellationToken::new(),
                grace_ms,
                |line, tx| {
                    let _sent = tx.send(line);
                },
            ))
        }
    }
}

/// Schedule graceful termination of a transport's underlying job tree after `grace_ms`.
pub fn schedule_graceful_kill(
    job: Option<Arc<ProcessJobGuard>>,
    shutdown_token: CancellationToken,
    grace_ms: u64,
) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(grace_ms)).await;
        shutdown_token.cancel();
        if let Some(j) = job {
            let _err_ignored = j.terminate(1).err();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_builtin_and_custom_shims() {
        assert_eq!(
            detect_shim_kind(r"C:\router\opencode-acp-shim.mjs"),
            ShimKind::OpenCodeDirect
        );
        assert_eq!(
            detect_shim_kind("/opt/router/Vibe-ACP-Shim.mjs"),
            ShimKind::VibeDirect
        );
        assert_eq!(
            detect_shim_kind(r"D:\x\dirac-acp-shim.mjs"),
            ShimKind::DiracNative
        );
        assert_eq!(
            detect_shim_kind(r"D:\x\freebuff-acp-shim.mjs"),
            ShimKind::FreebuffNative
        );
        assert_eq!(
            detect_shim_kind(r"D:\tmp\mock-acp.mjs"),
            ShimKind::CustomScript
        );
    }

    #[test]
    fn resolves_default_and_override_binary_paths() {
        let mut env = BTreeMap::new();
        env.insert("OPENCODE_ACP_BIN".to_string(), r"D:\bin\oc.exe".to_string());
        env.insert("VIBE_ACP_BIN".to_string(), r"D:\bin\vibe.exe".to_string());
        assert_eq!(resolve_opencode_bin(&env), PathBuf::from(r"D:\bin\oc.exe"));
        assert_eq!(resolve_vibe_bin(&env), PathBuf::from(r"D:\bin\vibe.exe"));

        let mut env2 = BTreeMap::new();
        env2.insert(
            "LOCALAPPDATA".to_string(),
            r"C:\Users\u\AppData\Local".to_string(),
        );
        env2.insert("USERPROFILE".to_string(), r"C:\Users\u".to_string());
        assert!(resolve_opencode_bin(&env2)
            .to_string_lossy()
            .ends_with(r"ai.opencode.desktop\resources\opencode-cli.exe"));
        assert!(resolve_vibe_bin(&env2)
            .to_string_lossy()
            .ends_with(r".local\bin\vibe-acp.exe"));
    }

    #[test]
    fn custom_spawn_args_matches_acp_client_mjs() {
        let explicit = vec!["--flag".to_string()];
        assert_eq!(
            custom_spawn_args("mock.mjs", Some(&explicit), &["ignored".to_string()]),
            vec!["mock.mjs", "--flag"]
        );
        assert_eq!(
            custom_spawn_args("mock.mjs", None, &["--x".to_string()]),
            vec!["mock.mjs", "acp", "--x"]
        );
        assert_eq!(custom_spawn_args("mock.mjs", None, &[]), vec!["mock.mjs"]);
    }

    #[test]
    fn native_shim_args_never_inherit_extra_args() {
        // OpenCode defaults to ["acp"] when explicit_args is None or empty
        assert_eq!(resolve_native_args(None, &["acp"]), vec!["acp"]);
        assert_eq!(resolve_native_args(Some(&[]), &["acp"]), vec!["acp"]);
        // Explicit args override defaults
        let custom = vec!["acp".to_string(), "--custom".to_string()];
        assert_eq!(
            resolve_native_args(Some(&custom), &["acp"]),
            vec!["acp", "--custom"]
        );
        // Vibe / Dirac default to empty args
        assert!(resolve_native_args(None, &[]).is_empty());
        assert!(resolve_native_args(Some(&[]), &[]).is_empty());
    }
}
