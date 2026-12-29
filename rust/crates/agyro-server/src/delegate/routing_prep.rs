//! Route selection preparation and ACP progress callback helpers.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agyro_acp::{AcpProgressEvent, ProgressCallback};
use agyro_core::bandit::{compute_bandit_scores, infer_task_context, BanditOptions, BanditScore};
use agyro_core::config::{
    secret_values_for_config, select_routes, CooldownInfo, RouteConfig, RouteHealthStat,
    RouterConfig, SelectRoutesOptions,
};
use agyro_core::guardrails::{compute_plan_guardrails_status, GuardrailsOptions};
use agyro_core::usage::{
    compute_adaptive_route_scores, compute_exhausted_providers, compute_monthly_budget_status,
    compute_route_health_map, exhausted_providers_flags, get_all_cooldowns,
    get_circuit_breaker_snapshot, read_ledger_entries, AdaptiveScoresOptions, ExternalBalances,
    MonthlyBudgetStatus,
};
use chrono::Utc;
use serde_json::Value;

use crate::progress::{append_progress_safe, write_checkpoint};
use crate::runtime_state::{compute_engines_available, engine_caps_from_config};

use super::ProgressNotifier;

pub(super) struct RoutePrepInput {
    pub cfg: RouterConfig,
    pub ledger_opt: Option<PathBuf>,
    pub locks_dir: PathBuf,
    pub file_paths: Vec<String>,
    pub external_balances: Option<ExternalBalances>,
    pub pref_model: Option<String>,
    pub mode_arg: String,
    pub strict_model: bool,
    pub strict_tier: bool,
    pub confidential_only: bool,
    pub eff_tier: String,
    pub has_images: bool,
    pub allow_acp_edits: bool,
}

pub(super) struct RoutePrepOutput {
    pub routes_without_cd: Vec<RouteConfig>,
    pub routes: Vec<RouteConfig>,
    pub cooldowns: BTreeMap<String, CooldownInfo>,
    pub gemini_budget: Option<MonthlyBudgetStatus>,
    pub secrets: Vec<String>,
}

pub(super) async fn prepare_routes(input: RoutePrepInput) -> Result<RoutePrepOutput, String> {
    tokio::task::spawn_blocking(move || {
        let raw_cd = get_all_cooldowns();
        let cooldowns: BTreeMap<String, CooldownInfo> = raw_cd
            .iter()
            .map(|(k, v)| (k.clone(), v.to_cooldown_info()))
            .collect();
        let cb_snapshot = get_circuit_breaker_snapshot(None);
        let engines_available = compute_engines_available(&input.cfg);
        let _guardrails = compute_plan_guardrails_status(
            &input.cfg,
            &GuardrailsOptions {
                ledger_path: input.ledger_opt.as_deref(),
                now_ms: None,
                external_balances: input.external_balances.as_ref(),
            },
        );
        let exhausted_map = compute_exhausted_providers(input.external_balances.as_ref(), None);
        let exhausted = exhausted_providers_flags(&exhausted_map);
        let routing_strategy = input
            .cfg
            .routing
            .as_ref()
            .and_then(|r| r.strategy.as_deref())
            .unwrap_or("adaptive");
        let gamma = input
            .cfg
            .routing
            .as_ref()
            .and_then(|r| r.gamma)
            .unwrap_or(0.85);
        let min_samples = input
            .cfg
            .routing
            .as_ref()
            .and_then(|r| r.min_samples)
            .unwrap_or(5);
        let adaptive_scores = compute_adaptive_route_scores(&AdaptiveScoresOptions {
            ledger_path: input.ledger_opt.as_deref(),
            gamma,
            min_samples,
            window_days: 14,
            kind: Some("delegate"),
            now_ms: None,
        })
        .into_iter()
        .map(|(k, v)| (k, v.to_route_score()))
        .collect::<BTreeMap<_, _>>();
        let bandit_scores: Option<BTreeMap<String, BanditScore>> = if routing_strategy == "bandit" {
            let task_ctx = infer_task_context(&input.file_paths, "delegate");
            let b_gamma = input
                .cfg
                .routing
                .as_ref()
                .and_then(|r| r.extra.get("banditGamma"))
                .and_then(Value::as_f64)
                .unwrap_or(0.92);
            let entries: Vec<Value> = read_ledger_entries(input.ledger_opt.as_deref())
                .into_iter()
                .filter_map(|e| serde_json::to_value(e).ok())
                .collect();
            Some(compute_bandit_scores(
                &entries,
                &BanditOptions {
                    lang_family: &task_ctx.lang_family,
                    kind: &task_ctx.kind,
                    gamma: b_gamma,
                    ..BanditOptions::new(
                        &task_ctx.lang_family,
                        &task_ctx.kind,
                        Utc::now().timestamp_millis(),
                    )
                },
            ))
        } else {
            None
        };
        let caps = engine_caps_from_config(&input.cfg);
        let active_locks: BTreeMap<String, bool> =
            agyro_acp::get_busy_engines_snapshot(&caps, Some(&input.locks_dir))
                .into_iter()
                .collect();
        let health_stats: BTreeMap<String, RouteHealthStat> =
            compute_route_health_map(input.ledger_opt.as_deref(), 24.0, None)
                .into_iter()
                .map(|(k, v)| (k, v.to_health_stat()))
                .collect();

        let base_opts = SelectRoutesOptions {
            preferred_model: input.pref_model.as_deref(),
            mode: &input.mode_arg,
            strict: input.strict_model,
            tier: Some(&input.eff_tier),
            strict_tier: input.strict_tier,
            confidential_only: input.confidential_only,
            has_images: input.has_images,
            health_stats: Some(&health_stats),
            check_keys: true,
            engines_available: Some(&engines_available),
            exhausted_providers: Some(&exhausted),
            routing_strategy: Some(routing_strategy),
            adaptive_scores: Some(&adaptive_scores),
            bandit_scores: bandit_scores.as_ref(),
            active_locks: Some(&active_locks),
            allow_edits: input.allow_acp_edits,
            circuit_breaker_snapshot: Some(&cb_snapshot),
            ..SelectRoutesOptions::default()
        };
        let routes_without_cd = select_routes(&input.cfg, &base_opts);
        let with_cd_opts = SelectRoutesOptions {
            cooldowns: Some(&cooldowns),
            ..base_opts.clone()
        };
        let routes = select_routes(&input.cfg, &with_cd_opts);
        let gemini_budget = input
            .cfg
            .budgets
            .as_ref()
            .and_then(|b| b.get("gemini"))
            .map(|_| {
                compute_monthly_budget_status(
                    &input.cfg,
                    "gemini",
                    input.ledger_opt.as_deref(),
                    None,
                )
            });
        let secrets = secret_values_for_config(&input.cfg);
        RoutePrepOutput {
            routes_without_cd,
            routes,
            cooldowns,
            gemini_budget,
            secrets,
        }
    })
    .await
    .map_err(|e| format!("route prep join error: {e}"))
}

pub(super) fn build_acp_progress_callback(
    route_id: String,
    step: u64,
    total: u64,
    progress_path: Option<PathBuf>,
    secrets: Vec<String>,
    checkpoint_every: usize,
    notifier: Option<ProgressNotifier>,
) -> ProgressCallback {
    let checkpoint_at = Arc::new(AtomicUsize::new(0));
    Arc::new(move |ev: AcpProgressEvent| {
        let msg = match ev.event_type.as_str() {
            "tool" => {
                let title = ev
                    .data
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                if let Some(ref nb) = notifier {
                    nb(step, total, format!("{route_id}: {title}"));
                }
                Some(format!("  - tool: {title}"))
            }
            "checkpoint" => {
                let chars = ev.data.get("chars").and_then(Value::as_u64).unwrap_or(0) as usize;
                let prev = checkpoint_at.load(Ordering::Relaxed);
                if checkpoint_every > 0 && chars.saturating_sub(prev) >= checkpoint_every {
                    checkpoint_at.store(chars, Ordering::Relaxed);
                    let tail = ev
                        .data
                        .get("tail")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let pp = progress_path.clone();
                    let sec = secrets.clone();
                    tokio::spawn(async move {
                        write_checkpoint(pp.as_deref(), &sec, &tail, chars, 0).await;
                    });
                }
                None
            }
            "limit" => {
                let kind = ev
                    .data
                    .get("limitKind")
                    .and_then(Value::as_str)
                    .unwrap_or("limit");
                Some(format!("  - limit: {kind}"))
            }
            "stall" => {
                let idle = ev.data.get("idleMs").and_then(Value::as_u64).unwrap_or(0) / 1000;
                Some(format!("  - stall: brak aktywności {idle} s"))
            }
            _ => None,
        };
        if let (Some(line), Some(pp)) = (msg, progress_path.clone()) {
            let sec = secrets.clone();
            tokio::spawn(async move {
                append_progress_safe(Some(&pp), &line, &sec).await;
            });
        }
    })
}
