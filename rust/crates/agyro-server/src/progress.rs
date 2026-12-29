//! Progress checkpoint logs, handoff compression, Swarm Board cards, and git status helper.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use agyro_context::{compress_handoff_context, CompressHandoffOptions, HandoffContext};
use agyro_core::config::{is_protected_path, RouteConfig, RouterConfig};
use agyro_core::redact::redact_secrets;
use chrono::{Local, Utc};
use tokio::process::Command;

use crate::assets::DECISION_MARKER;

pub const HANDOFF_TAIL_CHARS: usize = 1_500;
const RUNS_PRUNE_INTERVAL_MS: i64 = 60 * 60 * 1000;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static LAST_RUNS_PRUNE_AT: AtomicI64 = AtomicI64::new(0);

pub const GOAL_INSTRUCTIONS: &str = concat!(
    "TRYB CELU (goal mode): Pracuj autonomicznie i iteracyjnie aż do pełnego spełnienia kryteriów akceptacji.\n",
    "1. Ustal konkretne kryteria akceptacji zadania.\n",
    "2. Wykonaj implementację.\n",
    "3. Uruchom testy/sprawdzenia (testy jednostkowe, typecheck, lint, build) i przeczytaj wyniki.\n",
    "4. Napraw wszystkie błędy i powtarzaj kroki 3-4, aż wszystko przejdzie.\n",
    "5. Dopiero gdy wszystkie kryteria są zweryfikowane, zwróć końcowe podsumowanie wraz z dowodami (wyniki testów).\n",
    "Pauzuj wyłącznie przez Return-and-Resume ([WYMAGANA DECYZJA SUBAGENTA]) gdy wymaganie jest naprawdę niejednoznaczne.\n\nZADANIE:\n",
);

pub fn apply_goal_mode(task: &str, goal_mode: bool) -> String {
    if !goal_mode {
        return task.to_string();
    }
    let _marker = DECISION_MARKER;
    format!("{GOAL_INSTRUCTIONS}{task}")
}

/// ISO UTC timestamp string matching JS `new Date().toISOString()`.
pub fn stamp() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Slugify arbitrary text to lowercase ASCII `[a-z0-9-]` capped at `max` bytes.
pub fn slugify(text: &str, max: usize) -> String {
    let input = if text.trim().is_empty() { "run" } else { text };
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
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
        "run".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Local timestamp slug formatted as `YYYYMMDD-HHMMSS`.
pub fn timestamp_slug() -> String {
    Local::now().format("%Y%m%d-%H%M%S").to_string()
}

fn is_run_log_filename(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 17 || !name.ends_with(".md") {
        return false;
    }
    bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[8] == b'-'
        && bytes[9..15].iter().all(u8::is_ascii_digit)
        && bytes[15] == b'-'
}

/// Delete only router-generated run logs (`YYYYMMDD-HHMMSS-*.md`); never ledger/summary/cooldown files.
pub fn prune_old_runs(runs_dir: &Path, max_files: usize, max_age_days: u64) -> Vec<String> {
    let mut removed = Vec::new();
    if !runs_dir.exists() {
        return removed;
    }
    let Ok(read_dir) = fs::read_dir(runs_dir) else {
        return removed;
    };

    let mut entries: Vec<(String, PathBuf, i64)> = Vec::new();
    for entry in read_dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_run_log_filename(&name) {
            continue;
        }
        let full = entry.path();
        let Ok(meta) = fs::metadata(&full) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as i64);
        entries.push((name, full, mtime_ms));
    }

    entries.sort_by_key(|a| std::cmp::Reverse(a.2));
    let cutoff = if max_age_days > 0 {
        Utc::now().timestamp_millis() - (max_age_days as i64) * 24 * 3600 * 1000
    } else {
        0
    };

    let mut keep = Vec::new();
    for (name, full, mtime_ms) in entries {
        if cutoff > 0 && mtime_ms < cutoff {
            if fs::remove_file(&full).is_ok() {
                removed.push(name);
            }
        } else {
            keep.push((name, full));
        }
    }

    if keep.len() > max_files {
        for (name, full) in keep.into_iter().skip(max_files) {
            if fs::remove_file(&full).is_ok() {
                removed.push(name);
            }
        }
    }
    removed
}

fn resolve_progress_path(
    runs_dir: &Path,
    cwd: &Path,
    task_description: &str,
    requested_file: Option<&str>,
    cfg: &RouterConfig,
    allow_protected: bool,
) -> PathBuf {
    if let Some(req) = requested_file.filter(|s| !s.trim().is_empty()) {
        let candidate = cwd.join(req);
        let blocked =
            is_protected_path(&candidate, &cfg.acp.blocked_write_paths) && !allow_protected;
        if !blocked {
            if let Some(parent) = candidate.parent() {
                if fs::create_dir_all(parent).is_ok() {
                    return candidate;
                }
            }
        }
    }
    runs_dir.join(format!(
        "{}-{}.md",
        timestamp_slug(),
        slugify(task_description, 32)
    ))
}

/// Parameters for [`init_progress_log`].
pub struct InitProgressOptions<'a> {
    pub runs_dir: &'a Path,
    pub cwd: &'a Path,
    pub task_description: &'a str,
    pub requested_file: Option<&'a str>,
    pub cfg: &'a RouterConfig,
    pub secrets: &'a [String],
    pub allow_protected: bool,
}

/// Initialize a markdown run progress log (runs off the async executor via `spawn_blocking`).
pub async fn init_progress_log_async(
    runs_dir: PathBuf,
    cwd: PathBuf,
    task_description: String,
    requested_file: Option<String>,
    cfg: RouterConfig,
    secrets: Vec<String>,
    allow_protected: bool,
) -> Option<PathBuf> {
    tokio::task::spawn_blocking(move || {
        init_progress_log(&InitProgressOptions {
            runs_dir: &runs_dir,
            cwd: &cwd,
            task_description: &task_description,
            requested_file: requested_file.as_deref(),
            cfg: &cfg,
            secrets: &secrets,
            allow_protected,
        })
    })
    .await
    .ok()
    .flatten()
}

/// Initialize a markdown progress log synchronously.
pub fn init_progress_log(opts: &InitProgressOptions<'_>) -> Option<PathBuf> {
    let now_ms = Utc::now().timestamp_millis();
    let last = LAST_RUNS_PRUNE_AT.load(Ordering::Relaxed);
    if now_ms - last >= RUNS_PRUNE_INTERVAL_MS
        && LAST_RUNS_PRUNE_AT
            .compare_exchange(last, now_ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        let _removed = prune_old_runs(opts.runs_dir, 50, 14);
    }

    let progress_path = resolve_progress_path(
        opts.runs_dir,
        opts.cwd,
        opts.task_description,
        opts.requested_file,
        opts.cfg,
        opts.allow_protected,
    );
    let is_new = !progress_path.exists();
    if let Some(parent) = progress_path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return None;
        }
    }
    if is_new {
        let task_head: String = opts.task_description.chars().take(300).collect();
        let redacted_task = redact_secrets(&task_head, opts.secrets);
        let content = format!(
            "# Run Progress\n\
             - Started: {}\n\
             - Working directory: {}\n\
             - Task: {redacted_task}\n\n\
             ## Checklist (agent-maintained)\n\
             - [ ] Analyze & plan\n\
             - [ ] Implement changes\n\
             - [ ] Verify\n\n\
             ## Execution log (router-maintained)\n",
            stamp(),
            opts.cwd.to_string_lossy()
        );
        if fs::write(&progress_path, content).is_err() {
            return None;
        }
    }
    Some(progress_path)
}

/// Append a secret-redacted line to the progress log without blocking the Tokio runtime.
pub async fn append_progress_safe(progress_path: Option<&Path>, line: &str, secrets: &[String]) {
    let Some(path) = progress_path else {
        return;
    };
    let clean = redact_secrets(line, secrets);
    let mut payload = clean;
    if !payload.ends_with('\n') {
        payload.push('\n');
    }
    let path_buf = path.to_path_buf();
    let _res = tokio::task::spawn_blocking(move || {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path_buf) {
            let _w = file.write_all(payload.as_bytes());
        }
    })
    .await;
}

/// Write a rolling checkpoint block containing the tail of recent agent output.
pub async fn write_checkpoint(
    progress_path: Option<&Path>,
    secrets: &[String],
    tail: &str,
    chars: usize,
    tools_count: usize,
) {
    if progress_path.is_none() || tail.trim().is_empty() {
        return;
    }
    let clean = redact_secrets(tail, secrets);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return;
    }
    let slice: String = if trimmed.chars().count() > 1500 {
        let total = trimmed.chars().count();
        trimmed.chars().skip(total - 1500).collect()
    } else {
        trimmed.to_string()
    };
    let line = format!(
        "\n#### Checkpoint {} (~{chars} chars, {tools_count} tool calls)\n```\n{slice}\n```\n",
        stamp()
    );
    append_progress_safe(progress_path, &line, &[]).await;
}

/// Optional instruction telling the ACP agent to update the progress checklist file.
pub fn progress_note(progress_path: Option<&Path>, allow_progress_edit: bool) -> String {
    let Some(path) = progress_path.filter(|_| allow_progress_edit) else {
        return String::new();
    };
    format!(
        "\n\nPlik postępu: {}\nAktualizuj w nim sekcję \"## Checklist\" (zamieniaj \"- [ ]\" na \"- [x]\") po ukończeniu każdego większego kroku. Nie usuwaj istniejących wpisów.",
        path.to_string_lossy()
    )
}

/// Build compressed handoff context instructions for the next route in a cascade.
pub fn handoff_note(handoff: Option<&HandoffContext>, progress_path: Option<&Path>) -> String {
    let Some(ctx) = handoff else {
        return String::new();
    };
    let opts = CompressHandoffOptions {
        max_tail_chars: HANDOFF_TAIL_CHARS,
        ..CompressHandoffOptions::default()
    };
    let hc = compress_handoff_context(ctx, &opts);
    let mut parts: Vec<String> = Vec::new();
    let route_id = hc.route_id.as_deref().unwrap_or("unknown");
    let reason = hc
        .extra
        .get("reasonType")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("error");
    let limit_part = hc
        .extra
        .get("limitKind")
        .and_then(serde_json::Value::as_str)
        .map(|k| format!(" / {k}"))
        .unwrap_or_default();
    let err_part = hc
        .error
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|e| format!(" — {e}"))
        .unwrap_or_default();
    parts.push(format!(
        "HANDOFF (poprzednia trasa \"{route_id}\" zakończyła się: {reason}{limit_part}{err_part})."
    ));
    if let Some(p) = progress_path {
        parts.push(format!(
            "Kontynuuj na podstawie pliku postępu: {}",
            p.to_string_lossy()
        ));
    }
    if let Some(tools) = hc.tools.as_ref().filter(|t| !t.is_empty()) {
        parts.push(format!("Wykonane narzędzia: {}", tools.join(", ")));
    }
    if let Some(gs) = hc.git_status.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("Zmienione pliki (git status --short):\n{gs}"));
    }
    if let Some(last) = hc.last_output.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!(
            "Ostatnie wyjście poprzedniego agenta (koniec, ostatnie {HANDOFF_TAIL_CHARS} znaków):\n{last}"
        ));
    }
    if let Some(atts) = hc.attempts.as_ref().filter(|a| a.len() > 1) {
        let lines: Vec<String> = atts
            .iter()
            .map(|a| {
                let rid = a.route_id.as_deref().unwrap_or("?");
                let rt = a.reason_type.as_deref().unwrap_or("error");
                let lk = a
                    .extra
                    .get("limitKind")
                    .and_then(serde_json::Value::as_str)
                    .map(|k| format!("/{k}"))
                    .unwrap_or_default();
                let err = a.error.as_deref().unwrap_or("");
                format!("- {rid} [{rt}{lk}]: {err}")
            })
            .collect();
        parts.push(format!(
            "Wcześniejsze trasy w tej kaskadzie:\n{}",
            lines.join("\n")
        ));
    }
    parts.push(
        "Kontynuuj od miejsca, w którym poprzedni agent zakończył. NIE powtarzaj już ukończonej pracy."
            .to_string(),
    );
    format!("\n\n{}", parts.join("\n"))
}

/// Parameters for building a compact 5-line Swarm Board status card.
pub struct BoardCardParams<'a> {
    pub route_id: &'a str,
    pub family: &'a str,
    pub caller_tag: Option<&'a str>,
    pub changed_files: &'a [String],
    pub w1_passed: Option<bool>,
    pub w2_blocking_count: Option<usize>,
    pub snapshot_ref: Option<&'a str>,
}

/// Build a concise 5-line status card for Swarm Board (`Alt+S`).
pub fn build_compact_board_card(p: &BoardCardParams<'_>) -> String {
    let w1 = match p.w1_passed {
        Some(true) => "PASS",
        Some(false) => "FAIL",
        None => "SKIP",
    };
    let w2 = match p.w2_blocking_count {
        Some(n) => format!("{n} blocking"),
        None => "SKIP".to_string(),
    };
    let files_line = if p.changed_files.is_empty() {
        "none".to_string()
    } else {
        let shown = p
            .changed_files
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = if p.changed_files.len() > 5 {
            format!(" (+{})", p.changed_files.len() - 5)
        } else {
            String::new()
        };
        format!("{shown}{suffix}")
    };
    let caller = p.caller_tag.unwrap_or("direct");
    let snap = p.snapshot_ref.unwrap_or("none");
    format!(
        "[agyro card] caller={caller} · route={} ({})\n\
         files: {files_line}\n\
         W1: {w1} · W2: {w2}\n\
         snapshot: {snap}\n\
         status: {}",
        p.route_id,
        p.family,
        if p.w1_passed == Some(false) || p.w2_blocking_count.unwrap_or(0) > 0 {
            "NEEDS_ATTENTION"
        } else {
            "OK"
        }
    )
}

/// Options for formatting the markdown header above a delegation result.
pub struct HeaderMeta<'a> {
    pub route: &'a RouteConfig,
    pub attempts: &'a [String],
    pub applied_effort: Option<&'a str>,
    pub applied_context_window: Option<&'a str>,
    pub goal_timeout_ms: Option<u64>,
    pub limit_kind: Option<&'a str>,
    pub progress_path: Option<&'a Path>,
    pub snapshot_ref: Option<&'a str>,
}

/// Render the markdown header line block preceding a route's output.
pub fn format_header(m: &HeaderMeta<'_>) -> String {
    let kind = if m.route.route_type == "acp" {
        match m.route.engine.as_deref() {
            Some(e) if !e.is_empty() => format!("ACP · {e}"),
            _ => "ACP".to_string(),
        }
    } else {
        "REST".to_string()
    };
    let label = m.route.label.as_deref().unwrap_or(&m.route.id);
    let mut h = format!("### Wynik: {label} [{kind} · {}]\n", m.route.model);
    let mut applied = Vec::new();
    if let Some(eff) = m.applied_effort.filter(|s| !s.is_empty()) {
        applied.push(format!("effort: {eff}"));
    }
    if let Some(ctx) = m.applied_context_window.filter(|s| !s.is_empty()) {
        applied.push(format!("kontekst: {ctx}"));
    }
    if !applied.is_empty() {
        h.push_str(&format!("Ustawienia: {}\n", applied.join(" · ")));
    }
    if let Some(gt) = m.goal_timeout_ms.filter(|&v| v > 0) {
        h.push_str(&format!("Goal mode: timeout {gt} ms\n"));
    }
    if let Some(lk) = m.limit_kind.filter(|s| !s.is_empty()) {
        h.push_str(&format!("Wykryty limit: {lk}\n"));
    }
    if let Some(sr) = m.snapshot_ref.filter(|s| !s.is_empty()) {
        h.push_str(&format!("> Pre-edit snapshot: {sr}\n"));
    }
    if let Some(pp) = m.progress_path {
        h.push_str(&format!("Plik postępu: {}\n", pp.to_string_lossy()));
    }
    if !m.attempts.is_empty() {
        h.push_str(&format!("Wcześniejsze próby:\n{}\n", m.attempts.join("\n")));
    }
    h.push('\n');
    h
}

/// Run `git status --short` asynchronously with `CREATE_NO_WINDOW` and a 3s timeout.
pub async fn git_status_short(cwd: &Path, max_lines: usize) -> String {
    let mut cmd = Command::new("git");
    cmd.args(["status", "--short"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(child) = cmd.spawn() else {
        return String::new();
    };
    let Ok(Ok(output)) =
        tokio::time::timeout(Duration::from_secs(3), child.wait_with_output()).await
    else {
        return String::new();
    };
    if !output.status.success() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() <= max_lines {
        lines.join("\n")
    } else {
        let mut shown: Vec<String> = lines[..max_lines]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        shown.push(format!("... (+{} more files)", lines.len() - max_lines));
        shown.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_old_runs_only_removes_run_logs() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("usage-ledger.jsonl");
        let cooldowns = dir.path().join("cooldowns.json");
        let run1 = dir.path().join("20260101-120000-alpha.md");
        let run2 = dir.path().join("20260101-120001-beta.md");
        let run3 = dir.path().join("20260101-120002-gamma.md");
        fs::write(&ledger, "{}\n").unwrap();
        fs::write(&cooldowns, "{}").unwrap();
        fs::write(&run1, "1").unwrap();
        fs::write(&run2, "2").unwrap();
        fs::write(&run3, "3").unwrap();

        let removed = prune_old_runs(dir.path(), 2, 0);
        assert_eq!(removed.len(), 1);
        assert!(ledger.exists());
        assert!(cooldowns.exists());
    }

    #[test]
    fn compact_board_card_and_slugify_format_cleanly() {
        assert_eq!(slugify("Fix Bug #42!", 20), "fix-bug-42");
        let card = build_compact_board_card(&BoardCardParams {
            route_id: "r1",
            family: "deepseek",
            caller_tag: Some("worker-1"),
            changed_files: &["src/a.rs".to_string(), "src/b.rs".to_string()],
            w1_passed: Some(true),
            w2_blocking_count: Some(0),
            snapshot_ref: Some("refs/snap/1"),
        });
        assert!(card.contains("worker-1"));
        assert!(card.contains("W1: PASS · W2: 0 blocking"));
        assert!(card.contains("status: OK"));
    }
}
