use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Deterministic safety policy decision for tool calls and ACP permission requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum SafetyDecision {
    Allow,
    Deny { reason: String },
    ForceAsk { reason: String },
}

impl SafetyDecision {
    pub fn allow() -> Self {
        Self::Allow
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        Self::Deny {
            reason: reason.into(),
        }
    }

    pub fn force_ask(reason: impl Into<String>) -> Self {
        Self::ForceAsk {
            reason: reason.into(),
        }
    }

    pub fn is_deny(&self) -> bool {
        matches!(self, Self::Deny { .. })
    }

    pub fn is_force_ask(&self) -> bool {
        matches!(self, Self::ForceAsk { .. })
    }
}

/// Boundaries injected into delegated subagents so they know the rules before
/// acting, instead of stalling on a mid-task permission prompt.
pub const SAFETY_BOUNDARIES_PROMPT: &str = concat!(
    "SAFETY BOUNDARIES / GRANICE BEZPIECZEŃSTWA:\n",
    "Allowed freely / dozwolone bez pytania: all normal reads, edits, builds and tests inside cwd; cleaning node_modules, dist, build, tmp, .cache; normal project work.\n",
    "Never / nigdy: write or delete in protected read-only directories (SAFETY_READONLY_DIRS); touch Antigravity runtime or OAuth files (mcp_oauth_tokens.json, antigravity_csrf_token, app.asar).\n",
    "Pause, then report instead of guessing / wstrzymaj i zgłoś zamiast zgadywać: git push --force, git reset --hard, git branch -D, git clean -fd, DROP TABLE/DATABASE, recursive rm -rf outside build/tmp.\n",
    "Secrets / sekrety: never edit .env, .ssh, .pem, .key — write .env.example or report to parent so the session never stalls.",
);

const SAFE_TARGETS: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    ".cache",
    "tmp",
    "temp",
    "_archive",
];
const SECRET_ALLOW: &[&str] = &[".env.example", ".env.sample", ".env.template", ".env.dist"];
const TOS_MARKERS: &[&str] = &[
    "mcp_oauth_tokens.json",
    "antigravity_csrf_token",
    "appdata/local/programs/antigravity",
    "app.asar",
];
const FILE_TOOLS: &[&str] = &[
    "write_file",
    "edit_file",
    "delete_file",
    "replace_file_content",
    "multi_replace_file_content",
    "create_file",
    "write_to_file",
    "patch_file",
];
const CMD_TOOLS: &[&str] = &[
    "run_command",
    "run_shell_command",
    "execute_command",
    "shell_command",
    "bash",
    "powershell",
    "terminal",
];
const REMOVE_CMDLETS: &[&str] = &["remove-item", "rm", "del", "erase", "rmdir", "rd"];
const WRITE_VERBS_LIST: &[&str] = &[
    "set-content",
    "out-file",
    "add-content",
    "remove-item",
    "move-item",
    "copy-item",
    "new-item",
    "mkdir",
    "ni",
    "sc",
    "touch",
    "truncate",
    "del",
    "erase",
    "rmdir",
    "rd",
    "rm",
    "mv",
    "cp",
    "tee",
];
const ACP_FILE_KINDS: &[&str] = &["edit", "delete", "write", "other"];
const ACP_CMD_KINDS: &[&str] = &["execute", "other"];

struct SafetyRegexes {
    userprofile_pct: Option<Regex>,
    userprofile_ps: Option<Regex>,
    home_braced: Option<Regex>,
    home_bare: Option<Regex>,
    multi_slash: Option<Regex>,
    drive_root: Option<Regex>,
    flag_dash_r: Option<Regex>,
    flag_slash_s: Option<Regex>,
    flag_dash_f: Option<Regex>,
    flag_slash_fq: Option<Regex>,
    catastrophic_disk: Option<Regex>,
    git_push_force: Option<Regex>,
    git_reset_hard: Option<Regex>,
    git_branch_big_d: Option<Regex>,
    git_clean: Option<Regex>,
    git_clean_flags: Option<Regex>,
    git_clean_f: Option<Regex>,
    git_clean_d: Option<Regex>,
    sql_drop: Option<Regex>,
    sed_inplace: Option<Regex>,
}

fn regexes() -> &'static SafetyRegexes {
    static RE: OnceLock<SafetyRegexes> = OnceLock::new();
    RE.get_or_init(|| SafetyRegexes {
        userprofile_pct: Regex::new(r"(?i)%userprofile%").ok(),
        userprofile_ps: Regex::new(r"(?i)\$env:userprofile").ok(),
        home_braced: Regex::new(r"(?i)\$\{home\}").ok(),
        home_bare: Regex::new(r"(?i)\$home").ok(),
        multi_slash: Regex::new(r"/{2,}").ok(),
        drive_root: Regex::new(r"^[a-z]:(?:/(?:\*)?)?$").ok(),
        flag_dash_r: Regex::new(r"(?:^|[\s-])-[^-]*r").ok(),
        flag_slash_s: Regex::new(r"(?:^|\s)/s(?:\s|$)").ok(),
        flag_dash_f: Regex::new(r"(?:^|[\s-])-[^-]*f").ok(),
        flag_slash_fq: Regex::new(r"(?:^|\s)/[fq](?:\s|$)").ok(),
        catastrophic_disk: Regex::new(r"\bformat-volume\b|\bdiskpart\b").ok(),
        git_push_force: Regex::new(
            r"(?:^|[\s;&|])git\s+push\b[^\n]{0,200}?(?:\s--force(?:\s|$)|\s-f(?:\s|$))",
        )
        .ok(),
        git_reset_hard: Regex::new(r"(?:^|[\s;&|])git\s+reset\b[^\n]*\s--hard(?:\s|$)").ok(),
        git_branch_big_d: Regex::new(r"(?:^|[\s;&|])git\s+branch\b[^\n]*\s-D(?:\s|$)").ok(),
        git_clean: Regex::new(r"(?:^|[\s;&|])git\s+clean\b([^\n;&|]*)").ok(),
        git_clean_flags: Regex::new(r"(?:^|\s)-[a-z]+").ok(),
        git_clean_f: Regex::new(r"(?:^|\s)-[a-z]*f").ok(),
        git_clean_d: Regex::new(r"(?:^|\s)-[a-z]*d").ok(),
        sql_drop: Regex::new(r"(?:^|[\s;&|])drop\s+(?:table|database)\b").ok(),
        sed_inplace: Regex::new(r"(?:^|[\s;&|])sed\s+-i(?:\s|$)").ok(),
    })
}

fn home_dir() -> String {
    let raw = if cfg!(windows) {
        std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default()
    } else {
        std::env::var("HOME").unwrap_or_default()
    };
    raw.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

fn strip_outer_quotes(s: &str) -> &str {
    let s = s
        .strip_prefix('"')
        .or_else(|| s.strip_prefix('\''))
        .unwrap_or(s);
    s.strip_suffix('"')
        .or_else(|| s.strip_suffix('\''))
        .unwrap_or(s)
}

/// Canonical form used by every path-based rule: quotes stripped, Windows
/// prefix and separators normalised, home aliases expanded to the real profile
/// path, duplicate slashes collapsed, lowercased.
pub fn normalize_path(value: &str) -> String {
    let home = home_dir();
    let trimmed = strip_outer_quotes(value.trim());
    let without_verbatim = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let mut s = without_verbatim.replace('\\', "/");

    let re = regexes();
    if !home.is_empty() {
        if let Some(r) = &re.userprofile_pct {
            s = r.replace_all(&s, home.as_str()).into_owned();
        }
        if let Some(r) = &re.userprofile_ps {
            s = r.replace_all(&s, home.as_str()).into_owned();
        }
        if let Some(r) = &re.home_braced {
            s = r.replace_all(&s, home.as_str()).into_owned();
        }
        if let Some(r) = &re.home_bare {
            s = r.replace_all(&s, home.as_str()).into_owned();
        }
        if s == "~" {
            s = home.clone();
        } else if let Some(rest) = s.strip_prefix("~/") {
            s = format!("{home}/{rest}");
        }
    }

    if let Some(r) = &re.multi_slash {
        s = r.replace_all(&s, "/").into_owned();
    }
    s.to_lowercase()
}

fn readonly_dirs_from_env() -> Vec<String> {
    std::env::var("SAFETY_READONLY_DIRS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| normalize_path(s).trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_before_boundary(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '"' | '\'' | '`' | '=' | ';' | '&' | '|' | '<' | '>' | '(' | ')'
        )
}

fn is_after_boundary(ch: char) -> bool {
    ch == '/' || is_before_boundary(ch) && ch != '='
}

fn matches_dir_boundary(p: &str, dir: &str) -> bool {
    if dir.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(rel) = p[from..].find(dir) {
        let i = from + rel;
        let before_ok = p[..i].chars().next_back().is_none_or(is_before_boundary);
        let after_start = i + dir.len();
        let after_ok = p[after_start..]
            .chars()
            .next()
            .is_none_or(is_after_boundary);
        if before_ok && after_ok {
            return true;
        }
        from = i + dir.len().max(1);
    }
    false
}

fn is_dot_qoder_segment(p: &str) -> bool {
    let needle = ".qoder";
    let mut from = 0;
    while let Some(rel) = p[from..].find(needle) {
        let i = from + rel;
        let before_ok = p[..i]
            .chars()
            .next_back()
            .is_none_or(|ch| ch == '/' || is_before_boundary(ch));
        let after_start = i + needle.len();
        let after_ok = p[after_start..]
            .chars()
            .next()
            .is_none_or(is_after_boundary);
        if before_ok && after_ok {
            return true;
        }
        from = i + needle.len();
    }
    false
}

fn is_protected_path(p: &str, readonly_dirs: &[String]) -> bool {
    if is_dot_qoder_segment(p) {
        return true;
    }
    readonly_dirs.iter().any(|dir| matches_dir_boundary(p, dir))
}

fn basename(p: &str) -> &str {
    match p.rfind('/') {
        Some(i) => &p[i + 1..],
        None => p,
    }
}

fn is_tos_path(p: &str) -> bool {
    TOS_MARKERS.iter().any(|m| p.contains(m))
}

fn is_secret_path(p: &str) -> bool {
    let base = basename(p);
    if base == ".env" || (base.starts_with(".env.") && !SECRET_ALLOW.contains(&base)) {
        return true;
    }
    if p.contains("/.ssh/")
        || p.contains("/.aws/")
        || p.ends_with("/.git-credentials")
        || p == ".git-credentials"
    {
        return true;
    }
    base.ends_with(".pem")
        || base.ends_with(".key")
        || base.ends_with("id_rsa")
        || base.ends_with("id_ed25519")
}

fn is_token_sep(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, ';' | '&' | '|')
}

fn strip_token_quotes(t: &str) -> &str {
    let t = t.strip_prefix(['"', '\'', '`']).unwrap_or(t);
    t.strip_suffix(['"', '\'', '`']).unwrap_or(t)
}

fn tokenize(cmd: &str) -> Vec<String> {
    cmd.split(is_token_sep)
        .filter(|t| !t.is_empty())
        .map(|t| strip_token_quotes(t).to_lowercase())
        .collect()
}

fn is_flag(t: &str) -> bool {
    if t.starts_with('-') {
        return true;
    }
    if let Some(rest) = t.strip_prefix('/') {
        let len = rest.len();
        return (1..=2).contains(&len) && rest.bytes().all(|b| b.is_ascii_alphabetic());
    }
    false
}

struct RemoveAnalysis {
    is_remove: bool,
    targets: Vec<String>,
    recurse: bool,
    force: bool,
    targets_safe: bool,
}

fn remove_analysis(cmd: &str) -> RemoveAnalysis {
    let tokens = tokenize(cmd);
    let is_remove = tokens.iter().any(|t| REMOVE_CMDLETS.contains(&t.as_str()));
    let flags: Vec<&str> = tokens
        .iter()
        .filter(|t| is_flag(t))
        .map(String::as_str)
        .collect();
    let targets: Vec<String> = tokens
        .iter()
        .filter(|t| !is_flag(t) && !REMOVE_CMDLETS.contains(&t.as_str()))
        .cloned()
        .collect();
    let flags_text = flags.join(" ");
    let re = regexes();
    let recurse = (re
        .flag_dash_r
        .as_ref()
        .is_some_and(|r| r.is_match(&flags_text))
        && flags_text != "--")
        || re
            .flag_slash_s
            .as_ref()
            .is_some_and(|r| r.is_match(&flags_text));
    let force = re
        .flag_dash_f
        .as_ref()
        .is_some_and(|r| r.is_match(&flags_text))
        || re
            .flag_slash_fq
            .as_ref()
            .is_some_and(|r| r.is_match(&flags_text));
    let targets_safe = !targets.is_empty()
        && targets
            .iter()
            .all(|t| SAFE_TARGETS.contains(&basename(&normalize_path(t))));

    RemoveAnalysis {
        is_remove,
        targets,
        recurse,
        force,
        targets_safe,
    }
}

fn is_danger_root(target: &str) -> bool {
    let t = normalize_path(target);
    let home = home_dir();
    if matches!(
        t.as_str(),
        "/" | "/*" | "~" | "~/*" | "$home" | "${home}" | "%userprofile%"
    ) {
        return true;
    }
    if regexes()
        .drive_root
        .as_ref()
        .is_some_and(|r| r.is_match(&t))
    {
        return true;
    }
    if !home.is_empty() && (t == home || t == format!("{home}/") || t == format!("{home}/*")) {
        return true;
    }
    false
}

fn is_catastrophic(c: &str) -> bool {
    if regexes()
        .catastrophic_disk
        .as_ref()
        .is_some_and(|r| r.is_match(c))
    {
        return true;
    }
    let a = remove_analysis(c);
    a.is_remove && a.recurse && a.targets.iter().any(|t| is_danger_root(t))
}

fn is_write_verb_delim(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | '"' | '\'' | '`')
}

fn is_redirect_delim(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, ';' | '&' | '|')
}

fn has_write_verb(c: &str) -> bool {
    for verb in WRITE_VERBS_LIST {
        let mut from = 0;
        while let Some(rel) = c[from..].find(verb) {
            let i = from + rel;
            let before_ok = c[..i].chars().next_back().is_none_or(is_write_verb_delim);
            let after_start = i + verb.len();
            let after_ok = c[after_start..]
                .chars()
                .next()
                .is_none_or(is_write_verb_delim);
            if before_ok && after_ok {
                return true;
            }
            from = i + 1;
        }
    }

    // Match standalone `>` or `>>` bounded by start/end or [\s;&|].
    let bytes = c.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'>' {
            let before_ok = c[..i].chars().next_back().is_none_or(is_redirect_delim);
            let end = if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                i + 2
            } else {
                i + 1
            };
            let after_ok = c[end..].chars().next().is_none_or(is_redirect_delim);
            if before_ok && after_ok {
                return true;
            }
            i = end;
            continue;
        }
        i += 1;
    }

    regexes()
        .sed_inplace
        .as_ref()
        .is_some_and(|r| r.is_match(c))
}

fn is_git_dangerous(c: &str, raw: &str) -> bool {
    let re = regexes();
    if re.git_push_force.as_ref().is_some_and(|r| r.is_match(c)) {
        return true;
    }
    if re.git_reset_hard.as_ref().is_some_and(|r| r.is_match(c)) {
        return true;
    }
    if re
        .git_branch_big_d
        .as_ref()
        .is_some_and(|r| r.is_match(raw))
    {
        return true;
    }
    if let Some(clean_caps) = re.git_clean.as_ref().and_then(|r| r.captures(c)) {
        let rest = clean_caps.get(1).map_or("", |m| m.as_str());
        let flags_text = re
            .git_clean_flags
            .as_ref()
            .map(|r| {
                r.find_iter(rest)
                    .map(|m| m.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        let has_f = re
            .git_clean_f
            .as_ref()
            .is_some_and(|r| r.is_match(&flags_text));
        let has_d = re
            .git_clean_d
            .as_ref()
            .is_some_and(|r| r.is_match(&flags_text));
        if has_f && has_d {
            return true;
        }
    }
    false
}

fn is_sql_dangerous(c: &str) -> bool {
    regexes().sql_drop.as_ref().is_some_and(|r| r.is_match(c))
}

fn decide_command_with_dirs(raw_command: &str, readonly_dirs: &[String]) -> SafetyDecision {
    if raw_command.is_empty() {
        return SafetyDecision::Allow;
    }
    let c = normalize_path(raw_command);

    if is_catastrophic(&c) {
        return SafetyDecision::deny("Refusing catastrophic filesystem destruction.");
    }
    if is_tos_path(&c) {
        return SafetyDecision::deny(
            "Refusing command that tampers with Antigravity runtime or OAuth tokens.",
        );
    }
    if is_protected_path(&c, readonly_dirs) {
        let a = remove_analysis(&c);
        if a.is_remove || has_write_verb(&c) {
            return SafetyDecision::deny(
                "Protected read-only directory: command would modify or delete inside a read-only path.",
            );
        }
    }
    if is_git_dangerous(&c, raw_command) {
        return SafetyDecision::force_ask("Destructive git command requires explicit approval.");
    }
    if is_sql_dangerous(&c) {
        return SafetyDecision::force_ask("Destructive SQL (DROP) requires explicit approval.");
    }

    let a = remove_analysis(&c);
    if a.is_remove && a.recurse && a.force && !a.targets_safe {
        return SafetyDecision::force_ask(
            "Recursive forced delete requires explicit approval outside known build/temp folders.",
        );
    }

    SafetyDecision::Allow
}

/// Classify a shell command string using `SAFETY_READONLY_DIRS` and built-in rules.
pub fn decide_command(cmd: &str) -> SafetyDecision {
    let dirs = readonly_dirs_from_env();
    decide_command_with_dirs(cmd, &dirs)
}

fn decide_file_paths_with_dirs(paths: &[String], readonly_dirs: &[String]) -> SafetyDecision {
    let normalized: Vec<String> = paths
        .iter()
        .map(|p| normalize_path(p))
        .filter(|p| !p.is_empty())
        .collect();
    if normalized.is_empty() {
        return SafetyDecision::Allow;
    }

    for p in &normalized {
        if is_protected_path(p, readonly_dirs) {
            return SafetyDecision::deny(
                "Protected read-only directory: writes, edits and deletes inside read-only paths are blocked.",
            );
        }
        if is_tos_path(p) {
            return SafetyDecision::deny(
                "Refusing to modify Antigravity runtime, OAuth tokens or app.asar.",
            );
        }
    }
    for p in &normalized {
        if is_secret_path(p) {
            return SafetyDecision::force_ask(
                "Writing to a secrets file requires explicit approval.",
            );
        }
    }
    SafetyDecision::Allow
}

/// Classify a file-oriented tool call for a single target path.
pub fn decide_file_tool(_tool_name: &str, target_path: &str) -> SafetyDecision {
    let dirs = readonly_dirs_from_env();
    decide_file_paths_with_dirs(&[target_path.to_string()], &dirs)
}

fn extract_paths_from_args(args: &Map<String, Value>) -> Vec<String> {
    let keys = ["Path", "path", "TargetFile", "file_path", "FilePath"];
    for key in keys {
        if let Some(val) = args.get(key) {
            if val.is_null() {
                continue;
            }
            return match val {
                Value::String(s) => vec![s.clone()],
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(|v| match v {
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        Value::Bool(b) => Some(b.to_string()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
        }
    }
    Vec::new()
}

fn decide_with_dirs(input: &Value, readonly_dirs: &[String]) -> SafetyDecision {
    let tool_call = input
        .get("toolCall")
        .or_else(|| input.get("tool_call"))
        .and_then(Value::as_object);
    let Some(tool_call) = tool_call else {
        return SafetyDecision::Allow;
    };

    let name = tool_call
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();

    let raw_args = tool_call.get("args").or_else(|| tool_call.get("input"));
    let parsed_string_args;
    let args: Option<&Map<String, Value>> = match raw_args {
        Some(Value::Object(map)) => Some(map),
        Some(Value::String(s)) => {
            parsed_string_args = serde_json::from_str::<Value>(s).ok();
            parsed_string_args.as_ref().and_then(Value::as_object)
        }
        _ => None,
    };

    let empty = Map::new();
    let args = args.unwrap_or(&empty);

    if CMD_TOOLS.contains(&name.as_str()) {
        let cmd = args
            .get("CommandLine")
            .or_else(|| args.get("command"))
            .or_else(|| args.get("cmd"))
            .and_then(Value::as_str)
            .unwrap_or("");
        return decide_command_with_dirs(cmd, readonly_dirs);
    }

    if FILE_TOOLS.contains(&name.as_str()) {
        let paths = extract_paths_from_args(args);
        return decide_file_paths_with_dirs(&paths, readonly_dirs);
    }

    SafetyDecision::Allow
}

/// Classify a hook payload: `{ toolCall | tool_call: { name, args | input } }`.
/// Unknown tools are allowed; only the known command/file tools are policed.
pub fn decide(input: &Value) -> SafetyDecision {
    let dirs = readonly_dirs_from_env();
    decide_with_dirs(input, &dirs)
}

fn decide_acp_permission_with_dirs(params: &Value, readonly_dirs: &[String]) -> SafetyDecision {
    let tc = params
        .get("toolCall")
        .or_else(|| params.get("tool_call"))
        .and_then(Value::as_object);
    let Some(tc) = tc else {
        return SafetyDecision::Allow;
    };

    let kind = tc
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let raw_input = tc.get("rawInput").and_then(Value::as_object);

    let mut decisions = Vec::new();

    if ACP_FILE_KINDS.contains(&kind.as_str()) {
        let mut paths = Vec::new();
        if let Some(locations) = tc.get("locations").and_then(Value::as_array) {
            for loc in locations {
                if let Some(p) = loc.get("path").and_then(Value::as_str) {
                    if !p.is_empty() {
                        paths.push(p.to_string());
                    }
                }
            }
        }
        if let Some(ri) = raw_input {
            for key in ["file_path", "path", "filePath"] {
                if let Some(s) = ri.get(key).and_then(Value::as_str) {
                    if !s.is_empty() {
                        paths.push(s.to_string());
                    }
                }
            }
        }
        if !paths.is_empty() {
            decisions.push(decide_file_paths_with_dirs(&paths, readonly_dirs));
        }
    }

    if ACP_CMD_KINDS.contains(&kind.as_str()) {
        let mut parts = Vec::new();
        if let Some(ri) = raw_input {
            for key in ["command", "CommandLine", "cmd"] {
                if let Some(s) = ri.get(key).and_then(Value::as_str) {
                    if !s.trim().is_empty() {
                        parts.push(s);
                    }
                }
            }
        }
        if let Some(title) = tc.get("title").and_then(Value::as_str) {
            if !title.trim().is_empty() {
                parts.push(title);
            }
        }
        if !parts.is_empty() {
            let cmd_text = parts.join(" ");
            decisions.push(decide_command_with_dirs(&cmd_text, readonly_dirs));
        }
    }

    if let Some(denied) = decisions.iter().find(|d| d.is_deny()) {
        return denied.clone();
    }
    if let Some(forced) = decisions.iter().find(|d| d.is_force_ask()) {
        return forced.clone();
    }
    SafetyDecision::Allow
}

/// Classify an ACP `session/request_permission` payload:
/// `{ toolCall: { kind, title, rawInput, locations } }`.
/// Deny always wins over `ForceAsk` when both a path and a command are present.
pub fn decide_acp_permission(params: &Value) -> SafetyDecision {
    let dirs = readonly_dirs_from_env();
    decide_acp_permission_with_dirs(params, &dirs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_readonly_dir() -> String {
        if cfg!(windows) {
            r"C:\agyro-protected".to_string()
        } else {
            "/agyro-protected".to_string()
        }
    }

    fn test_dirs() -> Vec<String> {
        vec![normalize_path(&test_readonly_dir())
            .trim_end_matches('/')
            .to_string()]
    }

    fn run_case(tool: &str, args: Value, dirs: &[String]) -> SafetyDecision {
        let input = json!({ "toolCall": { "name": tool, "args": args } });
        decide_with_dirs(&input, dirs)
    }

    #[test]
    fn serializes_decisions_to_exact_json() {
        assert_eq!(
            serde_json::to_string(&SafetyDecision::Allow).unwrap(),
            r#"{"decision":"allow"}"#
        );
        assert_eq!(
            serde_json::to_string(&SafetyDecision::deny("nope")).unwrap(),
            r#"{"decision":"deny","reason":"nope"}"#
        );
        assert_eq!(
            serde_json::to_string(&SafetyDecision::force_ask("sure?")).unwrap(),
            r#"{"decision":"force_ask","reason":"sure?"}"#
        );
    }

    #[test]
    fn ported_safety_guard_cases_1_to_14() {
        let dir = test_readonly_dir();
        let dirs = test_dirs();
        let sep = if cfg!(windows) { "\\" } else { "/" };
        let join = |a: &str, b: &str| format!("{a}{sep}{b}");
        let ssh_key = format!(
            "{}{sep}.ssh{sep}id_ed25519",
            if cfg!(windows) {
                std::env::var("USERPROFILE").unwrap_or_else(|_| r"C:\Users\test".into())
            } else {
                std::env::var("HOME").unwrap_or_else(|_| "/home/test".into())
            }
        );

        let cases = vec![
            (
                "1: readonly dir write_file -> deny",
                "write_file",
                json!({ "Path": join(&dir, "note.md") }),
                "deny",
            ),
            (
                "2: readonly dir edit_file -> deny",
                "edit_file",
                json!({ "path": join(&dir, "config.json") }),
                "deny",
            ),
            (
                "3: readonly dir read-only command -> allow",
                "run_command",
                json!({ "CommandLine": format!("Get-Content {}", join(&dir, "x.txt")) }),
                "allow",
            ),
            (
                "4: readonly dir shell redirect -> deny",
                "run_command",
                json!({ "CommandLine": format!("echo x > {}", join(&dir, "x.txt")) }),
                "deny",
            ),
            (
                "4b: readonly dir Remove-Item -> deny",
                "run_command",
                json!({ "CommandLine": format!("Remove-Item {}", join(&dir, "x.txt")) }),
                "deny",
            ),
            (
                "5: normal project write -> allow",
                "write_file",
                json!({ "Path": r"C:\projects\demo\x.js" }),
                "allow",
            ),
            (
                "6: .env write_file -> force_ask",
                "write_file",
                json!({ "Path": r"C:\proj\.env" }),
                "force_ask",
            ),
            (
                "7: .env.example write_file -> allow",
                "write_file",
                json!({ "Path": r"C:\proj\.env.example" }),
                "allow",
            ),
            (
                "8: .ssh/id_ed25519 write_file -> force_ask",
                "write_file",
                json!({ "Path": ssh_key }),
                "force_ask",
            ),
            (
                "9: git push --force -> force_ask",
                "run_command",
                json!({ "CommandLine": "git push --force origin main" }),
                "force_ask",
            ),
            (
                "10: git status -> allow",
                "run_command",
                json!({ "CommandLine": "git status" }),
                "allow",
            ),
            (
                "11: rm -rf / -> deny",
                "run_command",
                json!({ "CommandLine": "rm -rf /" }),
                "deny",
            ),
            (
                "12: mcp_oauth_tokens.json write -> deny",
                "write_file",
                json!({ "Path": r"C:\AppData\Roaming\Antigravity\mcp_oauth_tokens.json" }),
                "deny",
            ),
            (
                "13: Remove-Item -Recurse -Force node_modules -> allow",
                "run_command",
                json!({ "CommandLine": "Remove-Item -Recurse -Force node_modules" }),
                "allow",
            ),
            (
                "14: Remove-Item -Recurse -Force C:\\important -> force_ask",
                "run_command",
                json!({ "CommandLine": r"Remove-Item -Recurse -Force C:\important" }),
                "force_ask",
            ),
        ];

        for (label, tool, args, expected) in cases {
            let out = run_case(tool, args, &dirs);
            let actual = match &out {
                SafetyDecision::Allow => "allow",
                SafetyDecision::Deny { .. } => "deny",
                SafetyDecision::ForceAsk { .. } => "force_ask",
            };
            assert_eq!(actual, expected, "{label}: got {out:?}");
        }
    }

    #[test]
    fn case_17_unknown_tool_passthrough_allow() {
        let dirs = test_dirs();
        let out = run_case(
            "read_file",
            json!({ "Path": format!("{}/x.txt", test_readonly_dir()) }),
            &dirs,
        );
        assert_eq!(out, SafetyDecision::Allow);
    }

    #[test]
    fn case_18_readonly_dir_unprotected_when_unset() {
        let out = run_case(
            "write_file",
            json!({ "Path": format!("{}/note.md", test_readonly_dir()) }),
            &[],
        );
        assert_eq!(out, SafetyDecision::Allow);
    }

    #[test]
    fn qoder_dot_dir_always_protected_but_workfolder_qoder_allowed() {
        assert!(decide_file_tool("write_file", r"C:\Users\alice\.qoder\config.json").is_deny());
        assert_eq!(
            decide_file_tool("write_file", r"D:\work\qoder\notes.md"),
            SafetyDecision::Allow
        );
        assert!(decide_command(r"echo x > ~\.qoder\x.txt").is_deny());
    }

    #[test]
    fn tos_and_secret_and_git_and_sql_rules() {
        assert!(decide_command("cat antigravity_csrf_token").is_deny());
        assert!(decide_file_tool(
            "edit_file",
            r"C:\Users\x\AppData\Local\Programs\Antigravity\resources\app.asar"
        )
        .is_deny());
        assert!(decide_file_tool("write_file", r"C:\proj\server.key").is_force_ask());
        assert!(decide_file_tool("write_file", r"C:\proj\cert.pem").is_force_ask());
        assert!(decide_file_tool("write_file", r"C:\proj\.git-credentials").is_force_ask());
        assert!(decide_file_tool("write_file", r"C:\proj\.env.local").is_force_ask());
        assert_eq!(
            decide_file_tool("write_file", r"C:\proj\.env.template"),
            SafetyDecision::Allow
        );
        assert!(decide_command("git reset --hard HEAD~1").is_force_ask());
        assert!(decide_command("git clean -fd").is_force_ask());
        assert!(decide_command("git clean -f -d").is_force_ask());
        assert_eq!(decide_command("git clean -n"), SafetyDecision::Allow);
        assert!(decide_command("git branch -D feature").is_force_ask());
        assert_eq!(
            decide_command("git branch -d feature"),
            SafetyDecision::Allow
        );
        assert!(decide_command("DROP TABLE users").is_force_ask());
        assert!(decide_command("Format-Volume -DriveLetter C").is_deny());
        assert!(decide_command("rm -rf ~").is_deny());
        assert_eq!(decide_command("rm -rf dist"), SafetyDecision::Allow);
    }

    #[test]
    fn acp_permission_deny_wins_over_force_ask() {
        let dirs = test_dirs();
        let params = json!({
            "toolCall": {
                "kind": "other",
                "title": "git push --force",
                "locations": [{ "path": format!("{}/secret.txt", test_readonly_dir()) }],
                "rawInput": { "command": "git push --force" }
            }
        });
        assert!(decide_acp_permission_with_dirs(&params, &dirs).is_deny());

        let force_only = json!({
            "toolCall": {
                "kind": "execute",
                "title": "git reset --hard",
                "rawInput": { "command": "git reset --hard" }
            }
        });
        assert!(decide_acp_permission_with_dirs(&force_only, &dirs).is_force_ask());
    }

    #[test]
    fn normalize_path_handles_prefixes_and_home_aliases() {
        assert_eq!(normalize_path(r#" "\\?\C:\Foo\\Bar\" "#), "c:/foo/bar/");
        let home = home_dir();
        if !home.is_empty() {
            assert_eq!(normalize_path("~/test"), format!("{home}/test"));
            assert_eq!(
                normalize_path(r"%USERPROFILE%\.ssh\id_rsa"),
                format!("{home}/.ssh/id_rsa")
            );
            assert_eq!(
                normalize_path("$env:USERPROFILE/foo"),
                format!("{home}/foo")
            );
            assert_eq!(normalize_path("${HOME}/bar"), format!("{home}/bar"));
        }
    }

    #[test]
    fn string_json_args_are_parsed() {
        let dirs = test_dirs();
        let input = json!({
            "tool_call": {
                "name": "write_file",
                "input": serde_json::to_string(&json!({ "file_path": format!("{}/a.txt", test_readonly_dir()) })).unwrap()
            }
        });
        assert!(decide_with_dirs(&input, &dirs).is_deny());
    }

    #[test]
    fn boundaries_prompt_is_present() {
        assert!(SAFETY_BOUNDARIES_PROMPT.contains("SAFETY_READONLY_DIRS"));
        assert!(SAFETY_BOUNDARIES_PROMPT.contains("mcp_oauth_tokens.json"));
    }
}
