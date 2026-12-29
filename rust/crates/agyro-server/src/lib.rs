//! Wave 5A library surface for `agyro-server`: embedded UI assets, MCP tool schemas,
//! runtime state snapshot builder, config/tier management, GUI actions, and Gemini Pro handler.

pub mod app_actions;
pub mod assets;
pub mod delegate;
pub mod dispatch;
pub mod manage;
pub mod pipeline;
pub mod pro_handler;
pub mod progress;
pub mod runtime_state;
pub mod schemas;
pub mod state_builder;

pub use app_actions::app_router_action;
pub use assets::{
    agyro_icons, load_app_html, load_app_html_async, AGYRO_ICON_DATA_URI, APP_MIME, APP_URI,
    CAPABILITIES_URI, DECISION_MARKER, EMBEDDED_APP_HTML, SERVER_VERSION,
};
pub use delegate::{delegate_smart_task, DelegateOptions, ProgressNotifier};
pub use manage::{
    handle_get_router_capabilities, handle_get_router_usage, list_models, list_router_models_tool,
    manage_router_models, manage_router_models_sync,
};
pub use pro_handler::handle_gemini_pro_action;
pub use runtime_state::{
    build_capabilities_for_state, build_router_state, compute_engines_available,
    engine_caps_from_config, fetch_balances_non_blocking, resolve_config_path,
    resolve_permission_policy, resolve_runs_dir, ActiveTaskView, AsyncTaskRecord, RecentRunView,
    ServerRuntimeState, ASYNC_TASK_TTL_MS, MAX_ASYNC_TASKS, PAUSED_META_TTL_MS, RECENT_RUNS_CAP,
};
pub use schemas::{
    mcp_first_text, mcp_is_error, mcp_text, mcp_with_state, resources_list, tools_list,
};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use serde_json::{json, Value};

    use super::*;

    fn fixture_models_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../router/test/fixtures/models.fixture.json")
    }

    fn temp_state_from_fixture() -> (tempfile::TempDir, ServerRuntimeState) {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("models.json");
        let runs_dir = dir.path().join("runs");
        let ledger_path = runs_dir.join("usage-ledger.jsonl");
        fs::create_dir_all(&runs_dir).unwrap();
        fs::copy(fixture_models_path(), &cfg_path).unwrap();
        let state = ServerRuntimeState::with_paths(cfg_path, runs_dir, Some(ledger_path));
        (dir, state)
    }

    #[test]
    fn tools_list_has_exact_12_tools_and_antigravity_ui_metadata() {
        let list = tools_list();
        let arr = list.as_array().unwrap();
        assert_eq!(arr.len(), 12);

        let names: Vec<&str> = arr
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            names,
            vec![
                "delegate_smart_task",
                "get_task_status",
                "cancel_task",
                "list_router_models",
                "manage_router_models",
                "run_quality_gate",
                "review_diff",
                "get_router_usage",
                "open_router_panel",
                "app_router_action",
                "get_router_capabilities",
                "gemini_pro_action",
            ]
        );

        let panel = arr
            .iter()
            .find(|t| t.get("name").and_then(Value::as_str) == Some("open_router_panel"))
            .unwrap();
        let entrypoints = panel
            .pointer("/_meta/com.google.antigravity~1ui/entrypoints")
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(entrypoints.len(), 2);
        assert_eq!(entrypoints[0]["type"], "aux_pane");
        assert_eq!(entrypoints[1]["type"], "global");
        assert_eq!(
            panel.pointer("/_meta/ui/resourceUri"),
            Some(&json!(APP_URI))
        );

        let app_tool = arr
            .iter()
            .find(|t| t.get("name").and_then(Value::as_str) == Some("app_router_action"))
            .unwrap();
        assert_eq!(
            app_tool.pointer("/_meta/ui/visibility"),
            Some(&json!(["app"]))
        );
        assert_eq!(
            app_tool
                .pointer("/inputSchema/properties/action/enum")
                .and_then(Value::as_array)
                .unwrap()
                .len(),
            18
        );

        let resources = resources_list();
        assert_eq!(resources["resources"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn embedded_app_html_is_loaded_and_valid() {
        let html = load_app_html();
        assert!(html.len() > 100_000, "embedded app.html should be >100KB");
        assert!(
            html.contains("<title>agyro</title>"),
            "app.html must contain <title>agyro</title>"
        );
        assert!(AGYRO_ICON_DATA_URI.starts_with("data:image/svg+xml;base64,"));
    }

    #[tokio::test]
    async fn build_router_state_exposes_all_gui_fields_from_fixture() {
        let (_dir, state) = temp_state_from_fixture();
        let st = build_router_state(&state).await.unwrap();
        let required_keys = [
            "version",
            "routingStrategy",
            "engineLeases",
            "configPath",
            "configFileUri",
            "cliScript",
            "cliAvailable",
            "acpPermissionPolicy",
            "enginesAvailable",
            "pausedSessionsCount",
            "updatedAt",
            "locale",
            "activeTasks",
            "recentRuns",
            "routes",
            "tiers",
            "cooldowns",
            "circuitBreakers",
            "adaptiveScores",
            "recentTraces",
            "usageToday",
            "budgets",
            "planGuardrails",
            "proServices",
            "proMode",
        ];
        for key in required_keys {
            assert!(
                st.get(key).is_some(),
                "build_router_state missing required GUI key: {key}"
            );
        }
        assert_eq!(st["version"], SERVER_VERSION);
        assert!(st["routes"].as_array().unwrap().len() >= 10);
        assert!(st["tiers"].as_object().unwrap().contains_key("coder"));
        assert!(st["tiers"].as_object().unwrap().contains_key("multimodal"));
    }

    #[tokio::test]
    async fn manage_router_models_validates_env_names_and_updates_atomically() {
        let (dir, state) = temp_state_from_fixture();

        // Reject raw secret in apiKeyEnv
        let bad_add = manage_router_models(
            &state,
            &json!({
                "action": "add_route",
                "route": {
                    "id": "bad-secret-route",
                    "type": "openai_chat",
                    "model": "test-model",
                    "baseUrl": "https://example.com/v1",
                    "apiKeyEnv": concat!("sk-live-", "secret1234567890")
                }
            }),
        )
        .await;
        assert!(mcp_is_error(&bad_add));

        // Valid add_route
        let good_add = manage_router_models(
            &state,
            &json!({
                "action": "add_route",
                "route": {
                    "id": "custom-test-route",
                    "type": "openai_chat",
                    "model": "test-model",
                    "baseUrl": "https://example.com/v1",
                    "apiKeyEnv": "CUSTOM_TEST_API_KEY"
                }
            }),
        )
        .await;
        assert!(!mcp_is_error(&good_add));
        assert!(dir.path().join("models.json.bak").exists());

        // Toggle route
        let toggled = manage_router_models(
            &state,
            &json!({ "action": "toggle_route", "id": "custom-test-route", "enabled": false }),
        )
        .await;
        assert!(!mcp_is_error(&toggled));
        let st = build_router_state(&state).await.unwrap();
        let added = st["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "custom-test-route")
            .unwrap();
        assert_eq!(added["enabled"], false);

        // Permission policy rejects inherit globally, accepts edits_only globally and inherit on tier
        let bad_pol = manage_router_models(
            &state,
            &json!({ "action": "set_permission_policy", "policy": "inherit" }),
        )
        .await;
        assert!(mcp_is_error(&bad_pol));

        let good_pol = manage_router_models(
            &state,
            &json!({ "action": "set_permission_policy", "policy": "edits_only" }),
        )
        .await;
        assert!(!mcp_is_error(&good_pol));
        assert_eq!(
            good_pol.pointer("/structuredContent/acpPermissionPolicy"),
            Some(&json!("edits_only"))
        );

        // Routing strategy
        let strat = manage_router_models(
            &state,
            &json!({ "action": "set_routing_strategy", "strategy": "bandit" }),
        )
        .await;
        assert!(!mcp_is_error(&strat));
        assert_eq!(
            strat.pointer("/structuredContent/routingStrategy"),
            Some(&json!("bandit"))
        );

        // Remove route
        let removed = manage_router_models(
            &state,
            &json!({ "action": "remove_route", "id": "custom-test-route" }),
        )
        .await;
        assert!(!mcp_is_error(&removed));
    }

    #[tokio::test]
    async fn app_router_action_handles_refresh_move_tier_assign_and_update_route() {
        let (_dir, state) = temp_state_from_fixture();

        let ref_res = app_router_action(&state, &json!({ "action": "refresh" })).await;
        assert!(!mcp_is_error(&ref_res));
        assert_eq!(ref_res["structuredContent"]["notice"], "Odświeżono.");

        let first_id = ref_res["structuredContent"]["routes"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let second_id = ref_res["structuredContent"]["routes"][1]["id"]
            .as_str()
            .unwrap()
            .to_string();

        let moved = app_router_action(
            &state,
            &json!({ "action": "move", "id": first_id, "direction": "down" }),
        )
        .await;
        assert!(!mcp_is_error(&moved));
        assert_eq!(moved["structuredContent"]["routes"][0]["id"], second_id);

        let assigned = app_router_action(
            &state,
            &json!({ "action": "tier_assign", "tier": "coder", "id": first_id }),
        )
        .await;
        assert!(!mcp_is_error(&assigned));
        let coder_routes = assigned["structuredContent"]["tiers"]["coder"]["routes"]
            .as_array()
            .unwrap();
        assert!(coder_routes.iter().any(|v| v.as_str() == Some(&first_id)));

        let updated = app_router_action(
            &state,
            &json!({
                "action": "update_route",
                "id": first_id,
                "defaultEffort": "xhigh",
                "defaultContextWindow": "1m"
            }),
        )
        .await;
        assert!(!mcp_is_error(&updated));
        let route_after = updated["structuredContent"]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == first_id)
            .unwrap();
        assert_eq!(route_after["defaultEffort"], "xhigh");
        assert_eq!(route_after["defaultContextWindow"], "1m");

        // Clearing via "auto"
        let cleared = app_router_action(
            &state,
            &json!({
                "action": "update_route",
                "id": first_id,
                "defaultEffort": "auto",
                "defaultContextWindow": ""
            }),
        )
        .await;
        assert!(!mcp_is_error(&cleared));
        let route_cleared = cleared["structuredContent"]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == first_id)
            .unwrap();
        assert!(route_cleared["defaultEffort"].is_null());
        assert!(route_cleared["defaultContextWindow"].is_null());
    }

    #[tokio::test]
    async fn gemini_pro_action_handles_log_colab_ccu_and_unknown_action() {
        let (_dir, state) = temp_state_from_fixture();
        let unknown = handle_gemini_pro_action(&state, &json!({ "action": "bogus" })).await;
        assert!(mcp_is_error(&unknown));

        let colab = handle_gemini_pro_action(
            &state,
            &json!({ "action": "log_colab_ccu", "gpu": "T4", "minutes": 30, "note": "smoke" }),
        )
        .await;
        assert!(!mcp_is_error(&colab));
        assert_eq!(colab["structuredContent"]["ok"], true);
    }

    #[tokio::test]
    async fn capabilities_and_usage_handlers_return_structured_output() {
        let (_dir, state) = temp_state_from_fixture();
        let listed = list_router_models_tool(&state, false).await;
        assert!(!mcp_is_error(&listed));
        assert!(listed["structuredContent"]["routeCount"].as_u64().unwrap() >= 10);

        let usage = handle_get_router_usage(&state, &json!({ "period": "7d" })).await;
        assert!(!mcp_is_error(&usage));
        assert_eq!(usage["structuredContent"]["period"], "7d");

        let caps = handle_get_router_capabilities(&state).await;
        assert!(!mcp_is_error(&caps));
        assert!(caps["structuredContent"]["routingMatrix"].is_object());
    }
}
