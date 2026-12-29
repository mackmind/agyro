//! MCP `tools/call` dispatcher and shared stdio JSON-RPC writer helpers.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use agyro_core::config::{secret_values_for_config, CooldownInfo};
use agyro_core::usage::{get_all_cooldowns, record_usage_event, RecordUsageOptions, UsageEvent};
use agyro_gate::{
    run_diff_review, run_quality_gate_async, DiffReviewOptions, QualityGateOptions, ReviewMode,
};
use chrono::Utc;
use serde_json::{json, Value};
use tokio::io::{AsyncWriteExt, Stdout};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::{
    app_router_action, delegate_smart_task, handle_gemini_pro_action,
    handle_get_router_capabilities, handle_get_router_usage, list_models, list_router_models_tool,
    manage_router_models, mcp_is_error, mcp_text, mcp_with_state, AsyncTaskRecord, DelegateOptions,
    ProgressNotifier, ServerRuntimeState, CAPABILITIES_URI, DECISION_MARKER,
};

pub type SharedStdout = Arc<Mutex<Stdout>>;

pub async fn write_json(out: &SharedStdout, payload: &Value) {
    let Ok(mut line) = serde_json::to_string(payload) else {
        return;
    };
    line.push('\n');
    let mut guard = out.lock().await;
    if guard.write_all(line.as_bytes()).await.is_ok() {
        let _flushed = guard.flush().await;
    }
}

pub async fn reply_result(out: &SharedStdout, id: Option<&Value>, result: Value) {
    let Some(req_id) = id else {
        return;
    };
    write_json(
        out,
        &json!({ "jsonrpc": "2.0", "id": req_id, "result": result }),
    )
    .await;
}

pub async fn reply_error(out: &SharedStdout, id: Option<&Value>, code: i64, message: &str) {
    let Some(req_id) = id else {
        return;
    };
    write_json(
        out,
        &json!({ "jsonrpc": "2.0", "id": req_id, "error": { "code": code, "message": message } }),
    )
    .await;
}

pub fn req_id_key(id: Option<&Value>) -> Option<String> {
    match id? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub async fn notify_resource_updated(state: &ServerRuntimeState, out: &SharedStdout, uri: &str) {
    let subscribed = match state.resource_subscriptions.lock() {
        Ok(set) => set.contains(uri),
        Err(poisoned) => poisoned.into_inner().contains(uri),
    };
    if subscribed {
        write_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/resources/updated",
                "params": { "uri": uri },
            }),
        )
        .await;
    }
}

fn lock_insert_in_flight(state: &ServerRuntimeState, key: String, tok: CancellationToken) {
    match state.in_flight_requests.lock() {
        Ok(mut m) => {
            m.insert(key, tok);
        }
        Err(poisoned) => {
            poisoned.into_inner().insert(key, tok);
        }
    }
}

fn lock_remove_in_flight(state: &ServerRuntimeState, key: &str) {
    match state.in_flight_requests.lock() {
        Ok(mut m) => {
            m.remove(key);
        }
        Err(poisoned) => {
            poisoned.into_inner().remove(key);
        }
    }
}

pub fn lock_cancel_in_flight(state: &ServerRuntimeState, key: &str) -> bool {
    let tok = match state.in_flight_requests.lock() {
        Ok(m) => m.get(key).cloned(),
        Err(poisoned) => poisoned.into_inner().get(key).cloned(),
    };
    if let Some(t) = tok {
        t.cancel();
        true
    } else {
        false
    }
}

pub async fn handle_tool_call(
    state: Arc<ServerRuntimeState>,
    out: SharedStdout,
    id: Option<Value>,
    params: Value,
) {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let progress_token = params
        .pointer("/_meta/progressToken")
        .cloned()
        .filter(|v| !v.is_null());
    state.sweep_expired();

    match name {
        "delegate_smart_task" => {
            if args.get("async").and_then(Value::as_bool) == Some(true) {
                let task_id = format!(
                    "async-{}-{}",
                    state.next_seq(),
                    Utc::now().timestamp_millis()
                );
                let token = CancellationToken::new();
                let rec = AsyncTaskRecord {
                    id: task_id.clone(),
                    status: "running".to_string(),
                    started_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    finished_at: None,
                    finished_at_ms: None,
                    result: None,
                    error: None,
                    cancel_token: token.clone(),
                };
                match state.async_tasks.lock() {
                    Ok(mut m) => {
                        m.insert(task_id.clone(), rec);
                    }
                    Err(poisoned) => {
                        poisoned.into_inner().insert(task_id.clone(), rec);
                    }
                }
                let (st_bg, out_bg, args_bg, tid_bg) = (
                    Arc::clone(&state),
                    Arc::clone(&out),
                    args.clone(),
                    task_id.clone(),
                );
                tokio::spawn(async move {
                    notify_resource_updated(&st_bg, &out_bg, CAPABILITIES_URI).await;
                    let res = delegate_smart_task(
                        &st_bg,
                        &args_bg,
                        DelegateOptions {
                            cancel_token: Some(token.clone()),
                            progress_notifier: None,
                            external_task_id: Some(tid_bg.clone()),
                        },
                    )
                    .await;
                    let fin_ms = Utc::now().timestamp_millis();
                    let fin_iso = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                    let final_status = if token.is_cancelled() {
                        "cancelled"
                    } else if mcp_is_error(&res) {
                        "error"
                    } else {
                        "completed"
                    };
                    {
                        let mut guard = match st_bg.async_tasks.lock() {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        if let Some(entry) = guard.get_mut(&tid_bg) {
                            entry.status = final_status.to_string();
                            entry.finished_at = Some(fin_iso);
                            entry.finished_at_ms = Some(fin_ms);
                            entry.result = Some(res);
                        }
                    }
                    notify_resource_updated(&st_bg, &out_bg, CAPABILITIES_URI).await;
                });
                reply_result(
                    &out,
                    id.as_ref(),
                    mcp_with_state(
                        format!("Uruchomiono asynchroniczne zadanie: {task_id}"),
                        json!({ "ok": true, "task_id": task_id, "status": "running" }),
                        false,
                    ),
                )
                .await;
                return;
            }

            let req_key = req_id_key(id.as_ref());
            let token = CancellationToken::new();
            if let Some(ref k) = req_key {
                lock_insert_in_flight(&state, k.clone(), token.clone());
            }
            let notifier: Option<ProgressNotifier> = progress_token.map(|pt| {
                let out_cb = Arc::clone(&out);
                Arc::new(move |step: u64, total: u64, message: String| {
                    let (out_n, pt_n) = (Arc::clone(&out_cb), pt.clone());
                    tokio::spawn(async move {
                        write_json(
                            &out_n,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "notifications/progress",
                                "params": { "progressToken": pt_n, "progress": step, "total": total, "message": message },
                            }),
                        )
                        .await;
                    });
                }) as ProgressNotifier
            });

            notify_resource_updated(&state, &out, CAPABILITIES_URI).await;
            let mut res = delegate_smart_task(
                &state,
                &args,
                DelegateOptions {
                    cancel_token: Some(token),
                    progress_notifier: notifier,
                    external_task_id: None,
                },
            )
            .await;
            if let Some(ref k) = req_key {
                lock_remove_in_flight(&state, k);
            }
            notify_resource_updated(&state, &out, CAPABILITIES_URI).await;

            if !mcp_is_error(&res) && res.get("structuredContent").is_none() {
                let txt = res
                    .pointer("/content/0/text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let is_pause = txt.starts_with(DECISION_MARKER);
                if let Some(obj) = res.as_object_mut() {
                    obj.insert(
                        "structuredContent".to_string(),
                        json!({ "ok": !is_pause, "needsDecision": is_pause, "text": txt }),
                    );
                }
            }
            reply_result(&out, id.as_ref(), res).await;
        }
        "get_task_status" => {
            let tid = args.get("task_id").and_then(Value::as_str).unwrap_or("");
            let rec_opt = match state.async_tasks.lock() {
                Ok(m) => m.get(tid).cloned(),
                Err(poisoned) => poisoned.into_inner().get(tid).cloned(),
            };
            let Some(rec) = rec_opt else {
                reply_result(
                    &out,
                    id.as_ref(),
                    mcp_text(format!("Nie znaleziono zadania: {tid}"), true),
                )
                .await;
                return;
            };
            let fin_suffix = rec
                .finished_at
                .as_deref()
                .map(|f| format!(" (zakończono: {f})"))
                .unwrap_or_default();
            let summary = format!("Zadanie {}: {}{fin_suffix}", rec.id, rec.status);
            let txt = rec
                .result
                .as_ref()
                .and_then(|r| r.pointer("/content/0/text").and_then(Value::as_str));
            reply_result(
                &out,
                id.as_ref(),
                mcp_with_state(
                    summary,
                    json!({ "task_id": rec.id, "status": rec.status, "startedAt": rec.started_at, "finishedAt": rec.finished_at, "error": rec.error, "text": txt }),
                    false,
                ),
            )
            .await;
        }
        "cancel_task" => {
            let tid = args.get("task_id").and_then(Value::as_str).unwrap_or("");
            let (found, was_running, status_now) = {
                let mut guard = match state.async_tasks.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if let Some(rec) = guard.get_mut(tid) {
                    if rec.status == "running" {
                        rec.cancel_token.cancel();
                        rec.status = "cancelled".to_string();
                        rec.finished_at =
                            Some(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
                        rec.finished_at_ms = Some(Utc::now().timestamp_millis());
                        (true, true, "cancelled".to_string())
                    } else {
                        (true, false, rec.status.clone())
                    }
                } else {
                    (false, false, String::new())
                }
            };
            if !found {
                reply_result(
                    &out,
                    id.as_ref(),
                    mcp_text(format!("Nie znaleziono zadania: {tid}"), true),
                )
                .await;
                return;
            }
            let msg = if was_running {
                format!("Anulowano zadanie: {tid}")
            } else {
                format!("Zadanie {tid} już zakończone ({status_now}).")
            };
            reply_result(
                &out,
                id.as_ref(),
                mcp_with_state(msg, json!({ "task_id": tid, "status": status_now }), false),
            )
            .await;
        }
        "list_router_models" => {
            let inc = args
                .get("include_ui_state")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            reply_result(
                &out,
                id.as_ref(),
                list_router_models_tool(&state, inc).await,
            )
            .await;
        }
        "open_router_panel" => reply_result(&out, id.as_ref(), list_models(&state).await).await,
        "manage_router_models" => {
            reply_result(&out, id.as_ref(), manage_router_models(&state, &args).await).await
        }
        "app_router_action" => {
            reply_result(&out, id.as_ref(), app_router_action(&state, &args).await).await
        }
        "run_quality_gate" => {
            let cfg = match state.load_cfg_async().await {
                Ok(c) => c,
                Err(e) => {
                    reply_result(
                        &out,
                        id.as_ref(),
                        mcp_text(format!("Błąd konfiguracji: {e}"), true),
                    )
                    .await;
                    return;
                }
            };
            let cwd = args
                .get("working_directory")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let base_ref = args
                .get("base_ref")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let paths = args.get("paths").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            });
            let mode = args
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("fast")
                .to_string();
            let secrets = secret_values_for_config(&cfg);
            let res = run_quality_gate_async(&QualityGateOptions {
                cwd,
                base_ref,
                paths,
                mode,
                secret_values: secrets,
                ..QualityGateOptions::default()
            })
            .await;
            reply_result(&out, id.as_ref(), mcp_text(res.summary, !res.ok)).await;
        }
        "review_diff" => {
            let cfg = match state.load_cfg_async().await {
                Ok(c) => c,
                Err(e) => {
                    reply_result(
                        &out,
                        id.as_ref(),
                        mcp_text(format!("Błąd konfiguracji: {e}"), true),
                    )
                    .await;
                    return;
                }
            };
            let cwd = args
                .get("working_directory")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let secrets = secret_values_for_config(&cfg);
            let cds: BTreeMap<String, CooldownInfo> = get_all_cooldowns()
                .into_iter()
                .map(|(k, v)| (k, v.to_cooldown_info()))
                .collect();
            let ledger_owned = state.ledger_path.clone();
            let on_usage = Arc::new(move |ev: UsageEvent| {
                record_usage_event(
                    ev,
                    &RecordUsageOptions {
                        ledger_path: ledger_owned.as_deref(),
                        skip_cooldown: false,
                        now_ms: None,
                    },
                );
            });
            let mode = if args.get("review_mode").and_then(Value::as_str) == Some("adversarial") {
                ReviewMode::Adversarial
            } else {
                ReviewMode::Standard
            };
            let res = run_diff_review(DiffReviewOptions {
                cfg: &cfg,
                cwd: &cwd,
                base_ref: args.get("base_ref").and_then(Value::as_str),
                intent: args.get("intent").and_then(Value::as_str).unwrap_or(""),
                exclude_family: args.get("exclude_family").and_then(Value::as_str),
                preferred_model: args.get("preferred_model").and_then(Value::as_str),
                confidential_only: args
                    .get("confidential_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                review_mode: mode,
                secret_values: &secrets,
                cooldowns: Some(&cds),
                on_usage: Some(on_usage),
                ..DiffReviewOptions::new(&cfg, &cwd)
            })
            .await;
            if !res.ok {
                reply_result(
                    &out,
                    id.as_ref(),
                    mcp_text(
                        format!(
                            "Warstwa 2 (review_diff) błąd: {}",
                            res.reason.as_deref().unwrap_or("unknown")
                        ),
                        true,
                    ),
                )
                .await;
                return;
            }
            if res.skipped {
                reply_result(
                    &out,
                    id.as_ref(),
                    mcp_text(
                        format!(
                            "Warstwa 2 (review_diff): pominięto ({}).",
                            res.reason.as_deref().unwrap_or("skipped")
                        ),
                        false,
                    ),
                )
                .await;
                return;
            }
            let same_fam = if res.same_family_fallback {
                " · ⚠️ FALLBACK NA RODZINĘ AUTORA"
            } else {
                ""
            };
            let mode_label = if res.review_mode.as_deref() == Some("adversarial") {
                " · RED-TEAM ADVERSARIAL"
            } else {
                ""
            };
            let body = if res.no_issues {
                "✅ `NO_ISSUES`"
            } else {
                &res.review_body
            };
            let text = format!(
                "### Warstwa 2 — Cross-Model Review ({} · rodzina: {}, wykluczono: {}{same_fam}{mode_label}, {} ms)\n\n{body}",
                res.route_id.as_deref().unwrap_or("reviewer"),
                res.family.as_deref().unwrap_or("unknown"),
                res.excluded_family.as_deref().unwrap_or("brak"),
                res.duration_ms
            );
            reply_result(&out, id.as_ref(), mcp_text(text, false)).await;
        }
        "get_router_usage" => {
            reply_result(
                &out,
                id.as_ref(),
                handle_get_router_usage(&state, &args).await,
            )
            .await
        }
        "get_router_capabilities" => {
            reply_result(
                &out,
                id.as_ref(),
                handle_get_router_capabilities(&state).await,
            )
            .await
        }
        "gemini_pro_action" => {
            reply_result(
                &out,
                id.as_ref(),
                handle_gemini_pro_action(&state, &args).await,
            )
            .await
        }
        other => reply_error(&out, id.as_ref(), -32602, &format!("Unknown tool: {other}")).await,
    }
}
