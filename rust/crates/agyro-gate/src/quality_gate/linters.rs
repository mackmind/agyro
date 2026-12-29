//! Scripting/web linters for Layer 1 Quality Gate (Python, JS/TS, PowerShell, Shell)
//! plus shared helpers for `linters_native` and `targeted_tests`.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

use super::{
    clip_output, normalize_slashes, relative_slash_path, resolve_tool, run_cmd_async, CheckStatus,
    CmdOptions, GateCheck, RepoGateConfig,
};

pub(crate) fn simple_check(
    name: impl Into<String>,
    status: CheckStatus,
    detail: impl Into<String>,
) -> GateCheck {
    GateCheck {
        name: name.into(),
        status,
        files: None,
        exit_code: None,
        duration_ms: None,
        detail: detail.into(),
        tool: None,
        findings: None,
    }
}

pub(crate) fn is_js_ts_file(f: &str) -> bool {
    let low = f.to_ascii_lowercase();
    [".js", ".mjs", ".cjs", ".jsx", ".ts", ".tsx"]
        .iter()
        .any(|ext| low.ends_with(ext))
}

fn is_plain_js_file(f: &str) -> bool {
    let low = f.to_ascii_lowercase();
    [".js", ".mjs", ".cjs"].iter().any(|ext| low.ends_with(ext))
}

pub(crate) fn is_rust_file(f: &str) -> bool {
    let low = normalize_slashes(f).to_ascii_lowercase();
    low.ends_with(".rs") || low == "cargo.toml" || low.ends_with("/cargo.toml")
}

pub(crate) fn is_go_file(f: &str) -> bool {
    let low = normalize_slashes(f).to_ascii_lowercase();
    low.ends_with(".go") || low == "go.mod" || low.ends_with("/go.mod")
}

pub(crate) fn root_label(cwd: &Path, root_dir: &Path) -> String {
    let rel = relative_slash_path(cwd, root_dir);
    if rel.is_empty() {
        ".".to_string()
    } else {
        rel
    }
}

pub(crate) fn go_packages(files: &[String]) -> Vec<String> {
    let mut pkgs = BTreeSet::new();
    for f in files {
        if !f.to_ascii_lowercase().ends_with(".go") {
            continue;
        }
        let norm = normalize_slashes(f);
        let dir = match norm.rfind('/') {
            Some(idx) => &norm[..idx],
            None => ".",
        };
        if dir.is_empty() || dir == "." {
            pkgs.insert("./".to_string());
        } else {
            pkgs.insert(format!("./{dir}"));
        }
    }
    pkgs.into_iter().collect()
}

pub(crate) fn non_empty_first<'a>(a: &'a str, b: &'a str, c: Option<&'a str>) -> &'a str {
    if !a.is_empty() {
        a
    } else if !b.is_empty() {
        b
    } else {
        c.unwrap_or("")
    }
}

/// Python checks: `ruff` (lint + security rules) and `pyright`/`mypy` (never both).
pub async fn check_python_async(
    cwd: &Path,
    py_files: &[String],
    repo_cfg: &RepoGateConfig,
    timeout_ms: u64,
    secrets: &[String],
) -> Vec<GateCheck> {
    if py_files.is_empty() {
        return Vec::new();
    }
    let mut checks = Vec::new();
    let opts = CmdOptions {
        cwd: cwd.to_path_buf(),
        timeout_ms,
        input: None,
        env: None,
    };

    if let Some(ruff) = resolve_tool("ruff", &[]).await {
        let mut args = vec![
            "check".into(),
            "--select".into(),
            "E,F,W,B,S".into(),
            "--no-fix".into(),
        ];
        args.extend(py_files.iter().cloned());
        let r = run_cmd_async(&ruff, &args, &opts).await;
        let ok = !r.timed_out && r.status == Some(0);
        let detail = if ok {
            format!("0 błędów ({} plików)", py_files.len())
        } else {
            clip_output(
                non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                secrets,
            )
        };
        checks.push(GateCheck {
            name: "python:ruff".into(),
            status: if ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            files: Some(py_files.len()),
            exit_code: r.status,
            duration_ms: Some(r.duration_ms),
            detail,
            tool: None,
            findings: None,
        });
    } else {
        checks.push(simple_check(
            "python:ruff",
            CheckStatus::Skipped,
            "ruff nieznaleziony",
        ));
    }

    let configured = repo_cfg.get_str("pythonTypechecker");
    if configured == Some("off") {
        checks.push(simple_check(
            "python:typecheck",
            CheckStatus::Skipped,
            "wyłączone w bugbot.json",
        ));
        return checks;
    }

    let prefer_mypy = configured == Some("mypy");
    let primary = if prefer_mypy { "mypy" } else { "pyright" };
    let fallback = if prefer_mypy { "pyright" } else { "mypy" };
    let checker = match resolve_tool(primary, &[]).await {
        Some(b) => Some(b),
        None => resolve_tool(fallback, &[]).await,
    };
    let Some(checker_bin) = checker else {
        checks.push(simple_check(
            "python:typecheck",
            CheckStatus::Skipped,
            "brak pyright/mypy",
        ));
        return checks;
    };

    let actual_name = if checker_bin
        .file_name()
        .is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().contains("mypy"))
    {
        "mypy"
    } else {
        "pyright"
    };
    let mut args = vec![if actual_name == "pyright" {
        "--outputjson"
    } else {
        "--no-error-summary"
    }
    .into()];
    args.extend(py_files.iter().cloned());
    let r = run_cmd_async(&checker_bin, &args, &opts).await;

    let mut parsed_detail = None;
    if actual_name == "pyright" && r.stdout.starts_with('{') {
        if let Ok(parsed) = serde_json::from_str::<Value>(&r.stdout) {
            let errs: Vec<&Value> = parsed
                .get("generalDiagnostics")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter(|d| d.get("severity").and_then(Value::as_str) == Some("error"))
                        .collect()
                })
                .unwrap_or_default();
            if errs.is_empty() {
                checks.push(GateCheck {
                    name: format!("python:{actual_name}"),
                    status: CheckStatus::Pass,
                    files: Some(py_files.len()),
                    exit_code: Some(0),
                    duration_ms: Some(r.duration_ms),
                    detail: format!("0 błędów typów ({} plików)", py_files.len()),
                    tool: None,
                    findings: None,
                });
                return checks;
            }
            let lines: Vec<String> = errs
                .iter()
                .take(12)
                .map(|d| {
                    let f = d.get("file").and_then(Value::as_str).unwrap_or("");
                    let rel = relative_slash_path(cwd, Path::new(f));
                    let line = d
                        .get("range")
                        .and_then(|rg| rg.get("start"))
                        .and_then(|st| st.get("line"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        + 1;
                    let msg = d.get("message").and_then(Value::as_str).unwrap_or("");
                    format!("{rel}:{line} — {msg}")
                })
                .collect();
            parsed_detail = Some(lines.join("\n"));
        }
    }
    let ok = !r.timed_out && r.status == Some(0);
    let detail = parsed_detail.unwrap_or_else(|| {
        if ok {
            format!("0 błędów typów ({} plików)", py_files.len())
        } else {
            clip_output(
                non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                secrets,
            )
        }
    });
    checks.push(GateCheck {
        name: format!("python:{actual_name}"),
        status: if ok {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        files: Some(py_files.len()),
        exit_code: r.status,
        duration_ms: Some(r.duration_ms),
        detail,
        tool: None,
        findings: None,
    });
    checks
}

/// JS/TS checks: `node --check` on plain JS plus local `eslint` or global `biome` (never both).
pub async fn check_js_ts_async(
    cwd: &Path,
    js_files: &[String],
    timeout_ms: u64,
    secrets: &[String],
) -> Vec<GateCheck> {
    if js_files.is_empty() {
        return Vec::new();
    }
    let mut checks = Vec::new();
    let plain_js: Vec<String> = js_files
        .iter()
        .filter(|f| is_plain_js_file(f))
        .cloned()
        .collect();
    if !plain_js.is_empty() {
        let mut failed = Vec::new();
        let mut dur = 0u64;
        let opts = CmdOptions {
            cwd: cwd.to_path_buf(),
            timeout_ms: 8_000,
            input: None,
            env: None,
        };
        for f in &plain_js {
            let r = run_cmd_async(Path::new("node"), &["--check".into(), f.clone()], &opts).await;
            dur = dur.saturating_add(r.duration_ms);
            if r.status != Some(0) {
                failed.push(format!(
                    "{f}: {}",
                    clip_output(
                        non_empty_first(&r.stderr, &r.stdout, r.error.as_deref()),
                        secrets
                    )
                ));
            }
        }
        let ok = failed.is_empty();
        checks.push(GateCheck {
            name: "js:node-check".into(),
            status: if ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            files: Some(plain_js.len()),
            exit_code: None,
            duration_ms: Some(dur),
            detail: if ok {
                format!("składnia OK ({} plików)", plain_js.len())
            } else {
                failed.join("\n")
            },
            tool: None,
            findings: None,
        });
    }

    let eslint_name = if cfg!(windows) {
        "eslint.cmd"
    } else {
        "eslint"
    };
    let local_eslint = cwd.join("node_modules").join(".bin").join(eslint_name);
    let opts = CmdOptions {
        cwd: cwd.to_path_buf(),
        timeout_ms,
        input: None,
        env: None,
    };
    if tokio::fs::try_exists(&local_eslint).await.unwrap_or(false) {
        let mut args = vec!["--no-warn-ignored".to_string()];
        args.extend(js_files.iter().cloned());
        let r = run_cmd_async(&local_eslint, &args, &opts).await;
        let ok = !r.timed_out && r.status == Some(0);
        let detail = if ok {
            format!("0 błędów ({} plików)", js_files.len())
        } else {
            clip_output(
                non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                secrets,
            )
        };
        checks.push(GateCheck {
            name: "js:eslint(local)".into(),
            status: if ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            files: Some(js_files.len()),
            exit_code: r.status,
            duration_ms: Some(r.duration_ms),
            detail,
            tool: None,
            findings: None,
        });
    } else if let Some(biome) = resolve_tool("biome", &[]).await {
        let mut args = vec!["lint".into(), "--diagnostic-level=error".into()];
        args.extend(js_files.iter().cloned());
        let r = run_cmd_async(&biome, &args, &opts).await;
        let ok = !r.timed_out && r.status == Some(0);
        let detail = if ok {
            format!("0 błędów ({} plików)", js_files.len())
        } else {
            clip_output(
                non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                secrets,
            )
        };
        checks.push(GateCheck {
            name: "js:biome".into(),
            status: if ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            files: Some(js_files.len()),
            exit_code: r.status,
            duration_ms: Some(r.duration_ms),
            detail,
            tool: None,
            findings: None,
        });
    } else {
        checks.push(simple_check(
            "js:lint",
            CheckStatus::Skipped,
            "brak lokalnego eslint i globalnego biome",
        ));
    }
    checks
}

/// PowerShell checks via `PSScriptAnalyzer`.
pub async fn check_powershell_async(
    cwd: &Path,
    ps_files: &[String],
    repo_cfg: &RepoGateConfig,
    timeout_ms: u64,
    secrets: &[String],
) -> Vec<GateCheck> {
    if ps_files.is_empty() {
        return Vec::new();
    }
    let sev_list = repo_cfg
        .get_string_list("psSeverity")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec!["Error".into()]);
    let sev_arg = sev_list
        .iter()
        .map(|s| format!("'{}'", s.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",");
    let file_args = ps_files
        .iter()
        .map(|f| format!("'{}'", f.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",");
    let script = format!(
        "if (-not (Get-Module -ListAvailable PSScriptAnalyzer)) {{ exit 42 }}; \
         $all = @({file_args}) | ForEach-Object {{ Invoke-ScriptAnalyzer -Path $_ }}; \
         $fail = @($all | Where-Object {{ $_.Severity.ToString() -in @({sev_arg}) }}); \
         $warns = @($all | Where-Object {{ $_.Severity.ToString() -eq 'Warning' }}).Count; \
         if ($fail.Count -gt 0) {{ $fail | ForEach-Object {{ \"$($_.ScriptName):$($_.Line) [$($_.Severity)/$($_.RuleName)] $($_.Message)\" }}; exit 1 }} \
         else {{ Write-Output \"WARNS:$warns\"; exit 0 }}"
    );
    let opts = CmdOptions {
        cwd: cwd.to_path_buf(),
        timeout_ms,
        input: None,
        env: None,
    };
    let r = run_cmd_async(
        Path::new("powershell.exe"),
        &[
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            script,
        ],
        &opts,
    )
    .await;
    if r.status == Some(42) {
        return vec![simple_check(
            "ps:PSScriptAnalyzer",
            CheckStatus::Skipped,
            "moduł PSScriptAnalyzer niezainstalowany",
        )];
    }
    let warn_note = r
        .stdout
        .find("WARNS:")
        .and_then(|idx| {
            r.stdout[idx + 6..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse::<u64>()
                .ok()
        })
        .filter(|n| *n > 0)
        .map(|n| format!("; {n} ostrzeżeń"))
        .unwrap_or_default();
    let ok = !r.timed_out && r.status == Some(0);
    let detail = if ok {
        format!("0 błędów ({} plików{warn_note})", ps_files.len())
    } else {
        clip_output(
            non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
            secrets,
        )
    };
    vec![GateCheck {
        name: "ps:PSScriptAnalyzer".into(),
        status: if ok {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        files: Some(ps_files.len()),
        exit_code: r.status,
        duration_ms: Some(r.duration_ms),
        detail,
        tool: None,
        findings: None,
    }]
}

/// Shell script checks via `shellcheck`.
pub async fn check_shell_async(
    cwd: &Path,
    sh_files: &[String],
    timeout_ms: u64,
    secrets: &[String],
) -> Vec<GateCheck> {
    if sh_files.is_empty() {
        return Vec::new();
    }
    let Some(sc) = resolve_tool("shellcheck", &[]).await else {
        return vec![simple_check(
            "sh:shellcheck",
            CheckStatus::Skipped,
            "shellcheck nieznaleziony",
        )];
    };
    let mut args = vec!["--severity=error".to_string()];
    args.extend(sh_files.iter().cloned());
    let opts = CmdOptions {
        cwd: cwd.to_path_buf(),
        timeout_ms,
        input: None,
        env: None,
    };
    let r = run_cmd_async(&sc, &args, &opts).await;
    let ok = !r.timed_out && r.status == Some(0);
    let detail = if ok {
        format!("0 błędów ({} plików)", sh_files.len())
    } else {
        clip_output(
            non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
            secrets,
        )
    };
    vec![GateCheck {
        name: "sh:shellcheck".into(),
        status: if ok {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        files: Some(sh_files.len()),
        exit_code: r.status,
        duration_ms: Some(r.duration_ms),
        detail,
        tool: None,
        findings: None,
    }]
}
