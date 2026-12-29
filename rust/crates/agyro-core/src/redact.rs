use std::sync::OnceLock;

use regex::Regex;

struct RedactRules {
    private_key: Option<Regex>,
    auth_header: Option<Regex>,
    sk_or_v1: Option<Regex>,
    prefixed_key: Option<Regex>,
    github_token: Option<Regex>,
    google_key: Option<Regex>,
    slack_token: Option<Regex>,
    jwt: Option<Regex>,
    kv_assignment: Option<Regex>,
    env_var_name: Option<Regex>,
}

fn rules() -> &'static RedactRules {
    static RULES: OnceLock<RedactRules> = OnceLock::new();
    RULES.get_or_init(|| RedactRules {
        private_key: Regex::new(concat!(
            "-----BEGIN",
            " [A-Z ]*PRIVATE KEY-----",
            r"[\s\S]*?-----END",
            " [A-Z ]*PRIVATE KEY-----",
        ))
        .ok(),
        auth_header: Regex::new(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{8,}").ok(),
        sk_or_v1: Regex::new(r"\bsk-or-v1-[A-Za-z0-9]{8,}").ok(),
        prefixed_key: Regex::new(r"\b(?:sk|rk|pk)-[A-Za-z0-9_-]{8,}").ok(),
        github_token: Regex::new(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{16,}").ok(),
        google_key: Regex::new(r"\bAIza[0-9A-Za-z_-]{20,}").ok(),
        slack_token: Regex::new(r"\bxox[baprs]-[A-Za-z0-9-]{10,}").ok(),
        jwt: Regex::new(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}").ok(),
        kv_assignment: Regex::new(
            r#"(?i)((?:api[_-]?key|apikey|access[_-]?token|auth[_-]?token|client[_-]?secret|secret|password|passwd)\s*["']?\s*[:=]\s*["']?)([^\s"',;}]{6,})"#,
        )
        .ok(),
        env_var_name: Regex::new(r"^[A-Z][A-Z0-9_]{2,}$").ok(),
    })
}

/// Collect values of the named environment variables when long enough that
/// replacing them cannot mangle ordinary prose (length >= 8 chars).
pub fn collect_secret_values(names: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for name in names {
        if name.is_empty() {
            continue;
        }
        if let Ok(val) = std::env::var(name) {
            if val.chars().count() >= 8 {
                out.push(val);
            }
        }
    }
    out
}

/// Redact literal secret values (length >= 8) and known secret patterns from `text`.
///
/// Mirrors `router/redact.mjs` 1:1, including preserving uppercase env var names
/// matching `^[A-Z][A-Z0-9_]{2,}$` in `api_key=...` style assignments.
pub fn redact_secrets(text: &str, secret_values: &[String]) -> String {
    if text.is_empty() {
        return String::new();
    }

    let mut out = text.to_string();
    for value in secret_values {
        if value.chars().count() < 8 {
            continue;
        }
        if out.contains(value.as_str()) {
            out = out.replace(value.as_str(), "[REDACTED]");
        }
    }

    let r = rules();
    if let Some(re) = &r.private_key {
        out = re.replace_all(&out, "[REDACTED_PRIVATE_KEY]").into_owned();
    }
    if let Some(re) = &r.auth_header {
        out = re.replace_all(&out, "$1 [REDACTED]").into_owned();
    }
    if let Some(re) = &r.sk_or_v1 {
        out = re.replace_all(&out, "[REDACTED_KEY]").into_owned();
    }
    if let Some(re) = &r.prefixed_key {
        out = re.replace_all(&out, "[REDACTED_KEY]").into_owned();
    }
    if let Some(re) = &r.github_token {
        out = re.replace_all(&out, "[REDACTED_KEY]").into_owned();
    }
    if let Some(re) = &r.google_key {
        out = re.replace_all(&out, "[REDACTED_KEY]").into_owned();
    }
    if let Some(re) = &r.slack_token {
        out = re.replace_all(&out, "[REDACTED_KEY]").into_owned();
    }
    if let Some(re) = &r.jwt {
        out = re.replace_all(&out, "[REDACTED_JWT]").into_owned();
    }
    if let Some(re) = &r.kv_assignment {
        let env_re = r.env_var_name.as_ref();
        out = re
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let full = caps.get(0).map_or("", |m| m.as_str());
                let label = caps.get(1).map_or("", |m| m.as_str());
                let value = caps.get(2).map_or("", |m| m.as_str());
                if env_re.is_some_and(|e| e.is_match(value)) {
                    full.to_string()
                } else {
                    format!("{label}[REDACTED]")
                }
            })
            .into_owned();
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_returns_empty() {
        assert_eq!(redact_secrets("", &["supersecret123".into()]), "");
    }

    #[test]
    fn redacts_literal_secret_values_min_len_8() {
        let secrets = vec!["my-secret-value".to_string(), "short".to_string()];
        let input = "token=my-secret-value again=my-secret-value keep=short";
        assert_eq!(
            redact_secrets(input, &secrets),
            "token=[REDACTED] again=[REDACTED] keep=short"
        );
    }

    #[test]
    fn redacts_private_key_block() {
        let input = "prefix\n-----BEGIN RSA PRIVATE KEY-----\nabcdef\n123456\n-----END RSA PRIVATE KEY-----\nsuffix";
        assert_eq!(
            redact_secrets(input, &[]),
            "prefix\n[REDACTED_PRIVATE_KEY]\nsuffix"
        );
    }

    #[test]
    fn redacts_bearer_and_basic_headers() {
        assert_eq!(
            redact_secrets("Authorization: Bearer eyAbCdEfGh12345", &[]),
            "Authorization: Bearer [REDACTED]"
        );
        assert_eq!(
            redact_secrets("authorization: basic dXNlcjpwYXNzMTIz", &[]),
            "authorization: basic [REDACTED]"
        );
    }

    #[test]
    fn redacts_api_key_prefixes() {
        let input = concat!(
            "or=",
            "sk-or-v1-",
            "1234567890 ",
            "openai=",
            "sk-proj_",
            "1234567890 ",
            "stripe=",
            "rk-live-",
            "12345678 ",
            "pk=",
            "pk-test_",
            "12345678 ",
            "gh=",
            "ghp_",
            "1234567890abcdef12 ",
            "google=",
            "AIzaSy",
            "A12345678901234567890 ",
            "slack=",
            "xoxb-",
            "1234567890-abc"
        );
        let out = redact_secrets(input, &[]);
        assert_eq!(
            out,
            "or=[REDACTED_KEY] openai=[REDACTED_KEY] stripe=[REDACTED_KEY] pk=[REDACTED_KEY] gh=[REDACTED_KEY] google=[REDACTED_KEY] slack=[REDACTED_KEY]"
        );
    }

    #[test]
    fn redacts_jwt() {
        let jwt = concat!(
            "eyJhbGciOiJIUzI1NiJ9.",
            "eyJzdWIiOiIxMjM0NTY3ODkwIn0.",
            "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
        );
        assert_eq!(
            redact_secrets(&format!("jwt={jwt}"), &[]),
            "jwt=[REDACTED_JWT]"
        );
    }

    #[test]
    fn redacts_kv_assignments_but_keeps_env_var_names() {
        assert_eq!(
            redact_secrets("api_key=MY_API_KEY_ENV", &[]),
            "api_key=MY_API_KEY_ENV"
        );
        assert_eq!(
            redact_secrets("api_key=super_secret_lower", &[]),
            "api_key=[REDACTED]"
        );
        assert_eq!(
            redact_secrets("password=\"p@ssword123\"", &[]),
            "password=\"[REDACTED]\""
        );
        assert_eq!(
            redact_secrets("client_secret: abcdefgh123", &[]),
            "client_secret: [REDACTED]"
        );
        assert_eq!(
            redact_secrets("access-token=tok123456", &[]),
            "access-token=[REDACTED]"
        );
        assert_eq!(redact_secrets("passwd=secretpw", &[]), "passwd=[REDACTED]");
    }

    #[test]
    fn collect_secret_values_filters_short_and_missing() {
        let long_name = "AGYRO_TEST_REDACT_LONG_VAR_1";
        let short_name = "AGYRO_TEST_REDACT_SHORT_VAR_1";
        let missing_name = "AGYRO_TEST_REDACT_MISSING_VAR_1";
        std::env::set_var(long_name, "secret_val_987654");
        std::env::set_var(short_name, "tiny");
        std::env::remove_var(missing_name);

        let collected = collect_secret_values(&[
            "".to_string(),
            long_name.to_string(),
            short_name.to_string(),
            missing_name.to_string(),
        ]);

        std::env::remove_var(long_name);
        std::env::remove_var(short_name);

        assert_eq!(collected, vec!["secret_val_987654".to_string()]);
    }
}
