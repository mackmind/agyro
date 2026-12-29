//! Configuration loading, validation, caching, environment sanitization,
//! route selection, image loading, limit classification, and TCP probing.
//!
//! 1:1 parity with `router/config-loader.mjs` plus hard ToS sanitization invariants.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use base64::Engine;
use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use thiserror::Error;
use tokio::net::TcpStream;
use url::Url;

use crate::bandit::BanditScore;
use crate::circuit_breaker::{pool_id_for_route_info, CbSnapshot, CbState, RoutePoolInfo};
use crate::redact::collect_secret_values;

pub const TIER_NAMES: &[&str] = &[
    "neon",
    "helium",
    "advanced",
    "reviewer",
    "coder",
    "routine",
    "multimodal",
];

const MANDATORY_STRIP_PREFIXES: &[&str] = &["google_", "gemini_", "antigravity_", "cloudsdk_"];
const MANDATORY_STRIP_EXACT: &[&str] = &[
    "google_api_key",
    "gemini_api_key",
    "google_application_credentials",
    "antigravity_csrf_token",
];

const SKIP_INTERPOLATE_KEYS: &[&str] = &["apiKeyEnv", "passEnvMap"];
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// Errors returned by [`load_config`] and [`save_config`].
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON parse/serialize error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Validation(String),
}

/// Top-level `models.json` configuration preserving all unknown fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouterConfig {
    pub acp: AcpConfig,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub acp_engines: IndexMap<String, AcpEngineConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest: Option<RestConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<RoutingConfig>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub tiers: IndexMap<String, TierConfig>,
    #[serde(default)]
    pub cascade: Vec<RouteConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budgets: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_limits: Option<Value>,
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// Base ACP runtime configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ttl_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_mcp: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strip_env_prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strip_env_exact: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_ca_bundle: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_write_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub extra_env: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub pass_env_map: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_model_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_config_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_fallback_order: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_config_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_context_window: Option<String>,
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// Per-engine override merged over [`AcpConfig`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpEngineConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ttl_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_mcp: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_env_prefixes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_env_exact: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_ca_bundle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_write_paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_env: Option<IndexMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass_env_map: Option<IndexMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_model_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_config_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_fallback_order: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_config_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_context_window: Option<String>,
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// Resolved effective ACP configuration for a named engine.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAcpEngine {
    pub engine: String,
    #[serde(flatten)]
    pub config: AcpConfig,
}

/// REST client defaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_file_context_mode: Option<String>,
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// Routing strategy configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_samples: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gamma: Option<f64>,
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// Tier definition mapping a tier name to ordered route IDs and an optional fallback tier.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TierConfig {
    #[serde(default)]
    pub routes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_tier: Option<String>,
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// Single route entry inside `cascade`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(rename = "type")]
    pub route_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    pub model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_stream: Option<bool>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub extra_env: IndexMap<String, String>,
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

impl RouteConfig {
    pub fn pool_info(&self) -> RoutePoolInfo<'_> {
        RoutePoolInfo {
            id: &self.id,
            route_type: Some(&self.route_type),
            engine: self.engine.as_deref(),
            model: Some(&self.model),
            api_key_env: self.api_key_env.as_deref(),
            pool_id: self.pool_id.as_deref(),
            tags: &self.tags,
        }
    }
}

/// Cooldown entry passed to [`select_routes`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CooldownInfo {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub until_ms: Option<i64>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Adaptive EWMA score entry passed to [`select_routes`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdaptiveRouteScore {
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub samples: usize,
    #[serde(default)]
    pub eligible: bool,
}

/// Route health stats entry passed to [`select_routes`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteHealthStat {
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub consecutive_failures: u32,
}

/// Provider exhaustion flags derived from external balance checks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExhaustedProviders {
    #[serde(default)]
    pub deepseek: bool,
    #[serde(default)]
    pub siliconflow: bool,
    #[serde(default)]
    pub openrouter_key_exhausted: bool,
    #[serde(default)]
    pub openrouter_free: bool,
    #[serde(default)]
    pub openrouter_paid: bool,
}

/// Options controlling route filtering and ranking in [`select_routes`].
#[derive(Debug, Clone)]
pub struct SelectRoutesOptions<'a> {
    pub preferred_model: Option<&'a str>,
    pub mode: &'a str,
    pub strict: bool,
    pub tier: Option<&'a str>,
    pub strict_tier: bool,
    pub fallback_to_cascade: bool,
    pub confidential_only: bool,
    pub exclude_family: Option<&'a str>,
    pub has_images: bool,
    pub cooldowns: Option<&'a BTreeMap<String, CooldownInfo>>,
    pub health_stats: Option<&'a BTreeMap<String, RouteHealthStat>>,
    pub check_keys: bool,
    pub engines_available: Option<&'a BTreeMap<String, bool>>,
    pub exhausted_providers: Option<&'a ExhaustedProviders>,
    pub routing_strategy: Option<&'a str>,
    pub adaptive_scores: Option<&'a BTreeMap<String, AdaptiveRouteScore>>,
    pub bandit_scores: Option<&'a BTreeMap<String, BanditScore>>,
    pub active_locks: Option<&'a BTreeMap<String, bool>>,
    pub allow_edits: bool,
    pub circuit_breaker_snapshot: Option<&'a CbSnapshot>,
}

impl<'a> Default for SelectRoutesOptions<'a> {
    fn default() -> Self {
        Self {
            preferred_model: None,
            mode: "auto",
            strict: false,
            tier: None,
            strict_tier: false,
            fallback_to_cascade: false,
            confidential_only: false,
            exclude_family: None,
            has_images: false,
            cooldowns: None,
            health_stats: None,
            check_keys: false,
            engines_available: None,
            exhausted_providers: None,
            routing_strategy: None,
            adaptive_scores: None,
            bandit_scores: None,
            active_locks: None,
            allow_edits: false,
            circuit_breaker_snapshot: None,
        }
    }
}

/// Loaded base64 image ready for ACP or REST multimodal payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedImage {
    pub path: String,
    pub mime_type: String,
    pub data: String,
}

/// Result of [`load_images`].
#[derive(Debug, Clone, Default)]
pub struct LoadImagesResult {
    pub images: Vec<LoadedImage>,
    pub notes: Vec<String>,
}

/// Normalize a route/model/alias/tag key for fuzzy matching.
pub fn normalize_key(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '.' | '_' | '/' | '\\' | ':'))
        .flat_map(char::to_lowercase)
        .collect()
}

struct CachedConfig {
    main_sig: String,
    local_sig: String,
    cfg: RouterConfig,
}

fn config_cache() -> &'static Mutex<HashMap<PathBuf, CachedConfig>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedConfig>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stat_sig(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(meta) => {
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis());
            format!("{mtime_ms}:{}", meta.len())
        }
        Err(_) => "missing".to_string(),
    }
}

fn resolve_abs_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn user_home_dir() -> String {
    if cfg!(windows) {
        std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default()
    } else {
        std::env::var("HOME").unwrap_or_default()
    }
}

fn merge_object_section(target: &mut Map<String, Value>, key: &str, overlay: &Value) {
    let Some(over_obj) = overlay.as_object() else {
        return;
    };
    let entry = target
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    if let Some(base_obj) = entry.as_object_mut() {
        for (k, v) in over_obj {
            base_obj.insert(k.clone(), v.clone());
        }
    }
}

fn merge_nested_object_section(target: &mut Map<String, Value>, key: &str, overlay: &Value) {
    let Some(over_obj) = overlay.as_object() else {
        return;
    };
    let entry = target
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    if let Some(base_obj) = entry.as_object_mut() {
        for (name, val) in over_obj {
            let Some(val_obj) = val.as_object() else {
                continue;
            };
            let sub = base_obj
                .entry(name.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if !sub.is_object() {
                *sub = Value::Object(Map::new());
            }
            if let Some(sub_obj) = sub.as_object_mut() {
                for (sk, sv) in val_obj {
                    sub_obj.insert(sk.clone(), sv.clone());
                }
            }
        }
    }
}

fn merge_local_overlay(cfg: &mut Map<String, Value>, local: &Map<String, Value>) {
    if let Some(v) = local.get("acp") {
        merge_object_section(cfg, "acp", v);
    }
    if let Some(v) = local.get("acpEngines") {
        merge_nested_object_section(cfg, "acpEngines", v);
    }
    if let Some(v) = local.get("rest") {
        merge_object_section(cfg, "rest", v);
    }
    if let Some(v) = local.get("budgets") {
        merge_nested_object_section(cfg, "budgets", v);
    }
    if let Some(v) = local.get("tiers") {
        merge_nested_object_section(cfg, "tiers", v);
    }
    if let Some(v) = local.get("planLimits") {
        merge_nested_object_section(cfg, "planLimits", v);
    }
    if let Some(Value::Array(local_cascade)) = local.get("cascade") {
        let entry = cfg
            .entry("cascade".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !entry.is_array() {
            *entry = Value::Array(Vec::new());
        }
        if let Some(base_arr) = entry.as_array_mut() {
            for route in local_cascade {
                let Some(route_obj) = route.as_object() else {
                    continue;
                };
                let rid = route_obj.get("id").and_then(Value::as_str);
                let found_idx = rid.and_then(|id| {
                    base_arr
                        .iter()
                        .position(|existing| existing.get("id").and_then(Value::as_str) == Some(id))
                });
                match found_idx {
                    Some(idx) => {
                        if let Some(existing_obj) = base_arr[idx].as_object_mut() {
                            for (k, v) in route_obj {
                                existing_obj.insert(k.clone(), v.clone());
                            }
                        }
                    }
                    None => base_arr.push(route.clone()),
                }
            }
        }
    }
}

fn interpolate_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\$\{(HOME|HERE|NODE)\}").ok())
        .as_ref()
}

fn interpolate_value(node: &mut Value, home: &str, here: &str, node_bin: &str) {
    match node {
        Value::String(s) => {
            if let Some(re) = interpolate_regex() {
                let replaced = re.replace_all(s, |caps: &regex::Captures<'_>| {
                    let key = caps.get(1).map_or("", |m| m.as_str());
                    match key {
                        "HOME" => home.to_string(),
                        "HERE" => here.to_string(),
                        "NODE" => node_bin.to_string(),
                        _ => caps
                            .get(0)
                            .map_or_else(String::new, |m| m.as_str().to_string()),
                    }
                });
                if replaced.as_ref() != s.as_str() {
                    *s = replaced.into_owned();
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                interpolate_value(item, home, here, node_bin);
            }
        }
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if SKIP_INTERPOLATE_KEYS.contains(&k.as_str()) {
                    continue;
                }
                interpolate_value(v, home, here, node_bin);
            }
        }
        _ => {}
    }
}

fn default_plan_limits() -> Value {
    json!({
        "googleCredits": { "monthlyLimitUsd": 10, "warnAtPct": 80, "softBlockAtPct": 100, "plnRate": 4 },
        "geminiCli": { "enabled": true, "dailyLimit": 1200, "warnAtPct": 80, "softBlockAtPct": 100, "bin": "gemini" },
        "colabPro": { "enabled": true, "monthlyLimitCcu": 180, "warnAtPct": 80, "softBlockAtPct": 100 },
        "geminiBatch": { "enabled": true, "discountFactor": 0.5 },
        "geminiCache": { "enabled": true, "defaultTtlSeconds": 1800, "maxTtlSeconds": 7200 },
        "openrouterFree": { "enabled": true, "rpmLimit": 20, "dailyLimit": 50, "warnAtPct": 80, "softBlockAtPct": 100 }
    })
}

fn merge_plain_json(base: &mut Value, overlay: &Value) {
    if let (Some(base_obj), Some(over_obj)) = (base.as_object_mut(), overlay.as_object()) {
        for (k, v) in over_obj {
            if v.is_null() {
                continue;
            }
            if v.is_object() {
                if let Some(existing) = base_obj.get_mut(k) {
                    if existing.is_object() {
                        merge_plain_json(existing, v);
                        continue;
                    }
                }
            }
            base_obj.insert(k.clone(), v.clone());
        }
    }
}

struct PassEnvRegexes {
    ident: Option<Regex>,
    aiza: Option<Regex>,
    sk_rk_pk: Option<Regex>,
    ghp: Option<Regex>,
}

fn pass_env_regexes() -> &'static PassEnvRegexes {
    static RE: OnceLock<PassEnvRegexes> = OnceLock::new();
    RE.get_or_init(|| PassEnvRegexes {
        ident: Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").ok(),
        aiza: Regex::new(r"AIza[0-9A-Za-z_-]{8,}").ok(),
        sk_rk_pk: Regex::new(r"(?:^|[^A-Za-z0-9])(?:sk|rk|pk)-[A-Za-z0-9_-]{8,}").ok(),
        ghp: Regex::new(r"ghp_[A-Za-z0-9]{16,}").ok(),
    })
}

fn is_forbidden_env_name(name: &str) -> bool {
    let upper = name.to_uppercase();
    upper.starts_with("ANTIGRAVITY_") || upper == "GOOGLE_APPLICATION_CREDENTIALS"
}

fn validate_pass_env_map(section_name: &str, value: Option<&Value>) -> Result<(), ConfigError> {
    let Some(val) = value else {
        return Ok(());
    };
    if val.is_null() {
        return Ok(());
    }
    let Some(map) = val.as_object() else {
        return Err(ConfigError::Validation(format!(
            "models.json: {section_name}.passEnvMap must be a flat object {{ TARGET_VAR: \"SOURCE_VAR\" }}"
        )));
    };
    let re = pass_env_regexes();
    for (target, source_val) in map {
        let Some(source) = source_val.as_str() else {
            return Err(ConfigError::Validation(format!(
                "models.json: {section_name}.passEnvMap[\"{target}\"] must be an env var name (non-empty string)"
            )));
        };
        if source.is_empty() {
            return Err(ConfigError::Validation(format!(
                "models.json: {section_name}.passEnvMap[\"{target}\"] must be an env var name (non-empty string)"
            )));
        }
        if is_forbidden_env_name(source) || is_forbidden_env_name(target) {
            return Err(ConfigError::Validation(format!(
                "models.json: {section_name}.passEnvMap must not reference Antigravity/ADC credentials (target \"{target}\")"
            )));
        }
        // Never echo rejected value into error message (it may be a literal secret).
        let looks_literal = re.aiza.as_ref().is_some_and(|r| r.is_match(source))
            || re.sk_rk_pk.as_ref().is_some_and(|r| r.is_match(source))
            || re.ghp.as_ref().is_some_and(|r| r.is_match(source))
            || !re.ident.as_ref().is_some_and(|r| r.is_match(source));
        if looks_literal {
            return Err(ConfigError::Validation(format!(
                "models.json: {section_name}.passEnvMap[\"{target}\"] must be an env var NAME, not a literal key/value"
            )));
        }
    }
    Ok(())
}

/// Load, overlay (`models.local.json`), interpolate, validate, and cache `models.json`.
pub fn load_config(config_path: &Path) -> Result<RouterConfig, ConfigError> {
    let abs_config_path = resolve_abs_path(config_path);
    let parent_dir = abs_config_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let local_path = parent_dir.join("models.local.json");
    let main_sig = stat_sig(&abs_config_path);
    let local_sig = stat_sig(&local_path);

    if let Ok(cache) = config_cache().lock() {
        if let Some(entry) = cache.get(&abs_config_path) {
            if entry.main_sig == main_sig && entry.local_sig == local_sig {
                return Ok(entry.cfg.clone());
            }
        }
    }

    let raw = fs::read_to_string(&abs_config_path)?;
    let mut root: Value = serde_json::from_str(raw.trim_start_matches('\u{FEFF}'))?;
    let Some(root_obj) = root.as_object_mut() else {
        return Err(ConfigError::Validation(
            "models.json: root must be an object".to_string(),
        ));
    };

    if local_sig != "missing" {
        let local_raw = fs::read_to_string(&local_path)?;
        let local_val: Value = serde_json::from_str(local_raw.trim_start_matches('\u{FEFF}'))?;
        if let Some(local_obj) = local_val.as_object() {
            merge_local_overlay(root_obj, local_obj);
        }
    }

    let home = user_home_dir();
    let here = parent_dir.to_string_lossy().into_owned();
    let node_bin = std::env::var("NODE_PATH_BIN").unwrap_or_else(|_| "node".to_string());
    interpolate_value(&mut root, &home, &here, &node_bin);

    let Some(obj) = root.as_object_mut() else {
        return Err(ConfigError::Validation(
            "models.json: root must be an object".to_string(),
        ));
    };

    if !obj.get("acp").is_some_and(Value::is_object) {
        return Err(ConfigError::Validation(
            "models.json: missing \"acp\" section".to_string(),
        ));
    }
    let Some(cascade_arr) = obj.get("cascade").and_then(Value::as_array) else {
        return Err(ConfigError::Validation(
            "models.json: \"cascade\" must be an array".to_string(),
        ));
    };

    let mut ids = HashSet::new();
    for r in cascade_arr {
        let id = r.get("id").and_then(Value::as_str).unwrap_or("");
        let rtype = r.get("type").and_then(Value::as_str).unwrap_or("");
        let model = r.get("model").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() || rtype.is_empty() || model.is_empty() {
            let preview: String = r.to_string().chars().take(80).collect();
            return Err(ConfigError::Validation(format!(
                "models.json: route needs id/type/model: {preview}"
            )));
        }
        if !ids.insert(id.to_string()) {
            return Err(ConfigError::Validation(format!(
                "models.json: duplicate route id {id}"
            )));
        }
        if rtype == "openai_chat" {
            let base_url = r.get("baseUrl").and_then(Value::as_str).unwrap_or("");
            let api_key_env = r.get("apiKeyEnv").and_then(Value::as_str).unwrap_or("");
            if base_url.is_empty() || api_key_env.is_empty() {
                return Err(ConfigError::Validation(format!(
                    "models.json: route {id} needs baseUrl + apiKeyEnv"
                )));
            }
        }
    }

    validate_pass_env_map("acp", obj.get("acp").and_then(|v| v.get("passEnvMap")))?;
    if let Some(engines) = obj.get("acpEngines").and_then(Value::as_object) {
        for (name, ecfg) in engines {
            validate_pass_env_map(&format!("acpEngines.{name}"), ecfg.get("passEnvMap"))?;
        }
    }

    if let Some(tiers) = obj.get("tiers").and_then(Value::as_object) {
        for (t_name, t_cfg) in tiers {
            if let Some(routes) = t_cfg.get("routes").and_then(Value::as_array) {
                for rid_val in routes {
                    if let Some(rid) = rid_val.as_str() {
                        if !ids.contains(rid) {
                            eprintln!(
                                "[router] warning: tier \"{t_name}\" references unknown route \"{rid}\""
                            );
                        }
                    }
                }
            }
            let mut seen = HashSet::new();
            seen.insert(t_name.as_str());
            let mut cur = t_cfg.get("fallbackTier").and_then(Value::as_str);
            while let Some(c) = cur {
                let Some(next_cfg) = tiers.get(c) else {
                    break;
                };
                if !seen.insert(c) {
                    eprintln!(
                        "[router] warning: fallbackTier cycle detected at \"{t_name}\" -> \"{c}\""
                    );
                    break;
                }
                cur = next_cfg.get("fallbackTier").and_then(Value::as_str);
            }
        }
    }

    let mut merged_limits = default_plan_limits();
    if let Some(existing_limits) = obj.get("planLimits") {
        merge_plain_json(&mut merged_limits, existing_limits);
    }
    obj.insert("planLimits".to_string(), merged_limits);

    let cfg: RouterConfig = serde_json::from_value(root)?;
    if let Ok(mut cache) = config_cache().lock() {
        cache.insert(
            abs_config_path,
            CachedConfig {
                main_sig,
                local_sig,
                cfg: cfg.clone(),
            },
        );
    }
    Ok(cfg)
}

/// Atomically persist `cfg` to `config_path` (creating `.bak` if target exists) and invalidate cache.
pub fn save_config(config_path: &Path, cfg: &RouterConfig) -> Result<(), ConfigError> {
    let abs_config_path = resolve_abs_path(config_path);
    if abs_config_path.exists() {
        let mut bak = abs_config_path.as_os_str().to_os_string();
        bak.push(".bak");
        if let Err(err) = fs::copy(&abs_config_path, PathBuf::from(bak)) {
            eprintln!("[router] warning: failed to write config backup: {err}");
        }
    }
    if let Some(parent) = abs_config_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut tmp = abs_config_path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp_path = PathBuf::from(tmp);
    let json = serde_json::to_string_pretty(cfg)?;
    fs::write(&tmp_path, format!("{json}\n"))?;
    fs::rename(&tmp_path, &abs_config_path)?;
    if let Ok(mut cache) = config_cache().lock() {
        cache.remove(&abs_config_path);
    }
    Ok(())
}

/// Merge `cfg.acpEngines[engine_name]` over `cfg.acp`.
pub fn resolve_acp_engine(cfg: &RouterConfig, engine_name: &str) -> ResolvedAcpEngine {
    let mut merged = cfg.acp.clone();
    if let Some(override_cfg) = cfg.acp_engines.get(engine_name) {
        if let Some(ref v) = override_cfg.node_path {
            merged.node_path = Some(v.clone());
        }
        if let Some(ref v) = override_cfg.cli_script {
            merged.cli_script = Some(v.clone());
        }
        if let Some(ref v) = override_cfg.args {
            merged.args = Some(v.clone());
        }
        if let Some(ref v) = override_cfg.extra_args {
            merged.extra_args = v.clone();
        }
        if let Some(ref v) = override_cfg.default_permission_mode {
            merged.default_permission_mode = Some(v.clone());
        }
        if let Some(ref v) = override_cfg.read_only_permission_mode {
            merged.read_only_permission_mode = Some(v.clone());
        }
        if let Some(ref v) = override_cfg.permission_policy {
            merged.permission_policy = Some(v.clone());
        }
        if let Some(v) = override_cfg.timeout_ms {
            merged.timeout_ms = Some(v);
        }
        if let Some(v) = override_cfg.session_ttl_ms {
            merged.session_ttl_ms = Some(v);
        }
        if let Some(v) = override_cfg.stall_timeout_ms {
            merged.stall_timeout_ms = Some(v);
        }
        if let Some(v) = override_cfg.supports_mcp {
            merged.supports_mcp = Some(v);
        }
        if let Some(ref v) = override_cfg.strip_env_prefixes {
            merged.strip_env_prefixes = v.clone();
        }
        if let Some(ref v) = override_cfg.strip_env_exact {
            merged.strip_env_exact = v.clone();
        }
        if let Some(ref v) = override_cfg.default_ca_bundle {
            merged.default_ca_bundle = Some(v.clone());
        }
        if let Some(ref v) = override_cfg.blocked_write_paths {
            merged.blocked_write_paths = v.clone();
        }
        if let Some(ref v) = override_cfg.extra_env {
            merged.extra_env = v.clone();
        }
        if let Some(ref v) = override_cfg.pass_env_map {
            merged.pass_env_map = v.clone();
        }
        if let Some(ref v) = override_cfg.route_model_env {
            merged.route_model_env = Some(v.clone());
        }
        if let Some(ref v) = override_cfg.default_model {
            merged.default_model = Some(v.clone());
        }
        if let Some(ref v) = override_cfg.effort_config_id {
            merged.effort_config_id = Some(v.clone());
        }
        if let Some(ref v) = override_cfg.effort_fallback_order {
            merged.effort_fallback_order = v.clone();
        }
        if let Some(ref v) = override_cfg.context_window_config_id {
            merged.context_window_config_id = Some(v.clone());
        }
        if let Some(ref v) = override_cfg.default_context_window {
            merged.default_context_window = Some(v.clone());
        }
        for (k, v) in &override_cfg.extra {
            merged.extra.insert(k.clone(), v.clone());
        }
    }
    ResolvedAcpEngine {
        engine: engine_name.to_string(),
        config: merged,
    }
}

/// Build a sanitized child-process environment from an explicit base map (deterministic & testable).
///
/// Always strips `GOOGLE_`, `GEMINI_`, `ANTIGRAVITY_`, `CLOUDSDK_` prefixes and mandatory exact
/// credential variables (case-insensitive), plus anything in `acp_cfg.strip_env_exact` /
/// `strip_env_prefixes`. Applies `defaultCaBundle` -> `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`,
/// `REQUESTS_CA_BUNDLE`, `GIT_SSL_CAINFO`, `extraEnv`, ToS-gated `passEnvMap`, `routeModelEnv`,
/// and `route.extraEnv`.
pub fn build_sanitized_env_from(
    base_env: &BTreeMap<String, String>,
    acp_cfg: &AcpConfig,
    route: Option<&RouteConfig>,
) -> BTreeMap<String, String> {
    let mut exact: HashSet<String> = MANDATORY_STRIP_EXACT
        .iter()
        .map(|s| s.to_string())
        .collect();
    for s in &acp_cfg.strip_env_exact {
        exact.insert(s.to_lowercase());
    }
    let mut prefixes: Vec<String> = MANDATORY_STRIP_PREFIXES
        .iter()
        .map(|s| s.to_string())
        .collect();
    for s in &acp_cfg.strip_env_prefixes {
        let low = s.to_lowercase();
        if !low.is_empty() && !prefixes.contains(&low) {
            prefixes.push(low);
        }
    }

    let mut env = BTreeMap::new();
    for (k, v) in base_env {
        let lk = k.to_lowercase();
        if exact.contains(&lk) || prefixes.iter().any(|p| lk.starts_with(p)) {
            continue;
        }
        env.insert(k.clone(), v.clone());
    }

    if let Some(ref ca_bundle) = acp_cfg.default_ca_bundle {
        if !ca_bundle.is_empty() && Path::new(ca_bundle).exists() {
            for target_key in [
                "NODE_EXTRA_CA_CERTS",
                "SSL_CERT_FILE",
                "REQUESTS_CA_BUNDLE",
                "GIT_SSL_CAINFO",
            ] {
                let exists = env.keys().any(|k| k.eq_ignore_ascii_case(target_key));
                if !exists {
                    env.insert(target_key.to_string(), ca_bundle.clone());
                }
            }
        }
    }

    for (k, v) in &acp_cfg.extra_env {
        env.insert(k.clone(), v.clone());
    }

    for (target_key, source_key) in &acp_cfg.pass_env_map {
        if is_forbidden_env_name(source_key) || is_forbidden_env_name(target_key) {
            eprintln!(
                "[router] warning: passEnvMap refused forbidden source \"{source_key}\" -> \"{target_key}\""
            );
            continue;
        }
        if let Some((_, val)) = base_env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(source_key))
        {
            if !val.is_empty() {
                env.insert(target_key.clone(), val.clone());
            }
        }
    }

    if let Some(ref model_env) = acp_cfg.route_model_env {
        if !model_env.is_empty() {
            let model = route
                .map(|r| r.model.as_str())
                .filter(|s| !s.is_empty())
                .or(acp_cfg.default_model.as_deref().filter(|s| !s.is_empty()));
            if let Some(m) = model {
                env.insert(model_env.clone(), m.to_string());
            }
        }
    }

    if let Some(r) = route {
        for (k, v) in &r.extra_env {
            env.insert(k.clone(), v.clone());
        }
    }

    env
}

/// Build a sanitized child-process environment from the current process environment.
pub fn build_sanitized_env(
    acp_cfg: &AcpConfig,
    route: Option<&RouteConfig>,
) -> BTreeMap<String, String> {
    let base: BTreeMap<String, String> = std::env::vars().collect();
    build_sanitized_env_from(&base, acp_cfg, route)
}

/// Collect every credential reachable from `cfg` (env var values + secret-looking `extraEnv` literals).
pub fn secret_values_for_config(cfg: &RouterConfig) -> Vec<String> {
    let mut names = HashSet::new();
    let mut literals = Vec::new();
    for r in &cfg.cascade {
        if let Some(ref env_name) = r.api_key_env {
            if !env_name.is_empty() {
                names.insert(env_name.clone());
            }
        }
    }
    let key_re = secret_key_name_regex();
    let mut inspect_env = |pass_map: &IndexMap<String, String>,
                           extra: &IndexMap<String, String>| {
        for src in pass_map.values() {
            if !src.is_empty() {
                names.insert(src.clone());
            }
        }
        for (k, v) in extra {
            if v.chars().count() >= 8 && key_re.is_some_and(|re| re.is_match(k)) {
                literals.push(v.clone());
            }
        }
    };

    inspect_env(&cfg.acp.pass_env_map, &cfg.acp.extra_env);
    for eng in cfg.acp_engines.values() {
        let empty = IndexMap::new();
        inspect_env(
            eng.pass_env_map.as_ref().unwrap_or(&empty),
            eng.extra_env.as_ref().unwrap_or(&empty),
        );
    }

    let name_vec: Vec<String> = names.into_iter().collect();
    let mut out = collect_secret_values(&name_vec);
    out.extend(literals);
    out
}

fn secret_key_name_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)KEY|TOKEN|SECRET|PASSWORD|CREDENTIAL").ok())
        .as_ref()
}

/// Infer the model family slug for cross-model review exclusion and grouping.
pub fn route_family(route: &RouteConfig) -> String {
    if let Some(ref fam) = route.family {
        if !fam.is_empty() {
            return normalize_key(fam);
        }
    }
    let hay = format!("{} {} {}", route.id, route.model, route.tags.join(" ")).to_lowercase();
    if hay.contains("deepseek") {
        return "deepseek".to_string();
    }
    if hay.contains("glm-") || family_word_glm(&hay) {
        return "glm".to_string();
    }
    if hay.contains("mistral") {
        return "mistral".to_string();
    }
    if hay.contains("longcat") {
        return "longcat".to_string();
    }
    if hay.contains("mimo") {
        return "mimo".to_string();
    }
    if hay.contains("iceman") {
        return "iceman".to_string();
    }
    if hay.contains("muse")
        || hay.contains("meta-ai")
        || hay.contains("meta/")
        || hay.contains("ember")
    {
        return "meta".to_string();
    }
    if hay.contains("subq") || hay.contains("savant") {
        return "subq".to_string();
    }
    if hay.contains("nemotron") || hay.contains("nvidia") {
        return "nvidia".to_string();
    }
    if family_word_hy4(&hay) {
        return "hy4".to_string();
    }
    if hay.contains("tinsel") {
        return "tinsel".to_string();
    }
    if hay.contains("flint") {
        return "flint".to_string();
    }
    if hay.contains("laguna") {
        return "laguna".to_string();
    }
    if hay.contains("promo-model") {
        return "perch-promo".to_string();
    }
    if hay.contains("roost") {
        return "roost".to_string();
    }
    if hay.contains("gemini") {
        return "gemini".to_string();
    }
    let fallback = route.engine.as_deref().unwrap_or(&route.id);
    if fallback.is_empty() {
        "other".to_string()
    } else {
        normalize_key(fallback)
    }
}

fn family_word_glm(hay: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bglm\b").ok())
        .as_ref()
        .is_some_and(|r| r.is_match(hay))
}

fn family_word_hy4(hay: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bhy4\b").ok())
        .as_ref()
        .is_some_and(|r| r.is_match(hay))
}

pub fn is_confidential_unsafe(route: &RouteConfig) -> bool {
    route.tags.iter().any(|t| {
        let k = normalize_key(t);
        k == "stealth" || k == "logsdata"
    })
}

fn is_route_exhausted(route: &RouteConfig, exhausted: &ExhaustedProviders) -> bool {
    let id = route.id.to_lowercase();
    let model = route.model.to_lowercase();
    let engine = route
        .engine
        .as_deref()
        .unwrap_or(if route.route_type == "acp" {
            "commandcode"
        } else {
            ""
        })
        .to_lowercase();
    let api_key_env = route.api_key_env.as_deref().unwrap_or("");

    if exhausted.deepseek {
        let is_direct = api_key_env == "DEEPSEEK_API_KEY"
            || ((id.contains("deepseek") || model.contains("deepseek"))
                && (engine == "commandcode"
                    || (route.route_type == "openai_chat" && api_key_env == "DEEPSEEK_API_KEY")));
        if is_direct {
            return true;
        }
    }
    if exhausted.siliconflow
        && (api_key_env == "SILICONFLOW_API_KEY" || id.starts_with("rest-siliconflow-"))
    {
        return true;
    }
    let is_openrouter = api_key_env == "OPENROUTER_API_KEY"
        || id.contains("openrouter")
        || model.contains("openrouter");
    if exhausted.openrouter_key_exhausted
        && (api_key_env == "OPENROUTER_API_KEY" || id.contains("openrouter"))
    {
        return true;
    }
    if is_openrouter {
        let is_or_free =
            model.contains(":free") || model.contains("openrouter/free") || id.contains("-free");
        if is_or_free && exhausted.openrouter_free {
            return true;
        }
        if !is_or_free && exhausted.openrouter_paid {
            return true;
        }
    }
    false
}

fn route_matches(route: &RouteConfig, p: &str) -> bool {
    if p.is_empty() {
        return false;
    }
    let mut fields = vec![normalize_key(&route.id), normalize_key(&route.model)];
    if let Some(ref label) = route.label {
        fields.push(normalize_key(label));
    }
    for alias in &route.aliases {
        fields.push(normalize_key(alias));
    }
    for f in fields.into_iter().filter(|f| !f.is_empty()) {
        if f == p {
            return true;
        }
        if p.chars().count() >= 3
            && (f.contains(p) || (f.chars().count() >= 3 && p.contains(f.as_str())))
        {
            return true;
        }
    }
    route.tags.iter().any(|t| normalize_key(t) == p)
}

/// Filter and rank routes honoring tier fallback hierarchy (K-2), cooldowns, circuit breakers,
/// health stats, adaptive EWMA scores, Thompson bandit scores, engine locks, and edit preference.
pub fn select_routes(cfg: &RouterConfig, opts: &SelectRoutesOptions<'_>) -> Vec<RouteConfig> {
    let by_id: HashMap<&str, &RouteConfig> =
        cfg.cascade.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut tier_bucket: HashMap<String, usize> = HashMap::new();

    let mut effective_tier = opts.tier;
    if (effective_tier.is_none() || effective_tier == Some("auto"))
        && opts.has_images
        && cfg.tiers.contains_key("multimodal")
    {
        effective_tier = Some("multimodal");
    }

    let mut routes: Vec<RouteConfig> = if let Some(tname) = effective_tier {
        if tname != "auto" && cfg.tiers.contains_key(tname) {
            let mut picked = Vec::new();
            let mut seen = HashSet::new();
            let mut visited_tiers = HashSet::new();
            let mut cur = Some(tname);
            let mut hop = 0usize;
            while let Some(c) = cur {
                let Some(t_cfg) = cfg.tiers.get(c) else {
                    break;
                };
                if !visited_tiers.insert(c) {
                    break;
                }
                for rid in &t_cfg.routes {
                    if seen.contains(rid.as_str()) {
                        continue;
                    }
                    if let Some(r) = by_id.get(rid.as_str()) {
                        if r.enabled != Some(false) {
                            seen.insert(rid.as_str());
                            tier_bucket.insert(r.id.clone(), hop);
                            picked.push((*r).clone());
                        }
                    }
                }
                if opts.strict_tier {
                    break;
                }
                hop += 1;
                cur = t_cfg.fallback_tier.as_deref();
            }
            if !opts.strict_tier && opts.fallback_to_cascade {
                for r in &cfg.cascade {
                    if r.enabled != Some(false) && !seen.contains(r.id.as_str()) {
                        seen.insert(r.id.as_str());
                        tier_bucket.insert(r.id.clone(), hop);
                        picked.push(r.clone());
                    }
                }
            }
            picked
        } else {
            cfg.cascade
                .iter()
                .filter(|r| r.enabled != Some(false))
                .cloned()
                .inspect(|r| {
                    tier_bucket.insert(r.id.clone(), 0);
                })
                .collect()
        }
    } else {
        cfg.cascade
            .iter()
            .filter(|r| r.enabled != Some(false))
            .cloned()
            .inspect(|r| {
                tier_bucket.insert(r.id.clone(), 0);
            })
            .collect()
    };

    if opts.mode == "acp_only" {
        routes.retain(|r| r.route_type == "acp");
    } else if opts.mode == "rest_only" {
        routes.retain(|r| r.route_type == "openai_chat");
    }
    if opts.confidential_only {
        routes.retain(|r| !is_confidential_unsafe(r));
    }

    if let Some(ex_raw) = opts.exclude_family {
        if !ex_raw.is_empty() {
            let ex = normalize_key(ex_raw);
            let diff: Vec<RouteConfig> = routes
                .iter()
                .filter(|r| route_family(r) != ex)
                .cloned()
                .collect();
            if !diff.is_empty() {
                routes = diff;
            }
        }
    }

    if opts.check_keys {
        routes.retain(|r| {
            !(r.route_type == "openai_chat"
                && r.api_key_env
                    .as_deref()
                    .is_some_and(|env_k| std::env::var_os(env_k).is_none()))
        });
    }

    if let Some(avail) = opts.engines_available {
        routes.retain(|r| {
            if r.route_type != "acp" {
                return true;
            }
            let eng = r.engine.as_deref().unwrap_or("commandcode");
            avail.get(eng).copied() != Some(false)
        });
    }

    let has_preferred = opts.preferred_model.is_some_and(|p| !p.is_empty());
    if let Some(exh) = opts.exhausted_providers {
        if !has_preferred {
            routes.retain(|r| !is_route_exhausted(r, exh));
        }
    }

    let p = opts.preferred_model.map(normalize_key).unwrap_or_default();
    if !p.is_empty() {
        let mut exact_id = Vec::new();
        let mut other_hit = Vec::new();
        let mut rest = Vec::new();
        for r in routes {
            if route_matches(&r, &p) {
                if normalize_key(&r.id) == p {
                    exact_id.push(r);
                } else {
                    other_hit.push(r);
                }
            } else {
                rest.push(r);
            }
        }
        let mut ordered = exact_id;
        ordered.extend(other_hit);
        if !opts.strict {
            ordered.extend(rest);
        }
        routes = ordered;
    }

    if let Some(cooldowns) = opts.cooldowns {
        if !cooldowns.is_empty() {
            let mut healthy = Vec::new();
            let mut soft_cooled = Vec::new();
            let mut hard_blocked = Vec::new();
            for r in routes {
                match cooldowns.get(&r.id) {
                    None => healthy.push(r),
                    Some(cd)
                        if matches!(
                            cd.kind.as_str(),
                            "auth_expired" | "quota" | "model_unavailable"
                        ) =>
                    {
                        hard_blocked.push(r);
                    }
                    Some(_) => soft_cooled.push(r),
                }
            }
            routes = if !healthy.is_empty() || !soft_cooled.is_empty() {
                healthy.extend(soft_cooled);
                healthy
            } else {
                hard_blocked
            };
        }
    }

    if let Some(snap) = opts.circuit_breaker_snapshot {
        if !opts.strict {
            let mut usable = Vec::new();
            let mut open = Vec::new();
            for r in routes {
                let pid_full = pool_id_for_route_info(&r.pool_info());
                let pid = pid_full.strip_prefix("pool:").unwrap_or(&pid_full);
                let pool_open = snap
                    .pools
                    .get(pid)
                    .is_some_and(|e| e.state == CbState::Open);
                let route_open = snap
                    .routes
                    .get(&r.id)
                    .is_some_and(|e| e.state == CbState::Open);
                if pool_open || route_open {
                    open.push(r);
                } else {
                    usable.push(r);
                }
            }
            routes = if !usable.is_empty() { usable } else { open };
        }
    }

    if let Some(health) = opts.health_stats {
        if p.is_empty() {
            let idx_map: HashMap<String, usize> = routes
                .iter()
                .enumerate()
                .map(|(i, r)| (r.id.clone(), i))
                .collect();
            routes.sort_by(|a, b| {
                let deg_a = health
                    .get(&a.id)
                    .is_some_and(|st| st.degraded || st.consecutive_failures >= 3)
                    as u8;
                let deg_b = health
                    .get(&b.id)
                    .is_some_and(|st| st.degraded || st.consecutive_failures >= 3)
                    as u8;
                let deg = deg_a.cmp(&deg_b);
                if deg != std::cmp::Ordering::Equal {
                    return deg;
                }
                let hop_a = tier_bucket.get(&a.id).copied().unwrap_or(0);
                let hop_b = tier_bucket.get(&b.id).copied().unwrap_or(0);
                let hop = hop_a.cmp(&hop_b);
                if hop != std::cmp::Ordering::Equal {
                    return hop;
                }
                let ia = idx_map.get(&a.id).copied().unwrap_or(0);
                let ib = idx_map.get(&b.id).copied().unwrap_or(0);
                ia.cmp(&ib)
            });
        }
    }

    let eff_strategy = opts
        .routing_strategy
        .or_else(|| cfg.routing.as_ref().and_then(|r| r.strategy.as_deref()))
        .unwrap_or("adaptive");

    if eff_strategy == "bandit" && p.is_empty() {
        if let Some(bscores) = opts.bandit_scores {
            let idx_map: HashMap<String, usize> = routes
                .iter()
                .enumerate()
                .map(|(i, r)| (r.id.clone(), i))
                .collect();
            routes.sort_by(|a, b| {
                let hop_a = tier_bucket.get(&a.id).copied().unwrap_or(0);
                let hop_b = tier_bucket.get(&b.id).copied().unwrap_or(0);
                let hop = hop_a.cmp(&hop_b);
                if hop != std::cmp::Ordering::Equal {
                    return hop;
                }
                let ka = bscores
                    .get(&a.id)
                    .map(|s| s.sampled_score)
                    .filter(|v| v.is_finite());
                let kb = bscores
                    .get(&b.id)
                    .map(|s| s.sampled_score)
                    .filter(|v| v.is_finite());
                let score_ord = match (ka, kb) {
                    (Some(sa), Some(sb)) => sb.total_cmp(&sa),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                };
                if score_ord != std::cmp::Ordering::Equal {
                    return score_ord;
                }
                let ia = idx_map.get(&a.id).copied().unwrap_or(0);
                let ib = idx_map.get(&b.id).copied().unwrap_or(0);
                ia.cmp(&ib)
            });
        }
    } else if eff_strategy == "adaptive" && p.is_empty() {
        if let Some(ascores) = opts.adaptive_scores {
            let min_samples = cfg
                .routing
                .as_ref()
                .and_then(|r| r.min_samples)
                .unwrap_or(5);
            let idx_map: HashMap<String, usize> = routes
                .iter()
                .enumerate()
                .map(|(i, r)| (r.id.clone(), i))
                .collect();
            routes.sort_by(|a, b| {
                let hop_a = tier_bucket.get(&a.id).copied().unwrap_or(0);
                let hop_b = tier_bucket.get(&b.id).copied().unwrap_or(0);
                let hop = hop_a.cmp(&hop_b);
                if hop != std::cmp::Ordering::Equal {
                    return hop;
                }
                let ea = ascores
                    .get(&a.id)
                    .filter(|s| s.eligible && s.samples >= min_samples && s.score.is_finite())
                    .map(|s| s.score);
                let eb = ascores
                    .get(&b.id)
                    .filter(|s| s.eligible && s.samples >= min_samples && s.score.is_finite())
                    .map(|s| s.score);
                let score_ord = match (ea, eb) {
                    (Some(sa), Some(sb)) => sb.total_cmp(&sa),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                };
                if score_ord != std::cmp::Ordering::Equal {
                    return score_ord;
                }
                let ia = idx_map.get(&a.id).copied().unwrap_or(0);
                let ib = idx_map.get(&b.id).copied().unwrap_or(0);
                ia.cmp(&ib)
            });
        }
    }

    if let Some(locks) = opts.active_locks {
        if !opts.strict && p.is_empty() {
            let mut free = Vec::new();
            let mut busy = Vec::new();
            for r in routes {
                let is_busy = if r.route_type == "acp" {
                    let eng = r.engine.as_deref().unwrap_or("commandcode");
                    locks.get(eng).copied().unwrap_or(false)
                } else {
                    false
                };
                if is_busy {
                    busy.push(r);
                } else {
                    free.push(r);
                }
            }
            if !free.is_empty() {
                free.extend(busy);
                routes = free;
            } else {
                routes = busy;
            }
        }
    }

    if opts.allow_edits && opts.mode == "auto" && p.is_empty() {
        let mut acp = Vec::new();
        let mut rest = Vec::new();
        for r in routes {
            if r.route_type == "acp" {
                acp.push(r);
            } else {
                rest.push(r);
            }
        }
        if !acp.is_empty() && !rest.is_empty() {
            acp.extend(rest);
            routes = acp;
        } else if !acp.is_empty() {
            routes = acp;
        } else {
            routes = rest;
        }
    }

    routes
}

fn canonical_compare_path(p: &Path) -> String {
    let abs = resolve_abs_path(p);
    let mut normalized = abs.to_string_lossy().replace('\\', "/").to_lowercase();
    if let Some(stripped) = normalized.strip_prefix("//?/") {
        normalized = stripped.to_string();
    }
    normalized.trim_end_matches('/').to_string()
}

/// Return `true` if `target` is equal to or nested inside `base` (case-insensitive).
pub fn is_inside(target: &Path, base: &Path) -> bool {
    let t = canonical_compare_path(target);
    let b = canonical_compare_path(base);
    t == b || t.starts_with(&format!("{b}/"))
}

/// Return `true` if `target` falls inside any directory listed in `blocked`.
pub fn is_protected_path(target: &Path, blocked: &[String]) -> bool {
    blocked.iter().any(|b| is_inside(target, Path::new(b)))
}

fn image_mime_for_path(p: &Path) -> Option<&'static str> {
    let ext = p.extension()?.to_str()?.to_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

pub fn is_image_path(p: &str) -> bool {
    image_mime_for_path(Path::new(p)).is_some()
}

/// Read image files as base64 with MIME detection and 10 MiB / 20 MiB caps.
pub fn load_images(image_paths: &[String], cwd: Option<&Path>) -> LoadImagesResult {
    let mut out = LoadImagesResult::default();
    if image_paths.is_empty() {
        return out;
    }
    let fallback_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let base = cwd.unwrap_or(fallback_cwd.as_path());
    let mut total: usize = 0;

    for p in image_paths {
        let abs = if Path::new(p).is_absolute() {
            PathBuf::from(p)
        } else {
            base.join(p)
        };
        let Some(mime_type) = image_mime_for_path(&abs) else {
            out.notes.push(format!(
                "pominięto (nieobsługiwany format): {}",
                abs.display()
            ));
            continue;
        };
        let buf = match fs::read(&abs) {
            Ok(b) => b,
            Err(err) => {
                out.notes
                    .push(format!("nie można odczytać {}: {err}", abs.display()));
                continue;
            }
        };
        if buf.len() > MAX_IMAGE_BYTES {
            let mib = buf.len() as f64 / 1_048_576.0;
            out.notes.push(format!(
                "pominięto ({mib:.1} MiB > 10 MiB): {}",
                abs.display()
            ));
            continue;
        }
        if total.saturating_add(buf.len()) > MAX_TOTAL_IMAGE_BYTES {
            out.notes.push(format!(
                "pominięto (limit łączny 20 MiB): {}",
                abs.display()
            ));
            continue;
        }
        total = total.saturating_add(buf.len());
        out.images.push(LoadedImage {
            path: abs.to_string_lossy().into_owned(),
            mime_type: mime_type.to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(&buf),
        });
    }
    out
}

const CONTEXT_SRC: &str = r"\b(context[\s_-]*(?:length|window)[\s_-]*(?:exceeded|limit)|maximum context|too many tokens|token[\s_-]*limit[\s_-]*exceeded)\b";
const AUTH_SRC: &str = r"\b(not signed in|run [`']?perch login[`']?|session[\s_-]*expired|token[\s_-]*expired|authentication[\s_-]*(?:required|expired|failed)|invalid_grant|401\s+unauthorized)\b";
const QUOTA_SRC: &str = r"\b(quota[\s_-]*(?:exceeded|exhausted|reached|depleted|used[\s_-]*up)|insufficient[\s_-]*(?:quota|credits?|balance)|out of credits?|credit[\s_-]*balance|billing[\s_-]*(?:limit|hard[\s_-]*limit)|usage[\s_-]*limit[\s_-]*(?:reached|exceeded)|(?:monthly|daily|weekly|plan)[\s_-]*(?:limit|quota)|(?:exceeded|exhausted|reached|depleted)[\s_-]*(?:your|the|my)?[\s_-]*(?:monthly|daily|weekly|plan)?[\s_-]*(?:quota|credits?|allowance)|payment required|402)\b";
const MODEL_UNAVAIL_SRC: &str = r"\b(model[\s_-]*not[\s_-]*found|unknown[\s_-]*model|no[\s_-]*provider[\s_-]*serves|is no longer available|weekend has ended)\b";
const RATE_SRC: &str = r"\b(429|rate[\s_-]*limit(?:ed|ing)?|too many requests|throttl(?:ed|ing)|overloaded|capacity[\s_-]*limit|temporarily unavailable|service unavailable|503)\b";
const RATE_TEXT_SRC: &str = r"\b(429|rate[\s_-]*limit(?:ed|ing)\b|rate[\s_-]*limit[\s_-]*(?:exceeded|reached|hit|error|surpassed)|too many requests|throttl(?:ed|ing)|overloaded|capacity[\s_-]*limit|temporarily unavailable|service unavailable|503)\b";

struct LimitRegexes {
    context: Option<Regex>,
    auth: Option<Regex>,
    quota: Option<Regex>,
    model_unavailable: Option<Regex>,
    rate: Option<Regex>,
    limit_any: Option<Regex>,
    limit_text_any: Option<Regex>,
    strict_prefix: Option<Regex>,
    context_anchored: Option<Regex>,
    auth_anchored: Option<Regex>,
    quota_anchored: Option<Regex>,
    model_unavail_anchored: Option<Regex>,
    rate_text_anchored: Option<Regex>,
}

fn limit_regexes() -> &'static LimitRegexes {
    static RE: OnceLock<LimitRegexes> = OnceLock::new();
    RE.get_or_init(|| LimitRegexes {
        context: Regex::new(&format!("(?i){CONTEXT_SRC}")).ok(),
        auth: Regex::new(&format!("(?i){AUTH_SRC}")).ok(),
        quota: Regex::new(&format!("(?i){QUOTA_SRC}")).ok(),
        model_unavailable: Regex::new(&format!("(?i){MODEL_UNAVAIL_SRC}")).ok(),
        rate: Regex::new(&format!("(?i){RATE_SRC}")).ok(),
        limit_any: Regex::new(&format!(
            "(?i){CONTEXT_SRC}|{AUTH_SRC}|{QUOTA_SRC}|{MODEL_UNAVAIL_SRC}|{RATE_SRC}"
        ))
        .ok(),
        limit_text_any: Regex::new(&format!(
            "(?i){CONTEXT_SRC}|{AUTH_SRC}|{QUOTA_SRC}|{MODEL_UNAVAIL_SRC}|{RATE_TEXT_SRC}"
        ))
        .ok(),
        strict_prefix: Regex::new(
            r"(?i)^(?:perch\s+error|error|api\s*error|http\s*error|http|status|response|provider\s*error|upstream\s*error|exception)\s*[:=-]?\s*",
        )
        .ok(),
        context_anchored: Regex::new(&format!("(?i)^(?:{CONTEXT_SRC})")).ok(),
        auth_anchored: Regex::new(&format!("(?i)^(?:{AUTH_SRC})")).ok(),
        quota_anchored: Regex::new(&format!("(?i)^(?:{QUOTA_SRC})")).ok(),
        model_unavail_anchored: Regex::new(&format!("(?i)^(?:{MODEL_UNAVAIL_SRC})")).ok(),
        rate_text_anchored: Regex::new(&format!("(?i)^(?:{RATE_TEXT_SRC})")).ok(),
    })
}

pub fn limit_patterns() -> Option<&'static Regex> {
    limit_regexes().limit_any.as_ref()
}

pub fn limit_text_patterns() -> Option<&'static Regex> {
    limit_regexes().limit_text_any.as_ref()
}

pub fn model_unavailable_patterns() -> Option<&'static Regex> {
    limit_regexes().model_unavailable.as_ref()
}

/// Classify a provider error or prose line into `context_length`, `auth_expired`,
/// `quota`, `model_unavailable`, `rate_limit`, or `None`.
pub fn classify_limit(text: &str, strict: bool) -> Option<&'static str> {
    if text.is_empty() {
        return None;
    }
    let re = limit_regexes();
    if !strict {
        if re.context.as_ref().is_some_and(|r| r.is_match(text)) {
            return Some("context_length");
        }
        if re.auth.as_ref().is_some_and(|r| r.is_match(text)) {
            return Some("auth_expired");
        }
        if re.quota.as_ref().is_some_and(|r| r.is_match(text)) {
            return Some("quota");
        }
        if re
            .model_unavailable
            .as_ref()
            .is_some_and(|r| r.is_match(text))
        {
            return Some("model_unavailable");
        }
        if re.rate.as_ref().is_some_and(|r| r.is_match(text)) {
            return Some("rate_limit");
        }
        return None;
    }

    let trimmed = text.trim_start();
    let stripped = match re.strict_prefix.as_ref() {
        Some(p) => p.replace(trimmed, ""),
        None => std::borrow::Cow::Borrowed(trimmed),
    };
    let body = stripped.trim_start();
    if re
        .context_anchored
        .as_ref()
        .is_some_and(|r| r.is_match(body))
    {
        return Some("context_length");
    }
    if re.auth_anchored.as_ref().is_some_and(|r| r.is_match(body)) {
        return Some("auth_expired");
    }
    if re.quota_anchored.as_ref().is_some_and(|r| r.is_match(body)) {
        return Some("quota");
    }
    if re
        .model_unavail_anchored
        .as_ref()
        .is_some_and(|r| r.is_match(body))
    {
        return Some("model_unavailable");
    }
    if re
        .rate_text_anchored
        .as_ref()
        .is_some_and(|r| r.is_match(body))
    {
        return Some("rate_limit");
    }
    None
}

/// Probe whether the TCP host:port referenced by `url_str` accepts connections within `timeout_ms`.
pub async fn probe_tcp_port(url_str: &str, timeout_ms: u64) -> bool {
    let Ok(parsed) = Url::parse(url_str) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let port = parsed
        .port()
        .unwrap_or(if parsed.scheme() == "https" { 443 } else { 80 });
    let addr = format!("{host}:{port}");
    matches!(
        tokio::time::timeout(Duration::from_millis(timeout_ms), TcpStream::connect(&addr)).await,
        Ok(Ok(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_config_caches_reloads_and_preserves_unknown_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("models.json");
        fs::write(
            &cfg_path,
            "\u{FEFF}".to_string()
                + &serde_json::to_string(&json!({
                    "_readme": "keep me",
                    "acp": { "permissionPolicy": "ask", "customFlag": 123 },
                    "cascade": [{ "id": "a", "type": "acp", "model": "m1", "customRouteField": "hello" }]
                }))
                .unwrap(),
        )
        .unwrap();

        let c1 = load_config(&cfg_path).unwrap();
        assert_eq!(c1.acp.permission_policy.as_deref(), Some("ask"));
        assert_eq!(
            c1.extra.get("_readme").and_then(Value::as_str),
            Some("keep me")
        );
        assert_eq!(
            c1.acp.extra.get("customFlag").and_then(Value::as_i64),
            Some(123)
        );
        assert_eq!(
            c1.cascade[0]
                .extra
                .get("customRouteField")
                .and_then(Value::as_str),
            Some("hello")
        );

        save_config(&cfg_path, &c1).unwrap();
        assert!(tmp.path().join("models.json.bak").exists());
        let saved_raw = fs::read_to_string(&cfg_path).unwrap();
        assert!(saved_raw.contains("customRouteField"));
        assert!(saved_raw.contains("keep me"));
        assert!(saved_raw.contains("customFlag"));

        // Local overlay merge
        let local_path = tmp.path().join("models.local.json");
        fs::write(
            &local_path,
            serde_json::to_string(&json!({
                "acp": { "permissionPolicy": "turbo" },
                "cascade": [{ "id": "b", "type": "acp", "model": "m2" }]
            }))
            .unwrap(),
        )
        .unwrap();
        let c2 = load_config(&cfg_path).unwrap();
        assert_eq!(c2.acp.permission_policy.as_deref(), Some("turbo"));
        assert_eq!(c2.cascade.len(), 2);
    }

    #[test]
    fn load_config_rejects_forbidden_and_literal_pass_env_map() {
        let tmp = tempfile::tempdir().unwrap();
        let p1 = tmp.path().join("models.json");
        fs::write(
            &p1,
            serde_json::to_string(&json!({
                "acp": { "passEnvMap": { "FOO": "ANTIGRAVITY_CSRF_TOKEN" } },
                "cascade": []
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(load_config(&p1).is_err());

        let p2 = tmp.path().join("models2.json");
        fs::write(
            &p2,
            serde_json::to_string(&json!({
                "acp": { "passEnvMap": { "FOO": "GOOGLE_APPLICATION_CREDENTIALS" } },
                "cascade": []
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(load_config(&p2).is_err());

        let p3 = tmp.path().join("models3.json");
        let fake_key = concat!("sk-live-", "abcdef1234567890");
        fs::write(
            &p3,
            serde_json::to_string(&json!({
                "acp": { "passEnvMap": { "FOO": fake_key } },
                "cascade": []
            }))
            .unwrap(),
        )
        .unwrap();
        let err = load_config(&p3).unwrap_err().to_string();
        assert!(!err.contains(fake_key), "error must never echo literal key");
    }

    #[test]
    fn build_sanitized_env_strips_tos_and_applies_ca_and_pass_map() {
        let tmp = tempfile::tempdir().unwrap();
        let ca_path = tmp.path().join("ca.pem");
        fs::write(&ca_path, "cert").unwrap();

        let mut base = BTreeMap::new();
        base.insert("PATH".to_string(), "/bin".to_string());
        base.insert("GOOGLE_API_KEY".to_string(), "g-secret".to_string());
        base.insert("gemini_api_key".to_string(), "gem-secret".to_string());
        base.insert("ANTIGRAVITY_CSRF_TOKEN".to_string(), "ag-csrf".to_string());
        base.insert("CLOUDSDK_CONFIG".to_string(), "/cfg".to_string());
        base.insert("SAFE_VAR".to_string(), "ok".to_string());

        let mut pass_map = IndexMap::new();
        pass_map.insert("DIRAC_API_KEY".to_string(), "GEMINI_API_KEY".to_string());
        pass_map.insert("BAD_KEY".to_string(), "ANTIGRAVITY_CSRF_TOKEN".to_string());

        let acp_cfg = AcpConfig {
            default_ca_bundle: Some(ca_path.to_string_lossy().into_owned()),
            pass_env_map: pass_map,
            route_model_env: Some("DIRAC_MODEL".to_string()),
            default_model: Some("gemini-4-helium".to_string()),
            ..Default::default()
        };
        let env = build_sanitized_env_from(&base, &acp_cfg, None);
        assert!(!env.contains_key("GOOGLE_API_KEY"));
        assert!(!env.contains_key("gemini_api_key"));
        assert!(!env.contains_key("ANTIGRAVITY_CSRF_TOKEN"));
        assert!(!env.contains_key("CLOUDSDK_CONFIG"));
        assert!(!env.contains_key("BAD_KEY"));
        assert_eq!(env.get("SAFE_VAR").map(String::as_str), Some("ok"));
        assert_eq!(
            env.get("DIRAC_API_KEY").map(String::as_str),
            Some("gem-secret")
        );
        assert_eq!(
            env.get("DIRAC_MODEL").map(String::as_str),
            Some("gemini-4-helium")
        );
        for ca_key in [
            "NODE_EXTRA_CA_CERTS",
            "SSL_CERT_FILE",
            "REQUESTS_CA_BUNDLE",
            "GIT_SSL_CAINFO",
        ] {
            assert_eq!(
                env.get(ca_key).map(String::as_str),
                Some(ca_path.to_string_lossy().as_ref())
            );
        }
    }

    #[test]
    fn select_routes_preserves_tier_hierarchy_and_confidential_filter() {
        let mut tiers = IndexMap::new();
        tiers.insert(
            "advanced".to_string(),
            TierConfig {
                routes: vec!["adv-slow".to_string(), "adv-stealth".to_string()],
                fallback_tier: Some("routine".to_string()),
                ..Default::default()
            },
        );
        tiers.insert(
            "routine".to_string(),
            TierConfig {
                routes: vec!["rt-fast".to_string()],
                fallback_tier: None,
                ..Default::default()
            },
        );
        let cfg = RouterConfig {
            routing: Some(RoutingConfig {
                strategy: Some("adaptive".to_string()),
                min_samples: Some(5),
                gamma: Some(0.85),
                ..Default::default()
            }),
            tiers,
            cascade: vec![
                RouteConfig {
                    id: "adv-slow".into(),
                    route_type: "openai_chat".into(),
                    model: "m-adv".into(),
                    ..Default::default()
                },
                RouteConfig {
                    id: "adv-stealth".into(),
                    route_type: "openai_chat".into(),
                    model: "m-stealth".into(),
                    tags: vec!["stealth".into()],
                    ..Default::default()
                },
                RouteConfig {
                    id: "rt-fast".into(),
                    route_type: "openai_chat".into(),
                    model: "m-rt".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let mut adaptive = BTreeMap::new();
        adaptive.insert(
            "adv-slow".to_string(),
            AdaptiveRouteScore {
                score: 0.72,
                samples: 10,
                eligible: true,
            },
        );
        adaptive.insert(
            "rt-fast".to_string(),
            AdaptiveRouteScore {
                score: 0.99,
                samples: 10,
                eligible: true,
            },
        );

        let ranked = select_routes(
            &cfg,
            &SelectRoutesOptions {
                tier: Some("advanced"),
                confidential_only: true,
                adaptive_scores: Some(&adaptive),
                routing_strategy: Some("adaptive"),
                ..Default::default()
            },
        );
        let ids: Vec<&str> = ranked.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["adv-slow", "rt-fast"]);
    }

    #[test]
    fn classify_limit_distinguishes_strict_prose_from_diagnostics() {
        assert_eq!(
            classify_limit("429 Too Many Requests", false),
            Some("rate_limit")
        );
        assert_eq!(
            classify_limit("I fixed the quota exceeded handler in billing.js", true),
            None
        );
        assert_eq!(
            classify_limit("API Error: quota exceeded for this month", true),
            Some("quota")
        );
        assert_eq!(
            classify_limit("model not found: foo-bar", false),
            Some("model_unavailable")
        );
        assert_eq!(
            classify_limit("maximum context length exceeded", false),
            Some("context_length")
        );
        assert_eq!(
            classify_limit("401 unauthorized token expired", false),
            Some("auth_expired")
        );
    }

    #[test]
    fn load_images_encodes_png_and_skips_unsupported() {
        let tmp = tempfile::tempdir().unwrap();
        let img = tmp.path().join("ok.png");
        fs::write(&img, [0x89u8, 0x50, 0x4E, 0x47]).unwrap();
        let bad = tmp.path().join("nope.bmp");
        fs::write(&bad, [0u8; 4]).unwrap();

        let res = load_images(&["ok.png".into(), "nope.bmp".into()], Some(tmp.path()));
        assert_eq!(res.images.len(), 1);
        assert_eq!(res.images[0].mime_type, "image/png");
        assert_eq!(res.notes.len(), 1);
    }

    #[tokio::test]
    async fn probe_tcp_port_detects_listener_and_invalid_url() {
        assert!(!probe_tcp_port("not-a-url", 200).await);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(probe_tcp_port(&format!("http://127.0.0.1:{port}/v1"), 500).await);
    }
}
