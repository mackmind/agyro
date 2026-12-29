//! Return-and-Resume continuation handler for `delegate_smart_task`.

use std::path::PathBuf;

use agyro_acp::{resume_acp_session, AcpOutcome};
use agyro_core::config::{
    resolve_acp_engine, route_family, secret_values_for_config, RouteConfig, RouterConfig,
};
use agyro_core::otel::new_span_id;
use agyro_core::usage::{estimate_tokens, record_usage_event, RecordUsageOptions, UsageEvent};
use chrono::Utc;
use serde_json::{json, Value};

use crate::pipeline::{run_post_completion_pipeline, PostPipelineOptions};
use crate::progress::{format_header, stamp, HeaderMeta};
use crate::runtime_state::{
    lock_unpoisoned, RecentRunView, ServerRuntimeState, PAUSED_META_TTL_MS,
};
use crate::schemas::{mcp_text, mcp_with_state};

pub(super) async fn handle_resume(
    state: &ServerRuntimeState,
    cfg: &RouterConfig,
    args: &Value,
    trace_id: &str,
    root_span_id: &str,
) -> Value {
    let sid = args
        .get("resume_session_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let reply = args
        .get("decision_reply")
        .and_then(Value::as_str)
        .unwrap_or("");
    let meta = lock_unpoisoned(&state.paused_meta).remove(sid);
    let outcome = resume_acp_session(sid, reply).await;

    match outcome {
        AcpOutcome::NeedsDecision(nd) => {
            if let Some(mut m) = meta {
                if let Some(obj) = m.as_object_mut() {
                    obj.insert(
                        "expiresAtMs".to_string(),
                        json!(Utc::now().timestamp_millis() + PAUSED_META_TTL_MS),
                    );
                }
                lock_unpoisoned(&state.paused_meta).insert(nd.session_id.clone(), m);
            }
            mcp_with_state(
                nd.message.clone(),
                json!({
                    "ok": false,
                    "needsDecision": true,
                    "sessionId": nd.session_id,
                    "text": nd.message,
                }),
                false,
            )
        }
        AcpOutcome::Error(err) => {
            if let Some(ref m) = meta {
                let route_id = m
                    .get("routeId")
                    .and_then(Value::as_str)
                    .unwrap_or("resumed");
                let engine = m.get("engineName").and_then(Value::as_str).unwrap_or("acp");
                let model = m.get("model").and_then(Value::as_str).unwrap_or("");
                let family = m.get("family").and_then(Value::as_str).unwrap_or("unknown");
                let tier = m
                    .get("effectiveTier")
                    .and_then(Value::as_str)
                    .unwrap_or("auto");
                let started = m
                    .get("startedAt")
                    .and_then(Value::as_i64)
                    .unwrap_or_else(|| Utc::now().timestamp_millis());
                record_usage_event(
                    UsageEvent {
                        kind: Some("delegate".to_string()),
                        route_id: Some(route_id.to_string()),
                        engine: Some(engine.to_string()),
                        model: Some(model.to_string()),
                        family: Some(family.to_string()),
                        tier: Some(tier.to_string()),
                        status: Some("error".to_string()),
                        duration_ms: (Utc::now().timestamp_millis() - started).max(0) as f64,
                        reason_type: err
                            .reason_type
                            .clone()
                            .or_else(|| Some("error".to_string())),
                        limit_kind: err.limit_kind.clone(),
                        output_tokens: estimate_tokens(&err.partial_text),
                        tokens_estimated: true,
                        trace_id: m
                            .get("traceId")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                            .or_else(|| Some(trace_id.to_string())),
                        span_id: Some(new_span_id()),
                        parent_span_id: m
                            .get("rootSpanId")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                            .or_else(|| Some(root_span_id.to_string())),
                        ..UsageEvent::default()
                    },
                    &RecordUsageOptions {
                        ledger_path: state.ledger_path_opt(),
                        skip_cooldown: false,
                        now_ms: None,
                    },
                );
            }
            mcp_text(format!("Błąd sesji ACP: {}", err.error), true)
        }
        AcpOutcome::Ok(ok_res) => {
            let Some(m) = meta else {
                return mcp_with_state(
                    format!("### Wynik: sesja wznowiona [ACP]\n\n{}", ok_res.text),
                    json!({ "ok": true, "needsDecision": false, "text": ok_res.text }),
                    false,
                );
            };
            let route_id = m
                .get("routeId")
                .and_then(Value::as_str)
                .unwrap_or("resumed-session");
            let engine_name = m
                .get("engineName")
                .and_then(Value::as_str)
                .unwrap_or("commandcode");
            let route = cfg
                .cascade
                .iter()
                .find(|r| r.id == route_id)
                .cloned()
                .unwrap_or_else(|| RouteConfig {
                    id: route_id.to_string(),
                    route_type: "acp".to_string(),
                    engine: Some(engine_name.to_string()),
                    model: m
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    label: m
                        .get("label")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    ..RouteConfig::default()
                });
            let cwd = PathBuf::from(m.get("cwd").and_then(Value::as_str).unwrap_or("."));
            let allow_edits = m.get("allowEdits").and_then(Value::as_bool).unwrap_or(true);
            let allow_protected = m
                .get("allowProtected")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let bugbot_mode = m
                .get("bugbotMode")
                .and_then(Value::as_str)
                .unwrap_or("auto");
            let max_fix_rounds =
                m.get("maxFixRounds").and_then(Value::as_u64).unwrap_or(2) as usize;
            let memory_mode = m
                .get("memoryMode")
                .and_then(Value::as_str)
                .unwrap_or("read_auto");
            let confidential_only = m
                .get("confidentialOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let intent = m.get("intent").and_then(Value::as_str).unwrap_or("");
            let effective_tier = m
                .get("effectiveTier")
                .and_then(Value::as_str)
                .unwrap_or("auto");
            let route_effort = m
                .get("routeEffort")
                .and_then(Value::as_str)
                .unwrap_or("max");
            let route_context = m
                .get("routeContext")
                .and_then(Value::as_str)
                .unwrap_or("max");
            let stall_timeout_ms = m
                .get("stallTimeoutMs")
                .and_then(Value::as_u64)
                .unwrap_or(90_000);
            let snapshot_ref = m.get("snapshotRef").and_then(Value::as_str);
            let progress_path = m
                .get("progressPath")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let started = m
                .get("startedAt")
                .and_then(Value::as_i64)
                .unwrap_or_else(|| Utc::now().timestamp_millis());
            let dur = (Utc::now().timestamp_millis() - started).max(0) as u64;
            let res_span_id = new_span_id();
            let tr_id = m.get("traceId").and_then(Value::as_str).unwrap_or(trace_id);
            let parent_id = m
                .get("rootSpanId")
                .and_then(Value::as_str)
                .unwrap_or(root_span_id);
            let secrets = secret_values_for_config(cfg);
            let resolved_eng = resolve_acp_engine(cfg, engine_name);

            record_usage_event(
                UsageEvent {
                    kind: Some("delegate".to_string()),
                    route_id: Some(route.id.clone()),
                    engine: Some(engine_name.to_string()),
                    model: Some(route.model.clone()),
                    family: Some(route_family(&route)),
                    tier: Some(effective_tier.to_string()),
                    status: Some("ok".to_string()),
                    duration_ms: dur as f64,
                    input_tokens: if ok_res.usage_used > 0 {
                        ok_res.usage_used
                    } else {
                        estimate_tokens(intent)
                    },
                    output_tokens: estimate_tokens(&ok_res.text),
                    tokens_estimated: ok_res.usage_used == 0,
                    trace_id: Some(tr_id.to_string()),
                    span_id: Some(res_span_id.clone()),
                    parent_span_id: Some(parent_id.to_string()),
                    ..UsageEvent::default()
                },
                &RecordUsageOptions {
                    ledger_path: state.ledger_path_opt(),
                    skip_cooldown: false,
                    now_ms: None,
                },
            );

            let post = run_post_completion_pipeline(&PostPipelineOptions {
                cfg,
                cwd: &cwd,
                route: &route,
                engine_cfg: Some(&resolved_eng.config),
                engine_name,
                raw_text: &ok_res.text,
                allow_edits,
                allow_protected,
                bugbot_mode,
                max_fix_rounds,
                memory_mode,
                confidential_only,
                intent,
                secrets: &secrets,
                progress_path: progress_path.as_deref(),
                effective_tier,
                route_effort,
                route_context,
                stall_timeout_ms,
                snapshot_ref,
                fallback_acp_routes: &[],
                verify_command: None,
                live_session: None,
                trace_id: Some(tr_id),
                parent_span_id: Some(&res_span_id),
                ledger_path: state.ledger_path_opt(),
            })
            .await;

            state.push_recent_run(RecentRunView {
                id: sid.to_string(),
                route_id: route.id.clone(),
                engine: engine_name.to_string(),
                model: route.model.clone(),
                label: route.label.as_deref().unwrap_or(&route.id).to_string(),
                status: "ok".to_string(),
                started_at: stamp(),
                finished_at: stamp(),
                duration_ms: dur,
                caller_tag: m
                    .get("callerTag")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                error: None,
            });

            let hdr = format_header(&HeaderMeta {
                route: &route,
                attempts: &[],
                applied_effort: ok_res.applied_effort.as_deref(),
                applied_context_window: ok_res.applied_context_window.as_deref(),
                goal_timeout_ms: None,
                limit_kind: None,
                progress_path: progress_path.as_deref(),
                snapshot_ref,
            });
            let md = format!("{hdr}{}", post.text);
            mcp_with_state(
                md.clone(),
                json!({
                    "ok": true,
                    "routeId": route.id,
                    "engine": engine_name,
                    "model": route.model,
                    "family": route_family(&route),
                    "tier": effective_tier,
                    "text": md,
                    "changedFiles": post.changed_files,
                    "w1Passed": post.w1_passed,
                    "w2BlockingCount": post.w2_blocking_count,
                    "snapshotRef": snapshot_ref,
                    "needsDecision": false,
                }),
                false,
            )
        }
    }
}
