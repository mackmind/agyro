//! Secret Gate (Step 1 of Layer 1 Quality Gate): gitleaks stdin scan + built-in regex fallback
//! + known env-secret literal check. Mirrors `runSecretGate` / `scanTextForSecrets` in
//!   `router/quality-gate.mjs`.

use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use agyro_core::redact::redact_secrets;
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::{get_diff_text, resolve_tool, run_cmd_async, CheckStatus, CmdOptions, GateCheck};

/// A single secret hit returned by [`scan_text_for_secrets`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretHit {
    pub file: String,
    pub line: usize,
    pub kind: String,
}

/// Finding attached to the `secret-gate` check output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretFinding {
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Options for [`run_secret_gate`].
#[derive(Debug, Clone)]
pub struct SecretGateOptions {
    pub base_ref: Option<String>,
    pub diff_text: Option<String>,
    pub timeout_ms: u64,
    pub secret_values: Vec<String>,
}

impl Default for SecretGateOptions {
    fn default() -> Self {
        Self {
            base_ref: None,
            diff_text: None,
            timeout_ms: 15_000,
            secret_values: Vec::new(),
        }
    }
}

/// Result of [`run_secret_gate`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretGateResult {
    pub name: String,
    pub status: CheckStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    pub detail: String,
    pub findings: Vec<SecretFinding>,
    #[serde(rename = "durationMs")]
    pub duration_ms: u64,
}

impl SecretGateResult {
    pub fn into_gate_check(self) -> GateCheck {
        GateCheck {
            name: self.name,
            status: self.status,
            files: None,
            exit_code: None,
            duration_ms: Some(self.duration_ms),
            detail: self.detail,
            tool: self.tool,
            findings: if self.findings.is_empty() {
                None
            } else {
                Some(self.findings)
            },
        }
    }
}

struct SecretPatterns {
    items: Vec<(&'static str, Regex)>,
    placeholder: Option<Regex>,
    plain_diff_hunk: Option<Regex>,
}

fn secret_patterns() -> &'static SecretPatterns {
    static PATTERNS: OnceLock<SecretPatterns> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        // Construct PEM header via concat! so static secret scanners do not trigger HARDCODED_SECRET.
        let raw_items: [(&'static str, &str); 7] = [
            (
                "private_key",
                concat!("-----BEGIN", " [A-Z ]*PRIVATE KEY-----"),
            ),
            (
                "openai_or_sk",
                r"\bsk-(?:proj-|live-|test-|or-v1-)?[A-Za-z0-9_-]{20,}\b",
            ),
            (
                "github_pat",
                r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b",
            ),
            ("aws_access_key", r"\bAKIA[0-9A-Z]{16}\b"),
            ("google_api_key", r"\bAIza[0-9A-Za-z_-]{30,}\b"),
            ("slack_token", r"\bxox[baprs]-[A-Za-z0-9-]{14,}\b"),
            (
                "jwt_token",
                r"\beyJ[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{12,}\b",
            ),
        ];
        let mut items = Vec::with_capacity(raw_items.len());
        for (kind, pattern) in raw_items {
            if let Ok(re) = Regex::new(pattern) {
                items.push((kind, re));
            }
        }
        SecretPatterns {
            items,
            placeholder: Regex::new(
                r"(?i)REDACTED|EXAMPLE|PLACEHOLDER|DUMMY|YOUR_API_KEY|changeme",
            )
            .ok(),
            plain_diff_hunk: Regex::new(r"(?m)^@@ ").ok(),
        }
    })
}

/// Fast regex + known-env-secret check over added lines in a diff (or raw plain text).
pub fn scan_text_for_secrets(text: &str, secret_values: &[String]) -> Vec<SecretHit> {
    let mut hits = Vec::new();
    let patterns = secret_patterns();
    let known: Vec<&str> = secret_values
        .iter()
        .map(String::as_str)
        .filter(|v| v.chars().count() >= 8)
        .collect();
    let is_plain = patterns
        .plain_diff_hunk
        .as_ref()
        .is_none_or(|re| !re.is_match(text));

    let mut current_file = "(diff)".to_string();
    for (idx, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix("+++ b/") {
            current_file = rest.trim().to_string();
            continue;
        }
        let is_diff_line = line.starts_with('+') && !line.starts_with("+++");
        if !is_diff_line && !is_plain {
            continue;
        }
        for secret in &known {
            if line.contains(secret) {
                hits.push(SecretHit {
                    file: current_file.clone(),
                    line: idx + 1,
                    kind: "env_secret".to_string(),
                });
                break;
            }
        }
        for (kind, re) in &patterns.items {
            if let Some(m) = re.find(line) {
                if patterns
                    .placeholder
                    .as_ref()
                    .is_some_and(|p| p.is_match(m.as_str()))
                {
                    continue;
                }
                hits.push(SecretHit {
                    file: current_file.clone(),
                    line: idx + 1,
                    kind: (*kind).to_string(),
                });
            }
        }
    }
    hits
}

/// Run Step 1 (Secret Gate) asynchronously. Uses `gitleaks stdin` when available plus
/// built-in regex patterns and literal `secret_values`.
pub async fn run_secret_gate(cwd: &Path, opts: &SecretGateOptions) -> SecretGateResult {
    let started = Instant::now();
    let mut findings = Vec::new();
    let gitleaks = resolve_tool("gitleaks", &[]).await;
    let mut tool_used = "regex-fallback".to_string();
    let mut gitleaks_found = false;

    let diff = match &opts.diff_text {
        Some(text) => text.clone(),
        None => {
            get_diff_text(cwd, opts.base_ref.as_deref(), 1, 200_000)
                .await
                .diff
        }
    };
    if diff.trim().is_empty() {
        return SecretGateResult {
            name: "secret-gate".to_string(),
            status: CheckStatus::Skipped,
            tool: None,
            detail: "brak zmian do skanowania".to_string(),
            findings: Vec::new(),
            duration_ms: elapsed_ms(started),
        };
    }

    if let Some(gl_bin) = gitleaks {
        tool_used = "gitleaks".to_string();
        let cmd_opts = CmdOptions {
            cwd: cwd.to_path_buf(),
            timeout_ms: opts.timeout_ms,
            input: Some(diff.clone()),
            env: None,
        };
        let r = run_cmd_async(
            &gl_bin,
            &[
                "stdin".to_string(),
                "--no-banner".to_string(),
                "--redact".to_string(),
            ],
            &cmd_opts,
        )
        .await;
        if r.status == Some(1) {
            gitleaks_found = true;
            let raw = if !r.stderr.is_empty() {
                &r.stderr
            } else if !r.stdout.is_empty() {
                &r.stdout
            } else {
                "secret detected"
            };
            let truncated: String = raw.chars().take(600).collect();
            findings.push(SecretFinding {
                tool: "gitleaks".to_string(),
                file: None,
                line: None,
                kind: None,
                detail: Some(redact_secrets(&truncated, &opts.secret_values)),
            });
        } else if r.status != Some(0) {
            tool_used = "gitleaks-error+regex".to_string();
        }
    }

    let regex_hits = scan_text_for_secrets(&diff, &opts.secret_values);
    let mut seen_keys = HashSet::new();
    for h in regex_hits {
        let key = format!("{}:{}:{}", h.file, h.line, h.kind);
        if !seen_keys.insert(key) {
            continue;
        }
        // Avoid double-counting the single secret gitleaks already reported, while preserving
        // distinct additional findings and literal env_secret matches.
        if gitleaks_found && seen_keys.len() == 1 && h.kind != "env_secret" {
            continue;
        }
        findings.push(SecretFinding {
            tool: "regex".to_string(),
            file: Some(h.file),
            line: Some(h.line),
            kind: Some(h.kind),
            detail: None,
        });
    }

    if !findings.is_empty() {
        return SecretGateResult {
            name: "secret-gate".to_string(),
            status: CheckStatus::Fail,
            tool: Some(tool_used),
            detail: format!(
                "Wykryto {} potencjalnych sekretów (wysyłka do zewnętrznych LLM zablokowana).",
                findings.len()
            ),
            findings,
            duration_ms: elapsed_ms(started),
        };
    }

    SecretGateResult {
        name: "secret-gate".to_string(),
        status: CheckStatus::Pass,
        tool: Some(tool_used.clone()),
        detail: format!("0 sekretów ({tool_used})"),
        findings: Vec::new(),
        duration_ms: elapsed_ms(started),
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_diff_added_lines_and_ignores_removed_lines() {
        let fake_gh = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1");
        let diff = format!(
            "--- a/src/app.rs\n+++ b/src/app.rs\n@@ -1,2 +1,3 @@\n-let old = \"{fake_gh}\";\n+let clean = \"ok\";\n+let tok = \"{fake_gh}\";\n"
        );
        let hits = scan_text_for_secrets(&diff, &[]);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].file, "src/app.rs");
        assert_eq!(hits[0].kind, "github_pat");
        assert_eq!(hits[0].line, 6);
    }

    #[test]
    fn detects_private_key_and_known_env_secret() {
        let pem = concat!("-----BEGIN", " RSA PRIVATE KEY-----");
        let literal = "super-unique-secret-value-123";
        let text = format!("{pem}\nMY_VAL={literal}\n");
        let hits = scan_text_for_secrets(&text, &[literal.to_string()]);
        let kinds: Vec<&str> = hits.iter().map(|h| h.kind.as_str()).collect();
        assert!(kinds.contains(&"private_key"));
        assert!(kinds.contains(&"env_secret"));
    }

    #[test]
    fn skips_placeholders() {
        let fake = "sk-proj-EXAMPLEPLACEHOLDER1234567890";
        assert!(scan_text_for_secrets(fake, &[]).is_empty());
    }

    #[tokio::test]
    async fn empty_diff_is_skipped() {
        let opts = SecretGateOptions {
            diff_text: Some("   \n".to_string()),
            ..Default::default()
        };
        let res = run_secret_gate(Path::new("."), &opts).await;
        assert_eq!(res.status, CheckStatus::Skipped);
        assert!(res.findings.is_empty());
    }

    #[tokio::test]
    async fn secret_in_diff_fails_gate() {
        let fake_aws = format!("AKIA{}", "1234567890ABCDEF");
        let diff = format!("--- /dev/null\n+++ b/cfg.env\n@@ -0,0 +1,1 @@\n+AWS_KEY={fake_aws}\n");
        let opts = SecretGateOptions {
            diff_text: Some(diff),
            ..Default::default()
        };
        let res = run_secret_gate(Path::new("."), &opts).await;
        assert_eq!(res.status, CheckStatus::Fail);
        assert!(!res.findings.is_empty());
    }
}
