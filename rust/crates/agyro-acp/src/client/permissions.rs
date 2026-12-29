//! ACP permission policy evaluation, safety-rule integration, and reply mapping.

use std::path::{Path, PathBuf};

use agyro_core::config::{is_inside, is_protected_path};
use agyro_core::safety::{decide_acp_permission, SafetyDecision};
use serde_json::{json, Value};

/// Marker required in Return-and-Resume decision prompts.
pub const DECISION_MARKER: &str = "[WYMAGANA DECYZJA SUBAGENTA]";
/// Supported ACP permission policies.
pub const PERMISSION_POLICIES: &[&str] = &["turbo", "edits_only", "ask"];

const SAFE_KINDS: &[&str] = &[
    "read", "edit", "write", "create", "patch", "delete", "search", "think", "fetch", "execute",
    "shell", "bash", "command", "terminal", "other",
];
const EDITS_ONLY_KINDS: &[&str] = &[
    "read", "edit", "write", "create", "patch", "search", "think", "fetch",
];
const READ_ONLY_KINDS: &[&str] = &["read", "search", "think"];
const EXEC_KINDS: &[&str] = &["execute", "shell", "bash", "command", "terminal", "other"];
const SECRET_READ_ALLOW: &[&str] = &[".env.example", ".env.sample", ".env.template", ".env.dist"];
const TOS_READ_MARKERS: &[&str] = &[
    "mcp_oauth_tokens.json",
    "antigravity_csrf_token",
    "appdata/local/programs/antigravity",
    "app.asar",
];

/// Normalize a permission policy string, defaulting unknown values to `"turbo"`.
pub fn normalize_permission_policy(policy: Option<&str>) -> &'static str {
    match policy.unwrap_or("turbo").trim() {
        "edits_only" => "edits_only",
        "ask" => "ask",
        _ => "turbo",
    }
}

/// Detect ToS-sensitive or credential files that must never be auto-read outside `cwd`.
pub fn is_sensitive_read_path(abs_path: &Path) -> bool {
    let norm = abs_path.to_string_lossy().replace('\\', "/").to_lowercase();
    if TOS_READ_MARKERS.iter().any(|m| norm.contains(m)) {
        return true;
    }
    if norm.contains("/.ssh/") || norm.contains("/.aws/") || norm.ends_with("/.git-credentials") {
        return true;
    }
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    if base == ".env" || (base.starts_with(".env.") && !SECRET_READ_ALLOW.contains(&base)) {
        return true;
    }
    base.ends_with(".pem")
        || base.ends_with(".key")
        || base.ends_with("id_rsa")
        || base.ends_with("id_ed25519")
}

fn resolve_abs(cwd: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

/// Check if `abs_path` points to the session's progress file (or its directory for read-only ops).
pub fn is_session_progress_path(
    abs_path: &Path,
    progress_path: Option<&Path>,
    is_read_only_kind: bool,
) -> bool {
    let Some(pp) = progress_path else {
        return false;
    };
    let target = abs_path.to_string_lossy().replace('\\', "/").to_lowercase();
    let exact = pp.to_string_lossy().replace('\\', "/").to_lowercase();
    if target == exact {
        return true;
    }
    if is_read_only_kind {
        if let Some(dir) = pp.parent() {
            let dir_norm = dir.to_string_lossy().replace('\\', "/").to_lowercase();
            if target == dir_norm || is_inside(abs_path, dir) {
                return true;
            }
        }
    }
    false
}

/// Normalize synonym tool kinds (`create`/`patch` -> `edit`, `shell`/`bash`/etc. -> `execute`)
/// before passing params into `decide_acp_permission`.
pub fn normalize_safety_params(params: &Value) -> Value {
    let Some(tc) = params.get("toolCall").and_then(Value::as_object) else {
        return params.clone();
    };
    let k = tc
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let mapped = match k.as_str() {
        "create" | "patch" => Some("edit"),
        "shell" | "bash" | "command" | "terminal" => Some("execute"),
        _ => None,
    };
    let Some(new_kind) = mapped else {
        return params.clone();
    };
    let mut cloned = params.clone();
    if let Some(tc_mut) = cloned.get_mut("toolCall").and_then(Value::as_object_mut) {
        tc_mut.insert("kind".to_string(), Value::String(new_kind.to_string()));
    }
    cloned
}

/// Extract all file paths referenced by `toolCall.locations` or `toolCall.rawInput`.
pub fn tool_paths(params: &Value) -> Vec<String> {
    let Some(tc) = params.get("toolCall").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(locations) = tc.get("locations").and_then(Value::as_array) {
        for loc in locations {
            if let Some(p) = loc.get("path").and_then(Value::as_str) {
                if !p.is_empty() && !out.iter().any(|x| x == p) {
                    out.push(p.to_string());
                }
            }
        }
    }
    if let Some(ri) = tc.get("rawInput").and_then(Value::as_object) {
        for key in ["file_path", "path", "filePath"] {
            if let Some(cand) = ri.get(key).and_then(Value::as_str) {
                if !cand.is_empty() && !out.iter().any(|x| x == cand) {
                    out.push(cand.to_string());
                }
            }
        }
    }
    out
}

/// Detect whether an exec-kind tool call references any protected write path.
pub fn command_references_blocked_path(params: &Value, blocked_write_paths: &[String]) -> bool {
    if blocked_write_paths.is_empty() {
        return false;
    }
    let tc = params.get("toolCall");
    let title = tc
        .and_then(|t| t.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let raw_input = tc
        .and_then(|t| t.get("rawInput"))
        .map(Value::to_string)
        .unwrap_or_default();
    let cmd_norm = format!("{title} {raw_input}")
        .to_lowercase()
        .replace("\\\\", "/")
        .replace('\\', "/");

    let home_norm = if cfg!(windows) {
        std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default()
    } else {
        std::env::var("HOME").unwrap_or_default()
    }
    .to_lowercase()
    .replace('\\', "/")
    .trim_end_matches('/')
    .to_string();

    for bp in blocked_write_paths {
        let norm = bp
            .to_lowercase()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        if norm.is_empty() {
            continue;
        }
        if cmd_norm.contains(&norm) {
            return true;
        }
        if !home_norm.is_empty() {
            let prefix = format!("{home_norm}/");
            if let Some(rel) = norm.strip_prefix(&prefix) {
                if !rel.is_empty()
                    && (cmd_norm.contains(&format!("~/{rel}"))
                        || cmd_norm.contains(&format!("$home/{rel}"))
                        || cmd_norm.contains(&format!("%userprofile%/{rel}")))
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Format an ACP `session/request_permission` prompt for Return-and-Resume.
pub fn format_permission(params: &Value) -> String {
    let tc = params.get("toolCall");
    let action = tc
        .and_then(|t| t.get("title"))
        .or_else(|| tc.and_then(|t| t.get("kind")))
        .and_then(Value::as_str)
        .unwrap_or("tool");
    let first_path = tool_paths(params).into_iter().next();
    let path_suffix = first_path
        .map(|p| format!(" [ścieżka: {p}]"))
        .unwrap_or_default();
    let opts = params
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|o| {
                    let id = o.get("optionId").and_then(Value::as_str).unwrap_or("");
                    let name = o.get("name").and_then(Value::as_str).unwrap_or("");
                    let kind = o.get("kind").and_then(Value::as_str).unwrap_or("");
                    format!("  - {id} ({name}, {kind})")
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    format!(
        "Agent prosi o zgodę na akcję: {action}{path_suffix}.\nOpcje:\n{opts}\nOdpowiedz: \"allow\" / \"reject\" lub podaj optionId."
    )
}

/// Format a generic agent question request for Return-and-Resume.
pub fn format_question(method: &str, params: &Value) -> String {
    let q = params
        .get("question")
        .or_else(|| params.get("message"))
        .or_else(|| params.get("prompt"))
        .or_else(|| params.get("questions"))
        .unwrap_or(params);
    let mut txt = match q.as_str() {
        Some(s) => s.to_string(),
        None => q.to_string(),
    };
    if txt.chars().count() > 3000 {
        let truncated: String = txt.chars().take(3000).collect();
        txt = format!("{truncated}…");
    }
    format!("({method}) {txt}")
}

/// Context required to evaluate an ACP `session/request_permission` request.
pub struct PermissionContext<'a> {
    pub cwd: &'a Path,
    pub allow_edits: bool,
    pub allow_protected: bool,
    pub permission_policy: &'a str,
    pub blocked_write_paths: &'a [String],
    pub progress_path: Option<&'a Path>,
}

/// Outcome of evaluating an ACP `session/request_permission` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionVerdict {
    Allow { option_id: String },
    Deny { outcome: Value },
    Pause { reason: String, question: String },
}

fn find_option_id(
    opts: &[Value],
    exact_kind: &str,
    prefix_fallback: Option<&str>,
) -> Option<String> {
    if let Some(hit) = opts.iter().find_map(|o| {
        (o.get("kind").and_then(Value::as_str) == Some(exact_kind))
            .then(|| o.get("optionId").and_then(Value::as_str))
            .flatten()
    }) {
        return Some(hit.to_string());
    }
    if let Some(prefix) = prefix_fallback {
        return opts.iter().find_map(|o| {
            let kind = o.get("kind").and_then(Value::as_str)?;
            kind.starts_with(prefix)
                .then(|| o.get("optionId").and_then(Value::as_str))
                .flatten()
                .map(ToString::to_string)
        });
    }
    None
}

/// Evaluate an ACP `session/request_permission` request:
/// 1. `decide_acp_permission` runs FIRST (`Deny` rejects immediately; `ForceAsk` pauses).
/// 2. Permission policy (`turbo` / `edits_only` / `ask`), `allow_edits`, protected paths,
///    sensitive read paths, `cwd` containment, progress-file allowance, and blocked exec paths.
pub fn evaluate_permission_request(
    params: &Value,
    ctx: &PermissionContext<'_>,
) -> PermissionVerdict {
    let opts: &[Value] = params
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let policy = normalize_permission_policy(Some(ctx.permission_policy));

    match decide_acp_permission(&normalize_safety_params(params)) {
        SafetyDecision::Deny { .. } => {
            let outcome = match find_option_id(opts, "reject_once", Some("reject")) {
                Some(option_id) => {
                    json!({ "outcome": { "outcome": "selected", "optionId": option_id } })
                }
                None => json!({ "outcome": { "outcome": "cancelled" } }),
            };
            return PermissionVerdict::Deny { outcome };
        }
        SafetyDecision::ForceAsk { reason } => {
            let q = format!("{}\n[safety-rules] {reason}", format_permission(params));
            return PermissionVerdict::Pause {
                reason: format!("safety-rules: {reason}"),
                question: q,
            };
        }
        SafetyDecision::Allow => {}
    }

    let allow_id = if ctx.allow_edits && policy == "turbo" {
        find_option_id(opts, "allow_always", None)
            .or_else(|| find_option_id(opts, "allow_once", None))
    } else {
        find_option_id(opts, "allow_once", None)
    };

    let raw_kind = params
        .get("toolCall")
        .and_then(|t| t.get("kind"))
        .and_then(Value::as_str);
    let norm_kind = raw_kind.map(|k| k.trim().to_lowercase());
    let kind = match norm_kind.as_deref() {
        None | Some("") if ctx.allow_edits && policy == "turbo" => "other",
        Some(k) => k,
        None => "",
    };

    let allowed_kinds: &[&str] = if !ctx.allow_edits {
        READ_ONLY_KINDS
    } else if policy == "turbo" {
        SAFE_KINDS
    } else if policy == "edits_only" {
        EDITS_ONLY_KINDS
    } else {
        READ_ONLY_KINDS
    };

    let mut is_safe = allow_id.is_some() && allowed_kinds.contains(&kind);
    let mut pause_reason: Option<String> = if allow_id.is_none() {
        Some("no_allow_option".to_string())
    } else if !allowed_kinds.contains(&kind) {
        Some(format!(
            "disallowed_kind:{} (policy={policy}, allowEdits={})",
            raw_kind.unwrap_or("empty"),
            ctx.allow_edits
        ))
    } else {
        None
    };

    let is_read_only = READ_ONLY_KINDS.contains(&kind);
    if is_safe {
        for p in tool_paths(params) {
            let abs = resolve_abs(ctx.cwd, &p);
            if !ctx.allow_protected
                && is_protected_path(&abs, ctx.blocked_write_paths)
                && !(is_read_only && policy == "turbo" && !is_sensitive_read_path(&abs))
            {
                is_safe = false;
                pause_reason = Some(format!("protected_path:{p}"));
                break;
            }
            if is_session_progress_path(&abs, ctx.progress_path, is_read_only) {
                continue;
            }
            if !is_inside(&abs, ctx.cwd) {
                if is_read_only && policy == "turbo" {
                    if is_sensitive_read_path(&abs) {
                        is_safe = false;
                        pause_reason = Some(format!("sensitive_read:{p}"));
                        break;
                    }
                    continue;
                }
                is_safe = false;
                pause_reason = Some(format!("outside_cwd:{p}"));
                break;
            }
        }
    }

    if is_safe
        && !ctx.allow_protected
        && EXEC_KINDS.contains(&kind)
        && command_references_blocked_path(params, ctx.blocked_write_paths)
    {
        is_safe = false;
        pause_reason = Some("blocked_cmd_path".to_string());
    }

    if is_safe {
        if let Some(option_id) = allow_id {
            return PermissionVerdict::Allow { option_id };
        }
    }

    let reason = pause_reason.unwrap_or_else(|| "permission_denied".to_string());
    let question = format!("{}\n[powód: {reason}]", format_permission(params));
    PermissionVerdict::Pause { reason, question }
}

/// Map a parent agent's Return-and-Resume reply back into an ACP JSON-RPC result payload.
pub fn map_reply(req_method: &str, req_params: &Value, reply: &str) -> Value {
    let r = reply.trim();
    if req_method == "session/request_permission" {
        let opts: &[Value] = req_params
            .get("options")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let lc = r.to_lowercase();
        let mut opt_id = opts.iter().find_map(|o| {
            let oid = o.get("optionId").and_then(Value::as_str)?;
            let name = o.get("name").and_then(Value::as_str).unwrap_or("");
            (oid == r || name.to_lowercase() == lc).then_some(oid.to_string())
        });
        if opt_id.is_none()
            && ["allow", "yes", "tak", "approve", "ok", "zgoda"]
                .iter()
                .any(|p| lc.starts_with(p))
        {
            opt_id = find_option_id(opts, "allow_once", Some("allow"));
        }
        if opt_id.is_none()
            && ["reject", "deny", "no", "nie", "odrzu"]
                .iter()
                .any(|p| lc.starts_with(p))
        {
            opt_id = find_option_id(opts, "reject_once", Some("reject"));
        }
        return match opt_id {
            Some(option_id) => {
                json!({ "outcome": { "outcome": "selected", "optionId": option_id } })
            }
            None => json!({ "outcome": { "outcome": "cancelled" } }),
        };
    }
    json!({ "answer": r, "response": r, "text": r })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_denies_tos_oauth_and_qoder_write() {
        let cwd = PathBuf::from(r"D:\workspace\proj");
        let ctx = PermissionContext {
            cwd: &cwd,
            allow_edits: true,
            allow_protected: false,
            permission_policy: "turbo",
            blocked_write_paths: &[],
            progress_path: None,
        };

        let tos_params = json!({
            "toolCall": {
                "kind": "edit",
                "title": "edit oauth",
                "locations": [{ "path": r"C:\Users\u\.gemini\mcp_oauth_tokens.json" }]
            },
            "options": [
                { "optionId": "allow-1", "name": "Allow", "kind": "allow_once" },
                { "optionId": "reject-1", "name": "Reject", "kind": "reject_once" }
            ]
        });
        let v1 = evaluate_permission_request(&tos_params, &ctx);
        assert!(matches!(v1, PermissionVerdict::Deny { .. }));

        let qoder_params = json!({
            "toolCall": {
                "kind": "write",
                "title": "write qoder",
                "rawInput": { "file_path": r"C:\Users\alice\.qoder\settings.json" }
            },
            "options": [
                { "optionId": "allow-1", "name": "Allow", "kind": "allow_once" },
                { "optionId": "reject-1", "name": "Reject", "kind": "reject_once" }
            ]
        });
        let v2 = evaluate_permission_request(&qoder_params, &ctx);
        assert!(matches!(v2, PermissionVerdict::Deny { .. }));
    }

    #[test]
    fn sensitive_read_outside_cwd_pauses_in_turbo() {
        let cwd = PathBuf::from(r"D:\workspace\proj");
        let ctx = PermissionContext {
            cwd: &cwd,
            allow_edits: true,
            allow_protected: false,
            permission_policy: "turbo",
            blocked_write_paths: &[],
            progress_path: None,
        };
        let params = json!({
            "toolCall": {
                "kind": "read",
                "locations": [{ "path": r"D:\other\.env" }]
            },
            "options": [{ "optionId": "a1", "name": "Allow", "kind": "allow_once" }]
        });
        match evaluate_permission_request(&params, &ctx) {
            PermissionVerdict::Pause { reason, .. } => {
                assert!(reason.starts_with("sensitive_read:"))
            }
            other => panic!("expected Pause, got {other:?}"),
        }
    }

    #[test]
    fn map_reply_maps_allow_and_reject_keywords() {
        let params = json!({
            "options": [
                { "optionId": "allow_id", "name": "Allow Once", "kind": "allow_once" },
                { "optionId": "reject_id", "name": "Reject Once", "kind": "reject_once" }
            ]
        });
        assert_eq!(
            map_reply("session/request_permission", &params, "tak"),
            json!({ "outcome": { "outcome": "selected", "optionId": "allow_id" } })
        );
        assert_eq!(
            map_reply("session/request_permission", &params, "reject"),
            json!({ "outcome": { "outcome": "selected", "optionId": "reject_id" } })
        );
    }
}
