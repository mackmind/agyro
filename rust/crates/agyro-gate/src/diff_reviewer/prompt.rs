//! Prompt construction, response parsing, and finding deduplication for Layer 2 diff review.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

pub const BUGBOT_SYSTEM_RULES: &str = concat!(
    "You are a strict, low-noise senior code reviewer (Bugbot Layer 2).\n",
    "Focus ONLY on real defects visible in the diff:\n",
    "  1. Correctness bugs (logic errors, off-by-one, wrong conditions, null/undefined derefs, broken error paths, race conditions).\n",
    "  2. Security defects (injection, unsafe deserialization, path traversal, leaked credentials, overly broad permissions).\n",
    "  3. Regressions (broken public signatures, silent exception swallowing, resource leaks, dropped behavior).\n",
    "RULES:\n",
    "- Do NOT comment on formatting, naming nitpicks, or lint style (Layer 1 already handles those).\n",
    "- NEVER guess or invent code outside the diff. If something depends on unseen context, mark it [Needs context] instead of Blocking.\n",
    "- Group findings strictly under headings: `## Blocking`, `## Should-fix`, `## Nit` (omit empty sections).\n",
    "- Format each finding as one concise bullet: `- \\`file:line\\` — problem -> concrete fix`.\n",
    "- If there are NO real issues, reply with exactly: `NO_ISSUES`."
);

pub const ADVERSARIAL_SYSTEM_RULES: &str = concat!(
    "You are an adversarial Red-Team Challenger (Bugbot Layer 2 Adversarial Mode).\n",
    "Your job is to BREAK the diff — do not summarize or praise it.\n",
    "Construct concrete counterexamples, race/interleaving scenarios, boundary inputs, error-path leaks, or violated invariants visible in the diff.\n",
    "RULES:\n",
    "- Do NOT comment on formatting, naming nitpicks, or lint style.\n",
    "- NEVER guess or invent code outside the diff. Mark unseen assumptions [Needs context].\n",
    "- Group findings strictly under headings: `## Blocking`, `## Should-fix`, `## Nit` (omit empty sections).\n",
    "- Format each finding as: `- \\`file:line\\` — attack/counterexample -> invariant broken -> concrete fix`.\n",
    "- Only if the diff truly withstands adversarial scrutiny, reply with exactly: `NO_ISSUES`."
);

/// Layer 2 review execution mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewMode {
    #[default]
    Standard,
    Adversarial,
}

impl ReviewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Adversarial => "adversarial",
        }
    }
}

/// Parameters for [`build_review_prompt`].
#[derive(Debug, Clone, Default)]
pub struct BuildReviewPromptOptions<'a> {
    pub diff: &'a str,
    pub intent: &'a str,
    pub memory_candidates: &'a [String],
    pub review_mode: ReviewMode,
    pub custom_system_rules: Option<&'a str>,
}

/// Structured result of parsing a Layer 2 LLM review response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedReview {
    pub no_issues: bool,
    pub blocking: Vec<String>,
    pub should_fix: Vec<String>,
    pub nits: Vec<String>,
    pub review_body: String,
    pub memory_approved: Vec<String>,
    pub memory_rejected: Vec<String>,
}

pub(crate) struct TaggedFinding {
    pub family: String,
    pub route_id: String,
    pub text: String,
}

struct ReviewRegexes {
    inline_heading: Option<Regex>,
    mem_verdict_heading: Option<Regex>,
    no_issues: Option<Regex>,
    blocking_heading: Option<Regex>,
    section_blocking: Option<Regex>,
    section_should_fix: Option<Regex>,
    section_nit: Option<Regex>,
    bullet_prefix: Option<Regex>,
}

fn review_regexes() -> &'static ReviewRegexes {
    static RE: OnceLock<ReviewRegexes> = OnceLock::new();
    RE.get_or_init(|| ReviewRegexes {
        inline_heading: Regex::new(
            r"(?i)([^\r\n])(##\s*(?:Blocking|Should[- ]?fix|Nits?|Memory\s+Verdict)\b)",
        )
        .ok(),
        mem_verdict_heading: Regex::new(r"(?im)^##\s*Memory\s+Verdict").ok(),
        no_issues: Regex::new(r"(?i)\bNO_ISSUES\b").ok(),
        blocking_heading: Regex::new(r"(?im)^##\s*Blocking").ok(),
        section_blocking: Regex::new(r"(?i)(?:^|\r?\n)##\s*Blocking\b[^\r\n]*\r?\n").ok(),
        section_should_fix: Regex::new(r"(?i)(?:^|\r?\n)##\s*Should-fix\b[^\r\n]*\r?\n").ok(),
        section_nit: Regex::new(r"(?i)(?:^|\r?\n)##\s*Nit\b[^\r\n]*\r?\n").ok(),
        bullet_prefix: Regex::new(r"^[-*•]\s+").ok(),
    })
}

/// Build the Layer 2 diff review prompt (standard or adversarial) with optional memory checks.
pub fn build_review_prompt(opts: &BuildReviewPromptOptions<'_>) -> String {
    let sys = opts.custom_system_rules.unwrap_or(match opts.review_mode {
        ReviewMode::Adversarial => ADVERSARIAL_SYSTEM_RULES,
        ReviewMode::Standard => BUGBOT_SYSTEM_RULES,
    });
    let mut parts = vec![sys.to_string()];
    let trimmed_intent = opts.intent.trim();
    if !trimmed_intent.is_empty() {
        parts.push(format!("\nTask / Spec Intent:\n{trimmed_intent}"));
    }
    parts.push(format!("\nGit Diff:\n```diff\n{}\n```", opts.diff));
    if !opts.memory_candidates.is_empty() {
        let numbered = opts
            .memory_candidates
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{}. {c}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!(
            "\nAlso verify these proposed durable memory notes against the diff above. \
             At the very end, output a section `## Memory Verdict` with one line per item: \
             `1: APPROVE` or `1: REJECT (<short reason>)` (approve ONLY if factual, durable, non-trivial, and evidenced by the diff):\n{numbered}"
        ));
    }
    parts.join("\n")
}

fn extract_section_bullets(review_body: &str, heading_re: Option<&Regex>) -> Vec<String> {
    let (Some(h_re), Some(b_re)) = (heading_re, review_regexes().bullet_prefix.as_ref()) else {
        return Vec::new();
    };
    let Some(m) = h_re.find(review_body) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in review_body[m.end()..].lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") || trimmed == "##" {
            break;
        }
        if b_re.is_match(trimmed) {
            let item = b_re.replace(trimmed, "").trim().to_string();
            if !item.is_empty() {
                out.push(item);
            }
        }
    }
    out
}

/// Parse a raw reviewer response into structured findings and piggyback memory verdicts.
pub fn parse_review_response(raw_text: &str, memory_candidates: &[String]) -> ParsedReview {
    let re = review_regexes();
    let normalized = match re.inline_heading.as_ref() {
        Some(ih) => ih.replace_all(raw_text, "$1\n$2").into_owned(),
        None => raw_text.to_string(),
    };
    let text = normalized.trim();

    let mut memory_approved = Vec::new();
    let mut memory_rejected = Vec::new();
    let mut review_body = text.to_string();

    if let Some(m) = re.mem_verdict_heading.as_ref().and_then(|r| r.find(text)) {
        review_body = text[..m.start()].trim().to_string();
        let verdict_block = &text[m.start()..];
        for (i, candidate) in memory_candidates.iter().enumerate() {
            let idx = i + 1;
            let pat = format!(r"(?im)^\s*(?:[-*]\s*)?{idx}\s*[:.)-]\s*(APPROVE|REJECT)");
            let pat_alt = format!(r"(?im)^\s*(?:[-*]\s*)?{idx}\s+(APPROVE|REJECT)");
            let approved = Regex::new(&pat)
                .ok()
                .and_then(|rx| rx.captures(verdict_block))
                .or_else(|| {
                    Regex::new(&pat_alt)
                        .ok()
                        .and_then(|rx| rx.captures(verdict_block))
                })
                .and_then(|cap| cap.get(1))
                .is_some_and(|v| v.as_str().eq_ignore_ascii_case("APPROVE"));
            if approved {
                memory_approved.push(candidate.clone());
            } else {
                memory_rejected.push(candidate.clone());
            }
        }
    }

    let is_no_issues_banner = re
        .no_issues
        .as_ref()
        .is_some_and(|r| r.is_match(&review_body))
        && !re
            .blocking_heading
            .as_ref()
            .is_some_and(|r| r.is_match(&review_body));

    let blocking = if is_no_issues_banner {
        Vec::new()
    } else {
        extract_section_bullets(&review_body, re.section_blocking.as_ref())
    };
    let should_fix = if is_no_issues_banner {
        Vec::new()
    } else {
        extract_section_bullets(&review_body, re.section_should_fix.as_ref())
    };
    let nits = if is_no_issues_banner {
        Vec::new()
    } else {
        extract_section_bullets(&review_body, re.section_nit.as_ref())
    };

    ParsedReview {
        no_issues: blocking.is_empty() && should_fix.is_empty() && nits.is_empty(),
        blocking,
        should_fix,
        nits,
        review_body,
        memory_approved,
        memory_rejected,
    }
}

pub(crate) fn dedupe_findings(items: Vec<TaggedFinding>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let mut norm = String::new();
        let mut prev_space = true;
        for ch in item.text.chars() {
            if ch.is_ascii_alphanumeric() {
                norm.push(ch.to_ascii_lowercase());
                prev_space = false;
            } else if !prev_space {
                norm.push(' ');
                prev_space = true;
            }
        }
        let key: String = norm.trim().chars().take(80).collect();
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        out.push(format!("[{}/{}] {}", item.family, item.route_id, item.text));
    }
    out
}
