//! Shared thread-safe runtime state and environment/engine helpers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use agyro_acp::{resolve_opencode_bin, resolve_vibe_bin, PERMISSION_POLICIES};
use agyro_core::config::{
    build_sanitized_env, load_config, resolve_acp_engine, ConfigError, RouterConfig,
};
use agyro_core::usage::{
    fetch_external_balances, get_cached_external_balances, get_stale_or_cached_external_balances,
    ExternalBalances,
};
use chrono::Utc;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

pub use crate::state_builder::{build_capabilities_for_state, build_router_state};

pub const RECENT_RUNS_CAP: usize = 8;
pub const PAUSED_META_TTL_MS: i64 = 15 * 60 * 1000;
pub const ASYNC_TASK_TTL_MS: i64 = 30 * 60 * 1000;
pub const MAX_ASYNC_TASKS: usize = 100;
pub const MAX_KNOWN_SECRETS: usize = 200;

pub(crate) fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(crate) fn path_exists_nonempty(p: Option<&str>) -> bool {
    p.map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|s| Path::new(s).exists())
}

/// Live active task entry rendered in the GUI panel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveTaskView {
    pub id: String,
    pub route_id: String,
    pub engine: String,
    pub model: String,
    pub label: String,
    pub started_at: String,
    pub task_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_tag: Option<String>,
}

/// Recent completed task entry rendered in the GUI panel (newest-first, capped at 8).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentRunView {
    pub id: String,
    pub route_id: String,
    pub engine: String,
    pub model: String,
    pub label: String,
    pub status: String,
    pub started_at: String,
    pub finished_at: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Record for an asynchronous `delegate_smart_task(async=true)` job.
#[derive(Debug, Clone)]
pub struct AsyncTaskRecord {
    pub id: String,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub finished_at_ms: Option<i64>,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub cancel_token: CancellationToken,
}

/// Resolve `models.json` path from env vars or executable / router directory.
pub fn resolve_config_path() -> PathBuf {
    for var in ["AGYRO_CONFIG", "SMART_ROUTER_CONFIG"] {
        if let Ok(val) = env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("models.json");
            if sibling.exists() {
                return sibling;
            }
            if let Some(parent) = dir.parent() {
                let parent_cfg = parent.join("models.json");
                if parent_cfg.exists() {
                    return parent_cfg;
                }
            }
        }
    }
    PathBuf::from("models.json")
}

/// Resolve `runs/` directory from env var or sibling to `config_path`.
pub fn resolve_runs_dir(config_path: &Path) -> PathBuf {
    if let Ok(val) = env::var("AGYRO_RUNS_DIR") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(parent) = config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        return parent.join("runs");
    }
    PathBuf::from("runs")
}

/// Shared runtime state passed across all MCP tool handlers.
pub struct ServerRuntimeState {
    pub config_path: PathBuf,
    pub runs_dir: PathBuf,
    pub ledger_path: Option<PathBuf>,
    pub active_tasks: Mutex<IndexMap<String, ActiveTaskView>>,
    pub recent_runs: Mutex<Vec<RecentRunView>>,
    pub in_flight_requests: Mutex<HashMap<String, CancellationToken>>,
    pub async_tasks: Mutex<IndexMap<String, AsyncTaskRecord>>,
    pub paused_meta: Mutex<HashMap<String, Value>>,
    pub resource_subscriptions: Mutex<HashSet<String>>,
    pub known_secrets: Mutex<Vec<String>>,
    pub seq: AtomicU64,
}

impl ServerRuntimeState {
    /// Construct runtime state from environment defaults.
    pub fn from_env() -> Self {
        let config_path = resolve_config_path();
        let runs_dir = resolve_runs_dir(&config_path);
        Self::with_paths(config_path, runs_dir, None)
    }

    /// Construct runtime state with explicit paths (used in isolated tests).
    pub fn with_paths(
        config_path: PathBuf,
        runs_dir: PathBuf,
        ledger_path: Option<PathBuf>,
    ) -> Self {
        Self {
            config_path,
            runs_dir,
            ledger_path,
            active_tasks: Mutex::new(IndexMap::new()),
            recent_runs: Mutex::new(Vec::new()),
            in_flight_requests: Mutex::new(HashMap::new()),
            async_tasks: Mutex::new(IndexMap::new()),
            paused_meta: Mutex::new(HashMap::new()),
            resource_subscriptions: Mutex::new(HashSet::new()),
            known_secrets: Mutex::new(Vec::new()),
            seq: AtomicU64::new(0),
        }
    }

    /// Allocate a monotonically increasing task sequence number.
    pub fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Register known secret values for log redaction (length >= 8, capped at 200).
    pub fn register_known_secrets(&self, values: &[String]) {
        let mut secrets = lock_unpoisoned(&self.known_secrets);
        for v in values {
            if secrets.len() >= MAX_KNOWN_SECRETS {
                break;
            }
            if v.chars().count() >= 8 && !secrets.iter().any(|s| s == v) {
                secrets.push(v.clone());
            }
        }
    }

    /// Snapshot known secrets for redaction without holding the lock.
    pub fn known_secrets_snapshot(&self) -> Vec<String> {
        lock_unpoisoned(&self.known_secrets).clone()
    }

    /// Record a completed run at the front of `recent_runs` (capped at 8).
    pub fn push_recent_run(&self, run: RecentRunView) {
        let mut runs = lock_unpoisoned(&self.recent_runs);
        runs.insert(0, run);
        runs.truncate(RECENT_RUNS_CAP);
    }

    /// Sweep expired paused session metadata and finished async tasks.
    pub fn sweep_expired(&self) {
        let now_ms = Utc::now().timestamp_millis();
        {
            let mut paused = lock_unpoisoned(&self.paused_meta);
            let expired: Vec<String> = paused
                .iter()
                .filter_map(|(sid, meta)| {
                    let exp = meta.get("expiresAtMs").and_then(Value::as_i64)?;
                    (exp < now_ms).then(|| sid.clone())
                })
                .collect();
            for sid in expired {
                paused.remove(&sid);
                agyro_acp::cancel_paused_session(&sid);
            }
        }
        {
            let mut tasks = lock_unpoisoned(&self.async_tasks);
            let expired: Vec<String> = tasks
                .iter()
                .filter_map(|(tid, rec)| {
                    if rec.status == "running" {
                        return None;
                    }
                    let fin = rec.finished_at_ms?;
                    (now_ms - fin > ASYNC_TASK_TTL_MS).then(|| tid.clone())
                })
                .collect();
            for tid in expired {
                tasks.shift_remove(&tid);
            }
            while tasks.len() > MAX_ASYNC_TASKS {
                let oldest = tasks
                    .iter()
                    .filter(|(_, r)| r.status != "running")
                    .min_by_key(|(_, r)| r.finished_at_ms.unwrap_or(0))
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(k) => {
                        tasks.shift_remove(&k);
                    }
                    None => break,
                }
            }
        }
    }

    /// Load config from `self.config_path` (sync helper; call via `spawn_blocking` in async code).
    pub fn load_cfg(&self) -> Result<RouterConfig, ConfigError> {
        load_config(&self.config_path)
    }

    /// Async-safe config loader that runs disk I/O on a blocking thread.
    pub async fn load_cfg_async(&self) -> Result<RouterConfig, ConfigError> {
        let path = self.config_path.clone();
        match tokio::task::spawn_blocking(move || load_config(&path)).await {
            Ok(res) => res,
            Err(join_err) => Err(ConfigError::Validation(format!(
                "config loader join error: {join_err}"
            ))),
        }
    }

    /// Effective `locks_dir` inside `self.runs_dir`.
    pub fn locks_dir(&self) -> PathBuf {
        self.runs_dir.join("locks")
    }

    /// Path to ledger override or `None` to use core env default.
    pub fn ledger_path_opt(&self) -> Option<&Path> {
        self.ledger_path.as_deref()
    }
}

/// Resolve effective ACP permission policy globally or for a specific tier.
pub fn resolve_permission_policy(cfg: &RouterConfig, tier_name: Option<&str>) -> String {
    let global_policy = cfg
        .acp
        .permission_policy
        .as_deref()
        .filter(|p| PERMISSION_POLICIES.contains(p))
        .unwrap_or("turbo");
    if let Some(tname) = tier_name.filter(|t| !t.is_empty() && *t != "auto") {
        let tier_policy = cfg
            .tiers
            .get(tname)
            .and_then(|t| t.extra.get("permissionPolicy"))
            .and_then(Value::as_str);
        if let Some(tp) = tier_policy {
            if tp != "inherit" && PERMISSION_POLICIES.contains(&tp) {
                return tp.to_string();
            }
        }
    }
    global_policy.to_string()
}

/// Compute availability of each configured ACP engine.
///
/// For native-shimmed engines (`opencode`, `vibe`), checks either `cliScript` OR the resolved
/// native binary (`OPENCODE_ACP_BIN` / `VIBE_ACP_BIN` / default install path), so standalone
/// `agyro.exe` reports them as available even when `*-acp-shim.mjs` files are absent.
pub fn compute_engines_available(cfg: &RouterConfig) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    let names: Vec<String> = if cfg.acp_engines.is_empty() {
        vec!["commandcode".to_string()]
    } else {
        cfg.acp_engines.keys().cloned().collect()
    };

    for name in names {
        let resolved = resolve_acp_engine(cfg, &name);
        let script_ok = path_exists_nonempty(resolved.config.cli_script.as_deref());
        let native_ok = if name.eq_ignore_ascii_case("opencode") {
            let env_map = build_sanitized_env(&resolved.config, None);
            resolve_opencode_bin(&env_map).exists()
        } else if name.eq_ignore_ascii_case("vibe") {
            let env_map = build_sanitized_env(&resolved.config, None);
            resolve_vibe_bin(&env_map).exists()
        } else {
            false
        };
        out.insert(name, script_ok || native_ok);
    }

    if out.is_empty() {
        out.insert(
            "commandcode".to_string(),
            path_exists_nonempty(cfg.acp.cli_script.as_deref()),
        );
    }
    out
}

/// Extract per-engine concurrency limits from `cfg.extra["engineLimits"]`.
pub fn engine_caps_from_config(cfg: &RouterConfig) -> HashMap<String, usize> {
    let mut caps = HashMap::new();
    if let Some(obj) = cfg.extra.get("engineLimits").and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(n) = v.as_u64() {
                caps.insert(k.clone(), n as usize);
            }
        }
    }
    caps
}

/// Stale-While-Revalidate balance fetcher (0 ms when cached/stale data exists, bounded on cold start).
pub async fn fetch_balances_non_blocking(timeout_ms: u64) -> Option<ExternalBalances> {
    let (data, stale) = get_stale_or_cached_external_balances();
    if let Some(cached) = data {
        if stale {
            tokio::spawn(async move {
                let _bal = fetch_external_balances(false, None).await;
            });
        }
        return Some(cached);
    }
    match tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        fetch_external_balances(false, None),
    )
    .await
    {
        Ok(bal) => Some(bal),
        Err(_) => get_cached_external_balances(),
    }
}
