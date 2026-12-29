//! Safe allowlisted verification command validator and runner (SOTA-5).
//! Mirrors `router/verify-runner.mjs` with `shell: false`, `CREATE_NO_WINDOW`, and `decide_command`.

use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use agyro_core::safety::{decide_command, SafetyDecision};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::quality_gate::{hide_window, resolve_npm_cmd_script, resolve_tool_sync};

const SIMPLE_ALLOWED_BINS: &[&str] = &[
    "pytest",
    "ruff",
    "pyright",
    "mypy",
    "ohmyrust",
    "ohmygo",
    "golangci-lint",
    "biome",
    "eslint",
    "tsc",
];

struct VerifyRegexes {
    shell_meta: Option<Regex>,
    node_test_path: Option<Regex>,
    npm_run_script: Option<Regex>,
    python_module: Option<Regex>,
    cargo_sub: Option<Regex>,
    go_sub: Option<Regex>,
    dotnet_sub: Option<Regex>,
}

fn verify_regexes() -> &'static VerifyRegexes {
    static RE: OnceLock<VerifyRegexes> = OnceLock::new();
    RE.get_or_init(|| VerifyRegexes {
        shell_meta: Regex::new(r"[;&|><`$()\r\n]").ok(),
        node_test_path: Regex::new(r"(?i)^(?:\./)?tests?/.*\.(?:m?js|cjs)$").ok(),
        npm_run_script: Regex::new(r"(?i)^(?:test|lint|check|typecheck)").ok(),
        python_module: Regex::new(r"(?i)^(?:pytest|unittest|ruff|pyright|mypy)$").ok(),
        cargo_sub: Regex::new(r"(?i)^(?:test|nextest|check|clippy)$").ok(),
        go_sub: Regex::new(r"(?i)^(?:test|vet)$").ok(),
        dotnet_sub: Regex::new(r"(?i)^(?:test|build)$").ok(),
    })
}

/// Result of validating a verification command string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyValidation {
    pub allowed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bin: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl VerifyValidation {
    fn reject(reason: impl Into<String>) -> Self {
        Self {
            allowed: false,
            bin: None,
            args: Vec::new(),
            reason: Some(reason.into()),
        }
    }

    fn allow(bin: String, args: Vec<String>) -> Self {
        Self {
            allowed: true,
            bin: Some(bin),
            args,
            reason: None,
        }
    }
}

/// Options for [`run_verify_command`].
#[derive(Debug, Clone)]
pub struct VerifyCommandOptions {
    pub cwd: std::path::PathBuf,
    pub timeout_ms: u64,
}

impl Default for VerifyCommandOptions {
    fn default() -> Self {
        Self {
            cwd: std::path::PathBuf::from("."),
            timeout_ms: 60_000,
        }
    }
}

/// Result of executing a verification command via [`run_verify_command`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyResult {
    pub ok: bool,
    pub allowed: bool,
    #[serde(default)]
    pub skipped: bool,
    #[serde(rename = "exitCode", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    #[serde(rename = "durationMs")]
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn tokenize_argv(command: &str) -> Result<Vec<String>, &'static str> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;

    for ch in command.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            in_token = true;
            continue;
        }
        if ch == ' ' || ch == '\t' {
            if in_token {
                tokens.push(std::mem::take(&mut current));
                in_token = false;
            }
            continue;
        }
        current.push(ch);
        in_token = true;
    }

    if quote.is_some() {
        return Err("unterminated_quote");
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

fn normalize_bin_name(bin: &str) -> String {
    let base = bin
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(bin)
        .to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stripped) = base.strip_suffix(ext) {
            return stripped.to_string();
        }
    }
    base
}

/// Validate a verification command against shell metacharacters, `decide_command`,
/// and the strict allowlist of test/lint binaries and subcommands.
pub fn validate_verify_command(command: &str) -> VerifyValidation {
    let raw = command.trim();
    if raw.is_empty() {
        return VerifyValidation::reject("empty_command");
    }

    let re = verify_regexes();
    if re.shell_meta.as_ref().is_some_and(|r| r.is_match(raw)) {
        return VerifyValidation::reject("shell_metacharacter_blocked");
    }

    match decide_command(raw) {
        SafetyDecision::Allow => {}
        SafetyDecision::Deny { .. } => {
            return VerifyValidation::reject("policy_rejected:deny");
        }
        SafetyDecision::ForceAsk { .. } => {
            return VerifyValidation::reject("policy_rejected:force_ask");
        }
    }

    let tokens = match tokenize_argv(raw) {
        Ok(t) => t,
        Err(reason) => return VerifyValidation::reject(reason),
    };
    let Some((bin, args_slice)) = tokens.split_first() else {
        return VerifyValidation::reject("empty_command");
    };
    let args = args_slice.to_vec();
    let name = normalize_bin_name(bin);

    if SIMPLE_ALLOWED_BINS.contains(&name.as_str()) {
        return VerifyValidation::allow(bin.clone(), args);
    }

    let first = args.first().map(String::as_str).unwrap_or("");
    let second = args.get(1).map(String::as_str).unwrap_or("");

    match name.as_str() {
        "node" => {
            let allowed_node = first == "--test"
                || first == "--check"
                || re
                    .node_test_path
                    .as_ref()
                    .is_some_and(|r| r.is_match(first));
            if allowed_node {
                VerifyValidation::allow(bin.clone(), args)
            } else {
                VerifyValidation::reject("node_subcommand_not_allowed")
            }
        }
        "npm" | "pnpm" => {
            let allowed_npm = first == "test"
                || (first == "run"
                    && re
                        .npm_run_script
                        .as_ref()
                        .is_some_and(|r| r.is_match(second)));
            if allowed_npm {
                VerifyValidation::allow(bin.clone(), args)
            } else {
                VerifyValidation::reject(format!("{name}_subcommand_not_allowed"))
            }
        }
        "python" | "py" => {
            if first == "-m"
                && re
                    .python_module
                    .as_ref()
                    .is_some_and(|r| r.is_match(second))
            {
                VerifyValidation::allow(bin.clone(), args)
            } else {
                VerifyValidation::reject("python_module_not_allowed")
            }
        }
        "cargo" => {
            if re.cargo_sub.as_ref().is_some_and(|r| r.is_match(first)) {
                VerifyValidation::allow(bin.clone(), args)
            } else {
                VerifyValidation::reject("cargo_subcommand_not_allowed")
            }
        }
        "go" => {
            if re.go_sub.as_ref().is_some_and(|r| r.is_match(first)) {
                VerifyValidation::allow(bin.clone(), args)
            } else {
                VerifyValidation::reject("go_subcommand_not_allowed")
            }
        }
        "dotnet" => {
            if re.dotnet_sub.as_ref().is_some_and(|r| r.is_match(first)) {
                VerifyValidation::allow(bin.clone(), args)
            } else {
                VerifyValidation::reject("dotnet_subcommand_not_allowed")
            }
        }
        _ => VerifyValidation::reject(format!("binary_not_allowlisted:{name}")),
    }
}

/// Execute an allowlisted verification command asynchronously without a shell (`shell: false`,
/// `CREATE_NO_WINDOW`, Windows `.cmd`/`.bat` npm script resolution).
pub async fn run_verify_command(command: &str, opts: &VerifyCommandOptions) -> VerifyResult {
    let validation = validate_verify_command(command);
    if !validation.allowed {
        return VerifyResult {
            ok: false,
            allowed: false,
            skipped: true,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: 0,
            reason: validation.reason,
        };
    }

    let mut actual_bin = validation.bin.unwrap_or_default();
    let mut actual_args = validation.args;

    if cfg!(windows) {
        let bin_clone = actual_bin.clone();
        let resolved = tokio::task::spawn_blocking(move || {
            let p = Path::new(&bin_clone);
            if p.exists() {
                return (Some(p.to_path_buf()), None);
            }
            let found = resolve_tool_sync(&bin_clone, &[]);
            if let Some(ref f) = found {
                let low = f.to_string_lossy().to_ascii_lowercase();
                if low.ends_with(".cmd") || low.ends_with(".bat") {
                    let script = resolve_npm_cmd_script(f);
                    return (found, script);
                }
            }
            (found, None)
        })
        .await
        .unwrap_or((None, None));

        if let Some(found) = resolved.0 {
            let low = found.to_string_lossy().to_ascii_lowercase();
            if low.ends_with(".cmd") || low.ends_with(".bat") {
                if let Some(node_script) = resolved.1 {
                    actual_bin = "node".to_string();
                    let mut new_args = Vec::with_capacity(actual_args.len() + 1);
                    new_args.push(node_script.to_string_lossy().to_string());
                    new_args.append(&mut actual_args);
                    actual_args = new_args;
                } else {
                    return VerifyResult {
                        ok: false,
                        allowed: false,
                        skipped: true,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: String::new(),
                        duration_ms: 0,
                        reason: Some("cmd_shim_without_node_script".to_string()),
                    };
                }
            } else {
                actual_bin = found.to_string_lossy().to_string();
            }
        }
    }

    let started = Instant::now();
    let mut cmd = Command::new(&actual_bin);
    cmd.args(&actual_args)
        .current_dir(&opts.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_window(&mut cmd);

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return VerifyResult {
                ok: false,
                allowed: true,
                skipped: false,
                exit_code: Some(1),
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: elapsed_ms(started),
                reason: Some(e.to_string()),
            };
        }
    };

    let timeout_dur = Duration::from_millis(opts.timeout_ms.max(100));
    match tokio::time::timeout(timeout_dur, child.wait_with_output()).await {
        Ok(Ok(output)) => {
            let exit_code = output.status.code().unwrap_or(1);
            let ok = output.status.success();
            VerifyResult {
                ok,
                allowed: true,
                skipped: false,
                exit_code: Some(exit_code),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                duration_ms: elapsed_ms(started),
                reason: if ok {
                    None
                } else {
                    Some(format!("{exit_code}"))
                },
            }
        }
        Ok(Err(e)) => VerifyResult {
            ok: false,
            allowed: true,
            skipped: false,
            exit_code: Some(1),
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: elapsed_ms(started),
            reason: Some(e.to_string()),
        },
        Err(_) => VerifyResult {
            ok: false,
            allowed: true,
            skipped: false,
            exit_code: Some(1),
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: elapsed_ms(started),
            reason: Some("timeout".to_string()),
        },
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_safe_commands_and_subcommands() {
        assert!(validate_verify_command("pytest -q tests/test_a.py").allowed);
        assert!(validate_verify_command("cargo test -p agyro-gate").allowed);
        assert!(validate_verify_command("cargo clippy --all-targets").allowed);
        assert!(validate_verify_command("go test ./...").allowed);
        assert!(validate_verify_command("node --test test/a.test.mjs").allowed);
        assert!(validate_verify_command("npm test").allowed);
        assert!(validate_verify_command("pnpm run typecheck").allowed);
        assert!(validate_verify_command("python -m pytest -q").allowed);
        assert!(validate_verify_command("dotnet test").allowed);
        assert!(validate_verify_command("ohmyrust audit --changed").allowed);
    }

    #[test]
    fn blocks_metacharacters_and_disallowed_commands() {
        assert_eq!(
            validate_verify_command("cargo test && echo hi")
                .reason
                .as_deref(),
            Some("shell_metacharacter_blocked")
        );
        assert_eq!(
            validate_verify_command("pytest; whoami").reason.as_deref(),
            Some("shell_metacharacter_blocked")
        );
        assert_eq!(
            validate_verify_command("node script.js").reason.as_deref(),
            Some("node_subcommand_not_allowed")
        );
        assert_eq!(
            validate_verify_command("cargo publish").reason.as_deref(),
            Some("cargo_subcommand_not_allowed")
        );
        assert_eq!(
            validate_verify_command("npm install foo").reason.as_deref(),
            Some("npm_subcommand_not_allowed")
        );
        assert_eq!(
            validate_verify_command("python -m http.server")
                .reason
                .as_deref(),
            Some("python_module_not_allowed")
        );
        assert_eq!(
            validate_verify_command("powershell -Command dir")
                .reason
                .as_deref(),
            Some("binary_not_allowlisted:powershell")
        );
        assert_eq!(
            validate_verify_command("pytest \"unterminated")
                .reason
                .as_deref(),
            Some("unterminated_quote")
        );
    }
}
