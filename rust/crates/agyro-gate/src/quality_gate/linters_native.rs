//! Native toolchain linters for Layer 1 Quality Gate (Rust & Go).
//! Split out from `linters.rs` to keep every source file well under 700 lines.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use super::linters::{go_packages, non_empty_first, root_label, simple_check};
use super::{
    clip_output, env_with_tool_dirs, find_nearest_manifest_roots, home_dir, relative_slash_path,
    resolve_abs_path, resolve_tool, run_cmd_async, CheckStatus, CmdOptions, GateCheck,
    RepoGateConfig,
};

struct AuditCall<'a> {
    check_name: &'a str,
    tool_label: &'a str,
    bin: &'a Path,
    args: &'a [String],
    root_dir: &'a Path,
    file_count: usize,
    suffix: &'a str,
    timeout_ms: u64,
    secrets: &'a [String],
}

fn parse_json_output(text: &str) -> Option<Value> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(s) {
        return Some(v);
    }
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    if end > start {
        serde_json::from_str::<Value>(&s[start..=end]).ok()
    } else {
        None
    }
}

fn format_tool_findings(findings: &[Value], cwd: &Path, max: usize) -> String {
    let mut lines = Vec::new();
    for f in findings.iter().take(max) {
        let raw = f
            .get("file")
            .or_else(|| f.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("?");
        let abs = resolve_abs_path(cwd, Path::new(raw));
        let rel = relative_slash_path(cwd, &abs);
        let file = if rel.is_empty() { raw } else { &rel };
        let line = f
            .get("line")
            .or_else(|| f.get("line_no"))
            .or_else(|| f.get("row"))
            .and_then(Value::as_u64);
        let rule = f
            .get("rule")
            .or_else(|| f.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("rule");
        let sev = f
            .get("severity")
            .and_then(Value::as_str)
            .map(|s| format!("/{s}"))
            .unwrap_or_default();
        let msg = f
            .get("message")
            .or_else(|| f.get("msg"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let line_part = line.map(|l| format!(":{l}")).unwrap_or_default();
        let msg_part = if msg.is_empty() {
            String::new()
        } else {
            format!(" {msg}")
        };
        lines.push(format!("{file}{line_part} [{rule}{sev}]{msg_part}"));
    }
    if findings.len() > max {
        lines.push(format!("… +{} more", findings.len() - max));
    }
    lines.join("\n")
}

fn missing_rust_component(output: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)is not installed for the toolchain|is required to be installed|rustup component add",
        )
        .ok()
    })
    .as_ref()
    .is_some_and(|r| r.is_match(output))
}

async fn run_audit_tool(call: AuditCall<'_>) -> GateCheck {
    let opts = CmdOptions {
        cwd: call.root_dir.to_path_buf(),
        timeout_ms: call.timeout_ms.min(10_000),
        input: None,
        env: None,
    };
    let r = run_cmd_async(call.bin, call.args, &opts).await;
    let parsed = parse_json_output(&r.stdout);
    let score = parsed
        .as_ref()
        .and_then(|v| v.get("score"))
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| {
            if n.fract() == 0.0 {
                format!("score {}", n as i64)
            } else {
                format!("score {n}")
            }
        })
        .unwrap_or_else(|| "score ?".to_string());
    let findings: Vec<Value> = parsed
        .as_ref()
        .and_then(|v| v.get("findings"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|f| f.get("severity").and_then(Value::as_str) != Some("warning"))
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    if r.status == Some(0) {
        GateCheck {
            name: call.check_name.to_string(),
            status: CheckStatus::Pass,
            files: Some(call.file_count),
            exit_code: Some(0),
            duration_ms: Some(r.duration_ms),
            detail: format!(
                "{score} · {} plików zmienionych{}",
                call.file_count, call.suffix
            ),
            tool: None,
            findings: None,
        }
    } else if r.status == Some(2) {
        let body = if !findings.is_empty() {
            format_tool_findings(&findings, call.root_dir, 10)
        } else {
            clip_output(
                non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                call.secrets,
            )
        };
        let count = if findings.is_empty() {
            "?".to_string()
        } else {
            findings.len().to_string()
        };
        GateCheck {
            name: call.check_name.to_string(),
            status: CheckStatus::Fail,
            files: Some(call.file_count),
            exit_code: Some(2),
            duration_ms: Some(r.duration_ms),
            detail: clip_output(
                &format!(
                    "{score} · {count} blokujących znalezisk{}\n{body}",
                    call.suffix
                ),
                call.secrets,
            ),
            tool: None,
            findings: None,
        }
    } else {
        let st = r
            .status
            .map(|c| c.to_string())
            .unwrap_or_else(|| "null".to_string());
        let to = if r.timed_out { ", timeout" } else { "" };
        let out = non_empty_first(&r.stdout, &r.stderr, r.error.as_deref());
        GateCheck {
            name: call.check_name.to_string(),
            status: CheckStatus::Fail,
            files: Some(call.file_count),
            exit_code: r.status,
            duration_ms: Some(r.duration_ms),
            detail: clip_output(
                &format!(
                    "błąd narzędzia {} (exit {st}{to}){}\n{out}",
                    call.tool_label, call.suffix
                ),
                call.secrets,
            ),
            tool: None,
            findings: None,
        }
    }
}

/// Rust checks per nearest `Cargo.toml`: `ohmyrust audit --changed`, `cargo fmt --check`, `cargo clippy`.
pub async fn check_rust_async(
    cwd: &Path,
    rust_files: &[String],
    repo_cfg: &RepoGateConfig,
    timeout_ms: u64,
    secrets: &[String],
) -> Vec<GateCheck> {
    if rust_files.is_empty() {
        return Vec::new();
    }
    let cwd_c = cwd.to_path_buf();
    let files_c = rust_files.to_vec();
    let roots = tokio::task::spawn_blocking(move || {
        find_nearest_manifest_roots(&cwd_c, &files_c, "Cargo.toml")
    })
    .await
    .unwrap_or_default();
    if roots.is_empty() {
        return vec![simple_check(
            "rust:manifest",
            CheckStatus::Skipped,
            "brak Cargo.toml",
        )];
    }

    let ohmyrust = resolve_tool("ohmyrust", &[]).await;
    let cargo = resolve_tool("cargo", &[]).await;
    let mut tool_dirs = Vec::new();
    if let Some(p) = cargo.as_ref().and_then(|c| c.parent()) {
        tool_dirs.push(p.to_path_buf());
    }
    if let Some(home) = home_dir() {
        tool_dirs.push(home.join(".cargo").join("bin"));
    }
    let cargo_env = env_with_tool_dirs(&tool_dirs);
    let multi = roots.len() > 1;
    let mut checks = Vec::new();

    for group in roots {
        let suffix = if multi {
            format!(" ({})", root_label(cwd, &group.root_dir))
        } else {
            String::new()
        };
        if repo_cfg.get_str("rustAudit") == Some("off") {
            checks.push(simple_check(
                "rust:ohmyrust-audit",
                CheckStatus::Skipped,
                format!("wyłączone w bugbot.json (rustAudit: \"off\"){suffix}"),
            ));
        } else if let Some(ref bin) = ohmyrust {
            let args = vec![
                "audit".into(),
                "--cwd".into(),
                group.root_dir.to_string_lossy().to_string(),
                "--changed".into(),
                "--json".into(),
            ];
            checks.push(
                run_audit_tool(AuditCall {
                    check_name: "rust:ohmyrust-audit",
                    tool_label: "ohmyrust",
                    bin,
                    args: &args,
                    root_dir: &group.root_dir,
                    file_count: group.files.len(),
                    suffix: &suffix,
                    timeout_ms,
                    secrets,
                })
                .await,
            );
        } else {
            checks.push(simple_check(
                "rust:ohmyrust-audit",
                CheckStatus::Skipped,
                format!("ohmyrust nieznaleziony{suffix}"),
            ));
        }

        if repo_cfg.get_str("rustFmt") == Some("off") {
            checks.push(simple_check(
                "rust:fmt",
                CheckStatus::Skipped,
                format!("wyłączone w bugbot.json (rustFmt: \"off\"){suffix}"),
            ));
        } else if let Some(ref cargo_bin) = cargo {
            let opts = CmdOptions {
                cwd: group.root_dir.clone(),
                timeout_ms: timeout_ms.min(15_000),
                input: None,
                env: cargo_env.clone(),
            };
            let r = run_cmd_async(cargo_bin, &["fmt".into(), "--check".into()], &opts).await;
            let status = if r.status == Some(0) {
                CheckStatus::Pass
            } else if missing_rust_component(&r.stdout) || missing_rust_component(&r.stderr) {
                CheckStatus::Skipped
            } else {
                CheckStatus::Fail
            };
            let detail = match status {
                CheckStatus::Pass => format!("cargo fmt --check OK{suffix}"),
                CheckStatus::Skipped => format!(
                    "komponent rustfmt niezainstalowany (rustup component add rustfmt){suffix}"
                ),
                CheckStatus::Fail => clip_output(
                    non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                    secrets,
                ),
            };
            checks.push(GateCheck {
                name: "rust:fmt".into(),
                status,
                files: None,
                exit_code: r.status,
                duration_ms: Some(r.duration_ms),
                detail,
                tool: None,
                findings: None,
            });
        } else {
            checks.push(simple_check(
                "rust:fmt",
                CheckStatus::Skipped,
                format!("cargo nieznaleziony{suffix}"),
            ));
        }

        if repo_cfg.get_str("rustClippy") == Some("off") {
            checks.push(simple_check(
                "rust:clippy",
                CheckStatus::Skipped,
                format!("wyłączone w bugbot.json (rustClippy: \"off\"){suffix}"),
            ));
        } else if let Some(ref cargo_bin) = cargo {
            let args = if let Some(custom) = repo_cfg
                .get_string_list("rustClippyArgs")
                .filter(|v| !v.is_empty())
            {
                let mut a = vec!["clippy".to_string()];
                a.extend(custom);
                a
            } else {
                let mut a = vec!["clippy".into(), "--all-targets".into()];
                if repo_cfg.get_str("rustClippy") != Some("warn") {
                    a.extend(["--".into(), "-D".into(), "warnings".into()]);
                }
                a
            };
            let opts = CmdOptions {
                cwd: group.root_dir.clone(),
                timeout_ms: timeout_ms.max(45_000),
                input: None,
                env: cargo_env.clone(),
            };
            let r = run_cmd_async(cargo_bin, &args, &opts).await;
            let status = if r.status == Some(0) {
                CheckStatus::Pass
            } else if missing_rust_component(&r.stdout) || missing_rust_component(&r.stderr) {
                CheckStatus::Skipped
            } else {
                CheckStatus::Fail
            };
            let detail = match status {
                CheckStatus::Pass => format!("cargo {} OK{suffix}", args.join(" ")),
                CheckStatus::Skipped => format!(
                    "komponent clippy niezainstalowany (rustup component add clippy){suffix}"
                ),
                CheckStatus::Fail => clip_output(
                    non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                    secrets,
                ),
            };
            checks.push(GateCheck {
                name: "rust:clippy".into(),
                status,
                files: None,
                exit_code: r.status,
                duration_ms: Some(r.duration_ms),
                detail,
                tool: None,
                findings: None,
            });
        } else {
            checks.push(simple_check(
                "rust:clippy",
                CheckStatus::Skipped,
                format!("cargo nieznaleziony{suffix}"),
            ));
        }
    }
    checks
}

/// Go checks per nearest `go.mod`: `ohmygo audit`, `gofmt -l`, `go vet`, `golangci-lint`.
pub async fn check_go_async(
    cwd: &Path,
    go_files: &[String],
    repo_cfg: &RepoGateConfig,
    timeout_ms: u64,
    secrets: &[String],
) -> Vec<GateCheck> {
    if go_files.is_empty() {
        return Vec::new();
    }
    let cwd_c = cwd.to_path_buf();
    let files_c = go_files.to_vec();
    let roots = tokio::task::spawn_blocking(move || {
        find_nearest_manifest_roots(&cwd_c, &files_c, "go.mod")
    })
    .await
    .unwrap_or_default();
    if roots.is_empty() {
        return vec![simple_check(
            "go:manifest",
            CheckStatus::Skipped,
            "brak go.mod",
        )];
    }

    let ohmygo = resolve_tool("ohmygo", &[]).await;
    let go = resolve_tool("go", &[]).await;
    let gofmt = resolve_tool("gofmt", &[]).await;
    let golangci = resolve_tool("golangci-lint", &[]).await;
    let mut tool_dirs = Vec::new();
    if let Some(p) = go.as_ref().and_then(|b| b.parent()) {
        tool_dirs.push(p.to_path_buf());
    }
    if let Some(p) = gofmt.as_ref().and_then(|b| b.parent()) {
        tool_dirs.push(p.to_path_buf());
    }
    if let Some(home) = home_dir() {
        tool_dirs.push(home.join("go").join("bin"));
    }
    tool_dirs.push(PathBuf::from(r"C:\Program Files\Go\bin"));
    let go_env = env_with_tool_dirs(&tool_dirs);
    let multi = roots.len() > 1;
    let mut checks = Vec::new();

    for group in roots {
        let suffix = if multi {
            format!(" ({})", root_label(cwd, &group.root_dir))
        } else {
            String::new()
        };
        let pkgs = go_packages(&group.files);
        let rel_go_files: Vec<String> = group
            .files
            .iter()
            .filter(|f| f.to_ascii_lowercase().ends_with(".go"))
            .cloned()
            .collect();

        if repo_cfg.get_str("goAudit") == Some("off") {
            checks.push(simple_check(
                "go:ohmygo-audit",
                CheckStatus::Skipped,
                format!("wyłączone w bugbot.json (goAudit: \"off\"){suffix}"),
            ));
        } else if let Some(ref bin) = ohmygo {
            let args = vec![
                "audit".into(),
                "--cwd".into(),
                group.root_dir.to_string_lossy().to_string(),
                "--json".into(),
            ];
            checks.push(
                run_audit_tool(AuditCall {
                    check_name: "go:ohmygo-audit",
                    tool_label: "ohmygo",
                    bin,
                    args: &args,
                    root_dir: &group.root_dir,
                    file_count: group.files.len(),
                    suffix: &suffix,
                    timeout_ms,
                    secrets,
                })
                .await,
            );
        } else {
            checks.push(simple_check(
                "go:ohmygo-audit",
                CheckStatus::Skipped,
                format!("ohmygo nieznaleziony{suffix}"),
            ));
        }

        if let Some(ref fmt_bin) = gofmt {
            if rel_go_files.is_empty() {
                checks.push(simple_check(
                    "go:gofmt",
                    CheckStatus::Skipped,
                    format!("brak zmienionych plików .go{suffix}"),
                ));
            } else {
                let mut args = vec!["-l".to_string()];
                args.extend(rel_go_files.iter().cloned());
                let opts = CmdOptions {
                    cwd: group.root_dir.clone(),
                    timeout_ms: timeout_ms.min(15_000),
                    input: None,
                    env: go_env.clone(),
                };
                let r = run_cmd_async(fmt_bin, &args, &opts).await;
                let dirty: Vec<&str> = r
                    .stdout
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let ok = !r.timed_out && r.status == Some(0) && dirty.is_empty();
                let detail = if ok {
                    format!("gofmt OK ({} plików){suffix}", rel_go_files.len())
                } else if !dirty.is_empty() {
                    clip_output(
                        &format!("niesformatowane pliki{suffix}: {}", dirty.join(", ")),
                        secrets,
                    )
                } else {
                    let fb = non_empty_first(&r.stderr, "", r.error.as_deref());
                    let msg = if fb.is_empty() {
                        format!("exit {:?}", r.status)
                    } else {
                        fb.to_string()
                    };
                    clip_output(&format!("niesformatowane pliki{suffix}: {msg}"), secrets)
                };
                checks.push(GateCheck {
                    name: "go:gofmt".into(),
                    status: if ok {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    files: Some(rel_go_files.len()),
                    exit_code: r.status,
                    duration_ms: Some(r.duration_ms),
                    detail,
                    tool: None,
                    findings: None,
                });
            }
        } else {
            checks.push(simple_check(
                "go:gofmt",
                CheckStatus::Skipped,
                format!("gofmt nieznaleziony{suffix}"),
            ));
        }

        if let Some(ref go_bin) = go {
            if pkgs.is_empty() {
                checks.push(simple_check(
                    "go:vet",
                    CheckStatus::Skipped,
                    format!("brak zmienionych pakietów .go{suffix}"),
                ));
            } else {
                let mut args = vec!["vet".to_string()];
                args.extend(pkgs.iter().cloned());
                let opts = CmdOptions {
                    cwd: group.root_dir.clone(),
                    timeout_ms,
                    input: None,
                    env: go_env.clone(),
                };
                let r = run_cmd_async(go_bin, &args, &opts).await;
                let ok = !r.timed_out && r.status == Some(0);
                let detail = if ok {
                    format!("go vet OK ({}){suffix}", pkgs.join(", "))
                } else {
                    clip_output(
                        non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                        secrets,
                    )
                };
                checks.push(GateCheck {
                    name: "go:vet".into(),
                    status: if ok {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    files: Some(pkgs.len()),
                    exit_code: r.status,
                    duration_ms: Some(r.duration_ms),
                    detail,
                    tool: None,
                    findings: None,
                });
            }
        } else {
            checks.push(simple_check(
                "go:vet",
                CheckStatus::Skipped,
                format!("go nieznaleziony{suffix}"),
            ));
        }

        if repo_cfg.get_str("goLint") == Some("off") {
            checks.push(simple_check(
                "go:golangci-lint",
                CheckStatus::Skipped,
                format!("wyłączone w bugbot.json (goLint: \"off\"){suffix}"),
            ));
        } else if let Some(ref gl_bin) = golangci {
            if go.is_none() {
                checks.push(simple_check(
                    "go:golangci-lint",
                    CheckStatus::Skipped,
                    format!("golangci-lint wymaga toolchainu go{suffix}"),
                ));
            } else if pkgs.is_empty() {
                checks.push(simple_check(
                    "go:golangci-lint",
                    CheckStatus::Skipped,
                    format!("brak zmienionych pakietów .go{suffix}"),
                ));
            } else {
                let mut args = vec!["run".to_string()];
                args.extend(pkgs.iter().cloned());
                let opts = CmdOptions {
                    cwd: group.root_dir.clone(),
                    timeout_ms: timeout_ms.max(45_000),
                    input: None,
                    env: go_env.clone(),
                };
                let r = run_cmd_async(gl_bin, &args, &opts).await;
                let ok = !r.timed_out && r.status == Some(0);
                let detail = if ok {
                    format!("golangci-lint OK ({}){suffix}", pkgs.join(", "))
                } else {
                    clip_output(
                        non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                        secrets,
                    )
                };
                checks.push(GateCheck {
                    name: "go:golangci-lint".into(),
                    status: if ok {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    files: Some(pkgs.len()),
                    exit_code: r.status,
                    duration_ms: Some(r.duration_ms),
                    detail,
                    tool: None,
                    findings: None,
                });
            }
        } else {
            checks.push(simple_check(
                "go:golangci-lint",
                CheckStatus::Skipped,
                format!("golangci-lint nieznaleziony{suffix}"),
            ));
        }
    }
    checks
}
