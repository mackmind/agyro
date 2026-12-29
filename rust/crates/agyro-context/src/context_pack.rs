use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::path_util::{basename_or_file, ext_lower, resolve_from};
use crate::symbol_graph::{build_one_hop_symbol_block, OneHopSymbolOptions};

pub const CONTEXT_MODES: &[&str] = &["auto", "full", "compact", "outline", "off"];

const LONG_LINE_THRESHOLD: usize = 2000;
const LONG_LINE_HEAD: usize = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContextMode {
    Auto,
    Full,
    Compact,
    Outline,
    Off,
}

impl ContextMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Full => "full",
            Self::Compact => "compact",
            Self::Outline => "outline",
            Self::Off => "off",
        }
    }

    pub fn normalize(mode: Option<&str>, fallback: Self) -> Self {
        match mode.unwrap_or("").trim().to_lowercase().as_str() {
            "auto" => Self::Auto,
            "full" => Self::Full,
            "compact" => Self::Compact,
            "outline" => Self::Outline,
            "off" => Self::Off,
            _ => fallback,
        }
    }
}

pub fn normalize_context_mode(mode: Option<&str>, fallback: ContextMode) -> ContextMode {
    ContextMode::normalize(mode, fallback)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierFileBudget {
    pub threshold_chars: usize,
    pub target_chars: usize,
}

pub const TIER_FILE_BUDGETS: &[(&str, TierFileBudget)] = &[
    (
        "routine",
        TierFileBudget {
            threshold_chars: 16_000,
            target_chars: 32_000,
        },
    ),
    (
        "coder",
        TierFileBudget {
            threshold_chars: 24_000,
            target_chars: 80_000,
        },
    ),
    (
        "multimodal",
        TierFileBudget {
            threshold_chars: 24_000,
            target_chars: 64_000,
        },
    ),
    (
        "advanced",
        TierFileBudget {
            threshold_chars: 36_000,
            target_chars: 160_000,
        },
    ),
    (
        "reviewer",
        TierFileBudget {
            threshold_chars: usize::MAX,
            target_chars: usize::MAX,
        },
    ),
    (
        "auto",
        TierFileBudget {
            threshold_chars: 24_000,
            target_chars: 80_000,
        },
    ),
];

pub fn tier_file_budget(tier: &str) -> TierFileBudget {
    let key = tier.trim().to_lowercase();
    for (name, budget) in TIER_FILE_BUDGETS {
        if *name == key {
            return *budget;
        }
    }
    TierFileBudget {
        threshold_chars: 24_000,
        target_chars: 80_000,
    }
}

#[inline]
pub(crate) fn char_len(s: &str) -> usize {
    s.chars().count()
}

pub(crate) fn slice_chars_prefix(s: &str, max_chars: usize) -> &str {
    if max_chars == 0 {
        return "";
    }
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &s[..byte_idx],
        None => s,
    }
}

pub(crate) fn slice_chars_suffix(s: &str, max_chars: usize) -> &str {
    if max_chars == 0 {
        return "";
    }
    let total = char_len(s);
    if max_chars >= total {
        return s;
    }
    let start_char = total - max_chars;
    match s.char_indices().nth(start_char) {
        Some((byte_idx, _)) => &s[byte_idx..],
        None => s,
    }
}

/// Split lines on `\r?\n` while preserving a trailing empty element after a final newline (matching JS `split(/\r?\n/)`).
pub(crate) fn split_lines_crlf(s: &str) -> Vec<&str> {
    s.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

fn compile_cached<'a>(cell: &'a OnceLock<Option<Regex>>, pattern: &str) -> Option<&'a Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

fn data_uri_base64_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    compile_cached(
        &RE,
        r"(?i)(data:[a-z0-9.+/-]+(?:;[a-z0-9=._-]+)*;base64,)[A-Za-z0-9+/=\s]{200,}",
    )
}

fn triple_newline_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    compile_cached(&RE, r"(?:\r?\n){3,}")
}

fn ident_token_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    compile_cached(&RE, r"\b[A-Za-z_][A-Za-z0-9_]{3,}\b")
}

/// Lossless-ish compaction: strip long base64 data URIs, trim trailing horizontal whitespace,
/// truncate lines > 2000 chars, collapse 3+ blank lines to 2, and preserve `\r\n` vs `\n`.
pub fn compact_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let after_b64 = if let Some(re) = data_uri_base64_re() {
        re.replace_all(text, |caps: &regex::Captures<'_>| {
            let full_len = caps.get(0).map(|m| char_len(m.as_str())).unwrap_or(0);
            let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let omitted = full_len.saturating_sub(char_len(prefix));
            format!("{prefix}[base64 omitted: {omitted} chars]")
        })
        .into_owned()
    } else {
        text.to_string()
    };

    let eol = if after_b64.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let lines: Vec<String> = split_lines_crlf(&after_b64)
        .into_iter()
        .map(|line| {
            let trimmed = line.trim_end_matches([' ', '\t']);
            let tlen = char_len(trimmed);
            if tlen > LONG_LINE_THRESHOLD {
                let head = slice_chars_prefix(trimmed, LONG_LINE_HEAD);
                format!("{head} ... [line truncated: {tlen} chars]")
            } else {
                trimmed.to_string()
            }
        })
        .collect();

    let joined = lines.join(eol);
    if let Some(re) = triple_newline_re() {
        let double_eol = format!("{eol}{eol}");
        re.replace_all(&joined, double_eol.as_str()).into_owned()
    } else {
        joined
    }
}

struct LangMatchers {
    import_re: Option<&'static Regex>,
    decl_re: Option<&'static Regex>,
    max_imports: usize,
}

fn lang_matchers(ext: &str) -> Option<LangMatchers> {
    static JS_IMP: OnceLock<Option<Regex>> = OnceLock::new();
    static JS_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static PY_IMP: OnceLock<Option<Regex>> = OnceLock::new();
    static PY_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static RS_IMP: OnceLock<Option<Regex>> = OnceLock::new();
    static RS_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static GO_IMP: OnceLock<Option<Regex>> = OnceLock::new();
    static GO_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static CS_IMP: OnceLock<Option<Regex>> = OnceLock::new();
    static CS_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static C_IMP: OnceLock<Option<Regex>> = OnceLock::new();
    static C_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static PS_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static SH_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static MD_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static JSON_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static YAML_DECL: OnceLock<Option<Regex>> = OnceLock::new();
    static TOML_DECL: OnceLock<Option<Regex>> = OnceLock::new();

    match ext {
        ".js" | ".mjs" | ".cjs" | ".ts" | ".tsx" | ".jsx" => Some(LangMatchers {
            import_re: compile_cached(&JS_IMP, r"^\s*import\s+"),
            decl_re: compile_cached(
                &JS_DECL,
                r"^(?:\s*export\s+(?:default\s+)?(?:async\s+)?(?:function\*?|class|interface|type|enum|const|let|var)\b|\s*(?:async\s+)?function\*?\s+[A-Za-z_$][\w$]*|\s*(?:abstract\s+)?class\s+[A-Za-z_$][\w$]*|\s*(?:interface|type|enum)\s+[A-Za-z_$][\w$]*|\s*(?:const|let|var)\s+[A-Za-z_$][\w$]*\s*=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*=>|\s*(?:const|let|var)\s+[A-Za-z_$][\w$]*\s*=\s*(?:async\s+)?function\b|\s{2}(?:(?:public|private|protected|static|readonly|override|async|get|set)\s+)*[A-Za-z_$][\w$]*\s*\([^)]*\)\s*(?::\s*[^{]+)?\{)",
            ),
            max_imports: 8,
        }),
        ".py" | ".pyi" => Some(LangMatchers {
            import_re: compile_cached(&PY_IMP, r"^\s*(?:import|from)\s+"),
            decl_re: compile_cached(&PY_DECL, r"^\s*(?:class|async\s+def|def)\s+[A-Za-z_]\w*"),
            max_imports: 8,
        }),
        ".rs" => Some(LangMatchers {
            import_re: compile_cached(&RS_IMP, r"^\s*(?:pub(?:\([^)]+\))?\s+)?use\s+"),
            decl_re: compile_cached(
                &RS_DECL,
                r"^\s*(?:pub(?:\([^)]+\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:fn|struct|enum|trait|impl|mod|const|type|static)\b|^\s*macro_rules!\s+\w+",
            ),
            max_imports: 8,
        }),
        ".go" => Some(LangMatchers {
            import_re: compile_cached(&GO_IMP, r"^\s*import\s+"),
            decl_re: compile_cached(
                &GO_DECL,
                r"^\s*(?:package\s+\w+|func\b|type\s+\w+\s+(?:struct|interface)\b|(?:const|var)\s+(?:\w+|\())",
            ),
            max_imports: 4,
        }),
        ".cs" | ".java" | ".kt" | ".kts" => Some(LangMatchers {
            import_re: compile_cached(&CS_IMP, r"^\s*(?:using|import)\s+"),
            decl_re: compile_cached(
                &CS_DECL,
                r"^\s*(?:namespace|package)\s+|^\s*(?:(?:public|private|protected|internal|static|sealed|abstract|partial|override|virtual|async|final|open|data|suspend)\s+)*(?:class|interface|struct|record|enum|fun)\s+\w+|^\s*(?:public|private|protected|internal)\s+(?:static\s+|async\s+|virtual\s+|override\s+|sealed\s+|final\s+)*[\w<>[\].,?]+\s+\w+\s*\(",
            ),
            max_imports: 8,
        }),
        ".c" | ".cc" | ".cpp" | ".cxx" | ".h" | ".hpp" | ".hh" => Some(LangMatchers {
            import_re: compile_cached(&C_IMP, r"^\s*#\s*include\b"),
            decl_re: compile_cached(
                &C_DECL,
                r"^\s*(?:namespace|class|struct|enum|template)\b|^(?:static\s+|inline\s+|extern\s+|const\s+|virtual\s+)*[\w:*&<>]+\s+[A-Za-z_~][\w:]*\s*\([^;]*\)\s*(?:const\s*)?(?:\{|;)?$",
            ),
            max_imports: 8,
        }),
        ".ps1" | ".psm1" | ".psd1" => Some(LangMatchers {
            import_re: None,
            decl_re: compile_cached(
                &PS_DECL,
                r"(?i)^\s*(?:function|filter|class|enum)\s+[\w-]+|^\s*param\s*\(",
            ),
            max_imports: 0,
        }),
        ".sh" | ".bash" | ".zsh" => Some(LangMatchers {
            import_re: None,
            decl_re: compile_cached(
                &SH_DECL,
                r"^\s*(?:function\s+[A-Za-z_]\w*|[A-Za-z_]\w*\s*\(\)\s*\{)",
            ),
            max_imports: 0,
        }),
        ".md" | ".mdx" => Some(LangMatchers {
            import_re: None,
            decl_re: compile_cached(&MD_DECL, r"^#{1,4}\s+\S"),
            max_imports: 0,
        }),
        ".json" | ".jsonc" => Some(LangMatchers {
            import_re: None,
            decl_re: compile_cached(&JSON_DECL, r#"^(?:  )?"[^"]+"\s*:"#),
            max_imports: 0,
        }),
        ".yaml" | ".yml" => Some(LangMatchers {
            import_re: None,
            decl_re: compile_cached(&YAML_DECL, r"^[A-Za-z0-9_.-]+:"),
            max_imports: 0,
        }),
        ".toml" => Some(LangMatchers {
            import_re: None,
            decl_re: compile_cached(&TOML_DECL, r"^\[[^\]]+\]"),
            max_imports: 0,
        }),
        _ => None,
    }
}

fn head_tail_fallback(lines: &[&str], raw_len: usize, file_path: &str, max_chars: usize) -> String {
    let base = basename_or_file(file_path);
    let header = format!(
        "[outline: {base} ({} lines, {raw_len} chars) — head/tail excerpt]",
        lines.len()
    );
    let head_count = lines.len().min(35);
    let tail_count = lines.len().saturating_sub(head_count).min(15);
    let omitted = lines.len().saturating_sub(head_count + tail_count);

    let mut parts = Vec::with_capacity(1 + head_count + 1 + tail_count);
    parts.push(header);
    for (i, line) in lines.iter().take(head_count).enumerate() {
        parts.push(format!("L{}: {}", i + 1, slice_chars_prefix(line, 160)));
    }
    if omitted > 0 {
        parts.push(format!("... [{omitted} lines omitted] ..."));
    }
    if tail_count > 0 {
        let start = lines.len() - tail_count;
        for (i, line) in lines[start..].iter().enumerate() {
            parts.push(format!(
                "L{}: {}",
                start + i + 1,
                slice_chars_prefix(line, 160)
            ));
        }
    }

    let mut text = parts.join("\n");
    if char_len(&text) > max_chars {
        let keep_head = ((max_chars as f64) * 0.65).floor() as usize;
        let keep_head = keep_head.max(200);
        let keep_tail = max_chars.saturating_sub(keep_head + 40).max(100);
        let head = slice_chars_prefix(&text, keep_head);
        let tail = slice_chars_suffix(&text, keep_tail);
        text = format!("{head}\n... [truncated] ...\n{tail}");
    }
    text
}

#[derive(Debug, Clone, Copy)]
pub struct ExtractOutlineOptions {
    pub max_chars: usize,
    pub max_entries: usize,
    pub small_file_chars: usize,
}

impl Default for ExtractOutlineOptions {
    fn default() -> Self {
        Self {
            max_chars: 6000,
            max_entries: 140,
            small_file_chars: 2500,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineResult {
    pub text: String,
    pub outlined: bool,
    pub line_count: usize,
}

/// Extract structural `@L` outline for supported languages, falling back to a head/tail excerpt.
pub fn extract_outline(text: &str, file_path: &str, opts: &ExtractOutlineOptions) -> OutlineResult {
    let lines = split_lines_crlf(text);
    let raw_len = char_len(text);
    if raw_len <= opts.small_file_chars || lines.len() <= 60 {
        return OutlineResult {
            text: text.to_string(),
            outlined: false,
            line_count: lines.len(),
        };
    }

    let ext = ext_lower(file_path);
    let base = basename_or_file(file_path);
    let header = format!(
        "[outline: {base} ({} lines, {raw_len} chars) — key declarations with 1-based @L]",
        lines.len()
    );

    let mut candidate = String::new();

    if let Some(matchers) = lang_matchers(&ext) {
        let mut entries: Vec<String> = Vec::new();
        let mut import_count: usize = 0;
        let mut dropped_imports: usize = 0;
        let mut decl_matches: usize = 0;

        for (i, line) in lines.iter().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            if let Some(re) = matchers.import_re {
                if re.is_match(line) {
                    if import_count < matchers.max_imports {
                        import_count += 1;
                        entries.push(format!(
                            "L{}: {}",
                            i + 1,
                            slice_chars_prefix(line.trim(), 160)
                        ));
                    } else {
                        dropped_imports += 1;
                    }
                    continue;
                }
            }
            if let Some(re) = matchers.decl_re {
                if re.is_match(line) {
                    decl_matches += 1;
                    entries.push(format!(
                        "L{}: {}",
                        i + 1,
                        slice_chars_prefix(line.trim(), 160)
                    ));
                }
            }
        }

        if decl_matches >= 2 {
            let mut out_lines = vec![header.clone()];
            let mut used = char_len(&header);
            let mut included: usize = 0;
            let capped_len = entries.len().min(opts.max_entries);
            let limit = opts.max_chars.saturating_sub(40);
            for entry in entries.iter().take(capped_len) {
                let add_len = char_len(entry) + 1;
                if used + add_len > limit {
                    break;
                }
                out_lines.push(entry.clone());
                used += add_len;
                included += 1;
            }
            let remaining = entries.len().saturating_sub(included);
            if remaining > 0 {
                out_lines.push(format!("... (+{remaining} more declarations)"));
            }
            if dropped_imports > 0 && used < opts.max_chars.saturating_sub(30) {
                out_lines.push(format!("... (+{dropped_imports} more imports)"));
            }
            candidate = out_lines.join("\n");
        }
    }

    if candidate.is_empty() {
        candidate = head_tail_fallback(&lines, raw_len, file_path, opts.max_chars);
    }

    if char_len(&candidate) >= raw_len {
        return OutlineResult {
            text: compact_text(text),
            outlined: false,
            line_count: lines.len(),
        };
    }

    OutlineResult {
        text: candidate,
        outlined: true,
        line_count: lines.len(),
    }
}

fn slice_head_tail(text: &str, budget: usize) -> String {
    if budget == 0 {
        return "[... omitted: budget reached ...]".to_string();
    }
    let len = char_len(text);
    if len <= budget {
        return text.to_string();
    }
    if budget < 120 {
        return format!("{}\n[... truncated ...]", slice_chars_prefix(text, budget));
    }
    let marker = "\n\n[... middle truncated ...]\n\n";
    let avail = budget.saturating_sub(char_len(marker)).max(40);
    let head_len = ((avail as f64) * 0.7).floor() as usize;
    let tail_len = avail.saturating_sub(head_len);
    let head = slice_chars_prefix(text, head_len);
    let tail = if tail_len > 0 {
        slice_chars_suffix(text, tail_len)
    } else {
        ""
    };
    format!("{head}{marker}{tail}")
}

fn extract_query_identifiers(task_query: &str) -> Vec<String> {
    if task_query.is_empty() {
        return Vec::new();
    }
    const STOP: &[&str] = &[
        "that", "this", "with", "from", "have", "will", "when", "only", "file", "code", "test",
        "function", "return", "const", "import", "export", "should", "make", "update", "change",
        "check",
    ];
    let stop_set: HashSet<&str> = STOP.iter().copied().collect();
    let mut out = Vec::new();
    let Some(re) = ident_token_re() else {
        return out;
    };
    for m in re.find_iter(task_query) {
        let tok = m.as_str();
        let lc = tok.to_lowercase();
        if stop_set.contains(lc.as_str()) || out.iter().any(|existing: &String| existing == tok) {
            continue;
        }
        out.push(tok.to_string());
        if out.len() >= 12 {
            break;
        }
    }
    out
}

/// Slice `text` around lines matching any identifier in `identifiers`, keeping a small import head.
pub fn slice_around_symbols(
    text: &str,
    budget: usize,
    identifiers: &[String],
    window_lines: usize,
) -> String {
    if identifiers.is_empty() || budget == 0 || char_len(text) <= budget {
        return slice_head_tail(text, budget);
    }
    let lines = split_lines_crlf(text);
    if lines.len() <= window_lines.saturating_mul(2) {
        return slice_head_tail(text, budget);
    }

    let hits: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| identifiers.iter().any(|id| line.contains(id.as_str())))
        .map(|(idx, _)| idx)
        .collect();
    if hits.is_empty() {
        return slice_head_tail(text, budget);
    }

    let mut ranges: Vec<(usize, usize)> = vec![(0, 24.min(lines.len().saturating_sub(1)))];
    for h in hits {
        let s = h.saturating_sub(window_lines);
        let e = (h + window_lines).min(lines.len().saturating_sub(1));
        if let Some(prev) = ranges.last_mut() {
            if s <= prev.1 + 2 {
                prev.1 = prev.1.max(e);
            } else {
                ranges.push((s, e));
            }
        }
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut used: usize = 0;
    for (s, e) in ranges {
        let header = if s == 0 {
            String::new()
        } else {
            format!("\n[... lines skipped before L{} ...]\n", s + 1)
        };
        let body = lines[s..=e]
            .iter()
            .enumerate()
            .map(|(idx, l)| format!("L{}: {l}", s + idx + 1))
            .collect::<Vec<_>>()
            .join("\n");
        let piece_len = char_len(&header) + char_len(&body);
        if used + piece_len > budget {
            let rem = budget.saturating_sub(used + char_len(&header));
            if rem > 200 {
                let clipped = slice_chars_prefix(&body, rem);
                chunks.push(format!("{header}{clipped}\n[... truncated ...]"));
            }
            break;
        }
        chunks.push(format!("{header}{body}"));
        used += piece_len;
    }

    if chunks.is_empty() {
        slice_head_tail(text, budget)
    } else {
        chunks.join("\n")
    }
}

#[derive(Debug, Clone)]
pub struct PackRestOptions<'a> {
    pub file_paths: &'a [String],
    pub cwd: &'a Path,
    pub max_file_chars: usize,
    pub mode: ContextMode,
    pub tier: &'a str,
    pub threshold_chars: Option<usize>,
    pub target_chars: Option<usize>,
    pub force_tight: bool,
    pub task_query: &'a str,
    pub include_one_hop_symbols: bool,
}

impl<'a> PackRestOptions<'a> {
    pub fn new(file_paths: &'a [String], cwd: &'a Path) -> Self {
        Self {
            file_paths,
            cwd,
            max_file_chars: 400_000,
            mode: ContextMode::Auto,
            tier: "auto",
            threshold_chars: None,
            target_chars: None,
            force_tight: false,
            task_query: "",
            include_one_hop_symbols: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackRestStats {
    pub mode: String,
    pub effective_mode: String,
    pub raw_chars: usize,
    pub packed_chars: usize,
    pub saved_chars: usize,
    pub saved_pct: usize,
    pub files_full: usize,
    pub files_compacted: usize,
    pub files_outlined: usize,
    pub files_truncated: usize,
    pub files_unreadable: usize,
    pub force_tight: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackRestResult {
    pub text: String,
    pub stats: PackRestStats,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileState {
    Full,
    Compact,
    Outline,
    Truncated,
}

impl FileState {
    fn tag(self) -> &'static str {
        match self {
            Self::Full => "",
            Self::Compact => " [compact]",
            Self::Outline => " [outline]",
            Self::Truncated => " [truncated]",
        }
    }
}

struct PackedItem {
    abs_display: String,
    readable: bool,
    error: String,
    raw: String,
    content: String,
    state: FileState,
}

fn total_content_chars(items: &[PackedItem]) -> usize {
    items
        .iter()
        .filter(|it| it.readable)
        .map(|it| char_len(&it.content))
        .sum()
}

fn rounded_pct(part: usize, total: usize) -> usize {
    if total == 0 {
        0
    } else {
        ((part as f64 / total as f64) * 100.0).round() as usize
    }
}

fn apply_compact_all(items: &mut [PackedItem]) {
    for it in items.iter_mut() {
        if !it.readable {
            continue;
        }
        let c = compact_text(&it.raw);
        if char_len(&c) < char_len(&it.raw) {
            it.content = c;
            it.state = FileState::Compact;
        }
    }
}

fn outline_largest_until(
    items: &mut [PackedItem],
    limit_chars: usize,
    min_chars: usize,
    outline_max_chars: usize,
) {
    let mut indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| {
            it.readable && it.state != FileState::Outline && char_len(&it.content) > min_chars
        })
        .map(|(idx, _)| idx)
        .collect();
    indices.sort_by(|&a, &b| char_len(&items[b].content).cmp(&char_len(&items[a].content)));

    for idx in indices {
        if total_content_chars(items) <= limit_chars {
            break;
        }
        let out = extract_outline(
            &items[idx].raw,
            &items[idx].abs_display,
            &ExtractOutlineOptions {
                max_chars: outline_max_chars,
                ..ExtractOutlineOptions::default()
            },
        );
        let cur_len = char_len(&items[idx].content);
        let out_len = char_len(&out.text);
        if out.outlined && out_len < cur_len {
            items[idx].content = out.text;
            items[idx].state = FileState::Outline;
        } else if !out.outlined && out_len < cur_len {
            items[idx].content = out.text;
            items[idx].state = FileState::Compact;
        }
    }
}

fn apply_fair_cap(items: &mut [PackedItem], limit_chars: usize, query_identifiers: &[String]) {
    let readable_count = items.iter().filter(|it| it.readable).count();
    if readable_count == 0 || total_content_chars(items) <= limit_chars {
        return;
    }
    let per_file_max = (limit_chars / readable_count).max(400);
    for it in items.iter_mut() {
        if !it.readable {
            continue;
        }
        if char_len(&it.content) > per_file_max {
            it.content = if !query_identifiers.is_empty() {
                slice_around_symbols(&it.raw, per_file_max, query_identifiers, 40)
            } else {
                slice_head_tail(&it.content, per_file_max)
            };
            if it.state != FileState::Outline {
                it.state = FileState::Truncated;
            }
        }
    }
    let current_total = total_content_chars(items);
    if current_total > limit_chars {
        let ratio = (limit_chars as f64 / current_total as f64).max(0.1);
        for it in items.iter_mut() {
            if !it.readable {
                continue;
            }
            let len = char_len(&it.content);
            let budget = ((len as f64) * ratio).floor().max(200.0) as usize;
            if len > budget {
                it.content = slice_head_tail(&it.content, budget);
                if it.state != FileState::Outline {
                    it.state = FileState::Truncated;
                }
            }
        }
    }
}

/// Pack files for REST escalation routes using tier-aware budgets, compaction, `@L` outlining, and symbol-anchored slicing.
pub fn pack_rest_files(opts: &PackRestOptions<'_>) -> PackRestResult {
    let effective_mode = opts.mode;
    let query_identifiers = extract_query_identifiers(opts.task_query);
    let mut stats = PackRestStats {
        mode: effective_mode.as_str().to_string(),
        effective_mode: effective_mode.as_str().to_string(),
        raw_chars: 0,
        packed_chars: 0,
        saved_chars: 0,
        saved_pct: 0,
        files_full: 0,
        files_compacted: 0,
        files_outlined: 0,
        files_truncated: 0,
        files_unreadable: 0,
        force_tight: opts.force_tight,
    };

    if opts.file_paths.is_empty() {
        return PackRestResult {
            text: String::new(),
            stats,
        };
    }

    let mut items: Vec<PackedItem> = Vec::with_capacity(opts.file_paths.len());
    for fp in opts.file_paths {
        let abs = resolve_from(opts.cwd, fp);
        let abs_display = abs.to_string_lossy().to_string();
        match fs::read_to_string(&abs) {
            Ok(raw) => {
                stats.raw_chars += char_len(&raw);
                let content = raw.clone();
                items.push(PackedItem {
                    abs_display,
                    readable: true,
                    error: String::new(),
                    raw,
                    content,
                    state: FileState::Full,
                });
            }
            Err(e) => {
                stats.files_unreadable += 1;
                items.push(PackedItem {
                    abs_display,
                    readable: false,
                    error: e.to_string(),
                    raw: String::new(),
                    content: String::new(),
                    state: FileState::Full,
                });
            }
        }
    }

    if effective_mode == ContextMode::Off || effective_mode == ContextMode::Full {
        let mut used: usize = 0;
        let mut parts: Vec<String> = Vec::with_capacity(items.len());
        for it in &items {
            if !it.readable {
                parts.push(format!(
                    "\n--- FILE: {} (unreadable: {}) ---",
                    it.abs_display, it.error
                ));
                continue;
            }
            let room = opts.max_file_chars.saturating_sub(used);
            if room == 0 {
                stats.files_truncated += 1;
                parts.push(format!(
                    "\n--- {} (omitted: size cap reached) ---",
                    it.abs_display
                ));
                continue;
            }
            let raw_len = char_len(&it.raw);
            let (txt, note) = if raw_len > room {
                stats.files_truncated += 1;
                (slice_chars_prefix(&it.raw, room), "\n[... truncated ...]")
            } else {
                stats.files_full += 1;
                (it.raw.as_str(), "")
            };
            used += char_len(txt);
            parts.push(format!("\n--- FILE: {} ---\n{txt}{note}", it.abs_display));
        }
        stats.packed_chars = used;
        stats.saved_chars = stats.raw_chars.saturating_sub(stats.packed_chars);
        stats.saved_pct = rounded_pct(stats.saved_chars, stats.raw_chars);
        return PackRestResult {
            text: format!("\n\nContext files:{}", parts.join("\n")),
            stats,
        };
    }

    match effective_mode {
        ContextMode::Outline => {
            for it in &mut items {
                if !it.readable {
                    continue;
                }
                let out =
                    extract_outline(&it.raw, &it.abs_display, &ExtractOutlineOptions::default());
                if out.outlined {
                    it.content = out.text;
                    it.state = FileState::Outline;
                }
            }
            if total_content_chars(&items) > opts.max_file_chars {
                apply_fair_cap(&mut items, opts.max_file_chars, &query_identifiers);
            }
        }
        ContextMode::Compact => {
            apply_compact_all(&mut items);
            if total_content_chars(&items) > opts.max_file_chars {
                outline_largest_until(&mut items, opts.max_file_chars, 2500, 6000);
            }
            if total_content_chars(&items) > opts.max_file_chars {
                apply_fair_cap(&mut items, opts.max_file_chars, &query_identifiers);
            }
        }
        ContextMode::Auto => {
            let tier_budget = tier_file_budget(opts.tier);
            let mut eff_threshold = opts.threshold_chars.unwrap_or(tier_budget.threshold_chars);
            let mut eff_target = opts
                .max_file_chars
                .min(opts.target_chars.unwrap_or(tier_budget.target_chars));
            if opts.force_tight {
                eff_threshold = eff_threshold.min(6000);
                let quarter = opts.max_file_chars / 4;
                eff_target = eff_target.min(quarter).clamp(12_000, 24_000);
            }
            if stats.raw_chars > eff_threshold || stats.raw_chars > opts.max_file_chars {
                apply_compact_all(&mut items);
                if total_content_chars(&items) > eff_target {
                    outline_largest_until(
                        &mut items,
                        eff_target,
                        if opts.force_tight { 2500 } else { 4000 },
                        if opts.force_tight { 3500 } else { 6000 },
                    );
                }
                let cap = if opts.force_tight {
                    opts.max_file_chars.min(eff_target)
                } else {
                    opts.max_file_chars
                };
                if total_content_chars(&items) > cap {
                    apply_fair_cap(&mut items, cap, &query_identifiers);
                }
            }
        }
        ContextMode::Full | ContextMode::Off => {}
    }

    let mut parts: Vec<String> = Vec::with_capacity(items.len());
    let mut packed_chars: usize = 0;
    for it in &items {
        if !it.readable {
            parts.push(format!(
                "\n--- FILE: {} (unreadable: {}) ---",
                it.abs_display, it.error
            ));
            continue;
        }
        packed_chars += char_len(&it.content);
        match it.state {
            FileState::Full => stats.files_full += 1,
            FileState::Compact => stats.files_compacted += 1,
            FileState::Outline => stats.files_outlined += 1,
            FileState::Truncated => stats.files_truncated += 1,
        }
        parts.push(format!(
            "\n--- FILE: {}{} ---\n{}",
            it.abs_display,
            it.state.tag(),
            it.content
        ));
    }

    stats.packed_chars = packed_chars;
    stats.saved_chars = stats.raw_chars.saturating_sub(stats.packed_chars);
    stats.saved_pct = rounded_pct(stats.saved_chars, stats.raw_chars);

    let mut header = "\n\nContext files:".to_string();
    if stats.saved_chars > 0
        || stats.files_outlined > 0
        || stats.files_compacted > 0
        || stats.files_truncated > 0
    {
        let tight_suffix = if opts.force_tight { "/tight" } else { "" };
        header.push_str(&format!(
            "\n[context-pack: mode={}{tight_suffix}, {} -> {} chars (-{}%), full={}, compact={}, outline={}; pass file_context_mode=\"full\" for raw]",
            effective_mode.as_str(),
            stats.raw_chars,
            stats.packed_chars,
            stats.saved_pct,
            stats.files_full,
            stats.files_compacted,
            stats.files_outlined
        ));
    }

    let one_hop = if opts.include_one_hop_symbols && effective_mode == ContextMode::Auto {
        build_one_hop_symbol_block(&OneHopSymbolOptions::new(opts.file_paths, opts.cwd))
    } else {
        String::new()
    };

    let mut text = format!("{header}{}", parts.join("\n"));
    if !one_hop.is_empty() {
        text.push_str("\n\n");
        text.push_str(&one_hop);
    }

    PackRestResult { text, stats }
}

#[derive(Debug, Clone)]
pub struct AcpFileContextOptions<'a> {
    pub file_paths: &'a [String],
    pub cwd: &'a Path,
    pub mode: ContextMode,
    pub tier: &'a str,
    pub engine_name: &'a str,
    pub max_total_chars: Option<usize>,
    pub large_file_threshold_chars: usize,
}

impl<'a> AcpFileContextOptions<'a> {
    pub fn new(file_paths: &'a [String], cwd: &'a Path) -> Self {
        Self {
            file_paths,
            cwd,
            mode: ContextMode::Auto,
            tier: "auto",
            engine_name: "",
            max_total_chars: None,
            large_file_threshold_chars: 10_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpFileContextStats {
    pub mode: String,
    pub tier: String,
    pub engine_name: String,
    pub files: usize,
    pub outlined_files: usize,
    pub raw_chars: usize,
    pub packed_chars: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpFileContextResult {
    pub text: String,
    pub stats: AcpFileContextStats,
}

/// Build ACP file index annotations with budget-capped `@L` outlines for large files.
pub fn build_acp_file_context(opts: &AcpFileContextOptions<'_>) -> AcpFileContextResult {
    let effective_mode = opts.mode;
    let mut stats = AcpFileContextStats {
        mode: effective_mode.as_str().to_string(),
        tier: opts.tier.to_string(),
        engine_name: opts.engine_name.to_string(),
        files: opts.file_paths.len(),
        outlined_files: 0,
        raw_chars: 0,
        packed_chars: 0,
    };

    if opts.file_paths.is_empty() {
        return AcpFileContextResult {
            text: String::new(),
            stats,
        };
    }

    let cwd_display = opts.cwd.to_string_lossy();
    if effective_mode == ContextMode::Off || effective_mode == ContextMode::Full {
        let legacy = format!(
            "\n\nRelevant files (relative to {cwd_display}):\n{}",
            opts.file_paths
                .iter()
                .map(|f| format!("- {f}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        stats.packed_chars = char_len(&legacy);
        return AcpFileContextResult {
            text: legacy,
            stats,
        };
    }

    let eng_lc = opts.engine_name.to_lowercase();
    let budget = match opts.max_total_chars {
        Some(v) if v > 0 => v,
        _ => {
            if eng_lc == "dirac" {
                2500
            } else {
                4500
            }
        }
    };
    let threshold = if effective_mode == ContextMode::Outline {
        2500
    } else {
        opts.large_file_threshold_chars
    };
    let mut remaining = budget;
    let mut lines: Vec<String> = Vec::with_capacity(opts.file_paths.len());

    for fp in opts.file_paths {
        let abs = resolve_from(opts.cwd, fp);
        let meta = match fs::metadata(&abs) {
            Ok(m) if m.is_file() => m,
            _ => {
                lines.push(format!("- {fp}"));
                continue;
            }
        };

        let kb = (meta.len() as f64) / 1024.0;
        let raw = match fs::read_to_string(&abs) {
            Ok(r) => r,
            Err(_) => {
                lines.push(format!("- {fp} ({kb:.1} KB)"));
                continue;
            }
        };

        let raw_len = char_len(&raw);
        stats.raw_chars += raw_len;
        let line_count = split_lines_crlf(&raw).len();
        lines.push(format!("- {fp} ({line_count} lines, {kb:.1} KB)"));

        if raw_len >= threshold && remaining >= 400 {
            let abs_str = abs.to_string_lossy();
            let out = extract_outline(
                &raw,
                &abs_str,
                &ExtractOutlineOptions {
                    max_chars: remaining.min(1800),
                    max_entries: 45,
                    small_file_chars: 1,
                },
            );
            if out.outlined && !out.text.is_empty() {
                let indented = out
                    .text
                    .split('\n')
                    .map(|l| format!("  {l}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let indented_len = char_len(&indented);
                if indented_len <= remaining {
                    lines.push(indented);
                    remaining -= indented_len;
                    stats.outlined_files += 1;
                    stats.packed_chars += indented_len;
                } else if remaining >= 400 {
                    let clip_len = remaining.saturating_sub(30).max(200);
                    let clipped = slice_chars_prefix(&out.text, clip_len);
                    let indented_clipped = clipped
                        .split('\n')
                        .map(|l| format!("  {l}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    stats.packed_chars += char_len(&indented_clipped);
                    lines.push(indented_clipped);
                    remaining = 0;
                    stats.outlined_files += 1;
                }
            }
        }
    }

    let mut text = format!(
        "\n\nRelevant files (relative to {cwd_display}):\n{}",
        lines.join("\n")
    );
    if stats.outlined_files > 0 {
        text.push_str("\n[Context hint: read only needed line ranges (@L) for large files instead of full dumps; keep shell outputs bounded with head/tail/filters.]");
    }
    if effective_mode == ContextMode::Auto && (eng_lc == "freebuff" || eng_lc == "perch") {
        let mut sym_opts = OneHopSymbolOptions::new(opts.file_paths, opts.cwd);
        sym_opts.max_total_chars = 2500;
        let one_hop = build_one_hop_symbol_block(&sym_opts);
        if !one_hop.is_empty() {
            text.push_str("\n\n");
            text.push_str(&one_hop);
        }
    }

    AcpFileContextResult { text, stats }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HandoffAttempt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HandoffContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<Vec<HandoffAttempt>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_output: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy)]
pub struct CompressHandoffOptions {
    pub max_git_status_lines: usize,
    pub max_error_chars: usize,
    pub max_attempts: usize,
    pub max_tools: usize,
    pub max_tail_chars: usize,
}

impl Default for CompressHandoffOptions {
    fn default() -> Self {
        Self {
            max_git_status_lines: 30,
            max_error_chars: 240,
            max_attempts: 6,
            max_tools: 40,
            max_tail_chars: 1500,
        }
    }
}

fn collapse_duplicate_tools(tools: &[String], max_tools: usize) -> Vec<String> {
    if tools.is_empty() || max_tools == 0 {
        return Vec::new();
    }
    let mut collapsed: Vec<(String, usize)> = Vec::new();
    for raw in tools {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if let Some((last_name, count)) = collapsed.last_mut() {
            if last_name == t {
                *count += 1;
                continue;
            }
        }
        collapsed.push((t.to_string(), 1));
    }
    let formatted: Vec<String> = collapsed
        .into_iter()
        .map(|(name, count)| {
            if count > 1 {
                format!("{name} ×{count}")
            } else {
                name
            }
        })
        .collect();
    if formatted.len() > max_tools {
        formatted[formatted.len() - max_tools..].to_vec()
    } else {
        formatted
    }
}

fn truncate_ellipsis(s: &str, max_chars: usize) -> String {
    if char_len(s) <= max_chars {
        return s.to_string();
    }
    let prefix = slice_chars_prefix(s, max_chars.saturating_sub(1));
    format!("{prefix}…")
}

/// Compress handoff context via run-length tool deduplication, capped git status, and truncated errors.
pub fn compress_handoff_context(
    handoff: &HandoffContext,
    opts: &CompressHandoffOptions,
) -> HandoffContext {
    let mut out = handoff.clone();
    if let Some(err) = &out.error {
        out.error = Some(truncate_ellipsis(err, opts.max_error_chars));
    }
    if let Some(tools) = &out.tools {
        out.tools = Some(collapse_duplicate_tools(tools, opts.max_tools));
    }
    if let Some(git_status) = &out.git_status {
        if !git_status.trim().is_empty() {
            let g_lines = split_lines_crlf(git_status);
            if g_lines.len() > opts.max_git_status_lines {
                let extra = g_lines.len() - opts.max_git_status_lines;
                let kept = g_lines[..opts.max_git_status_lines].join("\n");
                out.git_status = Some(format!("{kept}\n... (+{extra} more files)"));
            }
        }
    }
    if let Some(attempts) = &out.attempts {
        let start = attempts.len().saturating_sub(opts.max_attempts);
        out.attempts = Some(
            attempts[start..]
                .iter()
                .map(|a| {
                    let mut copy = a.clone();
                    if let Some(err) = &copy.error {
                        copy.error = Some(truncate_ellipsis(err, opts.max_error_chars));
                    }
                    copy
                })
                .collect(),
        );
    }
    if let Some(last_output) = &out.last_output {
        if char_len(last_output) > opts.max_tail_chars {
            out.last_output =
                Some(slice_chars_suffix(last_output, opts.max_tail_chars).to_string());
        }
    }
    out
}

/// Return true if file count >= `min_files` or any readable file is >= `min_bytes`.
pub fn has_large_context_files(
    file_paths: &[String],
    cwd: &Path,
    min_files: usize,
    min_bytes: u64,
) -> bool {
    if file_paths.is_empty() {
        return false;
    }
    if file_paths.len() >= min_files {
        return true;
    }
    for fp in file_paths {
        let abs = resolve_from(cwd, fp);
        if let Ok(meta) = fs::metadata(&abs) {
            if meta.is_file() && meta.len() >= min_bytes {
                return true;
            }
        }
    }
    false
}
