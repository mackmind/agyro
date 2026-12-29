use std::path::{Component, Path, PathBuf};

/// Strip Windows verbatim prefix (`\\?\` or `\\?\UNC\`) if present.
pub(crate) fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// Lexically normalize `.` and `..` components without touching the filesystem.
pub(crate) fn lexical_normalize(path: &Path) -> PathBuf {
    let cleaned = strip_verbatim_prefix(path);
    let mut out = PathBuf::new();
    let mut has_root = false;

    for comp in cleaned.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => {
                out.push(comp.as_os_str());
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if can_pop {
                    out.pop();
                } else if !has_root {
                    out.push(comp.as_os_str());
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }

    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Resolve `target` against `base` (like Node's `path.resolve(base, target)`).
pub(crate) fn resolve_from(base: &Path, target: &str) -> PathBuf {
    let target_path = Path::new(target);
    let joined = if target_path.is_absolute() {
        target_path.to_path_buf()
    } else {
        base.join(target_path)
    };
    lexical_normalize(&joined)
}

/// Normalize path string to forward slashes without trailing slash, lowercased on Windows.
pub(crate) fn norm_compare_str(path: &Path) -> String {
    let norm = lexical_normalize(path).to_string_lossy().replace('\\', "/");
    let trimmed = if norm.len() > 1 {
        norm.trim_end_matches('/')
    } else {
        norm.as_str()
    };
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

/// Return true if `abs_target` is strictly inside `abs_base` (matching JS `isInsideDir` / `isInsideCwd`).
pub(crate) fn is_inside_dir(abs_target: &Path, abs_base: &Path) -> bool {
    let rel = match relative_components(abs_base, abs_target) {
        Some(parts) => parts,
        None => return false,
    };
    !rel.is_empty()
}

/// Compute relative normal path components from `abs_base` to `abs_target` if `abs_target` is inside or equal to `abs_base`.
/// Returns `None` if `abs_target` escapes `abs_base` or sits on a different root/drive.
pub(crate) fn relative_components(abs_base: &Path, abs_target: &Path) -> Option<Vec<String>> {
    let base_norm = norm_compare_str(abs_base);
    let target_raw = lexical_normalize(abs_target)
        .to_string_lossy()
        .replace('\\', "/");
    let target_trimmed = if target_raw.len() > 1 {
        target_raw.trim_end_matches('/')
    } else {
        target_raw.as_str()
    };
    let target_cmp = if cfg!(windows) {
        target_trimmed.to_lowercase()
    } else {
        target_trimmed.to_string()
    };

    if target_cmp == base_norm {
        return Some(Vec::new());
    }

    let suffix = if base_norm == "/" {
        target_trimmed.strip_prefix('/')?
    } else if target_cmp.starts_with(&base_norm)
        && target_cmp.as_bytes().get(base_norm.len()) == Some(&b'/')
    {
        &target_trimmed[base_norm.len() + 1..]
    } else {
        return None;
    };

    if suffix.is_empty() {
        return Some(Vec::new());
    }

    let parts: Vec<String> = suffix
        .split('/')
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    if parts.iter().any(|s| s == "..") {
        return None;
    }
    Some(parts)
}

/// Return slash-separated relative path string if `abs_target` is strictly inside `abs_base`.
pub(crate) fn relative_slash(abs_base: &Path, abs_target: &Path) -> Option<String> {
    let parts = relative_components(abs_base, abs_target)?;
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Return a normalized lookup key for deduplicating absolute paths.
pub(crate) fn norm_key(abs_path: &Path) -> String {
    norm_compare_str(abs_path)
}

/// Return the file extension lowercased with leading dot (e.g. `".rs"`), matching Node's `path.extname`.
pub(crate) fn ext_lower(path_str: &str) -> String {
    Path::new(path_str)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

/// Return basename or `"file"` fallback.
pub(crate) fn basename_or_file(path_str: &str) -> String {
    if path_str.is_empty() {
        return "file".to_string();
    }
    Path::new(path_str)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string())
}

/// Return user home directory from environment (`USERPROFILE` or `HOME`).
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}
