//! Step 3 (Targeted Fast Tests) for Layer 1 Quality Gate.
//! Split out from `linters.rs` to keep every source module well under 700 lines.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use regex::Regex;

use super::linters::{
    go_packages, is_go_file, is_rust_file, non_empty_first, root_label, simple_check,
};
use super::{
    clip_output, env_with_tool_dirs, find_nearest_manifest_roots, home_dir, normalize_slashes,
    resolve_tool, run_cmd_async, CheckStatus, CmdOptions, GateCheck, RepoGateConfig,
};

/// Step 3: Targeted fast tests honoring `bugbot.json` `fastTestCommand`/`testCommand`
/// or matched test files.
pub async fn check_targeted_tests_async(
    cwd: &Path,
    changed_files: &[String],
    repo_cfg: &RepoGateConfig,
    timeout_ms: u64,
    secrets: &[String],
) -> Vec<GateCheck> {
    if let Some(cmd_str) = repo_cfg
        .get_str("fastTestCommand")
        .or_else(|| repo_cfg.get_str("testCommand"))
        .filter(|s| !s.trim().is_empty())
    {
        let opts = CmdOptions {
            cwd: cwd.to_path_buf(),
            timeout_ms,
            input: None,
            env: None,
        };
        let r = run_cmd_async(
            Path::new("powershell.exe"),
            &[
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-Command".to_string(),
                cmd_str.to_string(),
            ],
            &opts,
        )
        .await;
        let ok = !r.timed_out && r.status == Some(0);
        return vec![GateCheck {
            name: "tests:repo-configured".to_string(),
            status: if ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            files: None,
            exit_code: r.status,
            duration_ms: Some(r.duration_ms),
            detail: if ok {
                format!("PASS ({cmd_str})")
            } else {
                clip_output(
                    non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                    secrets,
                )
            },
            tool: None,
            findings: None,
        }];
    }

    let node_test_re =
        Regex::new(r"(?i)(?:^|/)test/.*\.test\.[cm]?[jt]sx?$|\.test\.[cm]?[jt]sx?$").ok();
    let py_test_re = Regex::new(r"(?i)(?:^|/)test_[^/]+\.py$|_test\.py$").ok();

    let mut node_tests = BTreeSet::new();
    let mut py_tests = BTreeSet::new();

    for f in changed_files {
        let norm = normalize_slashes(f);
        if node_test_re.as_ref().is_some_and(|r| r.is_match(&norm)) {
            node_tests.insert(norm.clone());
        }
        if py_test_re.as_ref().is_some_and(|r| r.is_match(&norm)) {
            py_tests.insert(norm.clone());
        }
        let p = Path::new(&norm);
        let ext = p
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase()))
            .unwrap_or_default();
        let base = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let dir = p.parent().unwrap_or_else(|| Path::new(""));
        if ext == ".py"
            && !base.to_ascii_lowercase().starts_with("test_")
            && !base.to_ascii_lowercase().ends_with("_test")
        {
            let sibling = normalize_slashes(&dir.join(format!("test_{base}.py")).to_string_lossy());
            for cand in [
                format!("tests/test_{base}.py"),
                format!("test/test_{base}.py"),
                sibling,
            ] {
                if tokio::fs::try_exists(cwd.join(&cand))
                    .await
                    .unwrap_or(false)
                {
                    py_tests.insert(cand);
                }
            }
        } else if matches!(ext.as_str(), ".js" | ".mjs" | ".cjs" | ".ts" | ".tsx")
            && !base.to_ascii_lowercase().ends_with(".test")
        {
            for t_ext in [".test.mjs", ".test.js", ".test.ts", ".test.tsx"] {
                let sibling =
                    normalize_slashes(&dir.join(format!("{base}{t_ext}")).to_string_lossy());
                for cand in [
                    format!("test/{base}{t_ext}"),
                    format!("tests/{base}{t_ext}"),
                    sibling,
                ] {
                    if tokio::fs::try_exists(cwd.join(&cand))
                        .await
                        .unwrap_or(false)
                    {
                        node_tests.insert(cand);
                    }
                }
            }
        }
    }

    if !node_tests.is_empty() {
        let mut args = vec!["--test".to_string()];
        let count = node_tests.len();
        args.extend(node_tests);
        let opts = CmdOptions {
            cwd: cwd.to_path_buf(),
            timeout_ms,
            input: None,
            env: None,
        };
        let r = run_cmd_async(Path::new("node"), &args, &opts).await;
        let ok = !r.timed_out && r.status == Some(0);
        return vec![GateCheck {
            name: "tests:node-targeted".to_string(),
            status: if ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            files: Some(count),
            exit_code: r.status,
            duration_ms: Some(r.duration_ms),
            detail: if ok {
                format!("PASS ({count} plików testowych, targeted)")
            } else {
                clip_output(
                    non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                    secrets,
                )
            },
            tool: None,
            findings: None,
        }];
    }

    if !py_tests.is_empty() {
        if let Some(pytest) = resolve_tool("pytest", &[]).await {
            let mut args = vec!["-q".to_string(), "--maxfail=3".to_string()];
            let count = py_tests.len();
            args.extend(py_tests);
            let opts = CmdOptions {
                cwd: cwd.to_path_buf(),
                timeout_ms,
                input: None,
                env: None,
            };
            let r = run_cmd_async(&pytest, &args, &opts).await;
            let ok = !r.timed_out && r.status == Some(0);
            return vec![GateCheck {
                name: "tests:pytest-targeted".to_string(),
                status: if ok {
                    CheckStatus::Pass
                } else {
                    CheckStatus::Fail
                },
                files: Some(count),
                exit_code: r.status,
                duration_ms: Some(r.duration_ms),
                detail: if ok {
                    format!("PASS ({count} plików testowych, targeted)")
                } else {
                    clip_output(
                        non_empty_first(&r.stdout, &r.stderr, r.error.as_deref()),
                        secrets,
                    )
                },
                tool: None,
                findings: None,
            }];
        }
    }

    let native =
        check_native_targeted_tests_async(cwd, changed_files, repo_cfg, timeout_ms, secrets).await;
    if !native.is_empty() {
        return native;
    }

    vec![simple_check(
        "tests:targeted",
        CheckStatus::Skipped,
        "brak zmienionych plików testowych ani .agents/bugbot.json fastTestCommand (nie uruchamiam ślepo pełnej suity)",
    )]
}

async fn check_native_targeted_tests_async(
    cwd: &Path,
    changed_files: &[String],
    repo_cfg: &RepoGateConfig,
    timeout_ms: u64,
    secrets: &[String],
) -> Vec<GateCheck> {
    let mut checks = Vec::new();
    let rust_files: Vec<String> = changed_files
        .iter()
        .filter(|f| is_rust_file(f))
        .cloned()
        .collect();
    if !rust_files.is_empty() && repo_cfg.get_str("rustTests") != Some("off") {
        if let Some(cargo) = resolve_tool("cargo", &[]).await {
            let cwd_c = cwd.to_path_buf();
            let roots = tokio::task::spawn_blocking(move || {
                find_nearest_manifest_roots(&cwd_c, &rust_files, "Cargo.toml")
            })
            .await
            .unwrap_or_default();
            let mut tool_dirs = Vec::new();
            if let Some(p) = cargo.parent() {
                tool_dirs.push(p.to_path_buf());
            }
            if let Some(home) = home_dir() {
                tool_dirs.push(home.join(".cargo").join("bin"));
            }
            let cargo_env = env_with_tool_dirs(&tool_dirs);
            let multi = roots.len() > 1;
            for group in roots {
                let suffix = if multi {
                    format!(" ({})", root_label(cwd, &group.root_dir))
                } else {
                    String::new()
                };
                let probe_opts = CmdOptions {
                    cwd: group.root_dir.clone(),
                    timeout_ms: timeout_ms.min(10_000),
                    input: None,
                    env: cargo_env.clone(),
                };
                let nextest_probe = run_cmd_async(
                    &cargo,
                    &["nextest".to_string(), "--version".to_string()],
                    &probe_opts,
                )
                .await;
                let (args, label) = if nextest_probe.status == Some(0) {
                    (
                        vec![
                            "nextest".to_string(),
                            "run".to_string(),
                            "--no-fail-fast".to_string(),
                        ],
                        "cargo nextest run --no-fail-fast".to_string(),
                    )
                } else {
                    let manifest = tokio::fs::read_to_string(group.root_dir.join("Cargo.toml"))
                        .await
                        .unwrap_or_default();
                    let has_lib = tokio::fs::try_exists(group.root_dir.join("src").join("lib.rs"))
                        .await
                        .unwrap_or(false)
                        || manifest
                            .lines()
                            .any(|l| l.trim_start().starts_with("[lib]"));
                    let mut test_names = BTreeSet::new();
                    for f in &group.files {
                        let norm = normalize_slashes(f);
                        if let Some(rest) = norm.strip_prefix("tests/") {
                            if let Some(stem) = rest.strip_suffix(".rs") {
                                if !stem.contains('/') {
                                    test_names.insert(stem.to_string());
                                }
                            }
                        }
                    }
                    let src_changed = group.files.iter().any(|f| {
                        let norm = normalize_slashes(f);
                        norm == "Cargo.toml"
                            || ((norm.starts_with("src/")
                                || norm.starts_with("benches/")
                                || norm.starts_with("examples/"))
                                && norm.to_ascii_lowercase().ends_with(".rs"))
                    }) || test_names.is_empty();
                    let mut a = vec!["test".to_string()];
                    if src_changed {
                        a.push(if has_lib { "--lib" } else { "--bins" }.to_string());
                    }
                    for t in test_names {
                        a.push("--test".to_string());
                        a.push(t);
                    }
                    let lbl = format!("cargo {}", a.join(" "));
                    (a, lbl)
                };
                let opts = CmdOptions {
                    cwd: group.root_dir.clone(),
                    timeout_ms: timeout_ms.max(45_000),
                    input: None,
                    env: cargo_env.clone(),
                };
                let r = run_cmd_async(&cargo, &args, &opts).await;
                let ok = !r.timed_out && r.status == Some(0);
                checks.push(GateCheck {
                    name: "tests:cargo-targeted".to_string(),
                    status: if ok {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    files: Some(group.files.len()),
                    exit_code: r.status,
                    duration_ms: Some(r.duration_ms),
                    detail: if ok {
                        format!("PASS ({label}{suffix})")
                    } else {
                        clip_output(
                            &format!(
                                "{label}{suffix}\n{}",
                                non_empty_first(&r.stdout, &r.stderr, r.error.as_deref())
                            ),
                            secrets,
                        )
                    },
                    tool: None,
                    findings: None,
                });
            }
        }
    }

    let go_files: Vec<String> = changed_files
        .iter()
        .filter(|f| is_go_file(f))
        .cloned()
        .collect();
    if !go_files.is_empty() && repo_cfg.get_str("goTests") != Some("off") {
        if let Some(go) = resolve_tool("go", &[]).await {
            let cwd_c = cwd.to_path_buf();
            let roots = tokio::task::spawn_blocking(move || {
                find_nearest_manifest_roots(&cwd_c, &go_files, "go.mod")
            })
            .await
            .unwrap_or_default();
            let mut tool_dirs = Vec::new();
            if let Some(p) = go.parent() {
                tool_dirs.push(p.to_path_buf());
            }
            if let Some(home) = home_dir() {
                tool_dirs.push(home.join("go").join("bin"));
            }
            tool_dirs.push(PathBuf::from(r"C:\Program Files\Go\bin"));
            let go_env = env_with_tool_dirs(&tool_dirs);
            let multi = roots.len() > 1;
            for group in roots {
                let suffix = if multi {
                    format!(" ({})", root_label(cwd, &group.root_dir))
                } else {
                    String::new()
                };
                let pkgs = go_packages(&group.files);
                if pkgs.is_empty() {
                    checks.push(simple_check(
                        "tests:go-targeted",
                        CheckStatus::Skipped,
                        format!("brak zmienionych pakietów .go{suffix}"),
                    ));
                    continue;
                }
                let cgo_opts = CmdOptions {
                    cwd: group.root_dir.clone(),
                    timeout_ms: timeout_ms.min(10_000),
                    input: None,
                    env: go_env.clone(),
                };
                let cgo = run_cmd_async(
                    &go,
                    &["env".to_string(), "CGO_ENABLED".to_string()],
                    &cgo_opts,
                )
                .await;
                let mut args = vec!["test".to_string(), "-shuffle=on".to_string()];
                if cgo.status == Some(0) && cgo.stdout.trim() == "1" {
                    args.push("-race".to_string());
                }
                args.extend(pkgs.iter().cloned());
                let opts = CmdOptions {
                    cwd: group.root_dir.clone(),
                    timeout_ms: timeout_ms.max(45_000),
                    input: None,
                    env: go_env.clone(),
                };
                let r = run_cmd_async(&go, &args, &opts).await;
                let ok = !r.timed_out && r.status == Some(0);
                checks.push(GateCheck {
                    name: "tests:go-targeted".to_string(),
                    status: if ok {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    files: Some(pkgs.len()),
                    exit_code: r.status,
                    duration_ms: Some(r.duration_ms),
                    detail: if ok {
                        format!("PASS (go {}{suffix})", args.join(" "))
                    } else {
                        clip_output(
                            &format!(
                                "go {}{suffix}\n{}",
                                args.join(" "),
                                non_empty_first(&r.stdout, &r.stderr, r.error.as_deref())
                            ),
                            secrets,
                        )
                    },
                    tool: None,
                    findings: None,
                });
            }
        }
    }

    checks
}
