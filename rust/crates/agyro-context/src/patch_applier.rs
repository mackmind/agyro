use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::context_pack::{char_len, slice_chars_prefix, split_lines_crlf};
use crate::path_util::{home_dir, is_inside_dir, norm_compare_str, resolve_from};

pub const REST_PATCH_INSTRUCTIONS: &str = "\
Return edits strictly as SEARCH/REPLACE blocks using this exact format (no commentary inside blocks):
FILE: relative/path/to/file.ext
<<<<<<< SEARCH
exact lines to replace (leave empty to create a new file)
=======
replacement lines
>>>>>>> REPLACE
Zwracaj zmiany jako bloki SEARCH/REPLACE ze względną ścieżką FILE:. Pusty SEARCH tworzy nowy plik.";

const SEARCH_MARKER: &str = "<<<<<<< SEARCH";
const DIVIDER_MARKER: &str = "=======";
const REPLACE_MARKER: &str = ">>>>>>> REPLACE";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchBlock {
    pub file: String,
    pub search: String,
    pub replace: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedBlock {
    pub file: String,
    pub reason: String,
    pub search_preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyPatchResult {
    pub ok: bool,
    pub applied_files: Vec<String>,
    pub failed_blocks: Vec<FailedBlock>,
}

pub type DecideFileFn<'a> = dyn Fn(&str) -> Result<(), String> + 'a;

pub struct ApplyPatchOptions<'a> {
    pub blocks: &'a [PatchBlock],
    pub cwd: &'a Path,
    pub allow_protected: bool,
    pub blocked_write_paths: &'a [String],
    pub decide_file_fn: Option<&'a DecideFileFn<'a>>,
}

impl<'a> ApplyPatchOptions<'a> {
    pub fn new(blocks: &'a [PatchBlock], cwd: &'a Path) -> Self {
        Self {
            blocks,
            cwd,
            allow_protected: false,
            blocked_write_paths: &[],
            decide_file_fn: None,
        }
    }
}

fn clean_file_path(raw: &str) -> String {
    let mut p = raw.trim();
    if p.len() >= 2
        && ((p.starts_with('`') && p.ends_with('`'))
            || (p.starts_with('"') && p.ends_with('"'))
            || (p.starts_with('\'') && p.ends_with('\'')))
    {
        p = p[1..p.len() - 1].trim();
    }
    p.to_string()
}

fn parse_file_header(trimmed: &str) -> Option<String> {
    let rest = trimmed.strip_prefix("FILE:")?;
    let cleaned = clean_file_path(rest);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParseState {
    Idle,
    Search,
    Replace,
}

/// Parse `FILE:` + `<<<<<<< SEARCH` / `=======` / `>>>>>>> REPLACE` blocks from LLM output.
pub fn parse_patch_blocks(text: &str) -> Vec<PatchBlock> {
    if text.is_empty() {
        return Vec::new();
    }

    let mut blocks = Vec::new();
    let mut current_file: Option<String> = None;
    let mut state = ParseState::Idle;
    let mut search_lines: Vec<&str> = Vec::new();
    let mut replace_lines: Vec<&str> = Vec::new();

    for line in split_lines_crlf(text) {
        let trimmed = line.trim();
        match state {
            ParseState::Idle => {
                if let Some(f) = parse_file_header(trimmed) {
                    current_file = Some(f);
                    continue;
                }
                if trimmed == SEARCH_MARKER {
                    if current_file.is_some() {
                        state = ParseState::Search;
                        search_lines.clear();
                        replace_lines.clear();
                    }
                    continue;
                }
            }
            ParseState::Search => {
                if trimmed == DIVIDER_MARKER {
                    state = ParseState::Replace;
                    continue;
                }
                search_lines.push(line);
            }
            ParseState::Replace => {
                if trimmed == REPLACE_MARKER {
                    if let Some(file) = &current_file {
                        blocks.push(PatchBlock {
                            file: file.clone(),
                            search: search_lines.join("\n"),
                            replace: replace_lines.join("\n"),
                        });
                    }
                    state = ParseState::Idle;
                    search_lines.clear();
                    replace_lines.clear();
                    continue;
                }
                replace_lines.push(line);
            }
        }
    }

    blocks
}

fn expand_blocked_path(bp: &str) -> String {
    let s = bp.trim();
    if s.is_empty() {
        return String::new();
    }
    let expanded = if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix(r"~\")) {
        match home_dir() {
            Some(home) => home.join(rest),
            None => PathBuf::from(s),
        }
    } else {
        PathBuf::from(s)
    };
    norm_compare_str(&expanded)
}

fn is_blocked_path(abs_target: &Path, blocked_write_paths: &[String]) -> bool {
    if blocked_write_paths.is_empty() {
        return false;
    }
    let target_norm = norm_compare_str(abs_target);
    for bp in blocked_write_paths {
        let norm = expand_blocked_path(bp);
        if norm.is_empty() {
            continue;
        }
        if target_norm == norm {
            return true;
        }
        if target_norm.starts_with(&norm) && target_norm.as_bytes().get(norm.len()) == Some(&b'/') {
            return true;
        }
    }
    false
}

fn detect_eol(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn normalize_line_trailing(line: &str) -> &str {
    line.trim_end_matches([' ', '\t'])
}

fn leading_ws(line: &str) -> &str {
    let end = line
        .bytes()
        .position(|b| b != b' ' && b != b'\t')
        .unwrap_or(line.len());
    &line[..end]
}

fn min_indent_of(lines: &[&str]) -> usize {
    let mut min = usize::MAX;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let len = leading_ws(line).len();
        if len < min {
            min = len;
        }
    }
    if min == usize::MAX {
        0
    } else {
        min
    }
}

fn indent_prefix_of<'a>(lines: &[&'a str]) -> &'a str {
    let mut min = usize::MAX;
    let mut prefix = "";
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let ws = leading_ws(line);
        if ws.len() < min {
            min = ws.len();
            prefix = ws;
        }
    }
    prefix
}

fn strip_indent<'a>(lines: &[&'a str], count: usize) -> Vec<&'a str> {
    lines
        .iter()
        .map(|l| {
            if l.trim().is_empty() {
                ""
            } else if l.len() >= count && l.is_char_boundary(count) {
                &l[count..]
            } else {
                l.trim_start()
            }
        })
        .collect()
}

fn apply_single_block(content: Option<&str>, block: &PatchBlock) -> Result<String, &'static str> {
    let search = block.search.as_str();
    let replace = block.replace.as_str();

    // Empty search creates a new file only when it does not exist.
    if search.is_empty() {
        return if content.is_some() {
            Err("file_already_exists_for_empty_search")
        } else {
            Ok(replace.to_string())
        };
    }

    let Some(content) = content else {
        return Err("file_not_found");
    };

    // Tier 1: exact substring match.
    if let Some(exact_idx) = content.find(search) {
        let mut out = String::with_capacity(content.len() + replace.len());
        out.push_str(&content[..exact_idx]);
        out.push_str(replace);
        out.push_str(&content[exact_idx + search.len()..]);
        return Ok(out);
    }

    let eol = detect_eol(content);
    let content_lines = split_lines_crlf(content);
    let search_lines = split_lines_crlf(search);
    let replace_lines = split_lines_crlf(replace);
    let win_len = search_lines.len();

    // Tier 2: line-normalized match (CRLF/LF normalized + trailing whitespace stripped).
    if win_len > 0 && win_len <= content_lines.len() {
        let norm_search: Vec<&str> = search_lines
            .iter()
            .map(|l| normalize_line_trailing(l))
            .collect();
        let norm_content: Vec<&str> = content_lines
            .iter()
            .map(|l| normalize_line_trailing(l))
            .collect();
        for i in 0..=(norm_content.len() - win_len) {
            if norm_content[i..i + win_len] == norm_search[..] {
                let mut next = Vec::with_capacity(content_lines.len() + replace_lines.len());
                next.extend_from_slice(&content_lines[..i]);
                next.extend_from_slice(&replace_lines);
                next.extend_from_slice(&content_lines[i + win_len..]);
                return Ok(next.join(eol));
            }
        }
    }

    // Tier 3: indentation-relative match (preserves target base indentation & EOL).
    if win_len > 0 && win_len <= content_lines.len() {
        let search_base = min_indent_of(&search_lines);
        let rel_search: Vec<&str> = strip_indent(&search_lines, search_base)
            .into_iter()
            .map(normalize_line_trailing)
            .collect();
        let replace_base = min_indent_of(&replace_lines);
        let rel_replace = strip_indent(&replace_lines, replace_base);

        for i in 0..=(content_lines.len() - win_len) {
            let window = &content_lines[i..i + win_len];
            let target_base = min_indent_of(window);
            let rel_window: Vec<&str> = strip_indent(window, target_base)
                .into_iter()
                .map(normalize_line_trailing)
                .collect();
            if rel_window == rel_search {
                let target_prefix = indent_prefix_of(window);
                let reindented: Vec<String> = rel_replace
                    .iter()
                    .map(|l| {
                        if l.trim().is_empty() {
                            String::new()
                        } else {
                            format!("{target_prefix}{l}")
                        }
                    })
                    .collect();
                let mut next: Vec<&str> =
                    Vec::with_capacity(content_lines.len() + reindented.len());
                next.extend_from_slice(&content_lines[..i]);
                for r in &reindented {
                    next.push(r.as_str());
                }
                next.extend_from_slice(&content_lines[i + win_len..]);
                return Ok(next.join(eol));
            }
        }
    }

    Err("search_block_not_found")
}

fn make_preview(search: &str) -> String {
    let flat = search.replace("\r\n", "\\n").replace('\n', "\\n");
    if char_len(&flat) > 120 {
        format!("{}...", slice_chars_prefix(&flat, 117))
    } else {
        flat
    }
}

struct FileEntry<'a> {
    abs_target: PathBuf,
    rel_file: String,
    blocks: Vec<&'a PatchBlock>,
}

/// Validate and apply SEARCH/REPLACE blocks atomically per file with 3-tier matching,
/// path-traversal protection, `blocked_write_paths`, and optional policy callback.
pub fn apply_patch_blocks(opts: &ApplyPatchOptions<'_>) -> ApplyPatchResult {
    let mut applied_files = Vec::new();
    let mut failed_blocks = Vec::new();

    if opts.blocks.is_empty() {
        return ApplyPatchResult {
            ok: false,
            applied_files,
            failed_blocks,
        };
    }

    let abs_cwd = resolve_from(opts.cwd, ".");
    let mut by_file: Vec<FileEntry<'_>> = Vec::new();
    let mut index_map: HashMap<String, usize> = HashMap::new();

    for block in opts.blocks {
        let file = block.file.trim();
        if file.is_empty() {
            failed_blocks.push(FailedBlock {
                file: String::new(),
                reason: "missing_file_path".to_string(),
                search_preview: make_preview(&block.search),
            });
            continue;
        }

        let abs_target = resolve_from(&abs_cwd, file);
        if !is_inside_dir(&abs_target, &abs_cwd) {
            failed_blocks.push(FailedBlock {
                file: file.to_string(),
                reason: "path_traversal_blocked".to_string(),
                search_preview: make_preview(&block.search),
            });
            continue;
        }

        if !opts.allow_protected && is_blocked_path(&abs_target, opts.blocked_write_paths) {
            failed_blocks.push(FailedBlock {
                file: file.to_string(),
                reason: "protected_path_blocked".to_string(),
                search_preview: make_preview(&block.search),
            });
            continue;
        }

        if let Some(decide) = opts.decide_file_fn {
            let abs_str = abs_target.to_string_lossy();
            if let Err(msg) = decide(&abs_str) {
                let detail = if msg.is_empty() { "deny" } else { msg.as_str() };
                failed_blocks.push(FailedBlock {
                    file: file.to_string(),
                    reason: format!("policy_rejected:{detail}"),
                    search_preview: make_preview(&block.search),
                });
                continue;
            }
        }

        let key = norm_compare_str(&abs_target);
        if let Some(&idx) = index_map.get(&key) {
            by_file[idx].blocks.push(block);
        } else {
            let idx = by_file.len();
            index_map.insert(key, idx);
            by_file.push(FileEntry {
                abs_target,
                rel_file: file.to_string(),
                blocks: vec![block],
            });
        }
    }

    for entry in by_file {
        let content = if entry.abs_target.exists() {
            match fs::read_to_string(&entry.abs_target) {
                Ok(c) => Some(c),
                Err(err) => {
                    let msg = err.to_string();
                    for b in entry.blocks {
                        failed_blocks.push(FailedBlock {
                            file: entry.rel_file.clone(),
                            reason: format!("read_error:{msg}"),
                            search_preview: make_preview(&b.search),
                        });
                    }
                    continue;
                }
            }
        } else {
            None
        };

        let mut file_failed = false;
        let mut next_content = content;
        for b in &entry.blocks {
            match apply_single_block(next_content.as_deref(), b) {
                Ok(updated) => next_content = Some(updated),
                Err(reason) => {
                    file_failed = true;
                    failed_blocks.push(FailedBlock {
                        file: entry.rel_file.clone(),
                        reason: reason.to_string(),
                        search_preview: make_preview(&b.search),
                    });
                    break;
                }
            }
        }

        if file_failed {
            continue;
        }

        let Some(final_content) = next_content else {
            continue;
        };

        if let Some(parent) = entry.abs_target.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                failed_blocks.push(FailedBlock {
                    file: entry.rel_file,
                    reason: format!("write_error:{err}"),
                    search_preview: make_preview(
                        entry
                            .blocks
                            .first()
                            .map(|b| b.search.as_str())
                            .unwrap_or(""),
                    ),
                });
                continue;
            }
        }

        match fs::write(&entry.abs_target, final_content) {
            Ok(()) => applied_files.push(entry.rel_file),
            Err(err) => failed_blocks.push(FailedBlock {
                file: entry.rel_file,
                reason: format!("write_error:{err}"),
                search_preview: make_preview(
                    entry
                        .blocks
                        .first()
                        .map(|b| b.search.as_str())
                        .unwrap_or(""),
                ),
            }),
        }
    }

    ApplyPatchResult {
        ok: failed_blocks.is_empty() && !applied_files.is_empty(),
        applied_files,
        failed_blocks,
    }
}
