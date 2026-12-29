//! 3-state Circuit Breaker (`CLOSED` -> `OPEN` -> `HALF_OPEN`) with shared provider pools.
//!
//! 1:1 parity with `router/circuit-breaker.mjs`. Tracks both individual routes and shared
//! provider pools so a single quota/429 failure (e.g. `opencode-hy4-flash-free`) immediately
//! shields the entire pool.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const FAILURE_THRESHOLD: u32 = 3;
const DEFAULT_OPEN_MS: i64 = 60_000;
const QUOTA_OPEN_MS: i64 = 30 * 60_000;
const MODEL_UNAVAILABLE_OPEN_MS: i64 = 30 * 60_000;
const MAX_OPEN_MS: i64 = 60 * 60_000;

/// Circuit breaker state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CbState {
    #[default]
    #[serde(rename = "CLOSED")]
    Closed,
    #[serde(rename = "OPEN")]
    Open,
    #[serde(rename = "HALF_OPEN")]
    HalfOpen,
}

/// Persisted circuit breaker entry for a single route or pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CbEntry {
    pub state: CbState,
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub open_until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub probe_in_flight: bool,
    #[serde(default)]
    pub open_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl Default for CbEntry {
    fn default() -> Self {
        Self {
            state: CbState::Closed,
            failures: 0,
            open_until_ms: None,
            kind: None,
            reason: None,
            probe_in_flight: false,
            open_count: 0,
            updated_at: None,
        }
    }
}

/// Result of checking whether a route/pool may execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CbCheckResult {
    pub allowed: bool,
    pub scope: Option<String>,
    pub pool_id: Option<String>,
    pub state: CbState,
    pub kind: Option<String>,
    pub open_until_ms: Option<i64>,
    pub reason: Option<String>,
}

/// Snapshot of non-closed circuit breaker entries.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CbSnapshot {
    pub routes: BTreeMap<String, CbEntry>,
    pub pools: BTreeMap<String, CbEntry>,
}

/// Minimal route metadata used to derive the shared pool identifier.
#[derive(Debug, Clone, Default)]
pub struct RoutePoolInfo<'a> {
    pub id: &'a str,
    pub route_type: Option<&'a str>,
    pub engine: Option<&'a str>,
    pub model: Option<&'a str>,
    pub api_key_env: Option<&'a str>,
    pub pool_id: Option<&'a str>,
    pub tags: &'a [String],
}

/// Options for recording a failure against a route (and optionally its shared pool).
#[derive(Debug, Clone)]
pub struct RecordFailureOptions<'a> {
    pub pool_id: Option<&'a str>,
    pub kind: &'a str,
    pub retry_after_ms: Option<i64>,
    pub reason: &'a str,
    pub now_ms: i64,
}

impl<'a> RecordFailureOptions<'a> {
    pub fn new(kind: &'a str, reason: &'a str, now_ms: i64) -> Self {
        Self {
            pool_id: None,
            kind,
            retry_after_ms: None,
            reason,
            now_ms,
        }
    }
}

/// Reference to either a route ID string or full route metadata.
#[derive(Debug, Clone, Copy)]
pub enum RouteRef<'a> {
    Id(&'a str),
    Info(&'a RoutePoolInfo<'a>),
}

impl<'a> RouteRef<'a> {
    fn route_id(self) -> &'a str {
        match self {
            Self::Id(id) => id,
            Self::Info(info) => info.id,
        }
    }

    fn effective_pool(self, explicit: Option<&'a str>) -> Option<String> {
        if let Some(p) = explicit {
            return Some(p.to_string());
        }
        match self {
            Self::Id(_) => None,
            Self::Info(info) => Some(pool_id_for_route_info(info)),
        }
    }
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn iso_from_ms(ms: i64) -> String {
    match Utc.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        None => Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }
}

/// Compute the shared pool identifier for a route from `RoutePoolInfo`.
pub fn pool_id_for_route_info(route: &RoutePoolInfo<'_>) -> String {
    if let Some(explicit) = route.pool_id {
        if !explicit.is_empty() {
            return explicit.to_string();
        }
    }
    let id = route.id.to_lowercase();
    let engine = match route.engine {
        Some(e) if !e.is_empty() => e.to_lowercase(),
        _ if route.route_type == Some("acp") => "commandcode".to_string(),
        _ => "rest".to_string(),
    };
    let model = route.model.unwrap_or("").to_lowercase();
    let api_key_env = route.api_key_env.unwrap_or("");
    let is_free = route.tags.iter().any(|t| t.eq_ignore_ascii_case("free"))
        || id.contains("-free")
        || model.contains(":free")
        || model.ends_with("-free");

    if engine == "opencode" && is_free {
        return "pool:opencode-free".to_string();
    }
    if (id.contains("openrouter")
        || model.contains("openrouter")
        || api_key_env == "OPENROUTER_API_KEY")
        && is_free
    {
        return "pool:openrouter-free".to_string();
    }
    if engine == "dirac" {
        return "pool:dirac-gemini".to_string();
    }
    if engine == "freebuff" {
        return "pool:freebuff".to_string();
    }
    if engine == "perch" {
        return "pool:perch".to_string();
    }
    if engine == "vibe" {
        return "pool:vibe".to_string();
    }
    if api_key_env == "DEEPSEEK_API_KEY" || (engine == "commandcode" && id.contains("deepseek")) {
        return "pool:deepseek-direct".to_string();
    }
    if api_key_env == "META_API_KEY"
        || (engine == "commandcode" && (id.contains("muse") || id.contains("ember")))
    {
        return "pool:meta-api".to_string();
    }
    if api_key_env == "SILICONFLOW_API_KEY" || id.starts_with("rest-siliconflow-") {
        return "pool:siliconflow".to_string();
    }
    format!("pool:{engine}")
}

/// Convenience helper computing the shared pool identifier from a `serde_json::Value` route object.
pub fn pool_id_for_route(route: &Value) -> String {
    let Some(obj) = route.as_object() else {
        return "pool:unknown".to_string();
    };
    let tags: Vec<String> = obj
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let info = RoutePoolInfo {
        id: obj.get("id").and_then(Value::as_str).unwrap_or(""),
        route_type: obj.get("type").and_then(Value::as_str),
        engine: obj.get("engine").and_then(Value::as_str),
        model: obj.get("model").and_then(Value::as_str),
        api_key_env: obj.get("apiKeyEnv").and_then(Value::as_str),
        pool_id: obj.get("poolId").and_then(Value::as_str),
        tags: &tags,
    };
    pool_id_for_route_info(&info)
}

/// In-memory 3-state circuit breaker store with optional atomic JSON persistence.
#[derive(Debug, Default)]
pub struct CircuitBreakerStore {
    entries: BTreeMap<String, CbEntry>,
    active_path: Option<PathBuf>,
    cooldowns_fallback_path: Option<PathBuf>,
}

impl CircuitBreakerStore {
    pub fn new(file_path: Option<PathBuf>, cooldowns_fallback_path: Option<PathBuf>) -> Self {
        let mut store = Self {
            entries: BTreeMap::new(),
            active_path: file_path.clone(),
            cooldowns_fallback_path,
        };
        if let Some(ref path) = file_path {
            store.load(path);
        }
        store
    }

    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Load circuit breaker entries from `target_path`, migrating legacy `cooldowns.json` when absent.
    pub fn load(&mut self, target_path: &Path) {
        self.active_path = Some(target_path.to_path_buf());
        self.entries.clear();

        let parsed: Option<BTreeMap<String, CbEntry>> = if target_path.exists() {
            fs::read_to_string(target_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<BTreeMap<String, CbEntry>>(&raw).ok())
        } else if let Some(ref fallback) = self.cooldowns_fallback_path {
            if fallback.exists() {
                load_legacy_cooldowns(fallback)
            } else {
                None
            }
        } else {
            None
        };

        let Some(map) = parsed else {
            return;
        };
        let now = now_ms();
        for (k, mut v) in map {
            if v.state == CbState::Open {
                if let Some(until) = v.open_until_ms {
                    if v.kind.as_deref() != Some("auth_expired") && now > until {
                        v.state = CbState::HalfOpen;
                    }
                }
            }
            v.probe_in_flight = false;
            self.entries.insert(k, v);
        }
    }

    /// Atomically persist non-closed circuit breaker entries via `<path>.tmp` + rename.
    pub fn persist(&self) -> std::io::Result<()> {
        let Some(ref active_path) = self.active_path else {
            return Ok(());
        };
        let mut out = BTreeMap::new();
        for (k, v) in &self.entries {
            if v.state == CbState::Closed && v.failures == 0 {
                continue;
            }
            let mut copy = v.clone();
            copy.probe_in_flight = false;
            out.insert(k.clone(), copy);
        }
        if let Some(parent) = active_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut tmp = active_path.as_os_str().to_os_string();
        tmp.push(".tmp");
        let tmp_path = PathBuf::from(tmp);
        let json = serde_json::to_string_pretty(&out)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp_path, format!("{json}\n"))?;
        fs::rename(&tmp_path, active_path)?;
        Ok(())
    }

    fn persist_best_effort(&self) {
        if let Err(err) = self.persist() {
            eprintln!("[router] warning: circuit breaker persist failed: {err}");
        }
    }

    pub fn get_entry(&mut self, key: &str, now: i64) -> CbEntry {
        let Some(entry) = self.entries.get_mut(key) else {
            return CbEntry::default();
        };
        if entry.state == CbState::Open && entry.kind.as_deref() != Some("auth_expired") {
            if let Some(until) = entry.open_until_ms {
                if now >= until {
                    entry.state = CbState::HalfOpen;
                    entry.probe_in_flight = false;
                }
            }
        }
        entry.clone()
    }

    pub fn can_execute(
        &mut self,
        route: RouteRef<'_>,
        pool_id: Option<&str>,
        now: i64,
    ) -> CbCheckResult {
        let route_key = format!("route:{}", route.route_id());
        let eff_pool = route.effective_pool(pool_id);
        let pool_key = eff_pool
            .as_deref()
            .map(|p| format!("pool:{}", p.strip_prefix("pool:").unwrap_or(p)));

        let r = self.get_entry(&route_key, now);
        if r.state == CbState::Open {
            return CbCheckResult {
                allowed: false,
                scope: Some("route".to_string()),
                pool_id: None,
                state: r.state,
                kind: r.kind,
                open_until_ms: r.open_until_ms,
                reason: r.reason,
            };
        }
        if r.state == CbState::HalfOpen && r.probe_in_flight {
            return CbCheckResult {
                allowed: false,
                scope: Some("route".to_string()),
                pool_id: None,
                state: r.state,
                kind: None,
                open_until_ms: None,
                reason: Some("probe already in flight".to_string()),
            };
        }

        if let Some(pk) = pool_key {
            let p = self.get_entry(&pk, now);
            if p.state == CbState::Open {
                return CbCheckResult {
                    allowed: false,
                    scope: Some("pool".to_string()),
                    pool_id: eff_pool,
                    state: p.state,
                    kind: p.kind,
                    open_until_ms: p.open_until_ms,
                    reason: p.reason,
                };
            }
            if p.state == CbState::HalfOpen && p.probe_in_flight {
                return CbCheckResult {
                    allowed: false,
                    scope: Some("pool".to_string()),
                    pool_id: eff_pool,
                    state: p.state,
                    kind: None,
                    open_until_ms: None,
                    reason: Some("pool probe already in flight".to_string()),
                };
            }
        }

        CbCheckResult {
            allowed: true,
            scope: None,
            pool_id: None,
            state: if r.state == CbState::HalfOpen {
                CbState::HalfOpen
            } else {
                CbState::Closed
            },
            kind: None,
            open_until_ms: None,
            reason: None,
        }
    }

    pub fn acquire_probe(&mut self, route: RouteRef<'_>, pool_id: Option<&str>, now: i64) -> bool {
        let route_key = format!("route:{}", route.route_id());
        let eff_pool = route.effective_pool(pool_id);
        let pool_key = eff_pool
            .as_deref()
            .map(|p| format!("pool:{}", p.strip_prefix("pool:").unwrap_or(p)));

        let check = self.can_execute(route, eff_pool.as_deref(), now);
        if !check.allowed {
            return false;
        }
        if let Some(r) = self.entries.get_mut(&route_key) {
            if r.state == CbState::HalfOpen {
                r.probe_in_flight = true;
            }
        }
        if let Some(pk) = pool_key {
            if let Some(p) = self.entries.get_mut(&pk) {
                if p.state == CbState::HalfOpen {
                    p.probe_in_flight = true;
                }
            }
        }
        true
    }

    pub fn release_probe(&mut self, route: RouteRef<'_>, pool_id: Option<&str>) {
        let route_key = format!("route:{}", route.route_id());
        let eff_pool = route.effective_pool(pool_id);
        let pool_key = eff_pool
            .as_deref()
            .map(|p| format!("pool:{}", p.strip_prefix("pool:").unwrap_or(p)));

        if let Some(r) = self.entries.get_mut(&route_key) {
            if r.probe_in_flight {
                r.probe_in_flight = false;
            }
        }
        if let Some(pk) = pool_key {
            if let Some(p) = self.entries.get_mut(&pk) {
                if p.probe_in_flight {
                    p.probe_in_flight = false;
                }
            }
        }
    }

    fn open_key(&mut self, key: String, kind: &str, reason: &str, base_open_ms: i64, now: i64) {
        let (prev_failures, prev_open_count) = self
            .entries
            .get(&key)
            .map_or((0, 0), |e| (e.failures, e.open_count));
        let open_count = prev_open_count.saturating_add(1);
        let exponent = open_count.saturating_sub(1).min(4) as i32;
        let backoff = ((base_open_ms as f64) * 1.5_f64.powi(exponent))
            .min(MAX_OPEN_MS as f64)
            .round() as i64;
        let open_until_ms = if kind == "auth_expired" {
            None
        } else {
            Some(now.saturating_add(backoff))
        };
        let eff_reason = if reason.is_empty() { kind } else { reason };
        self.entries.insert(
            key,
            CbEntry {
                state: CbState::Open,
                failures: prev_failures.saturating_add(1),
                open_until_ms,
                kind: Some(kind.to_string()),
                reason: Some(eff_reason.to_string()),
                probe_in_flight: false,
                open_count,
                updated_at: Some(iso_from_ms(now)),
            },
        );
    }

    pub fn record_success(&mut self, route: RouteRef<'_>, pool_id: Option<&str>) {
        let route_key = format!("route:{}", route.route_id());
        let eff_pool = route.effective_pool(pool_id);
        let pool_key = eff_pool
            .as_deref()
            .map(|p| format!("pool:{}", p.strip_prefix("pool:").unwrap_or(p)));

        let mut mutated = self.entries.remove(&route_key).is_some();
        if let Some(pk) = pool_key {
            if self.entries.remove(&pk).is_some() {
                mutated = true;
            }
        }
        if mutated {
            self.persist_best_effort();
        }
    }

    pub fn record_failure(&mut self, route: RouteRef<'_>, opts: &RecordFailureOptions<'_>) {
        let route_key = format!("route:{}", route.route_id());
        let eff_pool = route.effective_pool(opts.pool_id);
        let pool_key = eff_pool
            .as_deref()
            .map(|p| format!("pool:{}", p.strip_prefix("pool:").unwrap_or(p)));

        let prev = self.entries.get(&route_key).cloned().unwrap_or_default();
        let open_duration = match opts.retry_after_ms {
            Some(ms) if ms > 0 => ms,
            _ if opts.kind == "quota" => QUOTA_OPEN_MS,
            _ if opts.kind == "model_unavailable" => MODEL_UNAVAILABLE_OPEN_MS,
            _ => DEFAULT_OPEN_MS,
        };

        let immediate_open = matches!(
            opts.kind,
            "quota" | "auth_expired" | "model_unavailable" | "rate_limit"
        );
        if immediate_open
            || prev.state == CbState::HalfOpen
            || prev.failures.saturating_add(1) >= FAILURE_THRESHOLD
        {
            self.open_key(
                route_key,
                opts.kind,
                opts.reason,
                open_duration,
                opts.now_ms,
            );
        } else {
            let eff_reason = if opts.reason.is_empty() {
                opts.kind
            } else {
                opts.reason
            };
            self.entries.insert(
                route_key,
                CbEntry {
                    state: CbState::Closed,
                    failures: prev.failures.saturating_add(1),
                    open_until_ms: prev.open_until_ms,
                    kind: Some(opts.kind.to_string()),
                    reason: Some(eff_reason.to_string()),
                    probe_in_flight: false,
                    open_count: prev.open_count,
                    updated_at: Some(iso_from_ms(opts.now_ms)),
                },
            );
        }

        let is_shared_pool = matches!(
            eff_pool.as_deref(),
            Some("pool:opencode-free" | "pool:openrouter-free")
        );
        if is_shared_pool && matches!(opts.kind, "quota" | "rate_limit") {
            if let (Some(pk), Some(ep)) = (pool_key, eff_pool.as_deref()) {
                let eff_reason = if opts.reason.is_empty() {
                    opts.kind
                } else {
                    opts.reason
                };
                let pool_reason = format!("shared pool {ep}: {eff_reason}");
                self.open_key(pk, opts.kind, &pool_reason, open_duration, opts.now_ms);
            }
        }
        self.persist_best_effort();
    }

    pub fn snapshot(&mut self, now: i64) -> CbSnapshot {
        let keys: Vec<String> = self.entries.keys().cloned().collect();
        let mut out = CbSnapshot::default();
        for k in keys {
            let e = self.get_entry(&k, now);
            if e.state == CbState::Closed && e.failures == 0 {
                continue;
            }
            if let Some(pool_name) = k.strip_prefix("pool:") {
                out.pools.insert(pool_name.to_string(), e);
            } else if let Some(route_name) = k.strip_prefix("route:") {
                out.routes.insert(route_name.to_string(), e);
            }
        }
        out
    }

    pub fn clear(&mut self, key: Option<&str>) {
        match key {
            None => self.entries.clear(),
            Some(k) => {
                self.entries.remove(k);
                self.entries.remove(&format!("route:{k}"));
                self.entries.remove(&format!("pool:{k}"));
            }
        }
        self.persist_best_effort();
    }
}

fn load_legacy_cooldowns(fallback_path: &Path) -> Option<BTreeMap<String, CbEntry>> {
    let raw = fs::read_to_string(fallback_path).ok()?;
    let val = serde_json::from_str::<Value>(&raw).ok()?;
    let obj = val.as_object()?;
    let mut migrated = BTreeMap::new();
    for (id, c) in obj {
        let Some(entry_obj) = c.as_object() else {
            continue;
        };
        let kind = entry_obj
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("rate_limit")
            .to_string();
        let reason = entry_obj
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or(kind.as_str())
            .to_string();
        let until_ms = entry_obj.get("untilMs").and_then(Value::as_i64);
        let updated_at = entry_obj
            .get("updatedAt")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| iso_from_ms(now_ms()));
        migrated.insert(
            format!("route:{id}"),
            CbEntry {
                state: CbState::Open,
                failures: 1,
                open_until_ms: until_ms,
                kind: Some(kind),
                reason: Some(reason),
                probe_in_flight: false,
                open_count: 1,
                updated_at: Some(updated_at),
            },
        );
    }
    Some(migrated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_id_maps_shared_free_pools() {
        let r1 = RoutePoolInfo {
            id: "opencode-hy4-flash-free",
            engine: Some("opencode"),
            model: Some("opencode/hy4-flash-free"),
            ..Default::default()
        };
        assert_eq!(pool_id_for_route_info(&r1), "pool:opencode-free");

        let r2 = RoutePoolInfo {
            id: "rest-openrouter-nemotron-3.5-lightning-free",
            api_key_env: Some("OPENROUTER_API_KEY"),
            model: Some("nvidia/nemotron:free"),
            ..Default::default()
        };
        assert_eq!(pool_id_for_route_info(&r2), "pool:openrouter-free");

        let r3 = RoutePoolInfo {
            id: "dirac-gemini-neon",
            engine: Some("dirac"),
            model: Some("gemini-4-neon"),
            ..Default::default()
        };
        assert_eq!(pool_id_for_route_info(&r3), "pool:dirac-gemini");

        let r4 = RoutePoolInfo {
            id: "rest-siliconflow-ds",
            api_key_env: Some("SILICONFLOW_API_KEY"),
            model: Some("ds"),
            ..Default::default()
        };
        assert_eq!(pool_id_for_route_info(&r4), "pool:siliconflow");
    }

    #[test]
    fn three_state_transitions_and_persistence() {
        let tmp = tempfile::tempdir().unwrap();
        let cb_file = tmp.path().join("circuit-breakers.json");
        let mut store = CircuitBreakerStore::new(Some(cb_file.clone()), None);
        let t0 = 1_700_000_000_000_i64;

        store.record_failure(
            RouteRef::Id("route-a"),
            &RecordFailureOptions::new("error", "boom 1", t0),
        );
        assert!(store.can_execute(RouteRef::Id("route-a"), None, t0).allowed);

        store.record_failure(
            RouteRef::Id("route-a"),
            &RecordFailureOptions::new("error", "boom 2", t0 + 100),
        );
        assert!(
            store
                .can_execute(RouteRef::Id("route-a"), None, t0 + 100)
                .allowed
        );

        store.record_failure(
            RouteRef::Id("route-a"),
            &RecordFailureOptions::new("error", "boom 3", t0 + 200),
        );
        let blocked = store.can_execute(RouteRef::Id("route-a"), None, t0 + 500);
        assert!(!blocked.allowed);
        assert_eq!(blocked.state, CbState::Open);
        assert!(cb_file.exists());

        let after_open = t0 + 200 + 61_000;
        assert!(store.acquire_probe(RouteRef::Id("route-a"), None, after_open));
        assert!(
            !store
                .can_execute(RouteRef::Id("route-a"), None, after_open + 10)
                .allowed
        );

        store.record_success(RouteRef::Id("route-a"), None);
        assert!(
            store
                .can_execute(RouteRef::Id("route-a"), None, after_open + 30)
                .allowed
        );
        assert_eq!(
            store.get_entry("route-a", after_open + 30).state,
            CbState::Closed
        );
    }

    #[test]
    fn shared_pool_tripping_shields_sibling_routes() {
        let mut store = CircuitBreakerStore::in_memory();
        let t0 = 1_700_000_000_000_i64;
        let r1 = RoutePoolInfo {
            id: "opencode-hy4-flash-free",
            engine: Some("opencode"),
            model: Some("opencode/hy4-flash-free"),
            ..Default::default()
        };
        let r2 = RoutePoolInfo {
            id: "opencode-mimo-v2.6-flash-free",
            engine: Some("opencode"),
            model: Some("opencode/mimo-v2.6-flash-free"),
            ..Default::default()
        };

        let mut opts = RecordFailureOptions::new("rate_limit", "429", t0);
        opts.retry_after_ms = Some(30_000);
        store.record_failure(RouteRef::Info(&r1), &opts);

        let c1 = store.can_execute(RouteRef::Info(&r1), None, t0 + 1000);
        let c2 = store.can_execute(RouteRef::Info(&r2), None, t0 + 1000);
        assert!(!c1.allowed);
        assert!(!c2.allowed);
        assert_eq!(c2.scope.as_deref(), Some("pool"));
        assert_eq!(c2.pool_id.as_deref(), Some("pool:opencode-free"));
    }

    #[test]
    fn exponential_backoff_caps_at_60_minutes() {
        let mut store = CircuitBreakerStore::in_memory();
        let t0 = 1_700_000_000_000_i64;
        for i in 0..8 {
            store.record_failure(
                RouteRef::Id("r-exp"),
                &RecordFailureOptions::new("quota", "limit", t0 + i),
            );
        }
        let e = store.get_entry("route:r-exp", t0 + 10);
        assert_eq!(e.open_until_ms, Some(t0 + 7 + MAX_OPEN_MS));
    }

    #[test]
    fn release_probe_allows_retry() {
        let mut cb = CircuitBreakerStore::in_memory();
        let mut opts = RecordFailureOptions::new("rate_limit", "429", 1000);
        opts.retry_after_ms = Some(1000);
        cb.record_failure(RouteRef::Id("r-half"), &opts);
        assert!(cb.acquire_probe(RouteRef::Id("r-half"), None, 3000));
        assert!(!cb.acquire_probe(RouteRef::Id("r-half"), None, 3100));
        cb.release_probe(RouteRef::Id("r-half"), None);
        assert!(cb.acquire_probe(RouteRef::Id("r-half"), None, 3200));
    }

    #[test]
    fn migrates_legacy_cooldowns_json() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join("cooldowns.json");
        let cb_path = tmp.path().join("circuit-breakers.json");
        let future = now_ms() + 60_000;
        let payload = serde_json::json!({
            "old-route": { "kind": "quota", "untilMs": future, "reason": "migrated test" }
        });
        fs::write(&legacy, serde_json::to_string(&payload).unwrap()).unwrap();

        let mut store = CircuitBreakerStore::new(Some(cb_path), Some(legacy));
        let res = store.can_execute(RouteRef::Id("old-route"), None, now_ms());
        assert!(!res.allowed);
        assert_eq!(res.kind.as_deref(), Some("quota"));
    }
}
