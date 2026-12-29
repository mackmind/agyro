//! Official unmodified `gemini` CLI read-only runner and Colab Pro CCU accounting.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use agyro_core::config::build_sanitized_env;
use agyro_core::guardrails::{check_guardrail_allow, get_plan_limits, GuardrailCheckOptions};
use agyro_core::usage::{estimate_tokens, record_usage_event, RecordUsageOptions, UsageEvent};

use crate::gemini_types::{
    check_guardrail_async, colab_ccu_rate, record_event_async, refusal_from_guardrail,
    ColabCcuOptions, GeminiCliOptions, GeminiProResult, COLAB_GUIDANCE, GEMINI_CLI_FALLBACK_HINT,
    ROUTER_FALLBACK_HINT,
};

fn parse_cli_json(raw: &str) -> (String, Option<Value>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    let mut parsed: Option<Value> = serde_json::from_str(trimmed).ok();
    if parsed.is_none() {
        for line in trimmed.lines().rev() {
            let l = line.trim();
            if !l.starts_with('{') && !l.starts_with('[') {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(l) {
                parsed = Some(v);
                break;
            }
        }
    }
    let Some(val) = parsed else {
        return (trimmed.to_string(), None);
    };
    match val {
        Value::Array(arr) => {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| {
                            item.get("response")
                                .or_else(|| item.get("text"))
                                .or_else(|| item.get("content"))
                                .and_then(Value::as_str)
                        })
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                })
                .collect();
            (parts.join("\n"), None)
        }
        Value::Object(ref obj) => {
            let text = obj
                .get("response")
                .or_else(|| obj.get("text"))
                .or_else(|| obj.get("output"))
                .or_else(|| obj.get("content"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .or_else(|| {
                    obj.get("candidates")
                        .and_then(Value::as_array)
                        .and_then(|c| c.first())
                        .and_then(|c0| c0.pointer("/content/parts"))
                        .and_then(Value::as_array)
                        .map(|parts| {
                            parts
                                .iter()
                                .filter_map(|p| p.get("text").and_then(Value::as_str))
                                .collect::<String>()
                        })
                })
                .unwrap_or_default();
            let stats = obj
                .get("stats")
                .or_else(|| obj.get("usage"))
                .or_else(|| obj.get("usageMetadata"))
                .cloned();
            (text, stats)
        }
        other => (other.to_string(), None),
    }
}

fn find_on_path_sync(bin: &str) -> Option<PathBuf> {
    let candidate = Path::new(bin);
    if candidate.components().count() > 1 {
        return candidate.exists().then(|| candidate.to_path_buf());
    }
    let path_var = std::env::var_os("PATH").or_else(|| std::env::var_os("Path"))?;
    let exts: Vec<&str> = if cfg!(windows) {
        vec![".cmd", ".bat", ".exe", ""]
    } else {
        vec![""]
    };
    for dir in std::env::split_paths(&path_var) {
        for ext in &exts {
            let p = if ext.is_empty() || bin.to_ascii_lowercase().ends_with(ext) {
                dir.join(bin)
            } else {
                dir.join(format!("{bin}{ext}"))
            };
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn win_shim_target_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)"%~?dp0\\([^"]+\.(?:m?js|cjs))""#).ok())
        .as_ref()
}

fn resolve_gemini_invocation_sync(bin: &str) -> (String, Vec<String>) {
    if !cfg!(windows) {
        return (bin.to_string(), Vec::new());
    }
    let Some(path) = find_on_path_sync(bin) else {
        return (bin.to_string(), Vec::new());
    };
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".exe") {
        return (path.to_string_lossy().into_owned(), Vec::new());
    }
    if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Some(dir) = path.parent() {
                if let Some(rel) = win_shim_target_re()
                    .and_then(|re| re.captures(&content))
                    .and_then(|cap| cap.get(1))
                {
                    let script = dir.join(rel.as_str());
                    if script.is_file() {
                        return (
                            "node".to_string(),
                            vec![script.to_string_lossy().into_owned()],
                        );
                    }
                }
            }
        }
        let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
        return (
            comspec,
            vec![
                "/d".to_string(),
                "/s".to_string(),
                "/c".to_string(),
                path.to_string_lossy().into_owned(),
            ],
        );
    }
    (path.to_string_lossy().into_owned(), Vec::new())
}

/// Invoke the official unmodified `gemini` CLI in read-only mode with sanitized env and `CREATE_NO_WINDOW`.
pub async fn run_gemini_cli_readonly(opts: GeminiCliOptions) -> GeminiProResult {
    let check = check_guardrail_async(
        "geminiCli",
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

    // Hard ToS fuse: strip Antigravity/ADC/Google/Gemini/CloudSDK credentials even if cfg.acp omits them.
    let mut env = build_sanitized_env(&opts.cfg.acp, None);
    env.retain(|k, _| {
        let up = k.to_ascii_uppercase();
        !up.starts_with("ANTIGRAVITY_") && up != "GOOGLE_APPLICATION_CREDENTIALS"
    });

    let limits = get_plan_limits(&opts.cfg);
    let bin = opts
        .bin_override
        .filter(|s| !s.is_empty())
        .or_else(|| {
            limits
                .pointer("/geminiCli/bin")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "gemini".to_string());

    let bin_for_resolve = bin.clone();
    let (spawn_cmd, mut spawn_args) =
        tokio::task::spawn_blocking(move || resolve_gemini_invocation_sync(&bin_for_resolve))
            .await
            .unwrap_or_else(|_| (bin, Vec::new()));

    let use_stdin = opts.prompt.chars().count() > 4_000
        || opts.prompt.contains('\n')
        || opts.prompt.contains('\r');
    if use_stdin {
        spawn_args.extend([
            "-p".to_string(),
            String::new(),
            "--output-format".to_string(),
            "json".to_string(),
        ]);
    } else {
        spawn_args.extend([
            "-p".to_string(),
            opts.prompt.clone(),
            "--output-format".to_string(),
            "json".to_string(),
        ]);
    }

    let mut cmd = Command::new(&spawn_cmd);
    cmd.args(&spawn_args)
        .env_clear()
        .envs(&env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if use_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    if let Some(ref cwd) = opts.cwd {
        cmd.current_dir(cwd);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let started_at = Instant::now();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            if err.kind() == std::io::ErrorKind::NotFound {
                return GeminiProResult {
                    ok: false,
                    unavailable: true,
                    error: Some(err.to_string()),
                    fallback_hint: Some(GEMINI_CLI_FALLBACK_HINT.to_string()),
                    ..Default::default()
                };
            }
            return GeminiProResult {
                ok: false,
                error: Some(err.to_string()),
                ..Default::default()
            };
        }
    };

    if use_stdin {
        if let Some(mut stdin) = child.stdin.take() {
            if let Err(err) = stdin.write_all(opts.prompt.as_bytes()).await {
                eprintln!("[gemini-cli] stdin write failed: {err}");
            }
            drop(stdin);
        }
    }

    let output = if opts.timeout_ms > 0 {
        match tokio::time::timeout(
            Duration::from_millis(opts.timeout_ms),
            child.wait_with_output(),
        )
        .await
        {
            Ok(Ok(out)) => out,
            Ok(Err(err)) => {
                return GeminiProResult {
                    ok: false,
                    error: Some(err.to_string()),
                    ..Default::default()
                };
            }
            Err(_) => {
                return GeminiProResult {
                    ok: false,
                    error: Some(format!("gemini CLI timed out after {}ms", opts.timeout_ms)),
                    ..Default::default()
                };
            }
        }
    } else {
        match child.wait_with_output().await {
            Ok(out) => out,
            Err(err) => {
                return GeminiProResult {
                    ok: false,
                    error: Some(err.to_string()),
                    ..Default::default()
                };
            }
        }
    };

    let duration_ms = started_at.elapsed().as_millis() as u64;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        let msg = if !stderr.trim().is_empty() {
            stderr.trim()
        } else if !stdout.trim().is_empty() {
            stdout.trim()
        } else {
            "gemini CLI exited non-zero"
        };
        let clipped: String = msg.chars().take(2_000).collect();
        return GeminiProResult {
            ok: false,
            status: Some(Value::from(code)),
            error: Some(clipped),
            raw: Some(stdout),
            stderr: Some(stderr),
            duration_ms: Some(duration_ms),
            ..Default::default()
        };
    }

    let (parsed_text, stats) = parse_cli_json(&stdout);
    let entry = record_event_async(
        UsageEvent {
            kind: Some("gemini_cli".to_string()),
            route_id: Some("gemini-cli".to_string()),
            engine: Some("gemini-cli".to_string()),
            model: Some("gemini-cli".to_string()),
            status: Some("ok".to_string()),
            duration_ms: duration_ms as f64,
            input_tokens: estimate_tokens(&opts.prompt),
            output_tokens: estimate_tokens(&parsed_text),
            tokens_estimated: true,
            saved_agy_turn: true,
            ..Default::default()
        },
        opts.ledger_path,
    )
    .await;

    GeminiProResult {
        ok: true,
        text: Some(parsed_text),
        stats,
        raw: Some(stdout),
        stderr: Some(stderr),
        duration_ms: Some(duration_ms),
        entry,
        ..Default::default()
    }
}

/// Log Colab Pro CCU consumption against the monthly `colabPro` guardrail.
pub fn record_colab_ccu_usage(opts: ColabCcuOptions) -> GeminiProResult {
    let gpu_key = if opts.gpu.trim().is_empty() {
        "T4".to_string()
    } else {
        opts.gpu.trim().to_ascii_uppercase()
    };
    let rate = colab_ccu_rate(&gpu_key);
    let minutes = if opts.minutes.is_finite() {
        opts.minutes.max(0.0)
    } else {
        0.0
    };
    let ccu_used = match opts.ccu.filter(|c| c.is_finite()) {
        Some(explicit) => explicit.max(0.0),
        None => rate * minutes / 60.0,
    };

    let check = check_guardrail_allow(
        "colabPro",
        &opts.cfg,
        &GuardrailCheckOptions {
            ledger_path: opts.ledger_path.as_deref(),
            now_ms: None,
            external_balances: None,
            estimated_cost_usd: 0.0,
            estimated_calls: 0,
            estimated_ccu: ccu_used,
        },
    );
    if !check.allowed {
        let mut r = refusal_from_guardrail(check, COLAB_GUIDANCE);
        r.gpu = Some(gpu_key);
        r.minutes = Some(minutes);
        r.ccu_used = Some(ccu_used);
        r.guidance = Some(COLAB_GUIDANCE.to_string());
        return r;
    }

    let entry = record_usage_event(
        UsageEvent {
            kind: Some("colab_ccu".to_string()),
            route_id: Some("colab-pro".to_string()),
            engine: Some("colab-pro".to_string()),
            model: Some(gpu_key.clone()),
            status: Some("ok".to_string()),
            ccu_used: Some(ccu_used),
            note: opts.note.filter(|s| !s.is_empty()),
            ..Default::default()
        },
        &RecordUsageOptions {
            ledger_path: opts.ledger_path.as_deref(),
            skip_cooldown: true,
            now_ms: None,
        },
    );

    GeminiProResult {
        ok: true,
        gpu: Some(gpu_key),
        minutes: Some(minutes),
        ccu_used: Some(ccu_used),
        guardrail: Some(check),
        entry: Some(entry),
        guidance: Some(COLAB_GUIDANCE.to_string()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_json_variants_and_noise() {
        let (text, stats) =
            parse_cli_json("log line\n{\"response\":\"pong\",\"stats\":{\"tokens\":7}}\n");
        assert_eq!(text, "pong");
        assert_eq!(
            stats.and_then(|s| s.get("tokens").and_then(Value::as_u64)),
            Some(7)
        );
        let (text2, _) = parse_cli_json(
            "{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"},{\"text\":\"b\"}]}}]}",
        );
        assert_eq!(text2, "ab");
        assert_eq!(parse_cli_json("plain text output").0, "plain text output");
    }

    #[test]
    fn colab_ccu_rates_match_spec() {
        assert_eq!(colab_ccu_rate("T4"), 1.96);
        assert_eq!(colab_ccu_rate("l4"), 4.82);
        assert_eq!(colab_ccu_rate("A100"), 11.77);
        assert_eq!(colab_ccu_rate("V100"), 5.36);
        assert_eq!(colab_ccu_rate("CPU"), 0.08);
        assert_eq!(colab_ccu_rate("UNKNOWN"), 1.96);
    }
}
