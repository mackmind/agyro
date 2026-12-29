//! MCP server profile resolution and creative-intent heuristics.
//!
//! 1:1 parity with `router/mcp-profiles.mjs`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MCP_PROFILES: &[&str] = &[
    "auto", "none", "core", "lsp", "rich", "research", "creative", "rust", "go", "fast",
];
pub const ROUTER_MCP_NAME: &str = "agyro";
pub const ROUTER_MCP_NAMES: &[&str] = &[
    "agyro",
    "agyro_router",
    "agyro_agyro",
    "smart-hybrid-router",
];

pub const CREATIVE_MCP_HINT: &str = "\n\n[MCP Creative aktywne: masz podłączone serwery MCP artcraft (18 aplikacji pakietu ArtCraft — zacznij od craft_list_apps -> craft_find_tools -> craft_describe_tool -> craft_call_tool) oraz forma (3D/CAD). Gdy pasują do zadania, użyj ich zamiast instalować ciężkie lokalne biblioteki.]";
pub const FAST_MCP_HINT: &str = "\n\n[MCP fast aktywne: przy dużych plikach użyj quick_outline -> read_slices oraz batch_search zamiast czytać całe pliki.]";

/// ACP-formatted environment entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpMcpEnvVar {
    pub name: String,
    pub value: String,
}

/// ACP-formatted MCP server definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpMcpServer {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<AcpMcpEnvVar>,
}

/// Input options for [`needs_creative_mcp`].
#[derive(Debug, Clone, Default)]
pub struct CreativeCheckOptions<'a> {
    pub task_description: &'a str,
    pub file_paths: &'a [String],
    pub image_paths: &'a [String],
}

/// Input options for [`build_mcp_servers_for_profile`].
#[derive(Debug, Clone)]
pub struct BuildMcpProfileOptions<'a> {
    pub memory_mode: &'a str,
    pub effective_tier: &'a str,
    pub engine_name: &'a str,
    pub canonical_path: Option<&'a Path>,
    pub task_description: &'a str,
    pub file_paths: &'a [String],
    pub image_paths: &'a [String],
    pub has_large_files: bool,
    pub file_context_mode: &'a str,
    pub advanced_servers: &'a [AcpMcpServer],
}

impl<'a> Default for BuildMcpProfileOptions<'a> {
    fn default() -> Self {
        Self {
            memory_mode: "read_auto",
            effective_tier: "auto",
            engine_name: "",
            canonical_path: None,
            task_description: "",
            file_paths: &[],
            image_paths: &[],
            has_large_files: false,
            file_context_mode: "auto",
            advanced_servers: &[],
        }
    }
}

struct McpRegexes {
    creative_ext: Option<Regex>,
    code_file_ext: Option<Regex>,
    creative_explicit: Option<Regex>,
    creative_noun: Option<Regex>,
    creative_action_verb: Option<Regex>,
    node_bin: Option<Regex>,
    js_ext: Option<Regex>,
}

fn regexes() -> &'static McpRegexes {
    static RE: OnceLock<McpRegexes> = OnceLock::new();
    RE.get_or_init(|| McpRegexes {
        creative_ext: Regex::new(
            r"(?i)\.(png|jpe?g|webp|gif|bmp|tiff?|avif|ico|svg|psd|ai|eps|fig|sketch|xcf|mp4|mov|mkv|webm|avi|wav|mp3|flac|ogg|aac|m4a|lottie|pdf|pptx?|docx?|xlsx?|eml|msg|stl|glb|gltf|step|stp|3mf|obj|blend|fbx|dae|exr|hdr|sbsar)$",
        )
        .ok(),
        code_file_ext: Regex::new(
            r"(?i)\.(?:gd|py|rs|go|ts|tsx|js|jsx|mjs|cjs|cs|cpp|cc|cxx|h|hpp|java|kt|swift|rb|php|sh|ps1|sql|json|yaml|yml|toml|md|txt)$",
        )
        .ok(),
        creative_explicit: Regex::new(
            r"(?i)(?:^|[^\p{L}\p{N}_])(?:artcraft|photocraft|vectorcraft|filmcraft|pdfcraft|effectcraft|anicraft|designcraft|figcraft|wordcraft|soundcraft|deckcraft|cadcraft|gridcraft|texturecraft|materialcraft|solidcraft|mailcraft|craft\s+anything|forma(?:[-\s]3d)?)(?:$|[^\p{L}\p{N}_])|\.(?:png|jpe?g|webp|gif|ico|svg|psd|pdf|pptx?|docx?|xlsx?|mp4|mov|mkv|webm|wav|mp3|flac|stl|glb|gltf|step|stp|3mf|obj|blend)(?:$|[^\p{L}\p{N}_])",
        )
        .ok(),
        creative_noun: Regex::new(
            r"(?i)(?:^|[^\p{L}\p{N}_])(?:ikon[\p{L}]*|icons?|logo|banner\p{L}*|mockup\p{L}*|miniatur\p{L}*|thumbnail\p{L}*|grafik\p{L}*|obraz\p{L}*|zdjęci\p{L}*|retusz\p{L}*|sprite\p{L}*|favicon\p{L}*|plakat\p{L}*|ulotk\p{L}*|wektor\p{L}*|vector\p{L}*|raster\p{L}*|palet\p{L}*|tekstur\p{L}*|texture\p{L}*|materiał\p{L}*|pbr|3d|cad|mesh|blueprint\p{L}*|render\p{L}*|animacj\p{L}*|animation\p{L}*|wideo|video|montaż\p{L}*|klip\p{L}*|audio|dźwięk\p{L}*|podcast\p{L}*|prezentacj\p{L}*|slajd\p{L}*|slides?|arkusz\p{L}*|spreadsheet\p{L}*|pdf|diagram\p{L}*|infografik\p{L}*)(?:$|[^\p{L}\p{N}_])",
        )
        .ok(),
        creative_action_verb: Regex::new(
            r"(?i)(?:^|[^\p{L}\p{N}_])(?:stw[oó]rz|utw[oó]rz|wygeneruj|narysuj|zaprojektuj|wyrenderuj|zmontuj|wyeksportuj|przer[oó]b|wyretuszuj|przygotuj|zr[oó]b|create|generate|design|draw|render|export|compose|retouch|illustrate|model|prepare)(?:$|[^\p{L}\p{N}_])",
        )
        .ok(),
        node_bin: Regex::new(r"(?i)(?:^|[\\/])node(?:\.exe)?$").ok(),
        js_ext: Regex::new(r"(?i)\.(?:m?js|cjs)$").ok(),
    })
}

pub fn default_mcp_canonical_path() -> PathBuf {
    if let Ok(p) = std::env::var("AGYRO_MCP_CANONICAL") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(p) = std::env::var("SMART_ROUTER_MCP_CANONICAL") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = if cfg!(windows) {
        std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default()
    } else {
        std::env::var("HOME").unwrap_or_default()
    };
    PathBuf::from(home)
        .join(".agents")
        .join("mcp.canonical.json")
}

fn is_router_mcp_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    ROUTER_MCP_NAMES.contains(&lower.as_str())
}

fn is_mcp_server_runnable(server: &AcpMcpServer) -> bool {
    let re = regexes();
    let cmd = server.command.as_deref().unwrap_or("");
    let first_arg = server.args.first().map(String::as_str).unwrap_or("");
    let is_node = re.node_bin.as_ref().is_some_and(|r| r.is_match(cmd));
    let is_js = re.js_ext.as_ref().is_some_and(|r| r.is_match(first_arg));
    if is_node && Path::new(first_arg).is_absolute() && is_js {
        return Path::new(first_arg).exists();
    }
    true
}

/// Detect whether a task genuinely needs creative/media/3D MCP servers.
pub fn needs_creative_mcp(opts: &CreativeCheckOptions<'_>) -> bool {
    if !opts.image_paths.is_empty() {
        return true;
    }
    let re = regexes();
    let normalized_paths: Vec<&str> = opts
        .file_paths
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if re
        .creative_ext
        .as_ref()
        .is_some_and(|r| normalized_paths.iter().any(|p| r.is_match(p)))
    {
        return true;
    }
    if opts.task_description.is_empty() {
        return false;
    }
    if re
        .creative_explicit
        .as_ref()
        .is_some_and(|r| r.is_match(opts.task_description))
    {
        return true;
    }
    let code_only_files = !normalized_paths.is_empty()
        && re
            .code_file_ext
            .as_ref()
            .is_some_and(|r| normalized_paths.iter().all(|p| r.is_match(p)));
    if !re
        .creative_noun
        .as_ref()
        .is_some_and(|r| r.is_match(opts.task_description))
    {
        return false;
    }
    if code_only_files {
        return false;
    }
    re.creative_action_verb
        .as_ref()
        .is_some_and(|r| r.is_match(opts.task_description))
}

/// Convert a canonical `mcpServers.<name>` JSON object into an [`AcpMcpServer`].
pub fn to_acp_mcp_server(name: &str, server: &Value) -> AcpMcpServer {
    let command = server
        .get("command")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let args = server
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let env = server
        .get("env")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(k, v)| AcpMcpEnvVar {
                    name: k.clone(),
                    value: match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    },
                })
                .collect()
        })
        .unwrap_or_default();

    AcpMcpServer {
        name: name.to_string(),
        command,
        args,
        env,
    }
}

fn read_canonical(canonical_path: Option<&Path>) -> Option<Value> {
    let owned_default;
    let file = match canonical_path {
        Some(p) => p,
        None => {
            owned_default = default_mcp_canonical_path();
            owned_default.as_path()
        }
    };
    if !file.exists() {
        return None;
    }
    match fs::read_to_string(file) {
        Ok(raw) => match serde_json::from_str::<Value>(raw.trim_start_matches('\u{FEFF}')) {
            Ok(val) => Some(val),
            Err(err) => {
                eprintln!("[router] mcp canonical parse failed: {err}");
                None
            }
        },
        Err(err) => {
            eprintln!("[router] mcp canonical read failed: {err}");
            None
        }
    }
}

fn resolve_profile_list(
    canonical: Option<&Value>,
    profile_name: &str,
    engine_name: &str,
) -> Option<Vec<AcpMcpServer>> {
    let canon = canonical?;
    let listed = canon
        .get("profiles")
        .and_then(|p| p.get(profile_name))
        .and_then(Value::as_array)?;
    let registry = canon.get("mcpServers").and_then(Value::as_object)?;

    let mut out = Vec::new();
    for raw_name in listed {
        let Some(name) = raw_name.as_str() else {
            continue;
        };
        if name.is_empty() || is_router_mcp_name(name) {
            continue;
        }
        // OpenCode has native LSP, so skip serena to avoid duplicating it.
        if name == "serena" && engine_name.eq_ignore_ascii_case("opencode") {
            continue;
        }
        if let Some(server) = registry.get(name) {
            if server.is_object() {
                out.push(to_acp_mcp_server(name, server));
            }
        }
    }
    Some(out)
}

fn dedupe_servers(list: Vec<AcpMcpServer>) -> Vec<AcpMcpServer> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for srv in list {
        let key = srv.name.to_lowercase();
        if key.is_empty() || is_router_mcp_name(&key) || !seen.insert(key) {
            continue;
        }
        out.push(srv);
    }
    out
}

/// Resolve the list of MCP servers to attach to an ACP session for `profile`.
pub fn build_mcp_servers_for_profile(
    profile: &str,
    opts: &BuildMcpProfileOptions<'_>,
) -> Vec<AcpMcpServer> {
    let p = if MCP_PROFILES.contains(&profile) {
        profile
    } else {
        "auto"
    };
    if p == "none" {
        return Vec::new();
    }

    if p == "auto" {
        let base: Vec<AcpMcpServer> = if opts.effective_tier == "advanced" {
            opts.advanced_servers.to_vec()
        } else {
            Vec::new()
        };
        let want_creative = needs_creative_mcp(&CreativeCheckOptions {
            task_description: opts.task_description,
            file_paths: opts.file_paths,
            image_paths: opts.image_paths,
        });
        let want_fast = opts.file_context_mode != "off"
            && opts.has_large_files
            && (opts.effective_tier == "advanced" || opts.effective_tier == "coder");
        if !want_creative && !want_fast {
            return dedupe_servers(base);
        }
        let canonical = read_canonical(opts.canonical_path);
        let mut combined = base;
        if want_creative {
            if let Some(creative) =
                resolve_profile_list(canonical.as_ref(), "creative", opts.engine_name)
            {
                combined.extend(creative);
            }
        }
        if want_fast {
            if let Some(fast) = resolve_profile_list(canonical.as_ref(), "fast", opts.engine_name) {
                combined.extend(fast.into_iter().filter(is_mcp_server_runnable));
            }
        }
        return dedupe_servers(combined);
    }

    let canonical = read_canonical(opts.canonical_path);
    let resolved = resolve_profile_list(canonical.as_ref(), p, opts.engine_name);
    if p == "fast" {
        return dedupe_servers(
            resolved
                .unwrap_or_default()
                .into_iter()
                .filter(is_mcp_server_runnable)
                .collect(),
        );
    }
    match resolved {
        Some(list) => dedupe_servers(list),
        None => dedupe_servers(opts.advanced_servers.to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn creative_detection_avoids_code_false_positives() {
        assert!(!needs_creative_mcp(&CreativeCheckOptions {
            task_description: "Fix texture render shader bug in mesh loader",
            file_paths: &["src/renderer.gd".into(), "src/mesh.py".into()],
            image_paths: &[],
        }));
        assert!(!needs_creative_mcp(&CreativeCheckOptions {
            task_description: "Update audio animation state machine",
            file_paths: &["player.ts".into()],
            image_paths: &[],
        }));
        assert!(needs_creative_mcp(&CreativeCheckOptions {
            task_description: "Wygeneruj ikonę logo dla aplikacji",
            file_paths: &[],
            image_paths: &[],
        }));
        assert!(needs_creative_mcp(&CreativeCheckOptions {
            task_description: "Resize this asset",
            file_paths: &["hero.png".into()],
            image_paths: &[],
        }));
        assert!(needs_creative_mcp(&CreativeCheckOptions {
            task_description: "Use forma to model a gear bracket",
            file_paths: &[],
            image_paths: &[],
        }));
    }

    #[test]
    fn builds_profile_filters_router_and_skips_serena_on_opencode() {
        let tmp = tempfile::tempdir().unwrap();
        let canonical = tmp.path().join("mcp.canonical.json");
        let cfg = json!({
            "mcpServers": {
                "agyro": { "command": "agyro.exe", "args": [] },
                "serena": { "command": "serena", "args": ["start"] },
                "context7": { "command": "npx", "args": ["-y", "@upstash/context7-mcp"], "env": { "FOO": "bar" } },
                "missing_fast": { "command": "node.exe", "args": [tmp.path().join("does-not-exist.mjs").to_string_lossy()] }
            },
            "profiles": {
                "lsp": ["agyro", "serena", "context7"],
                "fast": ["missing_fast", "context7"]
            }
        });
        fs::write(&canonical, serde_json::to_string(&cfg).unwrap()).unwrap();

        let cc = build_mcp_servers_for_profile(
            "lsp",
            &BuildMcpProfileOptions {
                engine_name: "commandcode",
                canonical_path: Some(&canonical),
                ..Default::default()
            },
        );
        let cc_names: Vec<&str> = cc.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(cc_names, vec!["serena", "context7"]);

        let oc = build_mcp_servers_for_profile(
            "lsp",
            &BuildMcpProfileOptions {
                engine_name: "opencode",
                canonical_path: Some(&canonical),
                ..Default::default()
            },
        );
        let oc_names: Vec<&str> = oc.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(oc_names, vec!["context7"]);

        let fast = build_mcp_servers_for_profile(
            "fast",
            &BuildMcpProfileOptions {
                canonical_path: Some(&canonical),
                ..Default::default()
            },
        );
        let fast_names: Vec<&str> = fast.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(fast_names, vec!["context7"]);
    }
}
