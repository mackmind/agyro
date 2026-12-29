//! Unified usage & limit tracker for `agyro-core`.
//!
//! 1:1 parity with `router/usage-tracker.mjs`:
//! - Local JSONL ledger (`runs/usage-ledger.jsonl`) with `mtime:size` cache & monthly rotation
//! - Secret-redacted recording, cooldown persistence (`cooldowns.json`), and shared `CircuitBreakerStore`
//! - `parse_reset_delay_sec`, `is_deepseek_off_peak_utc`, monthly budget guards, EWMA adaptive scores
//! - Route health map, usage summary (`today`/`7d`/`30d`/`all`), exhausted provider detection
//! - On-demand external balance fetchers (`balances.rs`) & Markdown formatter

mod balances;
#[cfg(test)]
mod tests;

pub use balances::{
    compute_exhausted_providers, exhausted_providers_flags, fetch_external_balances,
    format_usage_markdown, get_cached_external_balances, get_stale_or_cached_external_balances,
    probe_siliconflow_balance, DeepSeekBalance, DeepSeekBalanceInfo, ExternalBalances,
    OpenCodeStats, OpenCodeTopModel, OpenRouterBalance, ProviderBalances, SiliconFlowBalance,
    BALANCE_CACHE_TTL_MS, SILICONFLOW_PROBE_TTL_MS,
};

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Timelike, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::circuit_breaker::{CircuitBreakerStore, RecordFailureOptions, RoutePoolInfo, RouteRef};
use crate::config::{AdaptiveRouteScore, CooldownInfo, RouteHealthStat, RouterConfig};
use crate::otel::export_otlp_span;
use crate::redact::redact_secrets;

/// Single usage event / persisted JSONL ledger entry (`camelCase`, forward-compatible via `extra`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default)]
    pub duration_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_kind: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    #[serde(default)]
    pub tokens_estimated: bool,
    #[serde(default)]
    pub saved_agy_turn: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_headers: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w1_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w2_blocking_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ccu_used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// Alias matching existing `LedgerEntry` references.
pub type LedgerEntry = UsageEvent;

/// Persisted cooldown entry for a single route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteCooldown {
    pub kind: String,
    #[serde(default)]
    pub until_ms: Option<i64>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_sec: Option<i64>,
}

impl RouteCooldown {
    pub fn to_cooldown_info(&self) -> CooldownInfo {
        CooldownInfo {
            kind: self.kind.clone(),
            until_ms: self.until_ms,
            reason: if self.reason.is_empty() {
                None
            } else {
                Some(self.reason.clone())
            },
        }
    }
}

/// Options for [`record_usage_event`].
#[derive(Debug, Clone, Default)]
pub struct RecordUsageOptions<'a> {
    pub ledger_path: Option<&'a Path>,
    pub skip_cooldown: bool,
    pub now_ms: Option<i64>,
}

/// Result of [`rotate_ledger_if_needed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerRotationResult {
    pub rotated: bool,
    pub archived: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub months: Vec<String>,
}

/// Aggregated counters for totals / per-route / per-engine / per-tier buckets.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBucket {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    pub calls: u64,
    pub ok: u64,
    pub errors: u64,
    pub rate_limits: u64,
    pub quotas: u64,
    pub auth_expired: u64,
    pub model_unavailable: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cached_tokens: u64,
    pub saved_agy_turns: u64,
    pub avg_duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown: Option<RouteCooldown>,
    #[serde(skip)]
    total_duration_ms: f64,
}

impl UsageBucket {
    fn fold(&mut self, ev: &LedgerEntry) {
        self.calls += 1;
        match ev.status.as_deref() {
            Some("ok") => self.ok += 1,
            Some("error") => self.errors += 1,
            _ => {}
        }
        match ev.limit_kind.as_deref() {
            Some("rate_limit") => self.rate_limits += 1,
            Some("quota") => self.quotas += 1,
            Some("auth_expired") => self.auth_expired += 1,
            Some("model_unavailable") => self.model_unavailable += 1,
            _ => {}
        }
        self.input_tokens = self.input_tokens.saturating_add(ev.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(ev.output_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(ev.reasoning_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(ev.cached_tokens);
        if ev.saved_agy_turn {
            self.saved_agy_turns += 1;
        }
        if ev.duration_ms.is_finite() && ev.duration_ms > 0.0 {
            self.total_duration_ms += ev.duration_ms;
        }
    }

    fn finalize(mut self) -> Self {
        self.avg_duration_ms = if self.calls > 0 {
            (self.total_duration_ms / self.calls as f64).round() as u64
        } else {
            0
        };
        self
    }
}

/// Usage summary returned by [`read_usage_summary`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    pub period: String,
    pub updated_at: String,
    pub totals: UsageBucket,
    pub by_route: Vec<UsageBucket>,
    /// Legacy alias matching `usage-tracker.mjs` (`byHarness`).
    pub by_harness: Vec<UsageBucket>,
    /// Same per-engine buckets exposed as `byEngine`.
    pub by_engine: Vec<UsageBucket>,
    pub by_tier: Vec<UsageBucket>,
    pub active_cooldowns: BTreeMap<String, RouteCooldown>,
}

/// Options for [`compute_adaptive_route_scores`].
#[derive(Debug, Clone)]
pub struct AdaptiveScoresOptions<'a> {
    pub ledger_path: Option<&'a Path>,
    pub gamma: f64,
    pub min_samples: usize,
    pub window_days: u64,
    pub kind: Option<&'a str>,
    pub now_ms: Option<i64>,
}

impl Default for AdaptiveScoresOptions<'_> {
    fn default() -> Self {
        Self {
            ledger_path: None,
            gamma: 0.85,
            min_samples: 5,
            window_days: 14,
            kind: None,
            now_ms: None,
        }
    }
}

/// Detailed EWMA adaptive score for a single route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdaptiveScoreDetail {
    pub samples: usize,
    pub eligible: bool,
    pub ewma_ok: f64,
    pub ewma_latency_ms: u64,
    pub ewma_w1: f64,
    pub score: f64,
}

impl AdaptiveScoreDetail {
    pub fn to_route_score(&self) -> AdaptiveRouteScore {
        AdaptiveRouteScore {
            score: self.score,
            samples: self.samples,
            eligible: self.eligible,
        }
    }
}

/// Detailed route health statistics for a single route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteHealth {
    pub calls: u64,
    pub ok: u64,
    pub ok_pct: f64,
    pub avg_duration_ms: u64,
    pub consecutive_failures: u32,
    pub degraded: bool,
}

impl RouteHealth {
    pub fn to_health_stat(&self) -> RouteHealthStat {
        RouteHealthStat {
            degraded: self.degraded,
            consecutive_failures: self.consecutive_failures,
        }
    }
}

/// Monthly budget accounting status for a paid model family.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthlyBudgetStatus {
    pub family: String,
    pub month_key: String,
    pub calls: u64,
    pub spent_usd: f64,
    pub spent_pln: f64,
    pub limit_usd: f64,
    pub limit_pln: f64,
    pub pct: f64,
    pub has_estimated_entries: bool,
    pub warn: bool,
    pub blocked: bool,
}

struct LedgerCache {
    path: Option<PathBuf>,
    sig: String,
    entries: Vec<LedgerEntry>,
}

struct CooldownState {
    cooldowns: BTreeMap<String, RouteCooldown>,
    active_path: Option<PathBuf>,
    last_env_path: Option<PathBuf>,
}

fn ledger_cache() -> &'static Mutex<LedgerCache> {
    static CACHE: OnceLock<Mutex<LedgerCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(LedgerCache {
            path: None,
            sig: String::new(),
            entries: Vec::new(),
        })
    })
}

fn cooldown_state() -> &'static Mutex<CooldownState> {
    static STATE: OnceLock<Mutex<CooldownState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(CooldownState {
            cooldowns: BTreeMap::new(),
            active_path: None,
            last_env_path: None,
        })
    })
}

fn cb_store_global() -> &'static Mutex<CircuitBreakerStore> {
    static STORE: OnceLock<Mutex<CircuitBreakerStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(CircuitBreakerStore::in_memory()))
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(crate) fn now_ms_utc() -> i64 {
    Utc::now().timestamp_millis()
}

pub(crate) fn iso_from_ms(ms: i64) -> String {
    match Utc.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        None => Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }
}

pub(crate) fn parse_ts_ms(ts: Option<&str>) -> Option<i64> {
    let s = ts?.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        return Some(dt.timestamp_millis());
    }
    None
}

pub(crate) fn month_bounds(now_ms: i64) -> (String, i64, i64) {
    let (year, month) = match Local.timestamp_millis_opt(now_ms).single() {
        Some(dt) => (dt.year(), dt.month()),
        None => {
            let dt = Utc
                .timestamp_millis_opt(now_ms)
                .single()
                .unwrap_or_else(Utc::now);
            (dt.year(), dt.month())
        }
    };
    let month_key = format!("{year:04}-{month:02}");
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let start_ms = NaiveDate::from_ymd_opt(year, month, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .and_then(|ndt| Local.from_local_datetime(&ndt).earliest())
        .map_or(now_ms, |dt| dt.timestamp_millis());
    let end_ms = NaiveDate::from_ymd_opt(next_year, next_month, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .and_then(|ndt| Local.from_local_datetime(&ndt).earliest())
        .map_or(start_ms + 31 * 86_400_000, |dt| dt.timestamp_millis());
    (month_key, start_ms, end_ms)
}

pub fn default_runs_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("AGYRO_RUNS_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    PathBuf::from("runs")
}

pub fn get_ledger_path() -> PathBuf {
    for var in ["AGYRO_LEDGER", "SMART_ROUTER_LEDGER"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
    }
    default_runs_dir().join("usage-ledger.jsonl")
}

pub fn get_cooldowns_path() -> PathBuf {
    if let Ok(val) = std::env::var("AGYRO_COOLDOWNS") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let ledger = get_ledger_path();
    let parent = ledger
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    parent.join("cooldowns.json")
}

fn cb_path_for_cooldowns(cd_path: &Path) -> PathBuf {
    let parent = cd_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    parent.join("circuit-breakers.json")
}

fn cooldowns_path_for_ledger(ledger_path: &Path) -> PathBuf {
    if let Ok(val) = std::env::var("AGYRO_COOLDOWNS") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    for var in ["AGYRO_LEDGER", "SMART_ROUTER_LEDGER"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let p = Path::new(trimmed);
                let parent = p
                    .parent()
                    .filter(|d| !d.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                return parent.join("cooldowns.json");
            }
        }
    }
    let parent = ledger_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    parent.join("cooldowns.json")
}

fn read_cooldowns_file(path: &Path, now_ms: i64) -> BTreeMap<String, RouteCooldown> {
    let mut out = BTreeMap::new();
    let Ok(raw) = fs::read_to_string(path) else {
        return out;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return out;
    };
    let Some(obj) = val.as_object() else {
        return out;
    };
    for (id, entry) in obj {
        let Ok(mut cd) = serde_json::from_value::<RouteCooldown>(entry.clone()) else {
            continue;
        };
        if cd.kind != "auth_expired" {
            if let Some(until) = cd.until_ms {
                if now_ms > until {
                    continue;
                }
            }
        }
        cd.remaining_sec = None;
        out.insert(id.clone(), cd);
    }
    out
}

fn persist_cooldowns(path: &Path, map: &BTreeMap<String, RouteCooldown>, now_ms: i64) {
    let mut filtered = BTreeMap::new();
    for (id, cd) in map {
        if cd.kind != "auth_expired" {
            if let Some(until) = cd.until_ms {
                if now_ms > until {
                    continue;
                }
            }
        }
        let mut copy = cd.clone();
        copy.remaining_sec = None;
        copy.reason = redact_secrets(&copy.reason, &[]);
        filtered.insert(id.clone(), copy);
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(err) = fs::create_dir_all(parent) {
                eprintln!("[router] warning: mkdir cooldowns failed: {err}");
                return;
            }
        }
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp_path = PathBuf::from(tmp);
    let Ok(json) = serde_json::to_string_pretty(&filtered) else {
        return;
    };
    if let Err(err) = fs::write(&tmp_path, format!("{json}\n")) {
        eprintln!("[router] warning: write cooldowns tmp failed: {err}");
        return;
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        eprintln!("[router] warning: rename cooldowns failed: {err}");
    }
}

fn load_cooldowns_from_path(path: &Path, now_ms: i64) {
    let loaded = read_cooldowns_file(path, now_ms);
    let cb_path = cb_path_for_cooldowns(path);
    {
        let mut cb = lock_unpoisoned(cb_store_global());
        *cb = CircuitBreakerStore::new(Some(cb_path), Some(path.to_path_buf()));
    }
    let mut st = lock_unpoisoned(cooldown_state());
    st.cooldowns = loaded;
    st.active_path = Some(path.to_path_buf());
}

fn sync_cooldowns_for_env(now_ms: i64) {
    let env_path = get_cooldowns_path();
    let needs_load = {
        let st = lock_unpoisoned(cooldown_state());
        st.active_path.is_none() || st.last_env_path.as_deref() != Some(env_path.as_path())
    };
    if needs_load {
        load_cooldowns_from_path(&env_path, now_ms);
        let mut st = lock_unpoisoned(cooldown_state());
        st.last_env_path = Some(env_path);
    }
}

fn ensure_cooldowns_path_loaded(path: &Path, now_ms: i64) {
    let needs_load = {
        let st = lock_unpoisoned(cooldown_state());
        st.active_path.as_deref() != Some(path)
    };
    if needs_load {
        load_cooldowns_from_path(path, now_ms);
    }
    let env_path = get_cooldowns_path();
    let mut st = lock_unpoisoned(cooldown_state());
    st.last_env_path = Some(env_path);
}

/// Force-reload cooldowns and circuit breaker state from `cooldowns_path`.
pub fn reload_cooldowns_for_path(cooldowns_path: Option<&Path>) -> BTreeMap<String, RouteCooldown> {
    let now = now_ms_utc();
    let target = cooldowns_path.map_or_else(get_cooldowns_path, Path::to_path_buf);
    load_cooldowns_from_path(&target, now);
    let env_path = get_cooldowns_path();
    {
        let mut st = lock_unpoisoned(cooldown_state());
        st.last_env_path = Some(env_path);
    }
    get_all_cooldowns()
}

/// Access the global synchronized [`CircuitBreakerStore`] after syncing for current env.
pub fn get_circuit_breaker_store() -> &'static Mutex<CircuitBreakerStore> {
    sync_cooldowns_for_env(now_ms_utc());
    cb_store_global()
}

/// Return a snapshot of all non-closed circuit breaker entries.
pub fn get_circuit_breaker_snapshot(now_ms: Option<i64>) -> crate::circuit_breaker::CbSnapshot {
    let ts = now_ms.unwrap_or_else(now_ms_utc);
    sync_cooldowns_for_env(ts);
    let mut cb = lock_unpoisoned(cb_store_global());
    cb.snapshot(ts)
}

/// Rough token estimate matching `ceil(chars / 4)`.
pub fn estimate_tokens(text: &str) -> u64 {
    let len = text.chars().count();
    if len == 0 {
        0
    } else {
        (len.div_ceil(4) as u64).max(1)
    }
}

fn with_remaining_sec(cd: &RouteCooldown, now_ms: i64) -> RouteCooldown {
    let mut copy = cd.clone();
    copy.remaining_sec = cd
        .until_ms
        .map(|until| ((until - now_ms) as f64 / 1000.0).round().max(0.0) as i64);
    copy
}

/// Return active cooldown for `route_id` (expiring stale non-auth entries).
pub fn get_route_cooldown(route_id: &str) -> Option<RouteCooldown> {
    let now = now_ms_utc();
    sync_cooldowns_for_env(now);
    let (active_path, snapshot_map) = {
        let mut st = lock_unpoisoned(cooldown_state());
        let cd = st.cooldowns.get(route_id).cloned()?;
        if cd.kind != "auth_expired" {
            if let Some(until) = cd.until_ms {
                if now > until {
                    st.cooldowns.remove(route_id);
                    let p = st.active_path.clone().unwrap_or_else(get_cooldowns_path);
                    let map = st.cooldowns.clone();
                    (p, map)
                } else {
                    return Some(with_remaining_sec(&cd, now));
                }
            } else {
                return Some(with_remaining_sec(&cd, now));
            }
        } else {
            return Some(with_remaining_sec(&cd, now));
        }
    };
    persist_cooldowns(&active_path, &snapshot_map, now);
    None
}

/// Clear cooldown and circuit breaker entry for a single route.
pub fn clear_route_cooldown(route_id: &str) -> bool {
    let now = now_ms_utc();
    sync_cooldowns_for_env(now);
    let (deleted, active_path, snapshot_map) = {
        let mut st = lock_unpoisoned(cooldown_state());
        let deleted = st.cooldowns.remove(route_id).is_some();
        let p = st.active_path.clone().unwrap_or_else(get_cooldowns_path);
        let map = st.cooldowns.clone();
        (deleted, p, map)
    };
    {
        let mut cb = lock_unpoisoned(cb_store_global());
        cb.clear(Some(route_id));
    }
    if deleted {
        persist_cooldowns(&active_path, &snapshot_map, now);
    }
    deleted
}

/// Clear all cooldowns (optionally restricted to matching `kind`).
pub fn clear_all_cooldowns(kind: Option<&str>) -> usize {
    let now = now_ms_utc();
    sync_cooldowns_for_env(now);
    let (cleared_ids, active_path, snapshot_map) = {
        let mut st = lock_unpoisoned(cooldown_state());
        let to_remove: Vec<String> = st
            .cooldowns
            .iter()
            .filter(|(_, cd)| kind.is_none_or(|k| cd.kind == k))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &to_remove {
            st.cooldowns.remove(id);
        }
        let p = st.active_path.clone().unwrap_or_else(get_cooldowns_path);
        let map = st.cooldowns.clone();
        (to_remove, p, map)
    };
    {
        let mut cb = lock_unpoisoned(cb_store_global());
        if kind.is_none() {
            cb.clear(None);
        } else {
            for id in &cleared_ids {
                cb.clear(Some(id));
            }
        }
    }
    if !cleared_ids.is_empty() {
        persist_cooldowns(&active_path, &snapshot_map, now);
    }
    cleared_ids.len()
}

/// Return all currently active cooldowns with computed `remaining_sec`.
pub fn get_all_cooldowns() -> BTreeMap<String, RouteCooldown> {
    let now = now_ms_utc();
    sync_cooldowns_for_env(now);
    let ids: Vec<String> = {
        let st = lock_unpoisoned(cooldown_state());
        st.cooldowns.keys().cloned().collect()
    };
    let mut out = BTreeMap::new();
    for id in ids {
        if let Some(cd) = get_route_cooldown(&id) {
            out.insert(id, cd);
        }
    }
    out
}

fn clamp_delay_sec(sec: f64) -> Option<u64> {
    if !sec.is_finite() {
        return None;
    }
    Some(sec.ceil().clamp(5.0, 300.0) as u64)
}

fn parse_compound_duration_sec(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut total = 0.0;
    let mut matched = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let num_start = i;
        let mut saw_dot = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b.is_ascii_digit() {
                i += 1;
            } else if b == b'.' && !saw_dot {
                saw_dot = true;
                i += 1;
            } else {
                break;
            }
        }
        if i == num_start || bytes[i - 1] == b'.' {
            return None;
        }
        let val = s[num_start..i].parse::<f64>().ok()?;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = s[unit_start..i].to_ascii_lowercase();
        match unit.as_str() {
            "h" => total += val * 3600.0,
            "m" => total += val * 60.0,
            "s" => total += val,
            "ms" => total += val / 1000.0,
            _ => return None,
        }
        matched = true;
    }
    if matched {
        Some(total)
    } else {
        None
    }
}

fn parse_reset_value(raw: &str, now_ms: i64) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        if let Ok(n) = s.parse::<f64>() {
            if n.is_finite() {
                let sec = if n >= 1e12 {
                    (n - now_ms as f64) / 1000.0
                } else if n >= 1e9 {
                    n - (now_ms as f64 / 1000.0)
                } else {
                    n
                };
                return clamp_delay_sec(sec);
            }
        }
        return None;
    }
    if let Some(total_sec) = parse_compound_duration_sec(s) {
        return clamp_delay_sec(total_sec);
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        let sec = (dt.timestamp_millis() - now_ms) as f64 / 1000.0;
        return clamp_delay_sec(sec);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        let sec = (dt.timestamp_millis() - now_ms) as f64 / 1000.0;
        return clamp_delay_sec(sec);
    }
    None
}

/// Parse rate-limit reset delay from HTTP response headers, clamped to `[5, 300]` seconds.
///
/// Supports numeric seconds, Unix seconds/ms timestamps, compound durations (`1m30s`, `500ms`),
/// and RFC 2822 / RFC 3339 HTTP dates.
pub fn parse_reset_delay_sec(headers: &HashMap<String, String>, now_ms: i64) -> Option<u64> {
    let candidates = [
        "retry-after",
        "x-ratelimit-reset-requests",
        "x-ratelimit-reset",
        "ratelimit-reset",
    ];
    for name in candidates {
        let val = headers.get(name).or_else(|| {
            headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v)
        });
        if let Some(raw) = val {
            if let Some(parsed) = parse_reset_value(raw, now_ms) {
                return Some(parsed);
            }
        }
    }
    None
}

/// DeepSeek off-peak window: 16:30–00:30 UTC (50% discount on DeepSeek V4.1 Flash).
pub fn is_deepseek_off_peak_utc(ts_ms: i64) -> bool {
    let dt = Utc
        .timestamp_millis_opt(ts_ms)
        .single()
        .unwrap_or_else(Utc::now);
    let mins = dt.hour() * 60 + dt.minute();
    !(30..(16 * 60 + 30)).contains(&mins)
}

fn infer_billing_mode(ev: &UsageEvent) -> String {
    if let Some(mode) = ev.billing_mode.as_deref() {
        if matches!(mode, "free" | "paid" | "credits") {
            return mode.to_string();
        }
    }
    let id = ev.route_id.as_deref().unwrap_or("").to_lowercase();
    let model = ev.model.as_deref().unwrap_or("").to_lowercase();
    let eng = ev.engine.as_deref().unwrap_or("").to_lowercase();
    if id.contains("-free")
        || model.contains(":free")
        || model.ends_with("-free")
        || id.contains("promo-model")
    {
        return "free".to_string();
    }
    if eng == "opencode"
        && (id.contains("free") || model.contains("free") || id.contains("lightning"))
    {
        return "free".to_string();
    }
    if matches!(eng.as_str(), "freebuff" | "perch" | "vibe") {
        return "free".to_string();
    }
    if eng == "dirac" {
        return "credits".to_string();
    }
    if matches!(
        ev.api_key_env.as_deref(),
        Some("DEEPSEEK_API_KEY" | "META_API_KEY" | "SILICONFLOW_API_KEY")
    ) {
        return "paid".to_string();
    }
    if id.starts_with("rest-muse-")
        || id.starts_with("rest-deepseek-")
        || id.starts_with("rest-siliconflow-")
    {
        return "paid".to_string();
    }
    if eng == "commandcode"
        && (id.contains("deepseek") || id.contains("muse") || id.contains("ember"))
    {
        return "paid".to_string();
    }
    "credits".to_string()
}

fn ledger_stat_sig(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis());
    Some(format!("{mtime_ms}:{}", meta.len()))
}

/// Read ledger entries with `mtime:size` in-memory caching.
pub fn read_ledger_entries(ledger_path: Option<&Path>) -> Vec<LedgerEntry> {
    let path = ledger_path.map_or_else(get_ledger_path, Path::to_path_buf);
    let Some(sig) = ledger_stat_sig(&path) else {
        return Vec::new();
    };
    {
        let cache = lock_unpoisoned(ledger_cache());
        if cache.path.as_deref() == Some(path.as_path()) && cache.sig == sig {
            return cache.entries.clone();
        }
    }
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(ev) = serde_json::from_str::<LedgerEntry>(trimmed) {
            entries.push(ev);
        }
    }
    let mut cache = lock_unpoisoned(ledger_cache());
    cache.path = Some(path);
    cache.sig = sig;
    cache.entries = entries.clone();
    entries
}

fn is_valid_month_prefix(ts: &str) -> bool {
    let b = ts.as_bytes();
    b.len() >= 7
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && b[4] == b'-'
        && b[5].is_ascii_digit()
        && b[6].is_ascii_digit()
}

/// Archive ledger lines from previous calendar months into `<dir>/archive/usage-ledger-YYYY-MM.jsonl`.
pub fn rotate_ledger_if_needed(
    ledger_path: Option<&Path>,
    now_ms: Option<i64>,
) -> LedgerRotationResult {
    let path = ledger_path.map_or_else(get_ledger_path, Path::to_path_buf);
    if !path.exists() {
        return LedgerRotationResult {
            rotated: false,
            archived: 0,
            months: Vec::new(),
        };
    }
    let ts_now = now_ms.unwrap_or_else(now_ms_utc);
    let (cur_month, _, _) = month_bounds(ts_now);
    let Ok(raw) = fs::read_to_string(&path) else {
        return LedgerRotationResult {
            rotated: false,
            archived: 0,
            months: Vec::new(),
        };
    };
    let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return LedgerRotationResult {
            rotated: false,
            archived: 0,
            months: Vec::new(),
        };
    }
    let mut current_lines: Vec<&str> = Vec::new();
    let mut archive_by_month: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for line in lines {
        let month = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| v.get("ts").and_then(Value::as_str).map(ToString::to_string))
            .filter(|ts| is_valid_month_prefix(ts))
            .map(|ts| ts[..7].to_string());
        match month {
            Some(m) if m < cur_month => archive_by_month.entry(m).or_default().push(line),
            _ => current_lines.push(line),
        }
    }
    if archive_by_month.is_empty() {
        return LedgerRotationResult {
            rotated: false,
            archived: 0,
            months: Vec::new(),
        };
    }
    let archive_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("archive");
    if fs::create_dir_all(&archive_dir).is_err() {
        return LedgerRotationResult {
            rotated: false,
            archived: 0,
            months: Vec::new(),
        };
    }
    let mut archived = 0;
    let mut months = Vec::new();
    for (month, m_lines) in &archive_by_month {
        let arch_path = archive_dir.join(format!("usage-ledger-{month}.jsonl"));
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&arch_path)
        {
            let chunk = format!("{}\n", m_lines.join("\n"));
            if f.write_all(chunk.as_bytes()).is_ok() {
                archived += m_lines.len();
                months.push(month.clone());
            }
        }
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp_path = PathBuf::from(tmp);
    let content = if current_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", current_lines.join("\n"))
    };
    if fs::write(&tmp_path, content).is_ok() && fs::rename(&tmp_path, &path).is_ok() {
        let mut cache = lock_unpoisoned(ledger_cache());
        cache.path = None;
        cache.sig.clear();
        cache.entries.clear();
        return LedgerRotationResult {
            rotated: true,
            archived,
            months,
        };
    }
    LedgerRotationResult {
        rotated: false,
        archived: 0,
        months: Vec::new(),
    }
}

fn redact_value_strings(val: &mut Value) {
    match val {
        Value::String(s) => {
            *s = redact_secrets(s, &[]);
        }
        Value::Array(arr) => {
            for item in arr {
                redact_value_strings(item);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                redact_value_strings(v);
            }
        }
        _ => {}
    }
}

fn header_is_explicit_zero(headers: &BTreeMap<String, String>) -> bool {
    const KEYS: &[&str] = &[
        "x-ratelimit-remaining-requests",
        "ratelimit-remaining",
        "x-ratelimit-remaining-tokens",
    ];
    KEYS.iter().any(|k| {
        headers
            .iter()
            .find(|(hk, _)| hk.eq_ignore_ascii_case(k))
            .is_some_and(|(_, raw)| {
                let t = raw.trim();
                !t.is_empty() && t.parse::<f64>().ok() == Some(0.0)
            })
    })
}

fn headers_as_hashmap(headers: &BTreeMap<String, String>) -> HashMap<String, String> {
    headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn apply_cooldown_for_entry(entry: &LedgerEntry, ledger_path: &Path, now: i64) {
    let Some(route_id) = entry
        .route_id
        .as_deref()
        .filter(|r| !r.is_empty() && *r != "unknown")
    else {
        return;
    };
    let cd_path = cooldowns_path_for_ledger(ledger_path);
    ensure_cooldowns_path_loaded(&cd_path, now);
    let pool_id = entry.pool_id.as_deref();
    let status = entry.status.as_deref().unwrap_or("ok");
    let limit_kind = entry.limit_kind.as_deref();
    let ts_iso = entry.ts.clone().unwrap_or_else(|| iso_from_ms(now));

    let mut cd_update: Option<Option<RouteCooldown>> = None;
    if status == "ok" {
        {
            let mut cb = lock_unpoisoned(cb_store_global());
            cb.record_success(RouteRef::Id(route_id), pool_id);
        }
        if let Some(ref rl) = entry.rate_limit_headers {
            if header_is_explicit_zero(rl) {
                let delay_sec = parse_reset_delay_sec(&headers_as_hashmap(rl), now).unwrap_or(30);
                let reason = "Proactive cooldown: rate-limit remaining=0 on HTTP 200";
                cd_update = Some(Some(RouteCooldown {
                    kind: "rate_limit_proactive".to_string(),
                    until_ms: Some(now.saturating_add(delay_sec as i64 * 1000)),
                    reason: reason.to_string(),
                    updated_at: ts_iso,
                    remaining_sec: None,
                }));
                let mut opts = RecordFailureOptions::new("rate_limit", reason, now);
                opts.pool_id = pool_id;
                opts.retry_after_ms = Some(delay_sec as i64 * 1000);
                lock_unpoisoned(cb_store_global()).record_failure(RouteRef::Id(route_id), &opts);
            } else {
                cd_update = Some(None);
            }
        } else {
            cd_update = Some(None);
        }
    } else if limit_kind == Some("rate_limit") {
        let retry_sec = entry
            .rate_limit_headers
            .as_ref()
            .and_then(|h| parse_reset_delay_sec(&headers_as_hashmap(h), now))
            .unwrap_or(60);
        let reason = "HTTP 429 / rate limit";
        cd_update = Some(Some(RouteCooldown {
            kind: "rate_limit".to_string(),
            until_ms: Some(now.saturating_add(retry_sec as i64 * 1000)),
            reason: reason.to_string(),
            updated_at: ts_iso,
            remaining_sec: None,
        }));
        let mut opts = RecordFailureOptions::new("rate_limit", reason, now);
        opts.pool_id = pool_id;
        opts.retry_after_ms = Some(retry_sec as i64 * 1000);
        lock_unpoisoned(cb_store_global()).record_failure(RouteRef::Id(route_id), &opts);
    } else if limit_kind == Some("quota") {
        let reason = "Quota / credits exhausted";
        cd_update = Some(Some(RouteCooldown {
            kind: "quota".to_string(),
            until_ms: Some(now.saturating_add(30 * 60 * 1000)),
            reason: reason.to_string(),
            updated_at: ts_iso,
            remaining_sec: None,
        }));
        let mut opts = RecordFailureOptions::new("quota", reason, now);
        opts.pool_id = pool_id;
        opts.retry_after_ms = Some(30 * 60 * 1000);
        lock_unpoisoned(cb_store_global()).record_failure(RouteRef::Id(route_id), &opts);
    } else if limit_kind == Some("auth_expired") {
        let reason = "Session token expired — refresh login";
        cd_update = Some(Some(RouteCooldown {
            kind: "auth_expired".to_string(),
            until_ms: None,
            reason: reason.to_string(),
            updated_at: ts_iso,
            remaining_sec: None,
        }));
        let mut opts = RecordFailureOptions::new("auth_expired", reason, now);
        opts.pool_id = pool_id;
        lock_unpoisoned(cb_store_global()).record_failure(RouteRef::Id(route_id), &opts);
    } else if limit_kind == Some("model_unavailable") {
        let reason = "Model unavailable / retired (HTTP 404)";
        cd_update = Some(Some(RouteCooldown {
            kind: "model_unavailable".to_string(),
            until_ms: Some(now.saturating_add(30 * 60 * 1000)),
            reason: reason.to_string(),
            updated_at: ts_iso,
            remaining_sec: None,
        }));
        let mut opts = RecordFailureOptions::new("model_unavailable", reason, now);
        opts.pool_id = pool_id;
        opts.retry_after_ms = Some(30 * 60 * 1000);
        lock_unpoisoned(cb_store_global()).record_failure(RouteRef::Id(route_id), &opts);
    } else if status == "error" {
        let kind = entry.reason_type.as_deref().unwrap_or("error");
        let reason = entry
            .note
            .as_deref()
            .or(entry.reason_type.as_deref())
            .unwrap_or("error");
        let mut opts = RecordFailureOptions::new(kind, reason, now);
        opts.pool_id = pool_id;
        lock_unpoisoned(cb_store_global()).record_failure(RouteRef::Id(route_id), &opts);
    }

    if let Some(action) = cd_update {
        let (mutated, snapshot_map) = {
            let mut st = lock_unpoisoned(cooldown_state());
            let changed = match action {
                Some(cd) => {
                    st.cooldowns.insert(route_id.to_string(), cd);
                    true
                }
                None => st.cooldowns.remove(route_id).is_some(),
            };
            (changed, st.cooldowns.clone())
        };
        if mutated {
            persist_cooldowns(&cd_path, &snapshot_map, now);
        }
    }
}

/// Append a secret-redacted usage event to the JSONL ledger, updating cooldowns & circuit breaker.
pub fn record_usage_event(mut ev: UsageEvent, opts: &RecordUsageOptions<'_>) -> LedgerEntry {
    let now = opts.now_ms.unwrap_or_else(now_ms_utc);
    let ledger_path = opts
        .ledger_path
        .map_or_else(get_ledger_path, Path::to_path_buf);

    let route_id = ev
        .route_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();
    let pool_id = ev
        .pool_id
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let info = RoutePoolInfo {
                id: &route_id,
                route_type: None,
                engine: ev.engine.as_deref(),
                model: ev.model.as_deref(),
                api_key_env: ev.api_key_env.as_deref(),
                pool_id: None,
                tags: &ev.tags,
            };
            crate::circuit_breaker::pool_id_for_route_info(&info)
        });

    ev.billing_mode = Some(infer_billing_mode(&ev));
    ev.ts = Some(ev.ts.unwrap_or_else(|| iso_from_ms(now)));
    ev.kind = Some(
        ev.kind
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "delegate".to_string()),
    );
    ev.route_id = Some(redact_secrets(&route_id, &[]));
    ev.engine = Some(
        ev.engine
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string()),
    );
    ev.model = Some(
        ev.model
            .filter(|s| !s.is_empty())
            .map_or_else(|| "unknown".to_string(), |m| redact_secrets(&m, &[])),
    );
    ev.pool_id = Some(pool_id);
    ev.tier = Some(
        ev.tier
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".to_string()),
    );
    ev.status = Some(
        ev.status
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "ok".to_string()),
    );
    ev.duration_ms = if ev.duration_ms.is_finite() {
        ev.duration_ms
    } else {
        0.0
    };
    ev.ttft_ms = ev.ttft_ms.filter(|v| v.is_finite());
    ev.cost_usd = ev.cost_usd.filter(|v| v.is_finite());
    ev.ccu_used = ev.ccu_used.filter(|v| v.is_finite());
    ev.note = ev.note.map(|n| redact_secrets(&n, &[]));
    ev.reason_type = ev.reason_type.map(|r| redact_secrets(&r, &[]));
    for v in ev.extra.values_mut() {
        redact_value_strings(v);
    }

    if !opts.skip_cooldown {
        apply_cooldown_for_entry(&ev, &ledger_path, now);
    }

    if let Some(parent) = ledger_path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(err) = fs::create_dir_all(parent) {
                eprintln!("[router] warning: mkdir ledger failed: {err}");
            }
        }
    }
    if let Ok(line) = serde_json::to_string(&ev) {
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&ledger_path)
        {
            if let Err(err) = writeln!(file, "{line}") {
                eprintln!("[router] warning: append ledger failed: {err}");
            }
        }
    }

    if std::env::var("AGYRO_OTLP_ENDPOINT")
        .ok()
        .is_some_and(|s| !s.trim().is_empty())
    {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            if let Ok(payload) = serde_json::to_value(&ev) {
                handle.spawn(async move {
                    let res = export_otlp_span(&payload, None).await;
                    if let Some(err) = res.error {
                        eprintln!("[router] warning: otlp export failed: {err}");
                    }
                });
            }
        }
    }

    ev
}

/// Async helper that records a usage event (off the async executor) and awaits OTLP export if configured.
pub async fn record_usage_event_and_export_otlp(
    ev: UsageEvent,
    ledger_path: Option<PathBuf>,
    skip_cooldown: bool,
) -> LedgerEntry {
    let entry = tokio::task::spawn_blocking(move || {
        let opts = RecordUsageOptions {
            ledger_path: ledger_path.as_deref(),
            skip_cooldown,
            now_ms: None,
        };
        record_usage_event(ev, &opts)
    })
    .await
    .unwrap_or_default();

    if std::env::var("AGYRO_OTLP_ENDPOINT")
        .ok()
        .is_some_and(|s| !s.trim().is_empty())
    {
        if let Ok(payload) = serde_json::to_value(&entry) {
            let res = export_otlp_span(&payload, None).await;
            if let Some(err) = res.error {
                eprintln!("[router] warning: otlp export failed: {err}");
            }
        }
    }
    entry
}

/// Compute discounted EWMA adaptive scores per route from the usage ledger.
pub fn compute_adaptive_route_scores(
    opts: &AdaptiveScoresOptions<'_>,
) -> BTreeMap<String, AdaptiveScoreDetail> {
    let now = opts.now_ms.unwrap_or_else(now_ms_utc);
    let cutoff = now.saturating_sub(opts.window_days as i64 * 24 * 3600 * 1000);
    let gamma = if opts.gamma.is_finite() {
        opts.gamma.clamp(0.1, 0.99)
    } else {
        0.85
    };

    let entries = read_ledger_entries(opts.ledger_path);
    let mut by_route_all: BTreeMap<String, Vec<(i64, LedgerEntry)>> = BTreeMap::new();
    let mut by_route_kind: BTreeMap<String, Vec<(i64, LedgerEntry)>> = BTreeMap::new();

    for ev in entries {
        let Some(route_id) = ev
            .route_id
            .as_deref()
            .filter(|r| !r.is_empty() && *r != "unknown")
        else {
            continue;
        };
        let Some(ts_ms) = parse_ts_ms(ev.ts.as_deref()) else {
            continue;
        };
        if ts_ms < cutoff || ts_ms > now {
            continue;
        }
        by_route_all
            .entry(route_id.to_string())
            .or_default()
            .push((ts_ms, ev.clone()));
        if let Some(k) = opts.kind {
            if ev.kind.as_deref() == Some(k) {
                by_route_kind
                    .entry(route_id.to_string())
                    .or_default()
                    .push((ts_ms, ev));
            }
        }
    }

    let mut out = BTreeMap::new();
    for (route_id, mut all_items) in by_route_all {
        let mut items = if opts.kind.is_some() {
            if let Some(k_items) = by_route_kind.remove(&route_id) {
                if k_items.len() >= opts.min_samples {
                    k_items
                } else {
                    all_items
                }
            } else {
                all_items
            }
        } else {
            std::mem::take(&mut all_items)
        };
        items.sort_by_key(|(ts_ms, _)| *ts_ms);
        let mut ewma_ok = 0.5_f64;
        let mut ewma_latency_ms = 15_000.0_f64;
        let mut ewma_w1 = 1.0_f64;
        let mut samples = 0usize;
        let mut last_billing = "credits".to_string();
        for (_, ev) in items {
            samples += 1;
            let ok_val = if ev.status.as_deref() == Some("ok") {
                1.0
            } else {
                0.0
            };
            let lat = if ev.duration_ms.is_finite() && ev.duration_ms > 0.0 {
                ev.duration_ms.clamp(100.0, 180_000.0)
            } else {
                15_000.0
            };
            ewma_ok = gamma * ewma_ok + (1.0 - gamma) * ok_val;
            ewma_latency_ms = gamma * ewma_latency_ms + (1.0 - gamma) * lat;
            if let Some(w1) = ev.w1_passed {
                ewma_w1 = gamma * ewma_w1 + (1.0 - gamma) * if w1 { 1.0 } else { 0.0 };
            }
            if let Some(bm) = ev.billing_mode {
                last_billing = bm;
            }
        }
        let latency_factor = 1.0 / (1.0 + ewma_latency_ms / 60_000.0);
        let cost_penalty = if last_billing == "free" {
            0.0
        } else if last_billing == "paid"
            && route_id.contains("deepseek")
            && is_deepseek_off_peak_utc(now)
        {
            0.02
        } else if last_billing == "paid" {
            0.05
        } else {
            0.04
        };
        let raw_score =
            (0.65 * ewma_ok + 0.25 * latency_factor + 0.10 * ewma_w1 - cost_penalty).max(0.0);
        out.insert(
            route_id,
            AdaptiveScoreDetail {
                samples,
                eligible: samples >= opts.min_samples,
                ewma_ok: round_to(ewma_ok, 3),
                ewma_latency_ms: ewma_latency_ms.round() as u64,
                ewma_w1: round_to(ewma_w1, 3),
                score: round_to(raw_score, 4),
            },
        );
    }
    out
}

fn round_to(val: f64, decimals: i32) -> f64 {
    let factor = 10_f64.powi(decimals);
    (val * factor).round() / factor
}

/// Compute per-route health stats within a rolling window (`window_hours`, default 24).
pub fn compute_route_health_map(
    ledger_path: Option<&Path>,
    window_hours: f64,
    now_ms: Option<i64>,
) -> BTreeMap<String, RouteHealth> {
    let ts_now = now_ms.unwrap_or_else(now_ms_utc);
    let hours = if window_hours.is_finite() {
        window_hours
    } else {
        24.0
    };
    let cutoff = ts_now.saturating_sub((hours * 3_600_000.0) as i64);

    let mut scoped: Vec<(i64, LedgerEntry)> = Vec::new();
    for ev in read_ledger_entries(ledger_path) {
        if ev.route_id.as_deref().is_none_or(str::is_empty) {
            continue;
        }
        let Some(ts_ms) = parse_ts_ms(ev.ts.as_deref()) else {
            continue;
        };
        if ts_ms < cutoff || ts_ms > ts_now {
            continue;
        }
        scoped.push((ts_ms, ev));
    }
    scoped.sort_by_key(|(ts_ms, _)| *ts_ms);

    let mut buckets: BTreeMap<String, (u64, u64, f64, u32)> = BTreeMap::new();
    for (_, ev) in scoped {
        let Some(route_id) = ev.route_id.as_deref() else {
            continue;
        };
        let entry = buckets
            .entry(route_id.to_string())
            .or_insert((0, 0, 0.0, 0));
        entry.0 += 1;
        if ev.duration_ms.is_finite() && ev.duration_ms > 0.0 {
            entry.2 += ev.duration_ms;
        }
        if ev.status.as_deref() == Some("ok") {
            entry.1 += 1;
            entry.3 = 0;
        } else {
            entry.3 = entry.3.saturating_add(1);
        }
    }

    let mut out = BTreeMap::new();
    for (route_id, (calls, ok, total_dur, consecutive_failures)) in buckets {
        let ok_pct = if calls > 0 {
            (ok as f64 / calls as f64) * 100.0
        } else {
            0.0
        };
        let degraded = consecutive_failures >= 3 || (calls >= 4 && ok_pct < 25.0);
        out.insert(
            route_id,
            RouteHealth {
                calls,
                ok,
                ok_pct,
                avg_duration_ms: if calls > 0 {
                    (total_dur / calls as f64).round() as u64
                } else {
                    0
                },
                consecutive_failures,
                degraded,
            },
        );
    }
    out
}

fn period_cutoff_ms(period: &str, now_ms: i64) -> i64 {
    match period {
        "today" => match Local.timestamp_millis_opt(now_ms).single() {
            Some(dt) => dt
                .date_naive()
                .and_hms_opt(0, 0, 0)
                .and_then(|ndt| Local.from_local_datetime(&ndt).earliest())
                .map_or(now_ms - 86_400_000, |start| start.timestamp_millis()),
            None => now_ms - 86_400_000,
        },
        "7d" => now_ms.saturating_sub(7 * 24 * 3_600_000),
        "30d" => now_ms.saturating_sub(30 * 24 * 3_600_000),
        _ => 0,
    }
}

/// Aggregate ledger entries for `period` (`"today"`, `"7d"`, `"30d"`, `"all"`).
pub fn read_usage_summary(period: &str, ledger_path: Option<&Path>) -> UsageSummary {
    let now = now_ms_utc();
    let cutoff = period_cutoff_ms(period, now);
    let default_ledger = get_ledger_path();
    let eff_ledger = ledger_path.unwrap_or(&default_ledger);

    let mut totals = UsageBucket::default();
    let mut route_map: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut engine_map: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut tier_map: BTreeMap<String, UsageBucket> = BTreeMap::new();

    for ev in read_ledger_entries(Some(eff_ledger)) {
        if cutoff > 0 {
            match parse_ts_ms(ev.ts.as_deref()) {
                Some(ts_ms) if ts_ms >= cutoff => {}
                _ => continue,
            }
        }
        totals.fold(&ev);

        let rk = ev.route_id.as_deref().unwrap_or("unknown").to_string();
        let rb = route_map.entry(rk.clone()).or_insert_with(|| UsageBucket {
            route_id: Some(rk),
            engine: Some(ev.engine.as_deref().unwrap_or("unknown").to_string()),
            model: Some(ev.model.as_deref().unwrap_or("unknown").to_string()),
            ..Default::default()
        });
        rb.fold(&ev);

        let ek = ev.engine.as_deref().unwrap_or("unknown").to_string();
        let eb = engine_map.entry(ek.clone()).or_insert_with(|| UsageBucket {
            engine: Some(ek),
            ..Default::default()
        });
        eb.fold(&ev);

        let tk = ev.tier.as_deref().unwrap_or("default").to_string();
        let tb = tier_map.entry(tk.clone()).or_insert_with(|| UsageBucket {
            tier: Some(tk),
            ..Default::default()
        });
        tb.fold(&ev);
    }

    let mut by_route: Vec<UsageBucket> = route_map
        .into_values()
        .map(|b| {
            let mut fin = b.finalize();
            fin.cooldown = fin.route_id.as_deref().and_then(get_route_cooldown);
            fin
        })
        .collect();
    by_route.sort_by_key(|a| std::cmp::Reverse(a.calls));

    let mut by_engine: Vec<UsageBucket> = engine_map
        .into_values()
        .map(UsageBucket::finalize)
        .collect();
    by_engine.sort_by_key(|a| std::cmp::Reverse(a.calls));

    let mut by_tier: Vec<UsageBucket> = tier_map.into_values().map(UsageBucket::finalize).collect();
    by_tier.sort_by_key(|a| std::cmp::Reverse(a.calls));

    let summary = UsageSummary {
        period: period.to_string(),
        updated_at: iso_from_ms(now),
        totals: totals.finalize(),
        by_route,
        by_harness: by_engine.clone(),
        by_engine,
        by_tier,
        active_cooldowns: get_all_cooldowns(),
    };

    if eff_ledger == default_ledger {
        let summary_path = default_runs_dir().join("usage-summary.json");
        if let Some(parent) = summary_path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(err) = fs::create_dir_all(parent) {
                    eprintln!("[router] warning: mkdir summary failed: {err}");
                }
            }
        }
        if let Ok(text) = serde_json::to_string_pretty(&summary) {
            if let Err(err) = fs::write(&summary_path, format!("{text}\n")) {
                eprintln!("[router] warning: write summary failed: {err}");
            }
        }
    }
    summary
}

fn is_free_budget_event(ev: &LedgerEntry) -> bool {
    if ev.billing_mode.as_deref() == Some("free") {
        return true;
    }
    let id = ev.route_id.as_deref().unwrap_or("").to_lowercase();
    let model = ev.model.as_deref().unwrap_or("").to_lowercase();
    let eng = ev.engine.as_deref().unwrap_or("").to_lowercase();
    if id.contains("-free")
        || model.contains(":free")
        || model.ends_with("-free")
        || id.contains("promo-model")
    {
        return true;
    }
    matches!(eng.as_str(), "opencode" | "freebuff" | "perch" | "vibe")
}

fn event_belongs_to_family(ev: &LedgerEntry, fam_lc: &str) -> bool {
    let id = ev.route_id.as_deref().unwrap_or("").to_lowercase();
    let model = ev.model.as_deref().unwrap_or("").to_lowercase();
    let eng = ev.engine.as_deref().unwrap_or("").to_lowercase();
    let hay = format!("{id} {model}");
    match fam_lc {
        "deepseek" => {
            if is_free_budget_event(ev) {
                return false;
            }
            hay.contains("deepseek") && matches!(eng.as_str(), "commandcode" | "rest" | "deepseek")
        }
        "meta" => {
            if is_free_budget_event(ev) {
                return false;
            }
            hay.contains("meta") || hay.contains("muse") || hay.contains("ember")
        }
        "gemini" => {
            if is_free_budget_event(ev) {
                return false;
            }
            eng == "dirac" || eng == "gemini" || (eng == "rest" && hay.contains("gemini"))
        }
        _ => hay.contains(fam_lc) || eng == fam_lc || eng.contains(fam_lc),
    }
}

fn json_num(v: Option<&Value>, fallback: f64) -> f64 {
    v.and_then(|val| {
        val.as_f64()
            .or_else(|| val.as_str().and_then(|s| s.parse::<f64>().ok()))
    })
    .filter(|n| n.is_finite())
    .unwrap_or(fallback)
}

/// Compute estimated monthly spend vs budget guard for a paid family (`gemini`, `deepseek`, `meta`, etc.).
pub fn compute_monthly_budget_status(
    cfg: &RouterConfig,
    family: &str,
    ledger_path: Option<&Path>,
    now_ms: Option<i64>,
) -> MonthlyBudgetStatus {
    let fam_lc = family.to_lowercase();
    let b_cfg = cfg
        .budgets
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|m| m.get(family).or_else(|| m.get(&fam_lc)))
        .and_then(Value::as_object);

    let limit_usd = b_cfg.map_or(0.0, |b| json_num(b.get("monthlyLimitUsd"), 0.0));
    let pln_rate = b_cfg.map_or(4.0, |b| {
        let r = json_num(b.get("plnRate"), 4.0);
        if r == 0.0 {
            4.0
        } else {
            r
        }
    });
    let warn_at_pct = b_cfg.map_or(80.0, |b| json_num(b.get("warnAtPct"), 80.0));
    let soft_block_at_pct = b_cfg.map_or(100.0, |b| json_num(b.get("softBlockAtPct"), 100.0));
    let pricing = b_cfg
        .and_then(|b| b.get("pricingPer1M"))
        .and_then(Value::as_object);
    let peak_pricing = b_cfg
        .and_then(|b| b.get("peakPricingPer1M"))
        .and_then(Value::as_object);
    let default_price = json!({ "input": 0.0, "output": 0.0, "cached": 0.0 });
    let def_ref = pricing
        .and_then(|p| p.get("_default"))
        .unwrap_or(&default_price);

    let ts_now = now_ms.unwrap_or_else(now_ms_utc);
    let (month_key, month_start, month_end) = month_bounds(ts_now);

    let mut calls = 0u64;
    let mut spent_usd = 0.0_f64;
    let mut has_estimated = false;

    for ev in read_ledger_entries(ledger_path) {
        let Some(ts_ms) = parse_ts_ms(ev.ts.as_deref()) else {
            continue;
        };
        if ts_ms < month_start || ts_ms >= month_end {
            continue;
        }
        if !event_belongs_to_family(&ev, &fam_lc) {
            continue;
        }
        calls += 1;
        if ev.tokens_estimated {
            has_estimated = true;
        }
        let model_key = ev.model.as_deref().unwrap_or("");
        let base_price = pricing.and_then(|p| p.get(model_key)).unwrap_or(def_ref);
        let use_peak =
            fam_lc == "deepseek" && peak_pricing.is_some() && !is_deepseek_off_peak_utc(ts_ms);
        let price = if use_peak {
            peak_pricing
                .and_then(|pp| pp.get(model_key).or_else(|| pp.get("_default")))
                .unwrap_or(base_price)
        } else {
            base_price
        };
        let input_tokens = ev.input_tokens as f64;
        let cached_tokens = (ev.cached_tokens as f64).min(input_tokens);
        let non_cached_input = (input_tokens - cached_tokens).max(0.0);
        let output_tokens = ev.output_tokens as f64;
        let reasoning_tokens = ev.reasoning_tokens as f64;
        let batch_discount = if ev.kind.as_deref() == Some("batch") {
            0.5
        } else {
            1.0
        };
        let p_in = json_num(price.get("input"), 0.0);
        let p_cached = json_num(price.get("cached"), 0.0);
        let p_out = json_num(price.get("output"), 0.0);
        spent_usd += batch_discount
            * (non_cached_input * p_in
                + cached_tokens * p_cached
                + (output_tokens + reasoning_tokens) * p_out)
            / 1_000_000.0;
    }

    let pct = if limit_usd > 0.0 {
        (spent_usd / limit_usd) * 100.0
    } else {
        0.0
    };
    MonthlyBudgetStatus {
        family: family.to_string(),
        month_key,
        calls,
        spent_usd,
        spent_pln: spent_usd * pln_rate,
        limit_usd,
        limit_pln: limit_usd * pln_rate,
        pct,
        has_estimated_entries: has_estimated,
        warn: limit_usd > 0.0 && pct >= warn_at_pct,
        blocked: limit_usd > 0.0 && pct >= soft_block_at_pct,
    }
}

/// Compute monthly cost estimates for all families configured under `cfg.budgets` (or `["gemini"]`).
pub fn compute_all_monthly_costs(
    cfg: &RouterConfig,
    ledger_path: Option<&Path>,
    now_ms: Option<i64>,
) -> BTreeMap<String, MonthlyBudgetStatus> {
    let families: Vec<String> = cfg
        .budgets
        .as_ref()
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| vec!["gemini".to_string()]);
    let mut out = BTreeMap::new();
    for fam in families {
        let status = compute_monthly_budget_status(cfg, &fam, ledger_path, now_ms);
        out.insert(fam, status);
    }
    out
}
