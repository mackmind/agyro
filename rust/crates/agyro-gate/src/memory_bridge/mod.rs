//! Shared `mnemon` memory bridge with zero LLM token overhead.
//! Mirrors `router/memory-bridge.mjs`:
//! - Pre-task local recall (`mnemon recall <q> --limit 5 --readonly`) with stale-file check.
//! - 3-stage gated capture (in [`capture`]): secret + protected-dir + dedup filter -> `importance=2` write.

pub mod capture;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;

use crate::quality_gate::{hide_window, home_dir};

pub use capture::{
    dedup_candidates, extract_memory_candidates, mentions_protected_dir,
    remember_approved_candidates, DedupResult, DroppedCandidate, ExtractedCandidates, FailedMemory,
    RememberOptions, RememberResult,
};

pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 2_500;
pub(crate) const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "that", "this", "into", "your", "have", "will", "when",
    "only", "jest", "oraz", "dla", "przez", "ktory", "ktore", "tego", "jako", "albo", "lub", "bez",
    "przy", "nad", "pod", "nie", "tak", "todo", "fix", "add", "update", "create", "file", "code",
    "test", "check",
];

/// Optional instructions appended to delegated tasks for candidate extraction.
pub const MEMORY_CAPTURE_INSTRUCTIONS: &str = concat!(
    "\n\n[OPCJONALNIE — WSPÓLNA PAMIĘĆ] Tylko jeśli w trakcie zadania odkryłeś trwałą, ",
    "nieoczywistą pułapkę repozytorium, inwariant lub decyzję techniczną (max 2 pozycje, ",
    "z konkretną nazwą pliku/komendy), dopisz na samym końcu:\n",
    "MEMORY_CANDIDATES:\n- <zwięzły fakt>\n",
    "Przy zwykłych edycjach całkowicie pomiń tę sekcję.",
);

/// A single recalled memory record from `mnemon`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryItem {
    pub id: Option<String>,
    pub content: String,
    pub category: String,
    pub importance: i64,
    pub score: Option<f64>,
}

/// Options for [`recall_shared_memory`].
#[derive(Debug, Clone)]
pub struct RecallOptions {
    pub cwd: PathBuf,
    pub task_description: String,
    pub limit: usize,
    pub max_chars: usize,
    pub mnemon_bin: Option<PathBuf>,
}

impl Default for RecallOptions {
    fn default() -> Self {
        Self {
            cwd: PathBuf::from("."),
            task_description: String::new(),
            limit: 5,
            max_chars: 1_500,
            mnemon_bin: None,
        }
    }
}

/// Result of [`recall_shared_memory`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallResult {
    pub ok: bool,
    pub query: String,
    pub count: usize,
    pub block: String,
    pub items: Vec<MemoryItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub(crate) fn non_word_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^a-z0-9ąćęłńóśźż._-]+").ok())
        .as_ref()
}

/// Locate `mnemon.exe` using `explicit_bin`, `MNEMON_BIN`, or the standard user install path.
pub fn resolve_mnemon_bin(explicit_bin: Option<&Path>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(p) = explicit_bin {
        candidates.push(p.to_path_buf());
    }
    if let Ok(env_bin) = std::env::var("MNEMON_BIN") {
        if !env_bin.trim().is_empty() {
            candidates.push(PathBuf::from(env_bin));
        }
    }
    if let Some(home) = home_dir() {
        candidates.push(
            home.join("AppData")
                .join("Local")
                .join("Programs")
                .join("mnemon")
                .join("mnemon.exe"),
        );
    }
    candidates.into_iter().find(|p| p.exists())
}

pub(crate) async fn run_mnemon(
    args: &[String],
    mnemon_bin: Option<&Path>,
    timeout_ms: u64,
) -> Result<String, String> {
    let explicit = mnemon_bin.map(Path::to_path_buf);
    let bin = tokio::task::spawn_blocking(move || resolve_mnemon_bin(explicit.as_deref()))
        .await
        .ok()
        .flatten()
        .ok_or_else(|| "mnemon.exe not found".to_string())?;

    let mut cmd = Command::new(&bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_window(&mut cmd);

    let child = cmd.spawn().map_err(|e| e.to_string())?;
    let dur = Duration::from_millis(timeout_ms.max(100));
    let output = tokio::time::timeout(dur, child.wait_with_output())
        .await
        .map_err(|_| "mnemon timed out".to_string())?
        .map_err(|e| e.to_string())?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !stderr.is_empty() {
            Err(stderr)
        } else if !stdout.is_empty() {
            Err(stdout)
        } else {
            Err("mnemon failed".to_string())
        }
    }
}

/// Build a concise keyword recall query (max 8 unique terms, max 120 chars).
pub fn build_recall_query(cwd: Option<&Path>, task_description: &str) -> String {
    let repo_name = cwd
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let task_head: String = task_description.chars().take(500).collect();
    let raw = format!("{repo_name} {task_head}").to_lowercase();
    let cleaned = match non_word_re() {
        Some(re) => re.replace_all(&raw, " ").into_owned(),
        None => raw,
    };
    let mut unique: Vec<String> = Vec::new();
    for word in cleaned.split_whitespace() {
        if word.chars().count() < 3 || STOPWORDS.contains(&word) {
            continue;
        }
        if !unique.iter().any(|u| u == word) {
            unique.push(word.to_string());
            if unique.len() >= 8 {
                break;
            }
        }
    }
    unique
        .join(" ")
        .chars()
        .take(120)
        .collect::<String>()
        .trim()
        .to_string()
}

pub(crate) fn parse_recall_output(stdout: &str) -> Vec<MemoryItem> {
    if stdout.trim().is_empty() {
        return Vec::new();
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(stdout) {
        let arr = parsed
            .as_array()
            .or_else(|| parsed.get("results").and_then(Value::as_array));
        if let Some(items) = arr {
            return items
                .iter()
                .filter_map(|x| {
                    let content = x
                        .get("content")
                        .or_else(|| x.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if content.is_empty() {
                        return None;
                    }
                    Some(MemoryItem {
                        id: x.get("id").and_then(Value::as_str).map(String::from),
                        content,
                        category: x
                            .get("category")
                            .and_then(Value::as_str)
                            .unwrap_or("fact")
                            .to_string(),
                        importance: x.get("importance").and_then(Value::as_i64).unwrap_or(3),
                        score: x.get("score").and_then(Value::as_f64),
                    })
                })
                .collect();
        }
    }

    stdout
        .lines()
        .map(str::trim)
        .filter(|l| l.chars().count() > 10)
        .take(5)
        .map(|content| MemoryItem {
            id: None,
            content: content.to_string(),
            category: "fact".to_string(),
            importance: 3,
            score: None,
        })
        .collect()
}

async fn find_missing_referenced_files(text: &str, cwd: &Path) -> Vec<String> {
    static FILES_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static PATH_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let files_tag = FILES_RE.get_or_init(|| Regex::new(r"(?i)\bfiles:([^\s)]+)").ok());
    let path_ref = PATH_RE.get_or_init(|| {
        Regex::new(r"\b[\w.-]+/[\w./-]+\.(?:mjs|js|ts|tsx|py|rs|go|gd|cs|json)\b").ok()
    });

    let mut candidates = Vec::new();
    if let Some(caps) = files_tag.as_ref().and_then(|r| r.captures(text)) {
        if let Some(m) = caps.get(1) {
            for p in m.as_str().split(',') {
                candidates.push(p.to_string());
            }
        }
    }
    if let Some(path_re) = path_ref.as_ref() {
        for m in path_re.find_iter(text) {
            candidates.push(m.as_str().to_string());
        }
    }

    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    for raw in candidates {
        let clean = raw
            .replace('\\', "/")
            .trim_start_matches(['.', '/'])
            .trim()
            .to_string();
        if clean.is_empty() || !clean.contains('/') || !seen.insert(clean.clone()) {
            continue;
        }
        if !tokio::fs::try_exists(cwd.join(&clean))
            .await
            .unwrap_or(false)
        {
            missing.push(clean);
            if missing.len() >= 2 {
                break;
            }
        }
    }
    missing
}

/// Recall shared project memory from `mnemon` (read-only, fail-open) and tag missing file references.
pub async fn recall_shared_memory(opts: &RecallOptions) -> RecallResult {
    let query = build_recall_query(Some(&opts.cwd), &opts.task_description);
    if query.is_empty() {
        return RecallResult {
            ok: false,
            query: String::new(),
            count: 0,
            block: String::new(),
            items: Vec::new(),
            error: None,
        };
    }

    let args = vec![
        "recall".to_string(),
        query.clone(),
        "--limit".to_string(),
        opts.limit.to_string(),
        "--readonly".to_string(),
    ];
    let stdout = match run_mnemon(&args, opts.mnemon_bin.as_deref(), DEFAULT_TIMEOUT_MS).await {
        Ok(s) => s,
        Err(err) => {
            return RecallResult {
                ok: false,
                query,
                count: 0,
                block: String::new(),
                items: Vec::new(),
                error: Some(err),
            };
        }
    };

    let items = parse_recall_output(&stdout);
    if items.is_empty() {
        return RecallResult {
            ok: true,
            query,
            count: 0,
            block: String::new(),
            items: Vec::new(),
            error: None,
        };
    }

    let header = "## Shared Project Memory (mnemon, read-only)\n";
    let mut used = header.chars().count();
    let mut lines = Vec::new();

    for item in &items {
        let compact = item
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let snippet = if compact.chars().count() > 320 {
            format!("{}…", compact.chars().take(317).collect::<String>())
        } else {
            compact.clone()
        };
        let missing = find_missing_referenced_files(&compact, &opts.cwd).await;
        let stale_tag = missing
            .first()
            .map(|m| format!(" [verify-if-current: missing {m}]"))
            .unwrap_or_default();
        let line = format!("- [{}] {snippet}{stale_tag}\n", item.category);
        let line_len = line.chars().count();
        if used + line_len > opts.max_chars {
            break;
        }
        lines.push(line);
        used += line_len;
    }

    let block = if lines.is_empty() {
        String::new()
    } else {
        format!("\n\n{header}{}", lines.join(""))
    };
    RecallResult {
        ok: true,
        query,
        count: lines.len(),
        block,
        items,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_recall_query_filters_stopwords_and_limits_terms() {
        let q = build_recall_query(
            Some(Path::new("/work/agyro-router")),
            "fix the update in router quality gate test for cargo clippy timeout handling",
        );
        assert!(q.contains("agyro-router"));
        assert!(!q.contains(" the "));
        assert!(q.split_whitespace().count() <= 8);
    }
}
