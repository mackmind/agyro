//! Layer 1 (Zero-Token) Deterministic Quality Gate.
//! Mirrors `router/quality-gate.mjs`:
//! 1. Secret Gate (`gitleaks` + regex fallback + literal secret values) — blocks immediately on fail.
//! 2. Parallel changed-file linters via `tokio::task::JoinSet`.
//! 3. Targeted fast tests (when `mode != "lint_only"`).

pub mod linters;
pub mod linters_native;
pub mod proc;
pub mod secrets;
pub mod targeted_tests;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

pub(crate) use proc::{
    clean_path, clip_output, elapsed_ms, hide_window, home_dir, normalize_slashes,
    relative_slash_path, resolve_abs_path,
};
pub use proc::{
    env_with_tool_dirs, resolve_npm_cmd_script, resolve_tool, resolve_tool_sync, run_cmd_async,
    CmdOptions, CmdOutput, MAX_OUTPUT_CHARS,
};
pub use secrets::{
    run_secret_gate, scan_text_for_secrets, SecretFinding, SecretGateOptions, SecretGateResult,
    SecretHit,
};

pub const DEFAULT_TIMEOUT_MS: u64 = 25_000;

/// Status of an individual check inside the quality gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum CheckStatus {
    Pass,
    Fail,
    Skipped,
}

impl CheckStatus {
    pub fn icon(self) -> &'static str {
        match self {
            Self::Pass => "✅ PASS",
            Self::Fail => "❌ FAIL",
            Self::Skipped => "⏭️ SKIPPED",
        }
    }
}

/// Output record for one check executed by the gate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateCheck {
    pub name: String,
    pub status: CheckStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<usize>,
    #[serde(rename = "exitCode", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(rename = "durationMs", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub findings: Option<Vec<SecretFinding>>,
}

/// Per-repo `.agents/bugbot.json` / `.bugbot.json` configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoGateConfig {
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub raw: serde_json::Value,
}

impl RepoGateConfig {
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.raw.get(key).and_then(serde_json::Value::as_str)
    }

    pub fn get_string_list(&self, key: &str) -> Option<Vec<String>> {
        let val = self.raw.get(key)?;
        match val {
            serde_json::Value::Array(arr) => Some(
                arr.iter()
                    .filter_map(|v| match v {
                        serde_json::Value::String(s) => Some(s.clone()),
                        serde_json::Value::Number(n) => Some(n.to_string()),
                        serde_json::Value::Bool(b) => Some(b.to_string()),
                        _ => None,
                    })
                    .collect(),
            ),
            serde_json::Value::String(s) => Some(
                s.split(',')
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_string)
                    .collect(),
            ),
            _ => None,
        }
    }
}

/// Group of changed files sharing the same nearest manifest root (`Cargo.toml` / `go.mod`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestGroup {
    pub root_dir: PathBuf,
    pub files: Vec<String>,
}

/// Result of [`get_diff_text`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffTextResult {
    pub diff: String,
    #[serde(rename = "totalChars")]
    pub total_chars: usize,
    pub truncated: bool,
}

/// Options for [`run_quality_gate_async`].
#[derive(Debug, Clone)]
pub struct QualityGateOptions {
    pub cwd: PathBuf,
    pub base_ref: Option<String>,
    pub paths: Option<Vec<String>>,
    pub mode: String,
    pub timeout_ms: u64,
    pub secret_values: Vec<String>,
}

impl Default for QualityGateOptions {
    fn default() -> Self {
        Self {
            cwd: PathBuf::from("."),
            base_ref: None,
            paths: None,
            mode: "fast".to_string(),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            secret_values: Vec::new(),
        }
    }
}

/// Result returned by [`run_quality_gate_async`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityGateResult {
    pub ok: bool,
    #[serde(rename = "secretBlocked")]
    pub secret_blocked: bool,
    #[serde(rename = "changedFiles")]
    pub changed_files: Vec<String>,
    pub checks: Vec<GateCheck>,
    #[serde(rename = "failedChecks")]
    pub failed_checks: Vec<GateCheck>,
    #[serde(rename = "durationMs")]
    pub duration_ms: u64,
    pub summary: String,
}

/// Load `.agents/bugbot.json` or `.bugbot.json` with 1-level parent inheritance,
/// never treating the user's home directory as a repo config.
pub async fn load_repo_gate_config(cwd: &Path) -> RepoGateConfig {
    let cwd_buf = cwd.to_path_buf();
    tokio::task::spawn_blocking(move || load_repo_gate_config_sync(&cwd_buf))
        .await
        .unwrap_or_default()
}

pub fn load_repo_gate_config_sync(cwd: &Path) -> RepoGateConfig {
    let abs = std::fs::canonicalize(cwd).unwrap_or_else(|_| clean_path(cwd));
    let home = home_dir().map(|h| {
        std::fs::canonicalize(&h)
            .unwrap_or(h)
            .to_string_lossy()
            .to_lowercase()
    });
    let mut dirs = vec![abs.clone()];
    if let Some(parent) = abs.parent() {
        let parent_buf = parent.to_path_buf();
        let parent_low = parent_buf.to_string_lossy().to_lowercase();
        if parent_buf != abs && home.as_deref() != Some(parent_low.as_str()) {
            dirs.push(parent_buf);
        }
    }
    for dir in dirs {
        for cand in [
            dir.join(".agents").join("bugbot.json"),
            dir.join(".bugbot.json"),
        ] {
            if !cand.exists() {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(&cand) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
                    let raw = if val.is_object() {
                        val
                    } else {
                        serde_json::json!({})
                    };
                    return RepoGateConfig {
                        path: Some(cand),
                        raw,
                    };
                }
            }
        }
    }
    RepoGateConfig {
        path: None,
        raw: serde_json::json!({}),
    }
}

/// Group changed files by their nearest manifest root (`Cargo.toml` / `go.mod`), walking up
/// from each file and stopping at `cwd`.
pub fn find_nearest_manifest_roots(
    cwd: &Path,
    files: &[String],
    manifest_name: &str,
) -> Vec<ManifestGroup> {
    let manifest = manifest_name.trim();
    if manifest.is_empty() {
        return Vec::new();
    }
    let abs_cwd = clean_path(cwd);
    let mut groups: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();

    for entry in files {
        let rel = normalize_slashes(entry.trim());
        if rel.is_empty() {
            continue;
        }
        let abs_file = resolve_abs_path(&abs_cwd, Path::new(&rel));
        if !abs_file.starts_with(&abs_cwd) || abs_file == abs_cwd {
            continue;
        }
        let Some(mut dir) = abs_file.parent().map(Path::to_path_buf) else {
            continue;
        };
        let mut root_dir: Option<PathBuf> = None;
        loop {
            if dir.join(manifest).exists() {
                root_dir = Some(dir.clone());
                break;
            }
            if dir == abs_cwd {
                break;
            }
            let Some(parent) = dir.parent() else { break };
            if parent == dir || !parent.starts_with(&abs_cwd) {
                break;
            }
            dir = parent.to_path_buf();
        }
        if let Some(root) = root_dir {
            let group_rel = relative_slash_path(&root, &abs_file);
            let list = groups.entry(root).or_default();
            if !list.contains(&group_rel) {
                list.push(group_rel);
            }
        }
    }

    groups
        .into_iter()
        .map(|(root_dir, files)| ManifestGroup { root_dir, files })
        .collect()
}

async fn get_new_untracked_files(cwd: &Path, base_ref: Option<&str>) -> Vec<String> {
    let opts = CmdOptions {
        cwd: cwd.to_path_buf(),
        timeout_ms: 5_000,
        input: None,
        env: None,
    };
    let r = run_cmd_async(
        Path::new("git"),
        &[
            "ls-files".into(),
            "--others".into(),
            "--exclude-standard".into(),
        ],
        &opts,
    )
    .await;
    if r.status != Some(0) || r.stdout.is_empty() {
        return Vec::new();
    }
    let untracked: Vec<String> = r
        .stdout
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_slashes)
        .collect();
    let Some(base) = base_ref.filter(|b| !b.is_empty()) else {
        return untracked;
    };
    if untracked.is_empty() {
        return untracked;
    }
    let tree = run_cmd_async(
        Path::new("git"),
        &[
            "ls-tree".into(),
            "-r".into(),
            "--name-only".into(),
            base.into(),
        ],
        &opts,
    )
    .await;
    if tree.status != Some(0) {
        return untracked;
    }
    let in_base: HashSet<String> = tree
        .stdout
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_slashes)
        .collect();
    untracked
        .into_iter()
        .filter(|f| !in_base.contains(f))
        .collect()
}

/// Collect changed files relative to `base_ref` (or `HEAD`), including newly created untracked
/// files filtered against `git ls-tree -r --name-only <base_ref>` when `base_ref` is set (K-4 fix).
pub async fn get_changed_files(
    cwd: &Path,
    base_ref: Option<&str>,
    paths: Option<&[String]>,
) -> Vec<String> {
    if let Some(explicit) = paths.filter(|p| !p.is_empty()) {
        let mut out = Vec::new();
        for p in explicit {
            let abs = resolve_abs_path(cwd, Path::new(p));
            if tokio::fs::try_exists(&abs).await.unwrap_or(false) {
                out.push(relative_slash_path(cwd, &abs));
            }
        }
        return out;
    }

    let opts = CmdOptions {
        cwd: cwd.to_path_buf(),
        timeout_ms: 5_000,
        input: None,
        env: None,
    };
    let mut files: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_unique = |item: String| {
        let clean = normalize_slashes(item.trim());
        if !clean.is_empty() && seen.insert(clean.clone()) {
            files.push(clean);
        }
    };

    if let Some(base) = base_ref.filter(|b| !b.is_empty()) {
        let r = run_cmd_async(
            Path::new("git"),
            &[
                "diff".into(),
                "--name-only".into(),
                "--diff-filter=ACMR".into(),
                base.into(),
            ],
            &opts,
        )
        .await;
        if r.status == Some(0) {
            for line in r.stdout.lines() {
                push_unique(line.to_string());
            }
        }
        for u in get_new_untracked_files(cwd, Some(base)).await {
            push_unique(u);
        }
    } else {
        let r1 = run_cmd_async(
            Path::new("git"),
            &[
                "diff".into(),
                "--name-only".into(),
                "--diff-filter=ACMR".into(),
                "HEAD".into(),
            ],
            &opts,
        )
        .await;
        if r1.status == Some(0) {
            for line in r1.stdout.lines() {
                push_unique(line.to_string());
            }
        } else {
            let r1b = run_cmd_async(
                Path::new("git"),
                &[
                    "diff".into(),
                    "--name-only".into(),
                    "--diff-filter=ACMR".into(),
                ],
                &opts,
            )
            .await;
            if r1b.status == Some(0) {
                for line in r1b.stdout.lines() {
                    push_unique(line.to_string());
                }
            }
        }
        for u in get_new_untracked_files(cwd, None).await {
            push_unique(u);
        }
    }

    let mut existing = Vec::with_capacity(files.len());
    for f in files {
        if tokio::fs::try_exists(cwd.join(&f)).await.unwrap_or(false) {
            existing.push(f);
        }
    }
    existing
}

/// Produce unified diff text against `base_ref` (or `HEAD`), appending new untracked text files.
pub async fn get_diff_text(
    cwd: &Path,
    base_ref: Option<&str>,
    context_lines: u32,
    max_chars: usize,
) -> DiffTextResult {
    let opts = CmdOptions {
        cwd: cwd.to_path_buf(),
        timeout_ms: 8_000,
        input: None,
        env: None,
    };
    let u_flag = format!("-U{context_lines}");
    let args = match base_ref.filter(|b| !b.is_empty()) {
        Some(base) => vec!["diff".into(), u_flag.clone(), base.into()],
        None => vec!["diff".into(), u_flag.clone(), "HEAD".into()],
    };
    let mut r = run_cmd_async(Path::new("git"), &args, &opts).await;
    if r.status != Some(0) && base_ref.is_none() {
        r = run_cmd_async(Path::new("git"), &["diff".into(), u_flag], &opts).await;
    }
    let mut diff = r.stdout;
    for rel in get_new_untracked_files(cwd, base_ref).await.iter().take(12) {
        let abs = cwd.join(rel);
        let Ok(meta) = tokio::fs::metadata(&abs).await else {
            continue;
        };
        if meta.len() > 40_000 || !meta.is_file() {
            continue;
        }
        let Ok(body) = tokio::fs::read_to_string(&abs).await else {
            continue;
        };
        if body.contains('\0') {
            continue;
        }
        let lines: Vec<&str> = body
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        let added = lines
            .iter()
            .map(|l| format!("+{l}"))
            .collect::<Vec<_>>()
            .join("\n");
        diff.push_str(&format!(
            "\n--- /dev/null\n+++ b/{rel}\n@@ -0,0 +1,{} @@\n{added}\n",
            lines.len()
        ));
    }

    let total_chars = diff.chars().count();
    let truncated = total_chars > max_chars;
    let final_diff = if truncated {
        format!(
            "{}\n[... diff truncated ...]",
            diff.chars().take(max_chars).collect::<String>()
        )
    } else {
        diff
    };
    DiffTextResult {
        diff: final_diff,
        total_chars,
        truncated,
    }
}

fn format_summary(
    abs_cwd: &Path,
    cfg_path: Option<&Path>,
    changed_files: &[String],
    checks: &[GateCheck],
    ok: bool,
    duration_ms: u64,
) -> String {
    let passed = checks
        .iter()
        .filter(|c| c.status == CheckStatus::Pass)
        .count();
    let failed = checks
        .iter()
        .filter(|c| c.status == CheckStatus::Fail)
        .count();
    let skipped = checks
        .iter()
        .filter(|c| c.status == CheckStatus::Skipped)
        .count();
    let cfg_note = cfg_path
        .and_then(|p| p.file_name())
        .map(|n| format!(" (config: {})", n.to_string_lossy()))
        .unwrap_or_default();
    let files_note = if changed_files.is_empty() {
        String::new()
    } else {
        let preview = changed_files
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let ellipsis = if changed_files.len() > 12 { "…" } else { "" };
        format!(" ({preview}{ellipsis})")
    };

    let mut lines = vec![
        format!(
            "### Warstwa 1 — Deterministyczna Bramka Jakości ({})",
            if ok { "PASS" } else { "FAIL" }
        ),
        format!("- Katalog: {}{cfg_note}", abs_cwd.to_string_lossy()),
        format!("- Zmienione pliki: {}{files_note}", changed_files.len()),
        format!(
            "- Podsumowanie: {passed} PASS · {failed} FAIL · {skipped} SKIPPED ({duration_ms} ms)"
        ),
        String::new(),
    ];
    for c in checks {
        lines.push(format!(
            "- **{}** [{}]: {}",
            c.name,
            c.status.icon(),
            c.detail
        ));
    }
    lines.join("\n")
}

/// Execute the full Layer 1 Quality Gate asynchronously.
/// Step 1 (Secret Gate) always runs first and short-circuits if a secret is detected.
pub async fn run_quality_gate_async(opts: &QualityGateOptions) -> QualityGateResult {
    let started = Instant::now();
    let abs_cwd = clean_path(&opts.cwd);
    if !tokio::fs::try_exists(&abs_cwd).await.unwrap_or(false) {
        return QualityGateResult {
            ok: false,
            secret_blocked: false,
            changed_files: Vec::new(),
            checks: Vec::new(),
            failed_checks: Vec::new(),
            duration_ms: 0,
            summary: format!("Katalog nie istnieje: {}", abs_cwd.to_string_lossy()),
        };
    }

    let repo_cfg = load_repo_gate_config(&abs_cwd).await;
    let changed_files =
        get_changed_files(&abs_cwd, opts.base_ref.as_deref(), opts.paths.as_deref()).await;
    let mut checks = Vec::new();

    // Step 1: Secret Gate ALWAYS runs first and blocks immediately on failure.
    let secret_result = run_secret_gate(
        &abs_cwd,
        &SecretGateOptions {
            base_ref: opts.base_ref.clone(),
            diff_text: None,
            timeout_ms: opts.timeout_ms.min(15_000),
            secret_values: opts.secret_values.clone(),
        },
    )
    .await;
    let secret_blocked = secret_result.status == CheckStatus::Fail;
    checks.push(secret_result.into_gate_check());

    if secret_blocked {
        let failed_checks: Vec<GateCheck> = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Fail)
            .cloned()
            .collect();
        let duration_ms = elapsed_ms(started);
        let summary = format_summary(
            &abs_cwd,
            repo_cfg.path.as_deref(),
            &changed_files,
            &checks,
            false,
            duration_ms,
        );
        return QualityGateResult {
            ok: false,
            secret_blocked: true,
            changed_files,
            checks,
            failed_checks,
            duration_ms,
            summary,
        };
    }

    // Step 2: Parallel language-specific linters via JoinSet.
    let mut set: JoinSet<Vec<GateCheck>> = JoinSet::new();
    let timeout_ms = opts.timeout_ms;
    let secrets = opts.secret_values.clone();

    let py_files: Vec<String> = changed_files
        .iter()
        .filter(|f| f.to_ascii_lowercase().ends_with(".py"))
        .cloned()
        .collect();
    let js_files: Vec<String> = changed_files
        .iter()
        .filter(|f| linters::is_js_ts_file(f))
        .cloned()
        .collect();
    let ps_files: Vec<String> = changed_files
        .iter()
        .filter(|f| f.to_ascii_lowercase().ends_with(".ps1"))
        .cloned()
        .collect();
    let sh_files: Vec<String> = changed_files
        .iter()
        .filter(|f| {
            let l = f.to_ascii_lowercase();
            l.ends_with(".sh") || l.ends_with(".bash")
        })
        .cloned()
        .collect();
    let rust_files: Vec<String> = changed_files
        .iter()
        .filter(|f| linters::is_rust_file(f))
        .cloned()
        .collect();
    let go_files: Vec<String> = changed_files
        .iter()
        .filter(|f| linters::is_go_file(f))
        .cloned()
        .collect();

    if !py_files.is_empty() {
        let (c, cfg, s) = (abs_cwd.clone(), repo_cfg.clone(), secrets.clone());
        set.spawn(
            async move { linters::check_python_async(&c, &py_files, &cfg, timeout_ms, &s).await },
        );
    }
    if !js_files.is_empty() {
        let (c, s) = (abs_cwd.clone(), secrets.clone());
        set.spawn(async move { linters::check_js_ts_async(&c, &js_files, timeout_ms, &s).await });
    }
    if !ps_files.is_empty() {
        let (c, cfg, s) = (abs_cwd.clone(), repo_cfg.clone(), secrets.clone());
        set.spawn(async move {
            linters::check_powershell_async(&c, &ps_files, &cfg, timeout_ms, &s).await
        });
    }
    if !sh_files.is_empty() {
        let (c, s) = (abs_cwd.clone(), secrets.clone());
        set.spawn(async move { linters::check_shell_async(&c, &sh_files, timeout_ms, &s).await });
    }
    if !rust_files.is_empty() {
        let (c, cfg, s) = (abs_cwd.clone(), repo_cfg.clone(), secrets.clone());
        set.spawn(async move {
            linters_native::check_rust_async(&c, &rust_files, &cfg, timeout_ms, &s).await
        });
    }
    if !go_files.is_empty() {
        let (c, cfg, s) = (abs_cwd.clone(), repo_cfg.clone(), secrets.clone());
        set.spawn(async move {
            linters_native::check_go_async(&c, &go_files, &cfg, timeout_ms, &s).await
        });
    }

    while let Some(joined) = set.join_next().await {
        if let Ok(mut batch) = joined {
            checks.append(&mut batch);
        }
    }

    // Step 3: Targeted fast tests (unless mode == "lint_only").
    if opts.mode != "lint_only" {
        let mut targeted = targeted_tests::check_targeted_tests_async(
            &abs_cwd,
            &changed_files,
            &repo_cfg,
            opts.timeout_ms,
            &opts.secret_values,
        )
        .await;
        checks.append(&mut targeted);
    }

    let failed_checks: Vec<GateCheck> = checks
        .iter()
        .filter(|c| c.status == CheckStatus::Fail)
        .cloned()
        .collect();
    let ok = failed_checks.is_empty();
    let duration_ms = elapsed_ms(started);
    let summary = format_summary(
        &abs_cwd,
        repo_cfg.path.as_deref(),
        &changed_files,
        &checks,
        ok,
        duration_ms,
    );

    QualityGateResult {
        ok,
        secret_blocked,
        changed_files,
        checks,
        failed_checks,
        duration_ms,
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let opts = CmdOptions {
            cwd: dir.path().to_path_buf(),
            timeout_ms: 10_000,
            input: None,
            env: None,
        };
        assert_eq!(
            run_cmd_async(Path::new("git"), &["init".into()], &opts)
                .await
                .status,
            Some(0)
        );
        assert_eq!(
            run_cmd_async(
                Path::new("git"),
                &["config".into(), "user.email".into(), "t@example.com".into()],
                &opts
            )
            .await
            .status,
            Some(0)
        );
        assert_eq!(
            run_cmd_async(
                Path::new("git"),
                &["config".into(), "user.name".into(), "T".into()],
                &opts
            )
            .await
            .status,
            Some(0)
        );
        dir
    }

    #[test]
    fn find_nearest_manifest_roots_groups_monorepo_crates() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (a, b) = (
            root.join("crates").join("alpha"),
            root.join("crates").join("beta"),
        );
        std::fs::create_dir_all(a.join("src")).unwrap();
        std::fs::create_dir_all(b.join("src")).unwrap();
        std::fs::write(a.join("Cargo.toml"), "[package]\nname = \"alpha\"\n").unwrap();
        std::fs::write(b.join("Cargo.toml"), "[package]\nname = \"beta\"\n").unwrap();
        std::fs::write(a.join("src").join("lib.rs"), "").unwrap();
        std::fs::write(b.join("src").join("main.rs"), "").unwrap();
        let groups = find_nearest_manifest_roots(
            root,
            &[
                "crates/alpha/src/lib.rs".into(),
                "crates/beta/src/main.rs".into(),
                "README.md".into(),
                "../outside.rs".into(),
            ],
            "Cargo.toml",
        );
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().any(|g| g.files == vec!["src/lib.rs"]));
        assert!(groups.iter().any(|g| g.files == vec!["src/main.rs"]));
    }

    #[tokio::test]
    async fn get_changed_files_includes_untracked_and_respects_base_ref() {
        let dir = init_repo().await;
        let root = dir.path();
        let opts = CmdOptions {
            cwd: root.to_path_buf(),
            timeout_ms: 10_000,
            input: None,
            env: None,
        };
        tokio::fs::write(root.join("tracked.txt"), "v1\n")
            .await
            .unwrap();
        assert_eq!(
            run_cmd_async(Path::new("git"), &["add".into(), ".".into()], &opts)
                .await
                .status,
            Some(0)
        );
        assert_eq!(
            run_cmd_async(
                Path::new("git"),
                &["commit".into(), "-m".into(), "init".into()],
                &opts
            )
            .await
            .status,
            Some(0)
        );
        tokio::fs::write(root.join("tracked.txt"), "v2\n")
            .await
            .unwrap();
        tokio::fs::write(root.join("untracked.txt"), "new\n")
            .await
            .unwrap();

        let changed = get_changed_files(root, None, None).await;
        assert!(changed.contains(&"tracked.txt".to_string()));
        assert!(changed.contains(&"untracked.txt".to_string()));

        let changed_head = get_changed_files(root, Some("HEAD"), None).await;
        assert!(changed_head.contains(&"tracked.txt".to_string()));
        assert!(changed_head.contains(&"untracked.txt".to_string()));

        let diff = get_diff_text(root, Some("HEAD"), 3, 20_000).await;
        assert!(diff.diff.contains("+v2"));
        assert!(diff.diff.contains("+++ b/untracked.txt"));
    }

    #[tokio::test]
    async fn quality_gate_blocks_on_secret_in_untracked_file() {
        let dir = init_repo().await;
        let fake_tok = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1");
        tokio::fs::write(dir.path().join("leak.txt"), format!("TOKEN={fake_tok}\n"))
            .await
            .unwrap();
        let res = run_quality_gate_async(&QualityGateOptions {
            cwd: dir.path().to_path_buf(),
            base_ref: None,
            paths: None,
            mode: "lint_only".into(),
            timeout_ms: 10_000,
            secret_values: Vec::new(),
        })
        .await;
        assert!(!res.ok);
        assert!(res.secret_blocked);
        assert_eq!(res.checks.len(), 1);
        assert_eq!(res.checks[0].name, "secret-gate");
    }
}
