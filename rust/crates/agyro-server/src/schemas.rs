//! MCP 2026 tool schemas, resource listings, and response envelope helpers.
//!
//! 1:1 parity with `TOOLS` and `resources/list` in `router/server.mjs`.

use agyro_context::CONTEXT_MODES;
use agyro_core::config::TIER_NAMES;
use agyro_core::mcp_profiles::MCP_PROFILES;
use serde_json::{json, Map, Value};

use crate::assets::{agyro_icons, APP_MIME, APP_URI, CAPABILITIES_URI, DECISION_MARKER};

fn tier_enum_with_auto() -> Vec<Value> {
    let mut out = Vec::with_capacity(TIER_NAMES.len() + 1);
    out.push(Value::String("auto".to_string()));
    for name in TIER_NAMES {
        out.push(Value::String((*name).to_string()));
    }
    out
}

fn tier_enum() -> Vec<Value> {
    TIER_NAMES
        .iter()
        .map(|name| Value::String((*name).to_string()))
        .collect()
}

fn str_enum(items: &[&str]) -> Vec<Value> {
    items
        .iter()
        .map(|name| Value::String((*name).to_string()))
        .collect()
}

/// Exact 12-element MCP `TOOLS` array matching `router/server.mjs`.
pub fn tools_list() -> Value {
    let delegate_desc = format!(
        "Deleguj zadanie kodowania do taniego zewnętrznego agenta (agyro v3.2: tier-scoped adaptive/bandit routing + 3-state circuit breaker + engine slot leasing + worktree isolation/tournament + Fast-Apply REST patches + Bugbot W1+W2 + session reuse). \
Jeśli wynik zaczyna się od \"{DECISION_MARKER}\", NIE zgaduj: podejmij decyzję i wywołaj to narzędzie ponownie z resume_session_id + decision_reply. \
Call get_router_capabilities once per session to see live healthy routes, plan-limit headroom, and optimal tier/tool recommendations."
    );
    let resume_desc = format!("ID sesji z komunikatu {DECISION_MARKER}.");

    let mut delegate_props = Map::new();
    let delegate_props_part1 = json!({
        "task_description": { "type": "string", "description": "Pełny opis zadania (wymagany, chyba że wznawiasz sesję)." },
        "working_directory": { "type": "string", "description": "Katalog roboczy (domyślnie CWD serwera)." },
        "file_paths": { "type": "array", "items": { "type": "string" }, "description": "Istotne pliki (względem working_directory)." },
        "image_paths": { "type": "array", "items": { "type": "string" }, "description": "Ścieżki do obrazów (.png/.jpg/.jpeg/.webp/.gif) dla modeli z vision." },
        "preferred_model": { "type": "string", "description": "Opcjonalnie: nazwa/alias/tag, np. \"deepseek v4.1 flash\", \"muse-spark-1.3\", \"longcat-2.5\", \"fusion\", \"auto\", \"free\"." },
        "tier": { "type": "string", "enum": tier_enum_with_auto(), "description": "Opcjonalny tier/kolejka modeli (neon, helium, advanced, reviewer, coder, routine, multimodal). Domyślnie auto (multimodal przy obrazach, inaczej cascade/coder)." },
        "strict_tier": { "type": "boolean", "description": "Jeśli true, nie spada na fallbackTier po wyczerpaniu wybranego tieru." },
        "confidential_only": { "type": "boolean", "description": "Jeśli true, wyklucza modele stealth/logs_data (np. dla kodu komercyjnego)." },
        "memory_mode": { "type": "string", "enum": ["read_auto", "read_only", "off"], "description": "Wspólna pamięć mnemon: read_auto (recall + bramkowany auto-zapis bez AGY), read_only, off. Domyślnie read_auto." },
        "bugbot_mode": { "type": "string", "enum": ["auto", "gate_only", "off"], "description": "Automatyczna weryfikacja Bugbot W1+W2 wewnątrz routera: auto (W1+W2+auto-fix), gate_only (tylko W1), off. Dotyczy wyłącznie tras ACP z allow_edits=true w repo git (trasy REST są tekstowe / read-only)." },
        "max_fix_rounds": { "type": "number", "description": "Maksymalna liczba automatycznych rund naprawczych W1/W2 (domyślnie 2)." },
        "mode": { "type": "string", "enum": ["auto", "acp_only", "rest_only", "tournament"], "description": "Domyślnie auto; tournament uruchamia Best-of-N w izolowanych worktree z różnych rodzin modeli." },
        "tournament_candidates": { "type": "number", "description": "Liczba równoległych kandydatów w mode=tournament (domyślnie 2, max 3)." },
        "rest_apply_edits": { "type": "boolean", "description": "Gdy true, trasy REST generują bloki SEARCH/REPLACE aplikowane bezpiecznie na dysku i weryfikowane przez Bugbot W1+W2." },
        "response_format": { "type": "string", "enum": ["markdown", "json"], "description": "Format odpowiedzi: markdown (domyślny) lub json (strukturalny dla run_workflow)." },
        "compact_board_card": { "type": "boolean", "description": "Gdy true, dodaje 5-liniową kartę statusu dla Swarm Board (Alt+S)." },
        "caller_tag": { "type": "string", "description": "Opcjonalny tag wywołującego (np. nazwa workera /swarm lub kroku workflow)." },
        "strict_model": { "type": "boolean", "description": "Tylko trasy pasujące do preferred_model (bez fallbacku)." },
        "allow_edits": { "type": "boolean", "description": "Czy agent ACP może edytować pliki (domyślnie true). REST zwraca tylko kod/tekst." },
        "allow_protected_paths": { "type": "boolean", "description": "Zezwól na zapis w skonfigurowanych chronionych katalogach (blockedWritePaths / SAFETY_READONLY_DIRS) (tylko po zgodzie użytkownika)." }
    });
    let delegate_props_part2 = json!({
        "resume_session_id": { "type": "string", "description": resume_desc },
        "decision_reply": { "type": "string", "description": "Odpowiedź/decyzja dla subagenta." },
        "reasoning_effort": { "type": "string", "enum": ["max", "ultra", "xhigh", "high", "medium", "low", "off"], "description": "Poziom rozumowania (domyślnie max — wybiera najwyższy wspierany poziom)." },
        "context_window": { "type": "string", "enum": ["max", "1m", "200k"], "description": "Długość okna kontekstu (domyślnie max — np. 1m w Perch Roost)." },
        "goal_mode": { "type": "boolean", "description": "Tryb autonomicznej pętli celu (dłuższy timeout + instrukcja iteracyjnej weryfikacji aż do spełnienia kryteriów)." },
        "goal_timeout_ms": { "type": "number", "description": "Timeout dla goal_mode w ms (domyślnie 1800000 = 30 min; 0 = bez twardego limitu, tylko watchdog bezczynności + monitor)." },
        "save_progress": { "type": "boolean", "description": "Domyślnie true — zapisuje plik postępu w smart-hybrid-router/runs/<timestamp>-<slug>.md." },
        "progress_file": { "type": "string", "description": "Opcjonalna ścieżka do istniejącego pliku postępu (do kontynuacji zadania)." },
        "stall_timeout_ms": { "type": "number", "description": "Limit bezczynności ACP w ms przed automatycznym przełączeniem na kolejną trasę (domyślnie 90000; w trakcie wykonywania narzędzia/skryptu automatycznie wydłużany do min. 300000; 0 = wyłączony)." },
        "checkpoint_every_chars": { "type": "number", "description": "Co ile znaków wyjścia zapisywać checkpoint do pliku postępu (domyślnie 2000, 0 = wyłączone)." },
        "handoff_retry_limit": { "type": "boolean", "description": "Domyślnie true — po wykryciu rate-limit ponów tę samą trasę raz po krótkiej pauzie, zanim przejdziesz do kolejnej." },
        "mcp_profile": { "type": "string", "enum": str_enum(MCP_PROFILES), "default": "auto", "description": "Profil serwerów MCP przekazywanych trasom ACP: auto (automatycznie dołącza creative: artcraft+forma przy zadaniach graficznych/medialnych/PDF/biurowych/3D, mnemon na advanced, oraz fast przy dużych plikach na coder/advanced), none (bez MCP), core/lsp/rich/research/creative/rust/go/fast (z ~/.agents/mcp.canonical.json). Domyślnie auto." },
        "file_context_mode": { "type": "string", "enum": str_enum(CONTEXT_MODES), "default": "auto", "description": "Kompresja kontekstu plików dla tras REST i ACP: auto (próg wg tieru + outline dużych plików + zawężanie po context_length), full (surowe pliki), compact (kompaktowe białe znaki/base64), outline (sygnatury z @L), off (wyłączona). Domyślnie auto." },
        "pre_snapshot": { "type": "boolean", "description": "Domyślnie true przy allow_edits=true w repo git: 0-tokenowy snapshot refs/ przed edycją ACP (fail-open, bez wpływu na HEAD)." },
        "isolation": { "type": "string", "enum": ["none", "worktree", "worktree_patch"], "description": "Opcjonalna izolacja edycji ACP w tymczasowym git worktree: none, worktree (aplikuje patch), worktree_patch (zwraca diff bez zapisu do cwd)." },
        "rollback_on_fail": { "type": "boolean", "description": "Jeśli true i utworzono pre-edit snapshot, przywróć drzewo robocze gdy uruchomienie zakończy się błędem." },
        "verify_command": { "type": "string", "description": "Opcjonalne polecenie weryfikacji po zakończeniu edycji." },
        "acceptance_criteria": { "type": "string", "description": "Opcjonalne kryteria akceptacji przekazywane do agenta i Bugbot W2." },
        "allow_progress_edit": { "type": "boolean", "description": "Domyślnie false — nie prosi agenta o edycję pliku postępu w runs/." },
        "async": { "type": "boolean", "description": "Jeśli true, zwraca natychmiast task_id do odpytywania przez get_task_status / anulowania przez cancel_task." }
    });
    for part in [delegate_props_part1, delegate_props_part2] {
        if let Value::Object(map) = part {
            delegate_props.extend(map);
        }
    }

    Value::Array(vec![
        json!({
            "name": "delegate_smart_task",
            "description": delegate_desc,
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            },
            "outputSchema": {
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "routeId": { "type": "string" },
                    "engine": { "type": "string" },
                    "model": { "type": "string" },
                    "family": { "type": "string" },
                    "tier": { "type": "string" },
                    "text": { "type": "string" },
                    "changedFiles": { "type": "array", "items": { "type": "string" } },
                    "w1Passed": { "type": ["boolean", "null"] },
                    "w2BlockingCount": { "type": ["number", "null"] },
                    "snapshotRef": { "type": ["string", "null"] },
                    "patch": { "type": ["string", "null"] },
                    "boardCard": { "type": ["string", "null"] },
                    "needsDecision": { "type": "boolean" },
                    "sessionId": { "type": ["string", "null"] },
                    "task_id": { "type": "string" },
                    "status": { "type": "string" },
                    "applyFailed": { "type": "boolean" }
                }
            },
            "inputSchema": {
                "type": "object",
                "properties": Value::Object(delegate_props)
            }
        }),
        json!({
            "name": "get_task_status",
            "description": "Sprawdź status asynchronicznego zadania uruchomionego przez delegate_smart_task(async=true).",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "required": ["task_id"],
                "properties": {
                    "task_id": { "type": "string", "description": "ID zadania zwrócone przez delegate_smart_task(async=true)." }
                }
            }
        }),
        json!({
            "name": "cancel_task",
            "description": "Anuluj aktywne zadanie asynchroniczne (wysyła AbortSignal i zamyka proces potomny ACP/REST).",
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "required": ["task_id"],
                "properties": {
                    "task_id": { "type": "string", "description": "ID zadania do anulowania." }
                }
            }
        }),
        json!({
            "name": "list_router_models",
            "description": "Pokaż trasy z models.json: włączone/wyłączone, dostępność kluczy (tylko true/false) i lokalnych usług.",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_ui_state": { "type": "boolean", "description": "Dołącz pełny stan GUI w structuredContent (domyślnie false dla oszczędności kontekstu)." }
                }
            },
            "_meta": { "ui": { "resourceUri": APP_URI } }
        }),
        json!({
            "name": "manage_router_models",
            "description": "Zmień models.json (z kopią .bak): add_route, remove_route, toggle_route, reorder_cascade, set_default_acp_model, reorder_tier, assign_tier_route, remove_tier_route, set_tier_fallback, clear_cooldown, set_permission_policy, set_routing_strategy. Klucze podawaj WYŁĄCZNIE jako nazwę zmiennej środowiskowej (apiKeyEnv).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "add_route",
                            "remove_route",
                            "toggle_route",
                            "reorder_cascade",
                            "set_default_acp_model",
                            "reorder_tier",
                            "assign_tier_route",
                            "remove_tier_route",
                            "set_tier_fallback",
                            "clear_cooldown",
                            "set_permission_policy",
                            "set_routing_strategy"
                        ]
                    },
                    "route": { "type": "object", "description": "add_route: {id,type(acp|openai_chat),model,label?,baseUrl?,apiKeyEnv?,aliases?,tags?,timeoutMs?,localHealthCheck?}" },
                    "id": { "type": "string", "description": "remove_route / toggle_route / assign_tier_route / remove_tier_route / clear_cooldown: id trasy." },
                    "kind": { "type": "string", "enum": ["rate_limit", "quota", "auth_expired", "model_unavailable"], "description": "clear_cooldown: opcjonalny typ cooldownu do wyczyszczenia." },
                    "enabled": { "type": "boolean", "description": "toggle_route: nowy stan (domyślnie przełącz)." },
                    "order": { "type": "array", "items": { "type": "string" }, "description": "reorder_cascade / reorder_tier: lista id w nowej kolejności." },
                    "model_id": { "type": "string", "description": "set_default_acp_model: id trasy ACP lub model." },
                    "tier": { "type": "string", "enum": tier_enum(), "description": "Nazwa tieru dla akcji tierowych." },
                    "fallbackTier": { "type": "string", "description": "set_tier_fallback: nazwa tieru fallbackowego (lub \"\" aby wyłączyć)." },
                    "policy": { "type": "string", "enum": ["turbo", "edits_only", "ask", "inherit"], "description": "set_permission_policy: polityka uprawnień ACP (turbo | edits_only | ask; inherit tylko przy podanym tier)." },
                    "strategy": { "type": "string", "enum": ["bandit", "adaptive", "static"], "description": "set_routing_strategy: strategia routingu." }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "run_quality_gate",
            "description": "Warstwa 1 (0 tokenów): deterministyczna bramka jakości — Secret Gate (gitleaks + regex) -> lint/typecheck zmienionych plików (ruff, pyright, biome/eslint, PSScriptAnalyzer, shellcheck, rust, go) -> szybkie testy targetowane.",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "working_directory": { "type": "string", "description": "Katalog repozytorium." },
                    "base_ref": { "type": "string", "description": "Opcjonalny punkt odniesienia git (np. main, HEAD~1)." },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Opcjonalna jawna lista plików do sprawdzenia." },
                    "mode": { "type": "string", "enum": ["fast", "lint_only", "full"], "description": "Domyślnie fast." }
                }
            }
        }),
        json!({
            "name": "review_diff",
            "description": "Warstwa 2 (0 tokenów Google): tani cross-model Bugbot review na git diff -U8 z obowiązkowym Secret Gate i wykluczeniem rodziny autora. Tryb adversarial uruchamia równolegle 2 różne rodziny modeli (Red-Team dla /boost i /teamwork).",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "working_directory": { "type": "string", "description": "Katalog repozytorium." },
                    "base_ref": { "type": "string", "description": "Opcjonalny ref git." },
                    "intent": { "type": "string", "description": "Krótki opis celu zmiany / specyfikacji." },
                    "exclude_family": { "type": "string", "description": "Rodzina modelu autora do wykluczenia (np. deepseek, glm, gemini)." },
                    "preferred_model": { "type": "string", "description": "Opcjonalny preferowany model recenzenta." },
                    "confidential_only": { "type": "boolean", "description": "Wyklucz modele stealth/logs_data." },
                    "review_mode": { "type": "string", "enum": ["standard", "adversarial"], "description": "standard (domyślny) lub adversarial (2 równoległe rodziny Red-Team)." }
                }
            }
        }),
        json!({
            "name": "get_router_usage",
            "description": "Zunifikowany raport zużycia i limitów Smart Hybrid Router (wywołania, tokeny, cooldowny, zaoszczędzone tury AGY + opcjonalnie oficjalne salda OpenRouter/DeepSeek/SiliconFlow/OpenCode).",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "period": { "type": "string", "enum": ["today", "7d", "30d", "all"], "description": "Okres raportu (domyślnie 7d)." },
                    "refresh_balances": { "type": "boolean", "description": "Czy odpytać oficjalne API sald i opencode stats (domyślnie false, cache 5 min)." },
                    "include_ui_state": { "type": "boolean", "description": "Dołącz pełny stan GUI w structuredContent (domyślnie false)." }
                }
            },
            "_meta": { "ui": { "resourceUri": APP_URI } }
        }),
        json!({
            "name": "open_router_panel",
            "title": "agyro",
            "description": "Otwiera interaktywny panel GUI Smart Hybrid Router: lista modeli, status kluczy i lokalnych usług, przełączniki kaskady.",
            "inputSchema": { "type": "object", "properties": {} },
            "icons": agyro_icons(),
            "_meta": {
                "ui": { "resourceUri": APP_URI },
                "com.google.antigravity/ui": {
                    "entrypoints": [
                        { "type": "aux_pane", "title": "agyro" },
                        { "type": "global", "title": "agyro" }
                    ]
                }
            }
        }),
        json!({
            "name": "app_router_action",
            "title": "Smart Router (akcje panelu)",
            "description": "Tylko dla panelu GUI: refresh, toggle, move, set_primary, add_route, remove_route, test_route, test_active, update_route, set_permission_policy.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "refresh",
                            "toggle",
                            "move",
                            "set_primary",
                            "add_route",
                            "remove_route",
                            "test_route",
                            "test_active",
                            "update_route",
                            "tier_move",
                            "tier_primary",
                            "tier_assign",
                            "tier_remove",
                            "tier_fallback",
                            "get_usage",
                            "clear_cooldown",
                            "set_permission_policy",
                            "set_routing_strategy"
                        ]
                    },
                    "strategy": { "type": "string", "enum": ["bandit", "adaptive", "static"] },
                    "id": { "type": "string" },
                    "kind": { "type": "string" },
                    "tier": { "type": "string" },
                    "fallbackTier": { "type": "string" },
                    "policy": { "type": "string", "enum": ["turbo", "edits_only", "ask", "inherit"] },
                    "period": { "type": "string" },
                    "refreshBalances": { "type": "boolean" },
                    "enabled": { "type": "boolean" },
                    "direction": { "type": "string", "enum": ["up", "down"] },
                    "route": { "type": "object" },
                    "defaultEffort": { "type": "string", "description": "update_route: domyślny effort trasy (\"\" lub \"auto\" usuwa ustawienie)." },
                    "defaultContextWindow": { "type": "string", "description": "update_route: domyślne okno kontekstu trasy (\"\" lub \"auto\" usuwa ustawienie)." }
                }
            },
            "_meta": { "ui": { "visibility": ["app"] } }
        }),
        json!({
            "name": "get_router_capabilities",
            "description": "Returns live operational capabilities of agyro: healthy ready routes per tier, cooldowns, plan-limit headroom (Google Pro credits, Gemini CLI 24h cap, Colab Pro CCU cap), optional Pro lanes (batch/cache/CLI/colab), and recommended workload routing matrix. Call once per session before delegating to choose the optimal route autonomously.",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "gemini_pro_action",
            "description": "Optional Google AI Pro helpers with hard plan-limit guardrails (gracefully returns unavailable when keys/CLIs are absent; zero mandatory Pro dependency). Actions: batch_submit, batch_status, cache_create, cache_generate, cache_delete, gemini_cli_qa, log_colab_ccu.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "batch_submit",
                            "batch_status",
                            "cache_create",
                            "cache_generate",
                            "cache_delete",
                            "gemini_cli_qa",
                            "log_colab_ccu"
                        ]
                    },
                    "model": { "type": "string" },
                    "requests": { "type": "array" },
                    "name": { "type": "string" },
                    "contents": { "type": "array" },
                    "systemInstruction": { "type": "object" },
                    "ttlSeconds": { "type": "number" },
                    "displayName": { "type": "string" },
                    "cachedContent": { "type": "string" },
                    "prompt": { "type": "string" },
                    "cwd": { "type": "string" },
                    "gpu": { "type": "string" },
                    "minutes": { "type": "number" },
                    "ccu": { "type": "number" },
                    "note": { "type": "string" }
                }
            }
        }),
    ])
}

/// MCP `resources/list` payload exposing `ui://agyro/app.html` and `agyro://capabilities`.
pub fn resources_list() -> Value {
    let icons = agyro_icons();
    json!({
        "resources": [
            {
                "uri": APP_URI,
                "name": "agyro UI",
                "description": "Panel GUI do podglądu, testowania i zarządzania modelami Smart Hybrid Router.",
                "mimeType": APP_MIME,
                "icons": icons,
                "_meta": { "ui": { "prefersBorder": false } }
            },
            {
                "uri": CAPABILITIES_URI,
                "name": "agyro capabilities",
                "description": "Live operational capabilities, healthy routes per tier, plan-limit guardrails, optional Pro tools, and routing matrix.",
                "mimeType": "application/json",
                "icons": icons
            }
        ]
    })
}

/// Wrap plain text into an MCP `tools/call` response envelope.
pub fn mcp_text(text: impl Into<String>, is_error: bool) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "content".to_string(),
        json!([{ "type": "text", "text": text.into() }]),
    );
    if is_error {
        obj.insert("isError".to_string(), Value::Bool(true));
    }
    Value::Object(obj)
}

/// Wrap summary text and `structuredContent` into an MCP `tools/call` response envelope.
pub fn mcp_with_state(
    summary: impl Into<String>,
    structured_content: Value,
    is_error: bool,
) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "content".to_string(),
        json!([{ "type": "text", "text": summary.into() }]),
    );
    obj.insert("structuredContent".to_string(), structured_content);
    if is_error {
        obj.insert("isError".to_string(), Value::Bool(true));
    }
    Value::Object(obj)
}

/// Extract `isError` flag from an MCP response value.
pub fn mcp_is_error(res: &Value) -> bool {
    res.get("isError").and_then(Value::as_bool).unwrap_or(false)
}

/// Extract primary text content from an MCP response value.
pub fn mcp_first_text(res: &Value) -> &str {
    res.pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or("")
}
