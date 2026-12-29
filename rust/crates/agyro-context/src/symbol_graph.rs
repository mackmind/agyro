use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rayon::prelude::*;
use regex::Regex;

use crate::context_pack::{char_len, extract_outline, slice_chars_prefix, ExtractOutlineOptions};
use crate::path_util::{
    ext_lower, lexical_normalize, norm_key, relative_components, relative_slash, resolve_from,
};

const SKIP_DIRS: &[&str] = &["node_modules", ".git", "target", "dist"];
const JS_EXTS: &[&str] = &[
    ".js",
    ".mjs",
    ".cjs",
    ".ts",
    ".tsx",
    ".jsx",
    "/index.js",
    "/index.mjs",
    "/index.ts",
    "/index.tsx",
];
const HEADING: &str = "## Imported Local Signatures (1-hop, read-only)";

fn compile_cached<'a>(cell: &'a OnceLock<Option<Regex>>, pattern: &str) -> Option<&'a Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

fn is_inside_cwd_clean(abs_target: &Path, abs_cwd: &Path) -> bool {
    let Some(parts) = relative_components(abs_cwd, abs_target) else {
        return false;
    };
    if parts.is_empty() {
        return false;
    }
    !parts.iter().any(|seg| SKIP_DIRS.contains(&seg.as_str()))
}

fn existing_file(candidate: &Path, abs_cwd: &Path) -> Option<PathBuf> {
    let norm = lexical_normalize(candidate);
    if !is_inside_cwd_clean(&norm, abs_cwd) {
        return None;
    }
    match fs::metadata(&norm) {
        Ok(m) if m.is_file() => Some(norm),
        _ => None,
    }
}

fn resolve_js_import(spec: &str, from_file: &Path, abs_cwd: &Path) -> Option<PathBuf> {
    if !spec.starts_with("./") && !spec.starts_with("../") {
        return None;
    }
    let parent = from_file.parent()?;
    let base = resolve_from(parent, spec);
    if let Some(hit) = existing_file(&base, abs_cwd) {
        return Some(hit);
    }
    let base_str = base.to_string_lossy();
    for ext in JS_EXTS {
        let candidate = PathBuf::from(format!("{base_str}{ext}"));
        if let Some(hit) = existing_file(&candidate, abs_cwd) {
            return Some(hit);
        }
    }
    None
}

fn resolve_py_import(
    dots: &str,
    module_name: &str,
    from_file: &Path,
    abs_cwd: &Path,
) -> Option<PathBuf> {
    let mut base_dir = if !dots.is_empty() {
        let mut dir = from_file.parent()?.to_path_buf();
        for _ in 1..dots.len() {
            dir = dir.parent()?.to_path_buf();
        }
        dir
    } else {
        abs_cwd.to_path_buf()
    };

    if !module_name.is_empty() {
        for seg in module_name.split('.') {
            if !seg.is_empty() {
                base_dir.push(seg);
            }
        }
        let py_file = PathBuf::from(format!("{}.py", base_dir.to_string_lossy()));
        if let Some(hit) = existing_file(&py_file, abs_cwd) {
            return Some(hit);
        }
    }
    let init_file = base_dir.join("__init__.py");
    existing_file(&init_file, abs_cwd)
}

fn resolve_rust_mod(name: &str, from_file: &Path, abs_cwd: &Path) -> Option<PathBuf> {
    let dir = from_file.parent()?;
    let candidates = [
        dir.join(format!("{name}.rs")),
        dir.join(name).join("mod.rs"),
        abs_cwd.join("src").join(format!("{name}.rs")),
        abs_cwd.join("src").join(name).join("mod.rs"),
    ];
    for c in &candidates {
        if let Some(hit) = existing_file(c, abs_cwd) {
            return Some(hit);
        }
    }
    None
}

fn resolve_go_import(spec: &str, from_file: &Path, abs_cwd: &Path) -> Option<PathBuf> {
    if !spec.starts_with("./") && !spec.starts_with("../") {
        return None;
    }
    let parent = from_file.parent()?;
    let dir = resolve_from(parent, spec);
    if !is_inside_cwd_clean(&dir, abs_cwd) {
        return None;
    }
    let entries = fs::read_dir(&dir).ok()?;
    let mut go_files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            name.ends_with(".go") && !name.ends_with("_test.go")
        })
        .collect();
    go_files.sort();
    go_files.into_iter().next()
}

fn resolve_gd_import(res_path: &str, abs_cwd: &Path) -> Option<PathBuf> {
    let rel = res_path.strip_prefix("res://")?;
    let mut candidate = abs_cwd.to_path_buf();
    for seg in rel.split('/') {
        if !seg.is_empty() {
            candidate.push(seg);
        }
    }
    existing_file(&candidate, abs_cwd)
}

fn extract_neighbor_paths(abs_file: &Path, raw: &str, abs_cwd: &Path) -> Vec<PathBuf> {
    static JS_FROM: OnceLock<Option<Regex>> = OnceLock::new();
    static JS_REQ: OnceLock<Option<Regex>> = OnceLock::new();
    static JS_DYN: OnceLock<Option<Regex>> = OnceLock::new();
    static PY_FROM: OnceLock<Option<Regex>> = OnceLock::new();
    static RS_MOD: OnceLock<Option<Regex>> = OnceLock::new();
    static RS_USE: OnceLock<Option<Regex>> = OnceLock::new();
    static GO_BLK: OnceLock<Option<Regex>> = OnceLock::new();
    static GO_STR: OnceLock<Option<Regex>> = OnceLock::new();
    static GD_IMP: OnceLock<Option<Regex>> = OnceLock::new();

    let ext = ext_lower(&abs_file.to_string_lossy());
    let mut found = Vec::new();

    match ext.as_str() {
        ".js" | ".mjs" | ".cjs" | ".ts" | ".tsx" | ".jsx" => {
            let regexes = [
                compile_cached(
                    &JS_FROM,
                    r#"\b(?:import|export)\s+(?:(?s:.*?)\s+from\s+)?['"]([^'"]+)['"]"#,
                ),
                compile_cached(&JS_REQ, r#"\brequire\s*\(\s*['"]([^'"]+)['"]\s*\)"#),
                compile_cached(&JS_DYN, r#"\bimport\s*\(\s*['"]([^'"]+)['"]\s*\)"#),
            ];
            for re in regexes.into_iter().flatten() {
                for caps in re.captures_iter(raw) {
                    if let Some(spec) = caps.get(1).map(|m| m.as_str()) {
                        if let Some(hit) = resolve_js_import(spec, abs_file, abs_cwd) {
                            found.push(hit);
                        }
                    }
                }
            }
        }
        ".py" | ".pyi" => {
            if let Some(re) =
                compile_cached(&PY_FROM, r"(?m)^\s*from\s+(\.*)([A-Za-z0-9_.]*)\s+import\b")
            {
                for caps in re.captures_iter(raw) {
                    let dots = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                    let mod_name = caps.get(2).map(|m| m.as_str()).unwrap_or("");
                    if let Some(hit) = resolve_py_import(dots, mod_name, abs_file, abs_cwd) {
                        found.push(hit);
                    }
                }
            }
        }
        ".rs" => {
            if let Some(re) = compile_cached(
                &RS_MOD,
                r"(?m)^\s*(?:pub(?:\([^)]+\))?\s+)?mod\s+([A-Za-z_]\w*)\s*;",
            ) {
                for caps in re.captures_iter(raw) {
                    if let Some(name) = caps.get(1).map(|m| m.as_str()) {
                        if let Some(hit) = resolve_rust_mod(name, abs_file, abs_cwd) {
                            found.push(hit);
                        }
                    }
                }
            }
            if let Some(re) = compile_cached(
                &RS_USE,
                r"(?m)^\s*(?:pub(?:\([^)]+\))?\s+)?use\s+crate::([A-Za-z_]\w*)",
            ) {
                for caps in re.captures_iter(raw) {
                    if let Some(name) = caps.get(1).map(|m| m.as_str()) {
                        if let Some(hit) = resolve_rust_mod(name, abs_file, abs_cwd) {
                            found.push(hit);
                        }
                    }
                }
            }
        }
        ".go" => {
            if let (Some(blk_re), Some(str_re)) = (
                compile_cached(&GO_BLK, r#"(?m)^\s*import\s+(?:\((?s:.*?)\)|"[^"]+")"#),
                compile_cached(&GO_STR, r#""([^"]+)""#),
            ) {
                for blk in blk_re.find_iter(raw) {
                    for caps in str_re.captures_iter(blk.as_str()) {
                        if let Some(spec) = caps.get(1).map(|m| m.as_str()) {
                            if let Some(hit) = resolve_go_import(spec, abs_file, abs_cwd) {
                                found.push(hit);
                            }
                        }
                    }
                }
            }
        }
        ".gd" => {
            if let Some(re) = compile_cached(
                &GD_IMP,
                r#"(?m)\b(?:preload|load)\s*\(\s*['"](res://[^'"]+)['"]\s*\)|^\s*extends\s+['"](res://[^'"]+)['"]"#,
            ) {
                for caps in re.captures_iter(raw) {
                    let res_path = caps
                        .get(1)
                        .or_else(|| caps.get(2))
                        .map(|m| m.as_str())
                        .unwrap_or("");
                    if let Some(hit) = resolve_gd_import(res_path, abs_cwd) {
                        found.push(hit);
                    }
                }
            }
        }
        _ => {}
    }

    found
}

#[derive(Debug, Clone)]
pub struct OneHopSymbolOptions<'a> {
    pub file_paths: &'a [String],
    pub cwd: &'a Path,
    pub max_total_chars: usize,
    pub max_neighbor_chars: usize,
}

impl<'a> OneHopSymbolOptions<'a> {
    pub fn new(file_paths: &'a [String], cwd: &'a Path) -> Self {
        Self {
            file_paths,
            cwd,
            max_total_chars: 4000,
            max_neighbor_chars: 900,
        }
    }
}

/// Resolve 1-hop local imports across JS/TS, Python, Rust, Go, and GDScript, reading neighbor files
/// in parallel with `rayon` while preserving deterministic output order.
pub fn build_one_hop_symbol_block(opts: &OneHopSymbolOptions<'_>) -> String {
    if opts.file_paths.is_empty() || opts.max_total_chars <= char_len(HEADING) + 10 {
        return String::new();
    }

    let abs_cwd = lexical_normalize(opts.cwd);
    let mut input_keys: HashSet<String> = HashSet::with_capacity(opts.file_paths.len());
    let mut abs_inputs: Vec<PathBuf> = Vec::with_capacity(opts.file_paths.len());

    for fp in opts.file_paths {
        let abs = resolve_from(&abs_cwd, fp);
        input_keys.insert(norm_key(&abs));
        abs_inputs.push(abs);
    }

    let mut neighbor_keys: HashSet<String> = HashSet::new();
    let mut neighbors: Vec<PathBuf> = Vec::new();

    for abs_file in &abs_inputs {
        if !is_inside_cwd_clean(abs_file, &abs_cwd) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(abs_file) else {
            continue;
        };
        for n_abs in extract_neighbor_paths(abs_file, &raw, &abs_cwd) {
            let key = norm_key(&n_abs);
            if input_keys.contains(&key) || !neighbor_keys.insert(key) {
                continue;
            }
            neighbors.push(n_abs);
        }
    }

    if neighbors.is_empty() {
        return String::new();
    }

    // Read neighbor files in parallel while preserving discovery order.
    let loaded: Vec<(PathBuf, Option<String>)> = neighbors
        .into_par_iter()
        .map(|n_abs| {
            let content = fs::read_to_string(&n_abs).ok();
            (n_abs, content)
        })
        .collect();

    let mut parts: Vec<String> = vec![HEADING.to_string()];
    let mut used = char_len(HEADING);

    for (n_abs, maybe_raw) in loaded {
        let Some(raw) = maybe_raw else {
            continue;
        };
        let remaining = opts.max_total_chars.saturating_sub(used + 2);
        if remaining < 80 {
            break;
        }
        let rel = relative_slash(&abs_cwd, &n_abs)
            .unwrap_or_else(|| n_abs.to_string_lossy().replace('\\', "/"));
        let rel_len = char_len(&rel);
        let budget = opts
            .max_neighbor_chars
            .min(remaining.saturating_sub(rel_len + 10));
        if budget < 40 {
            break;
        }
        let abs_str = n_abs.to_string_lossy();
        let out = extract_outline(
            &raw,
            &abs_str,
            &ExtractOutlineOptions {
                max_chars: budget,
                max_entries: 25,
                small_file_chars: 1,
            },
        );
        let body = out.text.trim();
        if body.is_empty() {
            continue;
        }
        let block = format!("\n### {rel}\n{body}");
        let block_len = char_len(&block);
        if used + block_len > opts.max_total_chars {
            let avail = opts.max_total_chars.saturating_sub(used);
            let clipped = slice_chars_prefix(&block, avail);
            if char_len(clipped) > rel_len + 20 {
                parts.push(clipped.to_string());
            }
            break;
        }
        parts.push(block);
        used += block_len;
    }

    if parts.len() > 1 {
        parts.join("\n")
    } else {
        String::new()
    }
}
