//! MCP handler for `gemini_pro_action` covering all 7 optional Google AI Pro helpers.

use std::path::PathBuf;

use agyro_core::config::secret_values_for_config;
use agyro_core::redact::redact_secrets;
use agyro_rest::{
    create_gemini_cache, delete_gemini_cache, generate_with_gemini_cache, get_gemini_batch_status,
    record_colab_ccu_usage, run_gemini_cli_readonly, submit_gemini_batch, ColabCcuOptions,
    GeminiBatchOptions, GeminiBatchStatusOptions, GeminiCacheCreateOptions,
    GeminiCacheDeleteOptions, GeminiCacheGenerateOptions, GeminiCliOptions, GeminiProResult,
};
use serde_json::Value;

use crate::runtime_state::ServerRuntimeState;
use crate::schemas::{mcp_text, mcp_with_state};

fn error_pro_result(msg: impl Into<String>) -> GeminiProResult {
    GeminiProResult {
        ok: false,
        error: Some(msg.into()),
        ..Default::default()
    }
}

/// Dispatch `gemini_pro_action` across all 7 actions with secret-redacted output.
pub async fn handle_gemini_pro_action(state: &ServerRuntimeState, args: &Value) -> Value {
    let cfg = match state.load_cfg_async().await {
        Ok(c) => c,
        Err(err) => return mcp_text(format!("Błąd odczytu konfiguracji: {err}"), true),
    };
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let ledger_path = state.ledger_path.clone();

    let res = match action {
        "batch_submit" => {
            let requests = args
                .get("requests")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut opts = GeminiBatchOptions::new(cfg.clone(), requests);
            if let Some(model) = args
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                opts.model = model.to_string();
            }
            opts.ledger_path = ledger_path;
            submit_gemini_batch(opts).await
        }
        "batch_status" => {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            get_gemini_batch_status(GeminiBatchStatusOptions {
                name,
                base_url: None,
                api_key_override: None,
            })
            .await
        }
        "cache_create" => {
            let contents = args
                .get("contents")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            let mut opts = GeminiCacheCreateOptions::new(cfg.clone(), contents);
            if let Some(model) = args
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                opts.model = model.to_string();
            }
            opts.system_instruction = args.get("systemInstruction").cloned();
            opts.ttl_seconds = args.get("ttlSeconds").and_then(Value::as_u64);
            opts.display_name = args
                .get("displayName")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            opts.ledger_path = ledger_path;
            create_gemini_cache(opts).await
        }
        "cache_generate" => {
            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut opts = GeminiCacheGenerateOptions::new(cfg.clone(), prompt);
            if let Some(model) = args
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                opts.model = model.to_string();
            }
            opts.cached_content = args
                .get("cachedContent")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            opts.ledger_path = ledger_path;
            generate_with_gemini_cache(opts).await
        }
        "cache_delete" => {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            delete_gemini_cache(GeminiCacheDeleteOptions {
                name,
                base_url: None,
                api_key_override: None,
            })
            .await
        }
        "gemini_cli_qa" => {
            let cwd_opt = args
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let cwd_invalid = if let Some(ref cwd) = cwd_opt {
                !tokio::fs::try_exists(cwd).await.unwrap_or(false)
            } else {
                false
            };
            if cwd_invalid {
                let shown = cwd_opt
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                error_pro_result(format!("cwd does not exist: {shown}"))
            } else {
                let prompt = args
                    .get("prompt")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut opts = GeminiCliOptions::new(cfg.clone(), prompt);
                opts.cwd = cwd_opt;
                opts.ledger_path = ledger_path;
                run_gemini_cli_readonly(opts).await
            }
        }
        "log_colab_ccu" => {
            let mut opts = ColabCcuOptions::new(cfg.clone());
            if let Some(gpu) = args
                .get("gpu")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                opts.gpu = gpu.to_string();
            }
            if let Some(minutes) = args.get("minutes").and_then(Value::as_f64) {
                opts.minutes = minutes;
            }
            opts.ccu = args.get("ccu").and_then(Value::as_f64);
            opts.note = args
                .get("note")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            opts.ledger_path = ledger_path;
            match tokio::task::spawn_blocking(move || record_colab_ccu_usage(opts)).await {
                Ok(r) => r,
                Err(err) => error_pro_result(format!("log_colab_ccu join error: {err}")),
            }
        }
        other => error_pro_result(format!("Unknown gemini_pro_action: {other}")),
    };

    let status_tag = if res.ok {
        "OK"
    } else if res.unavailable {
        "UNAVAILABLE"
    } else if res.blocked {
        "BLOCKED"
    } else if res.disabled {
        "DISABLED"
    } else {
        "ERROR"
    };

    let detail = res
        .reason
        .as_deref()
        .or(res.error.as_deref())
        .or(res.fallback_hint.as_deref())
        .or(res.name.as_deref())
        .or_else(|| {
            res.text
                .as_deref()
                .map(|t| t.split('\n').next().unwrap_or(t))
        })
        .map(|s| s.chars().take(240).collect::<String>())
        .unwrap_or_default();

    let summary = if detail.is_empty() {
        format!("gemini_pro_action({action}): {status_tag}")
    } else {
        format!("gemini_pro_action({action}): {status_tag} — {detail}")
    };
    let is_error = !res.ok && !res.unavailable && !res.blocked && !res.disabled;
    let structured = serde_json::to_value(&res).unwrap_or(Value::Null);
    let raw_json = serde_json::to_string_pretty(&structured).unwrap_or_else(|_| "{}".to_string());
    let secrets = secret_values_for_config(&cfg);
    let safe_json = redact_secrets(&raw_json, &secrets);

    mcp_with_state(format!("{summary}\n\n{safe_json}"), structured, is_error)
}
