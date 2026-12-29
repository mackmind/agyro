//! Isolated git worktree manager, per-repo serialized patch applier, and pre-edit shadow snapshots.
//! Mirrors `router/worktree-manager.mjs` and `createPreEditSnapshot` in `router/server.mjs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;

use crate::quality_gate::{hide_window, home_dir};

/// Descriptor of an isolated detached git worktree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsolatedWorktree {
    #[serde(rename = "baseDir")]
    pub base_dir: PathBuf,
    #[serde(rename = "worktreeDir")]
    pub worktree_dir: PathBuf,
    #[serde(rename = "baseRef")]
    pub base_ref: String,
}

/// Output of [`extract_worktree_patch`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreePatchResult {
    pub ok: bool,
    pub patch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Output of [`apply_worktree_patch`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyPatchResult {
    pub ok: bool,
    pub applied: bool,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Output of [`rollback_from_snapshot`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackResult {
    pub ok: bool,
    pub reason: String,
}

fn slugify(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= max {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "task".to_string()
    } else {
        trimmed.to_string()
    }
}

fn repo_apply_lock(cwd: &Path) -> Arc<AsyncMutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let key = cwd
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase();
    match map.lock() {
        Ok(mut guard) => guard
            .entry(key)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone(),
        Err(poisoned) => poisoned
            .into_inner()
            .entry(key)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone(),
    }
}

struct GitOut {
    ok: bool,
    stdout: String,
    stderr: String,
}

async fn git(cwd: &Path, args: &[&str], timeout_ms: u64) -> GitOut {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_window(&mut cmd);

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return GitOut {
                ok: false,
                stdout: String::new(),
                stderr: e.to_string(),
            };
        }
    };

    let dur = Duration::from_millis(timeout_ms.max(100));
    match tokio::time::timeout(dur, child.wait_with_output()).await {
        Ok(Ok(output)) => GitOut {
            ok: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        },
        Ok(Err(e)) => GitOut {
            ok: false,
            stdout: String::new(),
            stderr: e.to_string(),
        },
        Err(_) => GitOut {
            ok: false,
            stdout: String::new(),
            stderr: format!("git timed out after {timeout_ms} ms"),
        },
    }
}

async fn remove_dir_retry(path: &Path) {
    for attempt in 0..5u8 {
        if !tokio::fs::try_exists(path).await.unwrap_or(false) {
            return;
        }
        match tokio::fs::remove_dir_all(path).await {
            Ok(()) => return,
            Err(_) if attempt < 4 => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(_) => return,
        }
    }
}

/// Create an isolated detached git worktree and optionally seed uncommitted pre-edit changes
/// captured in `base_ref` (when `base_ref` is non-empty and not `"HEAD"`).
pub async fn create_isolated_worktree(
    cwd: &Path,
    slug: &str,
    base_ref: &str,
) -> Result<IsolatedWorktree, String> {
    if !tokio::fs::try_exists(cwd.join(".git"))
        .await
        .unwrap_or(false)
    {
        return Err("not a git repository".to_string());
    }

    let prefix = format!("agyro-wt-{}-", slugify(slug, 24));
    let base_dir = tokio::task::spawn_blocking(move || {
        tempfile::Builder::new()
            .prefix(&prefix)
            .tempdir()
            .map(tempfile::TempDir::keep)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    let wt_dir = base_dir.join("wt");
    let wt_str = wt_dir.to_string_lossy().to_string();
    let add = git(
        cwd,
        &["worktree", "add", "--detach", &wt_str, "HEAD"],
        25_000,
    )
    .await;
    if !add.ok {
        remove_dir_retry(&base_dir).await;
        return Err(add.stderr.trim().to_string());
    }

    let eff_base = if base_ref.trim().is_empty() {
        "HEAD"
    } else {
        base_ref.trim()
    };
    if eff_base != "HEAD" {
        let seeded = git(
            &wt_dir,
            &["restore", "--source", eff_base, "--worktree", "."],
            15_000,
        )
        .await;
        if !seeded.ok {
            let _fb = git(&wt_dir, &["checkout", eff_base, "--", "."], 15_000).await;
        }
    }

    Ok(IsolatedWorktree {
        base_dir,
        worktree_dir: wt_dir,
        base_ref: eff_base.to_string(),
    })
}

/// Extract a unified diff patch from an isolated worktree (staging intent-to-add so newly created
/// untracked files are included in `git diff`).
pub async fn extract_worktree_patch(wt: &IsolatedWorktree) -> WorktreePatchResult {
    extract_worktree_patch_from_dir(&wt.worktree_dir, &wt.base_ref).await
}

/// Directory-based variant of [`extract_worktree_patch`].
pub async fn extract_worktree_patch_from_dir(wt_dir: &Path, base_ref: &str) -> WorktreePatchResult {
    if !tokio::fs::try_exists(wt_dir).await.unwrap_or(false) {
        return WorktreePatchResult {
            ok: false,
            patch: String::new(),
            reason: Some("worktree missing".to_string()),
        };
    }

    let eff_base = if base_ref.trim().is_empty() {
        "HEAD"
    } else {
        base_ref.trim()
    };
    let _stage = git(wt_dir, &["add", "-N", "."], 10_000).await;
    let mut diff = git(wt_dir, &["diff", eff_base], 15_000).await;
    if !diff.ok && eff_base != "HEAD" {
        diff = git(wt_dir, &["diff", "HEAD"], 15_000).await;
    }
    if !diff.ok {
        return WorktreePatchResult {
            ok: false,
            patch: String::new(),
            reason: Some(diff.stderr.trim().to_string()),
        };
    }
    WorktreePatchResult {
        ok: true,
        patch: diff.stdout,
        reason: None,
    }
}

/// Atomically apply a patch to `cwd` using `git apply --3way --whitespace=nowarn`, serialized
/// per normalized repository path via an async mutex.
pub async fn apply_worktree_patch(cwd: &Path, patch_text: &str) -> ApplyPatchResult {
    if patch_text.trim().is_empty() {
        return ApplyPatchResult {
            ok: true,
            applied: false,
            reason: "empty patch".to_string(),
            error: None,
        };
    }

    let lock = repo_apply_lock(cwd);
    let _guard = lock.lock().await;

    let tmp_path = std::env::temp_dir().join(format!(
        "agyro-patch-{}-{}.diff",
        chrono::Utc::now().timestamp_millis(),
        std::process::id()
    ));
    if let Err(e) = tokio::fs::write(&tmp_path, patch_text.as_bytes()).await {
        let msg = e.to_string();
        return ApplyPatchResult {
            ok: false,
            applied: false,
            reason: msg.clone(),
            error: Some(msg),
        };
    }

    let tmp_str = tmp_path.to_string_lossy().to_string();
    let res = git(
        cwd,
        &["apply", "--3way", "--whitespace=nowarn", &tmp_str],
        15_000,
    )
    .await;
    match tokio::fs::remove_file(&tmp_path).await {
        Ok(()) | Err(_) => {}
    }

    let reason = if res.ok {
        "applied".to_string()
    } else {
        res.stderr.trim().to_string()
    };
    let error = if res.ok { None } else { Some(reason.clone()) };
    ApplyPatchResult {
        ok: res.ok,
        applied: res.ok,
        reason,
        error,
    }
}

/// Force-remove an isolated git worktree, retry deleting its parent temp directory, and prune.
pub async fn remove_isolated_worktree(cwd: &Path, wt: &IsolatedWorktree) {
    let wt_str = wt.worktree_dir.to_string_lossy().to_string();
    let _rm = git(cwd, &["worktree", "remove", "--force", &wt_str], 15_000).await;
    if wt
        .base_dir
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with("agyro-wt-"))
    {
        remove_dir_retry(&wt.base_dir).await;
    } else {
        remove_dir_retry(&wt.worktree_dir).await;
    }
    let _prune = git(cwd, &["worktree", "prune"], 10_000).await;
}

/// Restore `cwd`'s working tree from a snapshot ref (`refs/...`).
pub async fn rollback_from_snapshot(cwd: &Path, snapshot_ref: &str) -> RollbackResult {
    if !snapshot_ref.starts_with("refs/") {
        return RollbackResult {
            ok: false,
            reason: "invalid snapshotRef".to_string(),
        };
    }
    let res = git(
        cwd,
        &["restore", "--source", snapshot_ref, "--worktree", "."],
        15_000,
    )
    .await;
    RollbackResult {
        ok: res.ok,
        reason: if res.ok {
            format!("rolled back to {snapshot_ref}")
        } else {
            res.stderr.trim().to_string()
        },
    }
}

/// Fail-open 0-token pre-edit shadow snapshot via `~/.agents/scripts/git-snap.ps1`
/// or `~/.gemini/config/scripts/agy-snap.ps1`. Returns `Some("refs/...")` on success.
pub async fn create_pre_edit_snapshot(cwd: &Path, slug: &str) -> Option<String> {
    if !tokio::fs::try_exists(cwd.join(".git"))
        .await
        .unwrap_or(false)
    {
        return None;
    }
    let home = home_dir()?;
    let candidates = [
        home.join(".agents").join("scripts").join("git-snap.ps1"),
        home.join(".gemini")
            .join("config")
            .join("scripts")
            .join("agy-snap.ps1"),
    ];
    let mut script_path: Option<PathBuf> = None;
    for cand in candidates {
        if tokio::fs::try_exists(&cand).await.unwrap_or(false) {
            script_path = Some(cand);
            break;
        }
    }
    let script = script_path?;
    let label = format!(
        "router-{}",
        slugify(if slug.is_empty() { "run" } else { slug }, 40)
    );
    let script_str = script.to_string_lossy().to_string();
    let cwd_str = cwd.to_string_lossy().to_string();
    let ps_args = [
        "-NoProfile",
        "-NonInteractive",
        "-File",
        &script_str,
        "-RepoPath",
        &cwd_str,
        "-Label",
        &label,
    ];

    let mut out = run_snapshot_ps("pwsh", &ps_args).await;
    if out.timed_out {
        return None;
    }
    if out.output.is_none() {
        out = run_snapshot_ps("powershell", &ps_args).await;
    }
    let combined = out.output?;

    static SNAP_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = SNAP_RE.get_or_init(|| Regex::new(r"Snapshot\s+saved\s*:\s*(refs/\S+)").ok());
    re.as_ref()?
        .captures(&combined)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

struct PsSnapResult {
    output: Option<String>,
    timed_out: bool,
}

async fn run_snapshot_ps(bin: &str, args: &[&str]) -> PsSnapResult {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_window(&mut cmd);

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => {
            return PsSnapResult {
                output: None,
                timed_out: false,
            };
        }
    };

    match tokio::time::timeout(Duration::from_secs(5), child.wait_with_output()).await {
        Ok(Ok(output)) if output.status.success() => PsSnapResult {
            output: Some(format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )),
            timed_out: false,
        },
        Ok(_) => PsSnapResult {
            output: None,
            timed_out: false,
        },
        Err(_) => PsSnapResult {
            output: None,
            timed_out: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn init_temp_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        assert!(git(p, &["init"], 10_000).await.ok);
        assert!(
            git(p, &["config", "user.email", "test@example.com"], 5_000)
                .await
                .ok
        );
        assert!(
            git(p, &["config", "user.name", "Test User"], 5_000)
                .await
                .ok
        );
        tokio::fs::write(p.join("hello.txt"), "line1\nline2\n")
            .await
            .unwrap();
        assert!(git(p, &["add", "."], 5_000).await.ok);
        assert!(git(p, &["commit", "-m", "initial"], 5_000).await.ok);
        dir
    }

    #[tokio::test]
    async fn worktree_lifecycle_edit_extract_apply_remove() {
        let repo = init_temp_repo().await;
        let wt = create_isolated_worktree(repo.path(), "Test Slug!", "HEAD")
            .await
            .unwrap();
        assert!(wt.worktree_dir.exists());
        assert!(wt.worktree_dir.join("hello.txt").exists());

        // Modify existing file and create a new untracked file inside the worktree.
        tokio::fs::write(wt.worktree_dir.join("hello.txt"), "line1\nline2-edited\n")
            .await
            .unwrap();
        tokio::fs::write(wt.worktree_dir.join("new_file.txt"), "brand new\n")
            .await
            .unwrap();

        let extracted = extract_worktree_patch(&wt).await;
        assert!(extracted.ok);
        assert!(extracted.patch.contains("line2-edited"));
        assert!(extracted.patch.contains("new_file.txt"));

        let applied = apply_worktree_patch(repo.path(), &extracted.patch).await;
        assert!(applied.ok);
        assert!(applied.applied);

        let main_content = tokio::fs::read_to_string(repo.path().join("hello.txt"))
            .await
            .unwrap();
        assert!(main_content.contains("line2-edited"));
        assert!(repo.path().join("new_file.txt").exists());

        remove_isolated_worktree(repo.path(), &wt).await;
        assert!(!wt.base_dir.exists());
    }

    #[tokio::test]
    async fn rollback_rejects_invalid_ref() {
        let repo = init_temp_repo().await;
        let res = rollback_from_snapshot(repo.path(), "HEAD").await;
        assert!(!res.ok);
        assert_eq!(res.reason, "invalid snapshotRef");
    }
}
