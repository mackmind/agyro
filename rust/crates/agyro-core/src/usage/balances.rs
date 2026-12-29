//! External balance fetchers, exhaustion gating, and Markdown reporting for `agyro-core::usage`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::ExhaustedProviders;
use crate::usage::{iso_from_ms, lock_unpoisoned, now_ms_utc, MonthlyBudgetStatus, UsageSummary};

pub const BALANCE_CACHE_TTL_MS: i64 = 5 * 60 * 1000;
pub const SILICONFLOW_PROBE_TTL_MS: i64 = 30 * 60 * 1000;

/// Single currency balance returned by DeepSeek `/user/balance`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeepSeekBalanceInfo {
    pub currency: String,
    pub total: String,
    #[serde(default)]
    pub granted: String,
    #[serde(default)]
    pub topped_up: String,
}

/// DeepSeek balance status.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeepSeekBalance {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_available: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub balances: Vec<DeepSeekBalanceInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// OpenRouter key + credits status.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenRouterBalance {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_daily: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_free_tier: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_credits: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_usage: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_credits: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// SiliconFlow balance / probe status.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiliconFlowBalance {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charge_balance: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_balance: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insufficient_credits: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached: Option<bool>,
}

/// Top model entry from `opencode stats`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeTopModel {
    pub id: String,
    pub steps: u64,
    pub input: u64,
    pub output: u64,
}

/// Local `opencode stats` report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeStats {
    pub ok: bool,
    #[serde(default)]
    pub sessions: u64,
    #[serde(default)]
    pub steps: u64,
    #[serde(default)]
    pub cost: f64,
    #[serde(default)]
    pub tokens: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_models: Vec<OpenCodeTopModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Per-provider balance container.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBalances {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openrouter: Option<OpenRouterBalance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deepseek: Option<DeepSeekBalance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub siliconflow: Option<SiliconFlowBalance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode: Option<OpenCodeStats>,
}

/// Combined external balances response.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalBalances {
    pub fetched_at: String,
    #[serde(default)]
    pub cached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<bool>,
    pub providers: ProviderBalances,
}

struct BalanceCache {
    fetched_at_ms: i64,
    data: Option<ExternalBalances>,
}

struct SfProbeCache {
    fetched_at_ms: i64,
    data: Option<SiliconFlowBalance>,
}

fn balance_cache() -> &'static Mutex<BalanceCache> {
    static CACHE: OnceLock<Mutex<BalanceCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(BalanceCache {
            fetched_at_ms: 0,
            data: None,
        })
    })
}

fn sf_probe_cache() -> &'static Mutex<SfProbeCache> {
    static CACHE: OnceLock<Mutex<SfProbeCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(SfProbeCache {
            fetched_at_ms: 0,
            data: None,
        })
    })
}

/// Return cached external balances when still fresh (`< 5 min`).
pub fn get_cached_external_balances() -> Option<ExternalBalances> {
    let now = now_ms_utc();
    let cache = lock_unpoisoned(balance_cache());
    if let Some(ref data) = cache.data {
        if now - cache.fetched_at_ms < BALANCE_CACHE_TTL_MS {
            let mut copy = data.clone();
            copy.cached = true;
            return Some(copy);
        }
    }
    None
}

/// Return cached external balances even when stale, alongside a `stale` flag.
pub fn get_stale_or_cached_external_balances() -> (Option<ExternalBalances>, bool) {
    let now = now_ms_utc();
    let cache = lock_unpoisoned(balance_cache());
    let Some(ref data) = cache.data else {
        return (None, true);
    };
    let stale = now - cache.fetched_at_ms >= BALANCE_CACHE_TTL_MS;
    let mut copy = data.clone();
    copy.cached = true;
    copy.stale = Some(stale);
    (Some(copy), stale)
}

fn value_as_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(|val| {
        val.as_f64()
            .or_else(|| val.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    })
    .filter(|n| n.is_finite())
}

/// Compute provider exhaustion reasons from external balances and optional OpenRouter free guardrail flag.
pub fn compute_exhausted_providers(
    balances: Option<&ExternalBalances>,
    openrouter_free_blocked_by: Option<&str>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(bal) = balances {
        if let Some(ref ds) = bal.providers.deepseek {
            if ds.ok && ds.is_available == Some(false) {
                out.insert(
                    "deepseek".to_string(),
                    "DeepSeek API reports isAvailable=false".to_string(),
                );
            }
        }
        if let Some(ref sf) = bal.providers.siliconflow {
            if sf.ok {
                let raw = sf.total_balance.as_ref().or(sf.balance.as_ref());
                if let Some(raw_val) = raw {
                    let s = match raw_val {
                        Value::String(s) => s.trim().to_string(),
                        Value::Number(n) => n.to_string(),
                        _ => String::new(),
                    };
                    if !s.is_empty() {
                        if let Ok(num_bal) = s.parse::<f64>() {
                            if num_bal.is_finite() && num_bal <= 0.0 {
                                out.insert(
                                    "siliconflow".to_string(),
                                    format!("SiliconFlow balance exhausted ({s})"),
                                );
                            }
                        }
                    }
                }
            }
        }
        if let Some(ref or_bal) = bal.providers.openrouter {
            if or_bal.ok {
                let key_exhausted = or_bal.limit_remaining.is_some_and(|r| r <= 0.0);
                if key_exhausted {
                    let rem = or_bal.limit_remaining.unwrap_or(0.0);
                    out.insert(
                        "openrouter_key_exhausted".to_string(),
                        format!("OpenRouter key limit remaining={rem}"),
                    );
                }
                let credits_exhausted = or_bal.remaining_credits.is_some_and(|r| r <= 0.0)
                    && or_bal.is_free_tier != Some(true);
                if key_exhausted || credits_exhausted {
                    let msg = if key_exhausted {
                        format!(
                            "OpenRouter key limit remaining={}",
                            or_bal.limit_remaining.unwrap_or(0.0)
                        )
                    } else {
                        format!(
                            "OpenRouter credits exhausted (remainingCredits={})",
                            or_bal.remaining_credits.unwrap_or(0.0)
                        )
                    };
                    out.insert("openrouter_paid".to_string(), msg);
                }
            }
        }
    }
    if let Some(blocked_by) = openrouter_free_blocked_by {
        let reason = if blocked_by.is_empty() {
            "limit"
        } else {
            blocked_by
        };
        out.insert(
            "openrouter_free".to_string(),
            format!("OpenRouter :free guardrail blocked ({reason})"),
        );
    }
    out
}

/// Convert string-reason exhaustion map into `config::ExhaustedProviders` flags for `select_routes`.
pub fn exhausted_providers_flags(map: &BTreeMap<String, String>) -> ExhaustedProviders {
    ExhaustedProviders {
        deepseek: map.contains_key("deepseek"),
        siliconflow: map.contains_key("siliconflow"),
        openrouter_key_exhausted: map.contains_key("openrouter_key_exhausted"),
        openrouter_free: map.contains_key("openrouter_free"),
        openrouter_paid: map.contains_key("openrouter_paid"),
    }
}

async fn safe_json_get(client: &reqwest::Client, url: &str, bearer: &str) -> Result<Value, String> {
    let resp = client
        .get(url)
        .bearer_auth(bearer)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    resp.json::<Value>().await.map_err(|e| e.to_string())
}

/// Probe SiliconFlow balance via `/v1/user/info` (with 410->chat probe and `.cn` fallback).
pub async fn probe_siliconflow_balance(api_key: Option<&str>, force: bool) -> SiliconFlowBalance {
    let resolved_key = api_key
        .map(ToString::to_string)
        .or_else(|| std::env::var("SILICONFLOW_API_KEY").ok())
        .filter(|s| !s.trim().is_empty());
    let Some(key) = resolved_key else {
        return SiliconFlowBalance {
            ok: false,
            error: Some("SILICONFLOW_API_KEY not set".to_string()),
            ..Default::default()
        };
    };

    let now = now_ms_utc();
    if !force {
        let cache = lock_unpoisoned(sf_probe_cache());
        if let Some(ref data) = cache.data {
            if now - cache.fetched_at_ms < SILICONFLOW_PROBE_TTL_MS {
                let mut copy = data.clone();
                copy.cached = Some(true);
                return copy;
            }
        }
    }

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            return SiliconFlowBalance {
                ok: false,
                error: Some(err.to_string()),
                ..Default::default()
            };
        }
    };

    let status_code = match client
        .get("https://api.siliconflow.com/v1/user/info")
        .bearer_auth(&key)
        .send()
        .await
    {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if resp.status().is_success() {
                if let Ok(json) = resp.json::<Value>().await {
                    if let Some(d) = json.get("data") {
                        let res = SiliconFlowBalance {
                            ok: true,
                            balance: d.get("balance").cloned(),
                            charge_balance: d.get("chargeBalance").cloned(),
                            total_balance: d.get("totalBalance").cloned(),
                            ..Default::default()
                        };
                        let mut cache = lock_unpoisoned(sf_probe_cache());
                        cache.fetched_at_ms = now;
                        cache.data = Some(res.clone());
                        return res;
                    }
                }
            }
            Some(code)
        }
        Err(err) => {
            return SiliconFlowBalance {
                ok: false,
                error: Some(err.to_string()),
                ..Default::default()
            };
        }
    };

    if status_code == Some(410) {
        let probe_client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
        {
            Ok(c) => c,
            Err(err) => {
                return SiliconFlowBalance {
                    ok: false,
                    error: Some(err.to_string()),
                    ..Default::default()
                };
            }
        };
        let body = json!({
            "model": "deepseek-ai/DeepSeek-V4.1-Flash",
            "messages": [{ "role": "user", "content": "hi" }],
            "max_tokens": 1
        });
        match probe_client
            .post("https://api.siliconflow.com/v1/chat/completions")
            .bearer_auth(&key)
            .json(&body)
            .send()
            .await
        {
            Ok(probe) => {
                let p_code = probe.status().as_u16();
                if p_code == 402 {
                    let res = SiliconFlowBalance {
                        ok: true,
                        balance: Some(json!(0)),
                        total_balance: Some(json!(0)),
                        insufficient_credits: Some(true),
                        note: Some(
                            "insufficient balance (HTTP 402; /user/info retired)".to_string(),
                        ),
                        ..Default::default()
                    };
                    let mut cache = lock_unpoisoned(sf_probe_cache());
                    cache.fetched_at_ms = now;
                    cache.data = Some(res.clone());
                    return res;
                }
                if probe.status().is_success() {
                    let res = SiliconFlowBalance {
                        ok: true,
                        insufficient_credits: Some(false),
                        note: Some("active (HTTP 200; /user/info retired)".to_string()),
                        ..Default::default()
                    };
                    let mut cache = lock_unpoisoned(sf_probe_cache());
                    cache.fetched_at_ms = now;
                    cache.data = Some(res.clone());
                    return res;
                }
                return SiliconFlowBalance {
                    ok: false,
                    error: Some(format!(
                        "balance endpoint deprecated (HTTP 410), probe HTTP {p_code}"
                    )),
                    ..Default::default()
                };
            }
            Err(err) => {
                return SiliconFlowBalance {
                    ok: false,
                    error: Some(format!(
                        "balance endpoint deprecated (HTTP 410), probe failed: {err}"
                    )),
                    ..Default::default()
                };
            }
        }
    }

    if let Ok(fb) = client
        .get("https://api.siliconflow.cn/v1/user/info")
        .bearer_auth(&key)
        .send()
        .await
    {
        if fb.status().is_success() {
            if let Ok(json) = fb.json::<Value>().await {
                if let Some(d) = json.get("data") {
                    let res = SiliconFlowBalance {
                        ok: true,
                        balance: d.get("balance").cloned(),
                        charge_balance: d.get("chargeBalance").cloned(),
                        total_balance: d.get("totalBalance").cloned(),
                        ..Default::default()
                    };
                    let mut cache = lock_unpoisoned(sf_probe_cache());
                    cache.fetched_at_ms = now;
                    cache.data = Some(res.clone());
                    return res;
                }
            }
        }
    }

    SiliconFlowBalance {
        ok: false,
        error: Some(match status_code {
            Some(c) => format!("balance endpoint unavailable (HTTP {c})"),
            None => "balance endpoint unavailable".to_string(),
        }),
        ..Default::default()
    }
}

async fn fetch_openrouter(client: &reqwest::Client, key: &str) -> OpenRouterBalance {
    let (key_res, cred_res) = tokio::join!(
        safe_json_get(client, "https://openrouter.ai/api/v1/auth/key", key),
        safe_json_get(client, "https://openrouter.ai/api/v1/credits", key),
    );
    match key_res {
        Ok(k_json) => {
            let Some(d) = k_json.get("data") else {
                return OpenRouterBalance {
                    ok: false,
                    error: Some("missing data field".to_string()),
                    ..Default::default()
                };
            };
            let mut total_credits = None;
            let mut total_usage = None;
            let mut remaining_credits = None;
            if let Ok(c_json) = cred_res {
                if let Some(cd) = c_json.get("data") {
                    total_credits =
                        value_as_f64(cd.get("total_credits").or_else(|| cd.get("totalCredits")));
                    total_usage =
                        value_as_f64(cd.get("total_usage").or_else(|| cd.get("totalUsage")));
                    remaining_credits = match (total_credits, total_usage) {
                        (Some(tc), Some(tu)) => Some(tc - tu),
                        _ => value_as_f64(
                            cd.get("remaining_credits")
                                .or_else(|| cd.get("remainingCredits")),
                        ),
                    };
                }
            }
            OpenRouterBalance {
                ok: true,
                usage: value_as_f64(d.get("usage")),
                usage_daily: value_as_f64(d.get("usage_daily")),
                limit: value_as_f64(d.get("limit")),
                limit_remaining: value_as_f64(d.get("limit_remaining")),
                is_free_tier: Some(
                    d.get("is_free_tier")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                ),
                rate_limit: d.get("rate_limit").cloned(),
                total_credits,
                total_usage,
                remaining_credits,
                error: None,
            }
        }
        Err(err) => OpenRouterBalance {
            ok: false,
            error: Some(err),
            ..Default::default()
        },
    }
}

async fn fetch_deepseek(client: &reqwest::Client, key: &str) -> DeepSeekBalance {
    match safe_json_get(client, "https://api.deepseek.com/user/balance", key).await {
        Ok(data) => {
            let balances = data
                .get("balance_infos")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|b| DeepSeekBalanceInfo {
                            currency: b
                                .get("currency")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            total: value_to_display_str(b.get("total_balance")),
                            granted: value_to_display_str(b.get("granted_balance")),
                            topped_up: value_to_display_str(b.get("topped_up_balance")),
                        })
                        .collect()
                })
                .unwrap_or_default();
            DeepSeekBalance {
                ok: true,
                is_available: Some(
                    data.get("is_available")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                ),
                balances,
                error: None,
            }
        }
        Err(err) => DeepSeekBalance {
            ok: false,
            error: Some(err),
            ..Default::default()
        },
    }
}

fn value_to_display_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

async fn fetch_opencode_stats(bin_path: &PathBuf) -> OpenCodeStats {
    let mut cmd = tokio::process::Command::new(bin_path);
    cmd.args(["stats", "--days", "30", "--models", "--cost", "--json"]);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let output = match tokio::time::timeout(Duration::from_secs(6), cmd.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(err)) => {
            return OpenCodeStats {
                ok: false,
                error: Some(err.to_string()),
                ..Default::default()
            };
        }
        Err(_) => {
            return OpenCodeStats {
                ok: false,
                error: Some("opencode stats timed out".to_string()),
                ..Default::default()
            };
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let msg: String = if stderr.is_empty() {
            format!("exit {}", output.status)
        } else {
            stderr.chars().take(120).collect()
        };
        return OpenCodeStats {
            ok: false,
            error: Some(msg),
            ..Default::default()
        };
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.trim().is_empty() {
        return OpenCodeStats {
            ok: false,
            error: Some("empty output".to_string()),
            ..Default::default()
        };
    }
    match serde_json::from_str::<Value>(&stdout) {
        Ok(j) => {
            let top_models = j
                .get("models")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(6)
                        .map(|m| {
                            let prov = m
                                .pointer("/model/providerID")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let mid = m.pointer("/model/id").and_then(Value::as_str).unwrap_or("");
                            OpenCodeTopModel {
                                id: format!("{prov}/{mid}"),
                                steps: m.get("steps").and_then(Value::as_u64).unwrap_or(0),
                                input: m
                                    .pointer("/tokens/input")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0),
                                output: m
                                    .pointer("/tokens/output")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            OpenCodeStats {
                ok: true,
                sessions: j.get("sessions").and_then(Value::as_u64).unwrap_or(0),
                steps: j.get("steps").and_then(Value::as_u64).unwrap_or(0),
                cost: j.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
                tokens: j.get("tokens").cloned().unwrap_or_else(|| json!({})),
                top_models,
                error: None,
            }
        }
        Err(err) => OpenCodeStats {
            ok: false,
            error: Some(err.to_string()),
            ..Default::default()
        },
    }
}

fn default_opencode_bin() -> PathBuf {
    if let Ok(p) = std::env::var("OPENCODE_ACP_BIN") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    PathBuf::from(home)
        .join("AppData")
        .join("Local")
        .join("Programs")
        .join("ai.opencode.desktop")
        .join("resources")
        .join("opencode-cli.exe")
}

/// Fetch official external balances & OpenCode stats concurrently with 5-minute caching.
pub async fn fetch_external_balances(
    force: bool,
    opencode_bin: Option<PathBuf>,
) -> ExternalBalances {
    if !force {
        if let Some(cached) = get_cached_external_balances() {
            return cached;
        }
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap_or_default();

    let or_key = std::env::var("OPENROUTER_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let ds_key = std::env::var("DEEPSEEK_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let sf_key = std::env::var("SILICONFLOW_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let oc_bin = opencode_bin.unwrap_or_else(default_opencode_bin);
    let oc_exists = tokio::fs::metadata(&oc_bin).await.is_ok();

    let (openrouter, deepseek, siliconflow, opencode) = tokio::join!(
        async {
            match or_key.as_deref() {
                Some(k) => Some(fetch_openrouter(&client, k).await),
                None => None,
            }
        },
        async {
            match ds_key.as_deref() {
                Some(k) => Some(fetch_deepseek(&client, k).await),
                None => None,
            }
        },
        async {
            match sf_key.as_deref() {
                Some(k) => Some(probe_siliconflow_balance(Some(k), force).await),
                None => None,
            }
        },
        async {
            if oc_exists {
                Some(fetch_opencode_stats(&oc_bin).await)
            } else {
                None
            }
        },
    );

    let now = now_ms_utc();
    let out = ExternalBalances {
        fetched_at: iso_from_ms(now),
        cached: false,
        stale: None,
        providers: ProviderBalances {
            openrouter,
            deepseek,
            siliconflow,
            opencode,
        },
    };
    let mut cache = lock_unpoisoned(balance_cache());
    cache.fetched_at_ms = now;
    cache.data = Some(out.clone());
    out
}

/// Format usage summary, external balances, and monthly budgets as Markdown.
pub fn format_usage_markdown(
    summary: &UsageSummary,
    balances: Option<&ExternalBalances>,
    budgets: Option<&BTreeMap<String, MonthlyBudgetStatus>>,
) -> String {
    let t = &summary.totals;
    let reasoning_part = if t.reasoning_tokens > 0 {
        format!(" · reasoning {}", t.reasoning_tokens)
    } else {
        String::new()
    };
    let mut lines = vec![
        format!("### agyro — Zużycie i Limity ({})", summary.period),
        format!(
            "- Wywołania: **{}** (OK: {}, błędy: {}, rate-limit: {}, quota: {}, auth_expired: {}, model_unavailable: {})",
            t.calls, t.ok, t.errors, t.rate_limits, t.quotas, t.auth_expired, t.model_unavailable
        ),
        format!(
            "- Tokeny (router): in **{}** · out **{}**{reasoning_part}",
            t.input_tokens, t.output_tokens
        ),
        format!(
            "- Zaoszczędzone tury AGY (mikro-pętla / Bugbot W1+W2 / pamięć): **{}**",
            t.saved_agy_turns
        ),
        String::new(),
    ];

    if !summary.by_route.is_empty() {
        lines.push("#### Per trasa".to_string());
        lines.push(
            "| Trasa | Silnik | Wywołania | OK% | Limity | Śr. czas | Cooldown |".to_string(),
        );
        lines.push("|---|---|---|---|---|---|---|".to_string());
        for r in summary.by_route.iter().take(15) {
            let pct = if r.calls > 0 {
                format!(
                    "{}%",
                    ((r.ok as f64 / r.calls as f64) * 100.0).round() as u64
                )
            } else {
                "—".to_string()
            };
            let mut lim_parts = Vec::new();
            if r.rate_limits > 0 {
                lim_parts.push(format!("429:{}", r.rate_limits));
            }
            if r.quotas > 0 {
                lim_parts.push(format!("quota:{}", r.quotas));
            }
            if r.auth_expired > 0 {
                lim_parts.push(format!("auth:{}", r.auth_expired));
            }
            if r.model_unavailable > 0 {
                lim_parts.push(format!("model_unavailable:{}", r.model_unavailable));
            }
            let lim = if lim_parts.is_empty() {
                "—".to_string()
            } else {
                lim_parts.join(" ")
            };
            let cd = match &r.cooldown {
                Some(c) => match c.remaining_sec {
                    Some(sec) => format!("{} ({sec}s)", c.kind),
                    None => c.kind.clone(),
                },
                None => "OK".to_string(),
            };
            lines.push(format!(
                "| {} | {} | {} | {pct} | {lim} | {:.1}s | {cd} |",
                r.route_id.as_deref().unwrap_or("unknown"),
                r.engine.as_deref().unwrap_or("unknown"),
                r.calls,
                r.avg_duration_ms as f64 / 1000.0
            ));
        }
        lines.push(String::new());
    }

    if let Some(bal) = balances {
        let p = &bal.providers;
        if p.openrouter.is_some()
            || p.deepseek.is_some()
            || p.siliconflow.is_some()
            || p.opencode.is_some()
        {
            lines.push("#### Oficjalne salda i statystyki zewnętrzne".to_string());
            if let Some(ref or_b) = p.openrouter {
                if !or_b.ok {
                    lines.push(format!(
                        "- **openrouter**: niedostępne ({})",
                        or_b.error.as_deref().unwrap_or("error")
                    ));
                } else {
                    let usage_s = or_b
                        .usage
                        .map_or_else(|| "?".to_string(), |v| v.to_string());
                    let rem_s = or_b
                        .limit_remaining
                        .map_or_else(|| "bez limitu".to_string(), |v| format!("${v}"));
                    let mut line = format!(
                        "- **OpenRouter**: usage=${usage_s}, remaining={rem_s}, freeTier={}",
                        or_b.is_free_tier.unwrap_or(false)
                    );
                    if or_b.total_credits.is_some()
                        || or_b.total_usage.is_some()
                        || or_b.remaining_credits.is_some()
                    {
                        let rc = or_b
                            .remaining_credits
                            .map_or_else(|| "?".to_string(), |v| v.to_string());
                        let tc = or_b
                            .total_credits
                            .map_or_else(|| "?".to_string(), |v| v.to_string());
                        let tu = or_b
                            .total_usage
                            .map_or_else(|| "?".to_string(), |v| v.to_string());
                        line.push_str(&format!(", credits={rc} (total={tc}, used={tu})"));
                    }
                    lines.push(line);
                }
            }
            if let Some(ref ds_b) = p.deepseek {
                if !ds_b.ok {
                    lines.push(format!(
                        "- **deepseek**: niedostępne ({})",
                        ds_b.error.as_deref().unwrap_or("error")
                    ));
                } else {
                    let b_str = if ds_b.balances.is_empty() {
                        "brak".to_string()
                    } else {
                        ds_b.balances
                            .iter()
                            .map(|x| format!("{} {}", x.total, x.currency))
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    lines.push(format!(
                        "- **DeepSeek**: saldo={b_str} (available={})",
                        ds_b.is_available.unwrap_or(false)
                    ));
                }
            }
            if let Some(ref sf_b) = p.siliconflow {
                if !sf_b.ok {
                    lines.push(format!(
                        "- **siliconflow**: niedostępne ({})",
                        sf_b.error.as_deref().unwrap_or("error")
                    ));
                } else {
                    let bal_txt = sf_b
                        .total_balance
                        .as_ref()
                        .or(sf_b.balance.as_ref())
                        .map_or_else(|| "?".to_string(), Value::to_string);
                    lines.push(format!("- **SiliconFlow**: totalBalance={bal_txt}"));
                }
            }
            if let Some(ref oc_b) = p.opencode {
                if !oc_b.ok {
                    lines.push(format!(
                        "- **opencode**: niedostępne ({})",
                        oc_b.error.as_deref().unwrap_or("error")
                    ));
                } else {
                    let in_t = oc_b
                        .tokens
                        .get("input")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let out_t = oc_b
                        .tokens
                        .get("output")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    lines.push(format!(
                        "- **OpenCode (30d lokalnie)**: sesje={}, kroki={}, tokeny in={in_t} / out={out_t}, koszt=${}",
                        oc_b.sessions, oc_b.steps, oc_b.cost
                    ));
                }
            }
        }
    }

    if let Some(budget_map) = budgets {
        let gem = budget_map.get("gemini");
        let gem_has_limit = gem.is_some_and(|g| g.limit_usd > 0.0);
        if let Some(g) = gem {
            if gem_has_limit {
                let state = if g.blocked {
                    "⛔ miękka blokada aktywna (trasy Gemini pomijane)"
                } else if g.warn {
                    "⚠️ próg ostrzeżenia przekroczony"
                } else {
                    "OK"
                };
                let est_note = if g.has_estimated_entries {
                    " · część wpisów z estymowanymi tokenami"
                } else {
                    ""
                };
                lines.push(String::new());
                lines.push("#### Szacowany budżet miesięczny (Gemini Tier 1)".to_string());
                lines.push(format!(
                    "- Miesiąc: **{}** · wywołania: **{}** · stan: {state}",
                    g.month_key, g.calls
                ));
                lines.push(format!(
                    "- Wydano (szacunek lokalny): **${:.2} / ${:.2}** (~{:.2} zł / {:.2} zł) · **{:.1}%**",
                    g.spent_usd, g.limit_usd, g.spent_pln, g.limit_pln, g.pct
                ));
                lines.push(format!(
                    "- (szacunek lokalny — dokładne saldo sprawdzaj w Google AI Studio / Cloud Billing){est_note}"
                ));
            }
        }

        let others: Vec<(&String, &MonthlyBudgetStatus)> = budget_map
            .iter()
            .filter(|(fam, b)| {
                !(fam.as_str() == "gemini" && gem_has_limit) && (b.calls > 0 || b.limit_usd > 0.0)
            })
            .collect();
        if !others.is_empty() {
            lines.push(String::new());
            lines.push("#### Koszty rodzin modeli (szacunek lokalny)".to_string());
            for (fam, b) in others {
                let usd = if b.limit_usd > 0.0 {
                    format!("${:.2} / ${:.2}", b.spent_usd, b.limit_usd)
                } else {
                    format!("${:.2}", b.spent_usd)
                };
                let pln = if b.limit_usd > 0.0 {
                    format!("~{:.2} zł / {:.2} zł", b.spent_pln, b.limit_pln)
                } else {
                    format!("~{:.2} zł", b.spent_pln)
                };
                let pct = if b.limit_usd > 0.0 && b.pct.is_finite() {
                    format!(" · {:.1}%", b.pct)
                } else {
                    String::new()
                };
                lines.push(format!(
                    "- **{fam}**: {usd} ({pln}) · wywołania: **{}**{pct}",
                    b.calls
                ));
            }
        }
    }

    lines.join("\n")
}
