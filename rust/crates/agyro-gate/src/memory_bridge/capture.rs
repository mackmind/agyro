//! Gated candidate extraction, Jaccard deduplication, and `importance=2` persistence for `mnemon`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use agyro_core::redact::redact_secrets;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::task::JoinSet;

use crate::quality_gate::hide_window;

use super::{
    build_recall_query, non_word_re, parse_recall_output, run_mnemon, DEFAULT_TIMEOUT_MS, STOPWORDS,
};

/// Result of [`extract_memory_candidates`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedCandidates {
    pub candidates: Vec<String>,
    #[serde(rename = "strippedText")]
    pub stripped_text: String,
}

/// Duplicate candidate dropped during [`dedup_candidates`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedCandidate {
    pub text: String,
    pub reason: String,
}

/// Result of [`dedup_candidates`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DedupResult {
    pub accepted: Vec<String>,
    pub dropped: Vec<DroppedCandidate>,
}

/// Options for [`remember_approved_candidates`].
#[derive(Debug, Clone)]
pub struct RememberOptions {
    pub cwd: PathBuf,
    pub secret_values: Vec<String>,
    pub mnemon_bin: Option<PathBuf>,
    pub dry_run: bool,
    pub tag: String,
    pub changed_files: Vec<String>,
}

impl Default for RememberOptions {
    fn default() -> Self {
        Self {
            cwd: PathBuf::from("."),
            secret_values: Vec::new(),
            mnemon_bin: None,
            dry_run: false,
            tag: "router-auto".to_string(),
            changed_files: Vec::new(),
        }
    }
}

/// Failed memory write record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedMemory {
    pub text: String,
    pub error: String,
}

/// Result of [`remember_approved_candidates`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberResult {
    pub saved: Vec<String>,
    pub failed: Vec<FailedMemory>,
}

struct CaptureRegexes {
    candidates_header: Option<Regex>,
    candidates_prefix: Option<Regex>,
    bullet_prefix: Option<Regex>,
    ephemeral: Option<Regex>,
    protected_verbs: Option<Regex>,
    redacted_marker: Option<Regex>,
}

fn capture_regexes() -> &'static CaptureRegexes {
    static RE: OnceLock<CaptureRegexes> = OnceLock::new();
    RE.get_or_init(|| CaptureRegexes {
        candidates_header: Regex::new(r"(?im)(?:^|\n)MEMORY_CANDIDATES:\s*\n").ok(),
        candidates_prefix: Regex::new(r"(?i)^(?:\n)?MEMORY_CANDIDATES:\s*\n").ok(),
        bullet_prefix: Regex::new(r"^[-*•]\s+").ok(),
        ephemeral: Regex::new(
            r"(?i)^(?:i\s+(?:updated|edited|fixed|created|ran|checked)|all\s+tests\s+passed|done|completed|zaktualizowano|poprawiono|wszystkie\s+testy)",
        )
        .ok(),
        protected_verbs: Regex::new(
            r"(?i)(?:write|edit|modify|save|update|append|overwrite|patch|zapis|modyfik|zmie[ńn]|nadpisz)",
        )
        .ok(),
        redacted_marker: Regex::new(r"(?i)\[REDACTED").ok(),
    })
}

/// Returns `true` if `text` mentions a directory in `SAFETY_READONLY_DIRS` alongside a write verb.
pub fn mentions_protected_dir(text: &str) -> bool {
    let entries: Vec<String> = std::env::var("SAFETY_READONLY_DIRS")
        .unwrap_or_default()
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    mentions_protected_dir_with(text, &entries)
}

fn mentions_protected_dir_with(text: &str, entries: &[String]) -> bool {
    if entries.is_empty() {
        return false;
    }
    let mut needles = Vec::new();
    for entry in entries {
        let normalized = entry.replace('\\', "/").trim_end_matches('/').to_string();
        if !normalized.is_empty() {
            needles.push(normalized.to_lowercase());
        }
        if let Some(base) = normalized.rsplit('/').next() {
            if base.chars().count() >= 3 {
                needles.push(base.to_lowercase());
            }
        }
    }
    if needles.is_empty() {
        return false;
    }
    let text_low = text.to_lowercase();
    needles.iter().any(|n| text_low.contains(n.as_str()))
        && capture_regexes()
            .protected_verbs
            .as_ref()
            .is_some_and(|r| r.is_match(text))
}

/// Extract up to 2 durable `MEMORY_CANDIDATES:` bullet items, stripping the block from output
/// and filtering ephemeral chatter, redacted secrets, and protected-dir write instructions.
pub fn extract_memory_candidates(text: &str, secret_values: &[String]) -> ExtractedCandidates {
    let re = capture_regexes();
    let Some(header_match) = re.candidates_header.as_ref().and_then(|r| r.find(text)) else {
        return ExtractedCandidates {
            candidates: Vec::new(),
            stripped_text: text.to_string(),
        };
    };

    let idx = header_match.start();
    let stripped_text = text[..idx].trim_end().to_string();
    let tail = match re.candidates_prefix.as_ref() {
        Some(p) => p.replace(&text[idx..], "").into_owned(),
        None => text[header_match.end()..].to_string(),
    };

    let mut candidates = Vec::new();
    for raw_line in tail.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            if !candidates.is_empty() {
                break;
            }
            continue;
        }
        let Some(bullet_re) = re.bullet_prefix.as_ref() else {
            break;
        };
        if !bullet_re.is_match(line) {
            if !candidates.is_empty() {
                break;
            }
            continue;
        }
        let stripped_item = bullet_re.replace(line, "").trim().to_string();
        let item = redact_secrets(&stripped_item, secret_values);
        let len = item.chars().count();
        if !(30..=400).contains(&len)
            || re
                .redacted_marker
                .as_ref()
                .is_some_and(|r| r.is_match(&item))
            || mentions_protected_dir(&item)
            || re.ephemeral.as_ref().is_some_and(|r| r.is_match(&item))
        {
            continue;
        }
        candidates.push(item);
        if candidates.len() >= 2 {
            break;
        }
    }

    ExtractedCandidates {
        candidates,
        stripped_text,
    }
}

fn token_set(s: &str) -> HashSet<String> {
    let low = s.to_lowercase();
    let cleaned = match non_word_re() {
        Some(re) => re.replace_all(&low, " ").into_owned(),
        None => low,
    };
    cleaned
        .split_whitespace()
        .filter(|w| w.chars().count() >= 3 && !STOPWORDS.contains(w))
        .map(String::from)
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

/// Deduplicate candidates against existing `mnemon` memories using Jaccard token similarity.
pub async fn dedup_candidates(
    candidates: &[String],
    mnemon_bin: Option<&Path>,
    threshold: f64,
) -> DedupResult {
    if candidates.is_empty() {
        return DedupResult {
            accepted: Vec::new(),
            dropped: Vec::new(),
        };
    }

    let mut set: JoinSet<(usize, String, Option<String>)> = JoinSet::new();
    for (idx, cand) in candidates.iter().cloned().enumerate() {
        let bin = mnemon_bin.map(Path::to_path_buf);
        set.spawn(async move {
            let q = build_recall_query(None, &cand);
            let existing = if q.is_empty() {
                Vec::new()
            } else {
                let args = vec![
                    "recall".to_string(),
                    q,
                    "--limit".to_string(),
                    "3".to_string(),
                    "--readonly".to_string(),
                ];
                match run_mnemon(&args, bin.as_deref(), DEFAULT_TIMEOUT_MS).await {
                    Ok(out) => parse_recall_output(&out),
                    Err(_) => Vec::new(),
                }
            };
            let cand_tokens = token_set(&cand);
            let mut dup_of = None;
            for ex in existing {
                if jaccard(&cand_tokens, &token_set(&ex.content)) >= threshold {
                    dup_of = Some(ex.id.unwrap_or_else(|| "existing".to_string()));
                    break;
                }
            }
            (idx, cand, dup_of)
        });
    }

    let mut indexed = Vec::with_capacity(candidates.len());
    while let Some(res) = set.join_next().await {
        if let Ok(item) = res {
            indexed.push(item);
        }
    }
    indexed.sort_by_key(|(idx, _, _)| *idx);

    let mut accepted = Vec::new();
    let mut dropped = Vec::new();
    for (_, cand, dup_of) in indexed {
        if let Some(id) = dup_of {
            dropped.push(DroppedCandidate {
                text: cand,
                reason: format!("duplicate ({id})"),
            });
        } else {
            accepted.push(cand);
        }
    }
    DedupResult { accepted, dropped }
}

async fn short_git_sha(cwd: &Path) -> String {
    if !tokio::fs::try_exists(cwd.join(".git"))
        .await
        .unwrap_or(false)
    {
        return String::new();
    }
    let mut cmd = Command::new("git");
    cmd.args(["rev-parse", "--short", "HEAD"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    hide_window(&mut cmd);

    let Ok(child) = cmd.spawn() else {
        return String::new();
    };
    let Ok(Ok(output)) =
        tokio::time::timeout(Duration::from_millis(2_500), child.wait_with_output()).await
    else {
        return String::new();
    };
    if !output.status.success() {
        return String::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .chars()
        .take(12)
        .collect()
}

/// Persist approved candidates to `mnemon` with `importance=2` and `[router-auto]` tag.
pub async fn remember_approved_candidates(
    candidates: &[String],
    opts: &RememberOptions,
) -> RememberResult {
    if candidates.is_empty() {
        return RememberResult {
            saved: Vec::new(),
            failed: Vec::new(),
        };
    }

    let repo = opts
        .cwd
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "repo".to_string());
    let clean_tag_raw: String = opts
        .tag
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let clean_tag = if clean_tag_raw.is_empty() {
        "router-auto"
    } else {
        &clean_tag_raw
    };
    let sha = short_git_sha(&opts.cwd).await;
    let sha_part = if sha.is_empty() {
        String::new()
    } else {
        format!("@{sha}")
    };
    let files_part = if opts.changed_files.is_empty() {
        String::new()
    } else {
        let list = opts
            .changed_files
            .iter()
            .take(4)
            .map(|f| f.replace('\\', "/"))
            .collect::<Vec<_>>()
            .join(",");
        format!(" files:{list}")
    };
    let scope_meta = format!("{repo}{sha_part}{files_part}");

    let mut saved = Vec::new();
    let mut failed = Vec::new();
    let redacted_re = capture_regexes().redacted_marker.as_ref();

    for raw in candidates {
        let clean = redact_secrets(raw.trim(), &opts.secret_values);
        if clean.is_empty() || redacted_re.is_some_and(|r| r.is_match(&clean)) {
            failed.push(FailedMemory {
                text: raw.clone(),
                error: "rejected by secret redaction".to_string(),
            });
            continue;
        }
        let content = format!("[{clean_tag}] ({scope_meta}) {clean}");
        if opts.dry_run {
            saved.push(content);
            continue;
        }
        let args = vec![
            "remember".to_string(),
            content.clone(),
            "--cat".to_string(),
            "insight".to_string(),
            "--imp".to_string(),
            "2".to_string(),
            "--source".to_string(),
            "agent".to_string(),
            "--tags".to_string(),
            clean_tag.to_string(),
        ];
        match run_mnemon(&args, opts.mnemon_bin.as_deref(), 45_000).await {
            Ok(_) => saved.push(content),
            Err(error) => failed.push(FailedMemory {
                text: content,
                error,
            }),
        }
    }
    RememberResult { saved, failed }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_memory_candidates_strips_block_and_filters_items() {
        let secret = "my-ultra-secret-token-value";
        let output = format!(
            "Task completed cleanly.\n\nMEMORY_CANDIDATES:\n\
             - In quality_gate.rs always pass CREATE_NO_WINDOW on Windows subprocesses.\n\
             - All tests passed and everything is done now in this repo.\n\
             - Secret leak example value is {secret} in config.json file.\n\
             - Too short.\n"
        );
        let extracted = extract_memory_candidates(&output, &[secret.to_string()]);
        assert_eq!(extracted.stripped_text, "Task completed cleanly.");
        assert_eq!(extracted.candidates.len(), 1);
        assert!(extracted.candidates[0].contains("CREATE_NO_WINDOW"));
    }

    #[test]
    fn mentions_protected_dir_matches_dir_plus_write_verb() {
        let dirs = vec![r"C:\Users\alice\.qoder".to_string()];
        assert!(mentions_protected_dir_with(
            "Always write config inside .qoder directory for persistence.",
            &dirs
        ));
        assert!(!mentions_protected_dir_with(
            "Read-only reference notes live in .qoder memory folder.",
            &dirs
        ));
    }

    #[tokio::test]
    async fn remember_dry_run_formats_tag_and_rejects_secrets() {
        let opts = RememberOptions {
            cwd: PathBuf::from("my-repo"),
            secret_values: vec!["top-secret-literal-99".to_string()],
            mnemon_bin: None,
            dry_run: true,
            tag: "router-auto".to_string(),
            changed_files: vec!["src/lib.rs".to_string()],
        };
        let res = remember_approved_candidates(
            &[
                "Use spawn_blocking for manifest root discovery in async contexts.".to_string(),
                "Never commit top-secret-literal-99 to git history.".to_string(),
            ],
            &opts,
        )
        .await;
        assert_eq!(res.saved.len(), 1);
        assert!(res.saved[0].starts_with("[router-auto] (my-repo files:src/lib.rs) "));
        assert_eq!(res.failed.len(), 1);
        assert_eq!(res.failed[0].error, "rejected by secret redaction");
    }
}
