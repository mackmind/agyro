//! Deterministic zero-LLM task complexity classifier.
//!
//! 1:1 parity with `router/task-classifier.mjs`. Runs in <1 ms with zero token cost.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Result of deterministic complexity classification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassificationResult {
    pub suggested_tier: String,
    pub confidence: f64,
    pub reasons: Vec<String>,
}

/// Input options for [`classify_task_complexity`].
#[derive(Debug, Clone)]
pub struct ClassifyOptions<'a> {
    pub task_description: &'a str,
    pub file_paths: &'a [String],
    pub image_paths: &'a [String],
    pub cwd: Option<&'a Path>,
    pub allow_edits: bool,
    pub goal_mode: bool,
}

impl<'a> Default for ClassifyOptions<'a> {
    fn default() -> Self {
        Self {
            task_description: "",
            file_paths: &[],
            image_paths: &[],
            cwd: None,
            allow_edits: true,
            goal_mode: false,
        }
    }
}

struct ClassifierRegexes {
    advanced: Option<Regex>,
    routine: Option<Regex>,
}

fn regexes() -> &'static ClassifierRegexes {
    static RE: OnceLock<ClassifierRegexes> = OnceLock::new();
    RE.get_or_init(|| ClassifierRegexes {
        advanced: Regex::new(
            r"(?i)\b(architect(?:ure)?|architektur\p{L}*|redesign|migration|migracj\p{L}*|multi[- ]?file|wieloplik\p{L}*|refactor(?:ing)?|refaktor\p{L}*|security\s+audit|race\s+condition|deadlock|memory\s+leak|performance\s+overhaul|full\s+rewrite|przepisz|zaprojektuj|deep\s+debug|root\s+cause|system\s+design)\b",
        )
        .ok(),
        routine: Regex::new(
            r"(?i)\b(typo|literówk\p{L}*|rename|zmie[ńn]\s+nazw\p{L}*|comment|komentarz\p{L}*|docstring|format(?:ting)?|sformatuj|boilerplate|translate|przetłumacz|summarize|podsumuj|one[- ]?line|triage|quick\s+check|szybki|simple\s+edit|drobna)\b",
        )
        .ok(),
    })
}

/// Classify a task deterministically into `multimodal`, `advanced`, `routine`, or `coder`.
pub fn classify_task_complexity(opts: &ClassifyOptions<'_>) -> ClassificationResult {
    if !opts.image_paths.is_empty() {
        return ClassificationResult {
            suggested_tier: "multimodal".to_string(),
            confidence: 0.98,
            reasons: vec![format!("{} image(s) attached", opts.image_paths.len())],
        };
    }

    let mut reasons = Vec::new();
    let fallback_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let base_dir = opts.cwd.unwrap_or(fallback_cwd.as_path());

    let mut total_bytes: u64 = 0;
    for fp in opts.file_paths.iter().take(30) {
        let resolved = base_dir.join(fp);
        if let Ok(meta) = fs::metadata(&resolved) {
            if meta.is_file() {
                total_bytes = total_bytes.saturating_add(meta.len());
            }
        }
    }

    let mut score: i32 = 0;
    if opts.goal_mode {
        score += 2;
        reasons.push("goal_mode".to_string());
    }
    if opts.file_paths.len() >= 6 {
        score += 2;
        reasons.push(format!("{} files", opts.file_paths.len()));
    } else if opts.file_paths.len() >= 3 {
        score += 1;
        reasons.push(format!("{} files", opts.file_paths.len()));
    }

    if total_bytes >= 120_000 {
        score += 2;
        reasons.push(format!(
            "{}KB context",
            (total_bytes as f64 / 1024.0).round() as u64
        ));
    } else if total_bytes >= 40_000 {
        score += 1;
        reasons.push(format!(
            "{}KB context",
            (total_bytes as f64 / 1024.0).round() as u64
        ));
    }

    let text_len = opts.task_description.chars().count();
    if text_len >= 1500 {
        score += 1;
        reasons.push("long specification".to_string());
    }

    let re = regexes();
    if re
        .advanced
        .as_ref()
        .is_some_and(|r| r.is_match(opts.task_description))
    {
        score += 2;
        reasons.push("advanced keyword match".to_string());
    }
    if re
        .routine
        .as_ref()
        .is_some_and(|r| r.is_match(opts.task_description))
    {
        score -= 2;
        reasons.push("routine keyword match".to_string());
    }
    if !opts.allow_edits && text_len < 400 && opts.file_paths.len() <= 1 {
        score -= 1;
        reasons.push("short read-only".to_string());
    }

    if score >= 3 {
        return ClassificationResult {
            suggested_tier: "advanced".to_string(),
            confidence: (0.65 + (score as f64) * 0.06).min(0.95),
            reasons,
        };
    }
    if score <= -2 {
        return ClassificationResult {
            suggested_tier: "routine".to_string(),
            confidence: (0.65 + (score.abs() as f64) * 0.06).min(0.92),
            reasons,
        };
    }

    if reasons.is_empty() {
        reasons.push("default coding task".to_string());
    }
    ClassificationResult {
        suggested_tier: "coder".to_string(),
        confidence: 0.72,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_all_tiers_deterministically() {
        let imgs = vec!["shot.png".to_string()];
        assert_eq!(
            classify_task_complexity(&ClassifyOptions {
                task_description: "Analyze screenshot UI",
                image_paths: &imgs,
                ..Default::default()
            })
            .suggested_tier,
            "multimodal"
        );

        assert_eq!(
            classify_task_complexity(&ClassifyOptions {
                task_description: "Summarize this short note",
                allow_edits: false,
                ..Default::default()
            })
            .suggested_tier,
            "routine"
        );

        let many = vec![
            "a.js".to_string(),
            "b.js".to_string(),
            "c.js".to_string(),
            "d.js".to_string(),
        ];
        assert_eq!(
            classify_task_complexity(&ClassifyOptions {
                task_description:
                    "Refactor architecture across multiple modules and migrate concurrency pool",
                file_paths: &many,
                ..Default::default()
            })
            .suggested_tier,
            "advanced"
        );

        let single = vec!["parser.mjs".to_string()];
        assert_eq!(
            classify_task_complexity(&ClassifyOptions {
                task_description: "Implement helper function in parser.mjs",
                file_paths: &single,
                ..Default::default()
            })
            .suggested_tier,
            "coder"
        );
    }

    #[test]
    fn respects_polish_keywords_and_file_size_with_goal_mode() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("big.js"), "x".repeat(130_000)).unwrap();
        let files = vec!["big.js".to_string()];
        let c1 = classify_task_complexity(&ClassifyOptions {
            task_description: "fix bug",
            file_paths: &files,
            cwd: Some(tmp.path()),
            goal_mode: true,
            ..Default::default()
        });
        assert_eq!(c1.suggested_tier, "advanced");

        let c2 = classify_task_complexity(&ClassifyOptions {
            task_description: "Popraw literówkę i dodaj komentarz",
            ..Default::default()
        });
        assert_eq!(c2.suggested_tier, "routine");
    }
}
